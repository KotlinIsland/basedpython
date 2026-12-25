//! dedicated django support — model detection and the field/member
//! machinery the `django.db.models` runtime magic needs
//!
//! types come from the `django-stubs` package. the stubs are designed
//! around their mypy plugin; everything here re-derives what that plugin
//! computes, from information the stubs themselves declare (the
//! `_pyi_private_set_type`/`_pyi_private_get_type` markers on field
//! classes, the `to=` argument of relation fields), so detection stays
//! semantic and nothing is guessed. see
//! `docs/basedpython/frameworks/django.md`

use std::borrow::Cow;
use std::ops::Range;

use ruff_db::files::File;
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::{self, StatementVisitor};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_stdlib::identifiers::is_identifier;
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{
    ImportingFile, KnownModule, ModuleName, file_to_module, resolve_module, resolve_real_module,
};
use ty_python_core::definition::{Definition, DefinitionKind, DefinitionState};
use ty_python_core::scope::ScopeId;
use ty_python_core::{
    CreationReading, Program, ProgramFile, ReadingGuard, Truthiness, global_scope, place_table,
    semantic_index, use_def_map,
};

use crate::django_registry::facts::{
    AdminArgument, Event, Method, Runs, SITE_REGISTER_METHOD, Site, file_facts,
};
use crate::django_registry::settings::Value as SettingValue;
use crate::django_registry::{
    InstalledAppLabels, MODELS_MODULE, Settings, admin_instances, admin_setup,
    installed_app_labels, project_registry, qualified_name,
};
use crate::place::{
    ModuleGlobals, Place, imported_symbol, known_module_symbol, place_from_bindings,
    place_from_declarations,
};
use crate::stub_mapping::runtime_class_body;
use crate::types::ProgramEnvironment;
use crate::types::attribute_write::{
    DescriptorSetterDomain, attribute_write_requirement, descriptor_setter_domain,
};
use crate::types::call::{Argument, ArgumentParameter, CallArguments};
use crate::types::class::{
    CodeGeneratorKind, DynamicClassLiteral, Field, FieldKind, Override, solved_specialization,
};
use crate::types::creation::{
    self, CertainlyRunIndex, RunList, Statement, binding_type_in, class_statement,
    definition_reading,
};
use crate::types::function::FunctionType;
use crate::types::generics::Specialization;
use crate::types::ide_support::{
    ClassAttributeValue, class_attribute_value, definitions_for_name, module_global_definition,
};
use crate::types::infer::{
    infer_complete_scope_types, infer_creation_definition_types, nearest_enclosing_class,
    original_class_type,
};
use crate::types::list_members::all_end_of_scope_members;
use crate::types::member::class_member;
use crate::types::name_fallback::claimed_by_name_resolution;
use crate::types::protocol_class::{InlineProtocolMember, InlineProtocolMemberForm};
use crate::types::signatures::{Parameter, Parameters, Signature};
use crate::types::visitor::any_over_type;
use crate::types::{
    BindingContext, BoundMethodType, BoundTypeVarInstance, ClassBase, ClassLiteral, ClassType,
    GenericAlias, GenericContext, IntersectionBuilder, IntersectionType, KnownClass,
    KnownInstanceType, PropertyInstanceType, SelfTypeVarOrigin, StaticClassLiteral, SubclassOfType,
    Type, TypeContext, TypeVarBoundOrConstraints, TypeVarKind, TypeVarVariance, UnionType,
    binding_type, definition_expression_type,
};
use crate::{Db, FxIndexMap, FxIndexSet, ImportAliasResolution, ResolvedDefinition, SemanticModel};

mod field_strings;
mod lookups;
mod setting_paths;
mod setting_values;

pub(in crate::types) use field_strings::{
    FieldString, added_names_given, admin_unhashable_field_lists, class_attribute_field_strings,
    field_candidates, field_declaration, field_is_null, lookup_candidates,
    queryset_call_field_keywords, queryset_call_field_strings,
};
pub(in crate::types) use setting_paths::report_unimportable_setting_paths;
pub(in crate::types) use setting_values::report_invalid_setting_values;

pub(in crate::types) fn is_model(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    has_base(db, class, KnownClass::DjangoModel)
}

/// `class` is a `django.db.models.Field` subclass (relation fields included)
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
pub(in crate::types) fn is_field_class<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> bool {
    has_base(db, class, KnownClass::DjangoField)
}

/// `class` is a to-one relation field (`ForeignKey`, `OneToOneField`)
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
pub(in crate::types) fn is_relation_field_class<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> bool {
    has_base(db, class, KnownClass::DjangoForeignKey)
}

fn has_base(db: &dyn Db, class: StaticClassLiteral<'_>, base: KnownClass) -> bool {
    class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .any(|candidate| candidate.is_known(db, base))
}

/// `class` has a base declared as `name` in the module `module`
///
/// the classes this identifies (drf's view and serializer bases, django's
/// `ModelForm`) carry no runtime magic of their own; matching the declaring
/// module and name recognises them as exactly as a `KnownClass` variant would
fn has_base_named(db: &dyn Db, class: StaticClassLiteral<'_>, module: &str, name: &str) -> bool {
    class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|candidate| candidate.class_literal(db).as_static())
        .any(|candidate| is_literal_named(db, candidate, module, name))
}

/// `class` is a drf view or viewset — the classes whose `queryset` names the
/// model their filter-backend field lists are resolved against
fn is_drf_generic_view(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    has_base_named(db, class, "rest_framework.generics", "GenericAPIView")
}

/// the single type `class`'s own body binds `name` to
///
/// the binding is read out of the place table rather than by member lookup,
/// deliberately: resolving it as a member would infer the very scope these
/// queries run from. `None` when the body doesn't bind `name`, or binds it
/// more than one way
fn own_body_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<Type<'db>> {
    let body_scope = class.body_scope(db);
    let symbol = place_table(db, body_scope).symbol_id(name)?;
    let use_def = use_def_map(db, body_scope);
    let mut bound = None;
    for binding in use_def.end_of_scope_symbol_bindings(symbol) {
        let DefinitionState::Defined(definition) = binding.binding else {
            continue;
        };
        let candidate = binding_type_in(db, env, definition);
        // more than one binding only agrees if they say the same thing
        if bound.is_some_and(|bound| bound != candidate) {
            return None;
        }
        bound = Some(candidate);
    }
    bound
}

/// the model a drf view's filter-backend field lists resolve against: the
/// model its own `queryset` is a queryset of. `None` for anything else —
/// a view that builds its queryset in `get_queryset`, or inherits it, leaves
/// nothing to resolve against, and drf ignores the `model` attribute entirely
/// (it was removed in drf 3.0), so that is not a source either
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
pub(in crate::types) fn drf_view_model<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let env = &ProgramEnvironment::from_file(class.program_file(db));
    if !is_drf_generic_view(db, class) {
        return None;
    }
    queryset_or_manager_model(db, env, own_body_binding(db, env, class, "queryset")?)
}

/// how a django field constructor call specializes the field class it makes
pub(in crate::types) enum FieldInstance<'db> {
    /// the specialization pinned here, which the call's own inference can't give
    Pinned(Type<'db>),
    /// the stubs' constructor specializes the class itself, so the call's own
    /// inference gives it
    Constructed,
}

/// how a django field constructor call specializes the field class it makes,
/// or `None` when the call is not one
///
/// the stubs have declared a field's set/get types (`_ST`/`_GT`) in two ways.
/// older stubs leave the specialization to their mypy plugin: `_ST`/`_GT`
/// appear in no constructor parameter that could solve them, and every concrete
/// field class declares its types as `_pyi_private_set_type` /
/// `_pyi_private_get_type` markers instead, a relation field using `Any` in the
/// markers where the plugin substitutes the `to=` model. that is re-derived
/// here: marker types, `to=` substitution, `null=True` unioning `None`, and
/// anything dynamic (a string `to=`, a non-literal `null=`) degrades to no
/// pinning
///
/// newer stubs declare the types as defaults of the class's type parameters,
/// and a constructor overload whose `self` is annotated with the
/// specialization a `null=True` or a `to=` model gives, so the call's own
/// inference solves them, and nothing is pinned here. the markers decide which
/// form a class uses: a class with them is read by them
pub(in crate::types) fn field_constructor_instance_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    to_arg: Option<Type<'db>>,
    null_arg: Option<Type<'db>>,
    through_arg: Option<Type<'db>>,
) -> Option<FieldInstance<'db>> {
    if !is_field_class(db, class) {
        return None;
    }
    let generic_context = class.generic_context(db)?;
    if generic_context.len(db) != 2 {
        return None;
    }

    // a fact that doesn't resolve degrades to no pinning, and that degradation is pinned to
    // `Unknown` explicitly: leaving a type parameter no constructor parameter solves and
    // no default fills to the call's own inference would solve it to `Never` rather than
    // leave it gradual
    let unknown = || specialized_instance(db, env, class, [Type::unknown(), Type::unknown()]);

    // `ManyToManyField` is generic over `(_To, _Through)`, not `(_ST, _GT)`
    if has_base(db, class, KnownClass::DjangoManyToManyField) {
        return Some(FieldInstance::Pinned(
            many_to_many_instance_type(db, env, class, to_arg, through_arg).unwrap_or_else(unknown),
        ));
    }

    let markers = marker_type(db, class, "_pyi_private_set_type").zip(marker_type(
        db,
        class,
        "_pyi_private_get_type",
    ));
    if let Some(markers) = markers {
        return Some(FieldInstance::Pinned(
            pinned_field_instance_type(db, env, class, markers, to_arg, null_arg)
                .unwrap_or_else(unknown),
        ));
    }

    // without markers, a type parameter is the default the stubs give it unless an overload's
    // `self` says otherwise. a non-literal `null=` reaches the overload the stubs deprecate
    // because it can't give the field's type, and keeps the defaults, which leave `None` out
    let constructed = generic_context
        .variables(db)
        .all(|variable| variable.default_type(db).is_some())
        && is_null(null_arg).is_some();
    Some(if constructed {
        FieldInstance::Constructed
    } else {
        FieldInstance::Pinned(unknown())
    })
}

/// the instance type a call of the field class `class` with `to` as its model,
/// a model class, and `null` gives, under either form of the stubs: the type
/// the call's own inference gives where the stubs' constructor specializes the
/// class itself (see [`field_constructor_instance_type`])
///
/// where a model is named by a string the stubs can't resolve it, and only the
/// model django resolves it to says what the field holds
fn field_instance_for_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    to: Option<Type<'db>>,
    null: Option<Type<'db>>,
    through: Option<Type<'db>>,
) -> Option<Type<'db>> {
    match field_constructor_instance_type(db, env, class, to, null, through)? {
        FieldInstance::Pinned(ty) => Some(ty),
        FieldInstance::Constructed => {
            let mut arguments = CallArguments::none();
            if let Some(to) = to {
                arguments.push(Argument::Positional, to);
                if is_relation_field_class(db, class) {
                    // `on_delete`, which says nothing of the field's type
                    arguments.push(Argument::Positional, Type::unknown());
                }
            }
            if let Some(null) = null {
                arguments.push(Argument::Keyword("null"), null);
            }
            Type::ClassLiteral(ClassLiteral::Static(class))
                .try_call(db, env, &arguments)
                .ok()
                .map(|bindings| bindings.return_type(db, env))
        }
    }
}

fn many_to_many_instance_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    to_arg: Option<Type<'db>>,
    through_arg: Option<Type<'db>>,
) -> Option<Type<'db>> {
    let target = model_target_instance(db, env, to_arg?)?;
    let through = through_arg
        .and_then(|through| model_target_instance(db, env, through))
        .unwrap_or_else(Type::unknown);
    Some(specialized_instance(db, env, class, [target, through]))
}

fn pinned_field_instance_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    (set_marker, get_marker): (Type<'db>, Type<'db>),
    to_arg: Option<Type<'db>>,
    null_arg: Option<Type<'db>>,
) -> Option<Type<'db>> {
    let (mut set_ty, mut get_ty) = if is_relation_field_class(db, class) {
        let target = model_target_instance(db, env, to_arg?)?;
        (
            replace_dynamic(db, env, set_marker, target),
            replace_dynamic(db, env, get_marker, target),
        )
    } else {
        // the plugin reads a marker as it is declared, and `Field` declares both as `Any`, so a
        // class that declares only its get type, as a `DurationField` does, has a gradual set
        // type and the get type it declares
        let declared = |marker| {
            if contains_dynamic(db, marker) {
                Type::unknown()
            } else {
                marker
            }
        };
        (declared(set_marker), declared(get_marker))
    };

    if is_null(null_arg)? {
        set_ty = UnionType::from_two_elements(db, env, set_ty, Type::none(db, env));
        get_ty = UnionType::from_two_elements(db, env, get_ty, Type::none(db, env));
    }

    Some(specialized_instance(db, env, class, [set_ty, get_ty]))
}

/// resolve a literal `null=` argument: absent or `False` → `Some(false)`,
/// `True` → `Some(true)`, anything dynamic → `None` (degrade to no pinning)
fn is_null(null_arg: Option<Type<'_>>) -> Option<bool> {
    match null_arg {
        None => Some(false),
        Some(ty) => ty.as_bool_literal(),
    }
}

/// the instance type of a `to=`/`through=` argument, when it statically
/// resolves to a django model class
fn model_target_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    to_arg: Type<'db>,
) -> Option<Type<'db>> {
    let class = to_arg.as_class_literal()?;
    if !class.as_static().is_some_and(|class| is_model(db, class)) {
        return None;
    }
    to_arg.to_instance_approximation(db, env)
}

/// the first `name` declaration found on the mro, in mro order
fn marker_type<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<Type<'db>> {
    class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.static_class_literal_and_specialization(db))
        .find_map(|(base, _)| {
            class_member(db, base.body_scope(db), name).ignore_possibly_undefined()
        })
}

/// substitute the dynamic parts of a relation-field marker (`Any` in
/// `Any | Combinable`) with the resolved `to=` model instance type
fn replace_dynamic<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    marker: Type<'db>,
    replacement: Type<'db>,
) -> Type<'db> {
    match marker {
        Type::Union(union) => union.map(db, env, |element| {
            if element.is_dynamic() {
                replacement
            } else {
                *element
            }
        }),
        ty if ty.is_dynamic() => replacement,
        ty => ty,
    }
}

fn contains_dynamic(db: &dyn Db, ty: Type<'_>) -> bool {
    match ty {
        Type::Union(union) => union.elements(db).iter().any(Type::is_dynamic),
        ty => ty.is_dynamic(),
    }
}

fn specialized_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    types: [Type<'db>; 2],
) -> Type<'db> {
    let class_type = class.apply_specialization(db, |generic_context| {
        generic_context.specialize(db, Cow::Owned(types.to_vec()))
    });
    Type::instance(db, env, class_type)
}

/// `ty` is an instance of a `django.db.models.Field` subclass
pub(in crate::types) fn is_field_instance(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    ty: Type<'_>,
) -> bool {
    instance_static_class(db, env, ty).is_some_and(|class| is_field_class(db, class))
}

/// whether the binding `definition` in a model's body certainly binds something other than a field:
/// an assignment to the name alone whose value is not one, as `username = None` is, whatever the
/// name is declared as where it is inherited
pub(in crate::types) fn binds_other_than_field<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    module: &ParsedModuleRef,
) -> bool {
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment)
            if assignment.unpack().is_none()
                && matches!(assignment.target(module), ast::Expr::Name(_)) =>
        {
            assignment.value(module)
        }
        DefinitionKind::AnnotatedAssignment(assignment) => match assignment.value(module) {
            Some(value) => value,
            None => return false,
        },
        _ => return false,
    };
    let ty = definition_expression_type(db, definition, value);
    !ty.has_dynamic(db, env) && !is_field_instance(db, env, ty)
}

fn is_relation_field_instance(db: &dyn Db, env: &ProgramEnvironment<'_>, ty: Type<'_>) -> bool {
    instance_static_class(db, env, ty).is_some_and(|class| is_relation_field_class(db, class))
}

pub(in crate::types) fn is_many_to_many_instance(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    ty: Type<'_>,
) -> bool {
    instance_static_class(db, env, ty)
        .is_some_and(|class| has_base(db, class, KnownClass::DjangoManyToManyField))
}

/// the nominal class of an instance type, with a basedpython use-site modifier
/// erased first
///
/// every question in this module is about the class a value is an instance of,
/// and a constructor call in a `.by` file infers as `final CharField[…]` — a
/// restricted type, whose nominal class is nothing at all. reading through the
/// modifier is what keeps a model's fields visible there
fn nominal_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<ClassType<'db>> {
    ty.erase_restriction(db).nominal_class(db, env)
}

fn instance_static_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<StaticClassLiteral<'db>> {
    nominal_class(db, env, ty)?.class_literal(db).as_static()
}

/// a string argument a model declares, as far as it can be read statically
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
pub(crate) enum StringArgument {
    /// not given
    Absent,
    /// a literal string
    Literal(Box<str>),
    /// given, but not as a literal string
    Dynamic,
}

impl StringArgument {
    /// the name django builds from a related-name argument, formatting it with
    /// the declaring model's lowercased class name and its app label, where that
    /// is known. an empty string is falsy, so django treats it exactly as a
    /// missing one
    fn related_name(
        &self,
        class_name: &str,
        app_label: Option<&str>,
        allow_model_name: bool,
    ) -> RelatedName {
        match self {
            Self::Absent => RelatedName::Absent,
            Self::Literal(value) if value.is_empty() => RelatedName::Absent,
            Self::Literal(value) => {
                NamePattern::format(value, class_name, app_label, allow_model_name)
                    .map_or(RelatedName::Unreadable, RelatedName::Known)
            }
            Self::Dynamic => RelatedName::Unreadable,
        }
    }
}

/// a related name or related query name in effect for a relation
enum RelatedName {
    /// none is given, so django falls back to the next source of the name
    Absent,
    Known(NamePattern),
    /// one is given, but it can't be read statically
    Unreadable,
}

impl RelatedName {
    /// whether the related name hides the relation, as one ending in `+` does
    fn hides(&self) -> bool {
        matches!(self, Self::Known(name) if name.accessor().is_none())
    }

    /// the query name this gives, where it is the last source django consults:
    /// the declaring model's name. `None` when it can't be read
    fn query_name(self, class_name: &str) -> Option<NamePattern> {
        match self {
            Self::Absent => Some(NamePattern::literal(class_name)),
            Self::Known(name) => Some(name),
            Self::Unreadable => None,
        }
    }
}

/// the string a relation field names its own model by
const RECURSIVE_RELATIONSHIP: &str = "self";

/// the per-field facts read from a field constructor call in a class-body
/// assignment. literal arguments only; anything dynamic leaves the default
pub(in crate::types) struct FieldFacts {
    /// a literal non-empty `name=`, which replaces the attribute name as the
    /// field's name: the name django's constructor, lookups and generated
    /// members all use
    pub(in crate::types) name: Option<Name>,
    pub(in crate::types) primary_key: bool,
    pub(in crate::types) null: bool,
    pub(in crate::types) related_name: StringArgument,
    pub(in crate::types) related_query_name: StringArgument,
    /// whether the `parent_link=` passed to a relation field is truthy, `None`
    /// when that can't be told
    pub(in crate::types) parent_link: Option<bool>,
    /// a literal-string `to_field=` passed to a relation field
    pub(in crate::types) to_field: Option<Box<str>>,
    pub(in crate::types) has_choices: bool,
    /// whether a many-to-many field is symmetrical: its `symmetrical=` read for its truth
    /// value, or where that is not given, whether `to` is `"self"`, as django's constructor
    /// decides it. `None` when that can't be told
    pub(in crate::types) symmetrical: Option<bool>,
    /// the string `to` is given as: `"self"`, `"Model"` or `"app_label.Model"`
    pub(in crate::types) lazy_to: Option<Box<str>>,
    /// whether the field is editable, which `fields_for_model` makes a form field of only where
    /// it is: `None` when that can't be told
    pub(in crate::types) editable: Option<bool>,
}

/// which reading the arguments of a field constructor call are read in
#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgumentReading {
    /// the reading the call's definition belongs to
    Ordinary,
    /// the reading of the statement at `offset` in `file`, which makes a model:
    /// django evaluates the arguments while the class statement holding the
    /// field runs, and the model reads them as that statement's creation reading
    /// does, where that is one it knows. a field the model inherits from a class
    /// whose creation it can't tell has completed is read as an ordinary query
    /// of the creation readings reads it
    Creation { file: File, offset: u32 },
}

impl ArgumentReading {
    /// the reading the arguments of the fields of `model`, a class of the
    /// creation readings, are read in
    fn of_model(db: &dyn Db, model: StaticClassLiteral<'_>) -> Self {
        match definition_reading(db, model.definition(db)) {
            CreationReading::At { file, offset } => Self::Creation { file, offset },
            CreationReading::Lazy => Self::Ordinary,
        }
    }

    /// whether `definition`'s region is read in its own creation reading
    fn reads_creation(self, db: &dyn Db, definition: Definition<'_>) -> bool {
        match self {
            Self::Ordinary => false,
            Self::Creation { file, offset } => creation::reads_in_own_reading(
                db,
                definition.program_file(db).program(db),
                file,
                offset,
                definition_reading(db, definition),
            ),
        }
    }

    /// the type of `expression`, part of `definition`'s region, in this reading
    fn expression_type<'db>(
        self,
        db: &'db dyn Db,
        definition: Definition<'db>,
        expression: &ast::Expr,
    ) -> Type<'db> {
        if self.reads_creation(db, definition)
            && let Some(ty) =
                infer_creation_definition_types(db, definition).try_expression_type(expression)
        {
            return ty;
        }
        definition_expression_type(db, definition, expression)
    }

    /// the environment type operations on the arguments run under in this reading
    fn environment<'db>(
        self,
        db: &'db dyn Db,
        definition: Definition<'db>,
    ) -> ProgramEnvironment<'db> {
        let program = definition.program_file(db).program(db);
        if self.reads_creation(db, definition) {
            ProgramEnvironment::from_program(creation::reading_program(
                db,
                program,
                definition_reading(db, definition),
            ))
        } else {
            ProgramEnvironment::from_program(program)
        }
    }
}

pub(in crate::types) fn field_facts<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    module: &ParsedModuleRef,
) -> FieldFacts {
    field_facts_in(db, definition, module, ArgumentReading::Ordinary)
}

/// the facts of the field `definition` assigns as django reads them for `model`,
/// a class of the creation readings: its arguments evaluated as the class
/// statement holding it runs
fn creation_field_facts<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    definition: Definition<'db>,
) -> FieldFacts {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    field_facts_in(
        db,
        definition,
        &module,
        ArgumentReading::of_model(db, model),
    )
}

fn field_facts_in<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    module: &ParsedModuleRef,
    reading: ArgumentReading,
) -> FieldFacts {
    let mut facts = FieldFacts {
        name: None,
        primary_key: false,
        null: false,
        related_name: StringArgument::Absent,
        related_query_name: StringArgument::Absent,
        parent_link: Some(false),
        to_field: None,
        has_choices: false,
        symmetrical: Some(false),
        lazy_to: None,
        editable: None,
    };
    let kind = definition.kind(db);
    let value = match &kind {
        DefinitionKind::Assignment(assignment) => assignment.value(module),
        DefinitionKind::AnnotatedAssignment(assignment) => {
            let Some(value) = assignment.value(module) else {
                return facts;
            };
            value
        }
        _ => return facts,
    };
    let Some(call) = value.as_call_expr() else {
        return facts;
    };
    let literal_true = |name: &str| {
        call.arguments.find_keyword(name).is_some_and(|keyword| {
            reading
                .expression_type(db, definition, &keyword.value)
                .as_bool_literal()
                == Some(true)
        })
    };
    let literal_string = |name: &str| {
        call.arguments
            .find_keyword(name)
            .and_then(|keyword| {
                reading
                    .expression_type(db, definition, &keyword.value)
                    .as_string_literal()
            })
            .map(|literal| literal.value(db))
    };
    let arguments = FieldConstructorArguments::bind(db, definition, call, reading);
    // django falls back to the attribute name for an empty `name=`
    facts.name = literal_string("name")
        .filter(|name| !name.is_empty())
        .map(Name::new);
    facts.primary_key = literal_true("primary_key");
    facts.null = literal_true("null");
    // django adds `get_<field>_display` for a field whose `choices` is not
    // `None`, whatever else it holds
    facts.has_choices = call
        .arguments
        .find_keyword("choices")
        .is_some_and(|choices| {
            !reading
                .expression_type(db, definition, &choices.value)
                .is_none(db)
        });
    let string_argument = |name: &str| match arguments.get(name) {
        BoundArgument::Absent => StringArgument::Absent,
        bound => bound
            .value_type(db, definition, reading)
            .and_then(Type::as_string_literal)
            .map_or(StringArgument::Dynamic, |literal| {
                StringArgument::Literal(literal.value(db).into())
            }),
    };
    let truth = |bound: BoundArgument<'_, 'db>| {
        let env = &reading.environment(db, definition);
        match bound.value_type(db, definition, reading)?.bool(db, env) {
            Truthiness::AlwaysTrue => Some(true),
            Truthiness::AlwaysFalse => Some(false),
            Truthiness::Ambiguous | Truthiness::Uninhabited => None,
        }
    };
    // django reads `parent_link` for its truth value
    facts.parent_link = match arguments.get("parent_link") {
        BoundArgument::Absent => Some(false),
        bound => truth(bound),
    };
    facts.related_name = string_argument("related_name");
    facts.related_query_name = string_argument("related_query_name");
    facts.to_field = literal_string("to_field").map(Box::from);
    let to = arguments.get("to");
    facts.lazy_to = to
        .value_type(db, definition, reading)
        .and_then(Type::as_string_literal)
        .map(|literal| literal.value(db).into());
    // django's `symmetrical=None` defaults to whether `to` is `"self"`
    let symmetrical = arguments.get("symmetrical");
    let defaults = match symmetrical {
        BoundArgument::Absent => true,
        bound => bound
            .value_type(db, definition, reading)
            .is_some_and(|ty| ty.is_none(db)),
    };
    facts.symmetrical = if defaults {
        match to {
            BoundArgument::Given(_) | BoundArgument::Set(_) => {
                Some(facts.lazy_to.as_deref() == Some(RECURSIVE_RELATIONSHIP))
            }
            BoundArgument::Absent => Some(false),
            BoundArgument::Unreadable => None,
        }
    } else {
        truth(symmetrical)
    };
    // django's `DateField` and `TimeField` make a field `auto_now` or `auto_now_add` sets
    // uneditable whatever `editable` says, `BinaryField` defaults it to false, and
    // `GeneratedField` and `GenericRelation` are never editable
    let class = reading
        .expression_type(db, definition, &call.func)
        .as_class_literal()
        .and_then(ClassLiteral::as_static);
    facts.editable = class.and_then(|class| {
        let derives = |module: &str, name: &str| has_base_named(db, class, module, name);
        if derives("django.db.models.fields.generated", "GeneratedField")
            || derives("django.contrib.contenttypes.fields", "GenericRelation")
        {
            return Some(false);
        }
        if derives("django.db.models.fields", "DateField")
            || derives("django.db.models.fields", "TimeField")
        {
            let auto = ["auto_now", "auto_now_add"].map(|name| match arguments.get(name) {
                BoundArgument::Absent => Some(false),
                bound => truth(bound),
            });
            match any_holds(auto) {
                Some(true) => return Some(false),
                Some(false) => {}
                None => return None,
            }
        }
        match arguments.get("editable") {
            BoundArgument::Absent => Some(!derives("django.db.models.fields", "BinaryField")),
            bound => truth(bound),
        }
    });
    facts
}

/// what django makes of a field of a model, as far as the call making it says for certain
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldOptions<'db> {
    /// what reading the field off an instance of the model gives
    pub read_type: Option<Type<'db>>,
    /// the column of the model's table the field is stored in: its `db_column`, or else its
    /// attname. `None` for a field stored in no column of the table, and where it can't be told
    pub column: Option<Box<str>>,
    /// whether the column may hold `NULL`
    pub null: Option<bool>,
    pub default: WrittenOption,
    pub choices: WrittenOption,
    /// a string literal given as `help_text`
    pub help_text: Option<Box<str>>,
}

/// an option of a field as its call writes it
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrittenOption {
    /// the call doesn't give it
    Absent,
    /// the text of the argument giving it
    Given(Box<str>),
    /// whether, or what, the call gives can't be told
    Unknown,
}

/// [`FieldOptions`] of the field `definition` assigns in the body of a model, `None` where it
/// isn't one. the options of a field whose class isn't one of django's own are left unknown, as
/// its constructor may read them in a way of its own
pub fn field_options<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<FieldOptions<'db>> {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let (target, value) = match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => {
            (assignment.target(&module), assignment.value(&module))
        }
        DefinitionKind::AnnotatedAssignment(assignment) => {
            (assignment.target(&module), assignment.value(&module)?)
        }
        _ => return None,
    };
    let ast::Expr::Name(target) = target else {
        return None;
    };
    let call = value.as_call_expr()?;
    let index = semantic_index(db, definition.program_file(db));
    let owner = index.scope(definition.file_scope(db)).node().as_class()?;
    let owner = original_class_type(db, index.expect_single_definition(db, owner))?.as_static()?;
    if !is_model(db, owner) {
        return None;
    }
    let reading = ArgumentReading::Ordinary;
    let env = &reading.environment(db, definition);
    let class = reading
        .expression_type(db, definition, &call.func)
        .as_class_literal()?
        .as_static()?;
    if !has_base(db, class, KnownClass::DjangoField) {
        return None;
    }
    // a read the checker couldn't settle, and the `Never` a call it refuses leaves, say nothing
    // of what an instance holds
    let read_type = Type::instance(db, env, owner.default_specialization(db))
        .member(db, env, &target.id)
        .place
        .ignore_possibly_undefined()
        .filter(|read| {
            !read.is_never()
                && !any_over_type(db, env, *read, false, |ty| {
                    ty.is_unknown() || ty.is_divergent()
                })
        });
    if !is_django_module(db, class.file(db)) {
        return Some(FieldOptions {
            read_type,
            column: None,
            null: None,
            default: WrittenOption::Unknown,
            choices: WrittenOption::Unknown,
            help_text: None,
        });
    }
    let arguments = FieldConstructorArguments::bind(db, definition, call, reading);
    let source = ruff_db::source::source_text(db, definition.file(db));
    let written = |name: &str| match arguments.get(name) {
        BoundArgument::Absent => WrittenOption::Absent,
        BoundArgument::Given(argument) => {
            WrittenOption::Given(source[argument.range()].to_string().into_boxed_str())
        }
        BoundArgument::Set(_) | BoundArgument::Unreadable => WrittenOption::Unknown,
    };
    // a string literal given, `Some(None)` where `None` is given or nothing is
    let string = |name: &str| match arguments.get(name) {
        BoundArgument::Absent => Some(None),
        bound => {
            let value = bound.value_type(db, definition, reading)?;
            if value.is_none(db) {
                Some(None)
            } else {
                Some(Some(Box::<str>::from(value.as_string_literal()?.value(db))))
            }
        }
    };
    let many_to_many = has_base(db, class, KnownClass::DjangoManyToManyField);
    let foreign_key = has_base(db, class, KnownClass::DjangoForeignKey);
    // a relation of many rows, and a `ForeignObject` that isn't a `ForeignKey`, store nothing in
    // a column of the model's table
    let stored = !many_to_many
        && (foreign_key
            || !has_base_named(
                db,
                class,
                "django.db.models.fields.related",
                "ForeignObject",
            ));
    // `get_attname`: the field's name, which a `name=` that isn't empty gives, and a
    // `ForeignKey`'s with `_id` after it
    let attname = || {
        let name = match string("name")? {
            Some(name) if !name.is_empty() => name,
            _ => target.id.as_str().into(),
        };
        Some(if foreign_key {
            format!("{name}_id").into_boxed_str()
        } else {
            name
        })
    };
    let column = if stored {
        string("db_column").and_then(|column| column.or_else(attname))
    } else {
        None
    };
    let null =
        match arguments.get("null") {
            _ if many_to_many => None,
            BoundArgument::Absent => Some(false),
            bound => bound.value_type(db, definition, reading).and_then(|null| {
                match null.bool(db, env) {
                    Truthiness::AlwaysTrue => Some(true),
                    Truthiness::AlwaysFalse => Some(false),
                    Truthiness::Ambiguous | Truthiness::Uninhabited => None,
                }
            }),
        };
    Some(FieldOptions {
        read_type,
        column,
        null,
        default: written("default"),
        choices: written("choices"),
        help_text: string("help_text").flatten(),
    })
}

/// an `on_delete` rule django's system checks refuse for the relation field
/// it is given to, against the field's own options
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum RefusedOnDelete {
    /// `SET_NULL` on a field that can't be null, `fields.E320`
    SetNull,
    /// `SET_DEFAULT` on a field with no default, `fields.E321`
    SetDefault,
}

impl RefusedOnDelete {
    /// what django refuses, the check refusing it, and how to satisfy it
    pub(in crate::types) const fn explained(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::SetNull => (
                "specifies `on_delete=SET_NULL`, but cannot be null",
                "fields.E320",
                "set `null=True` on the field, or change the `on_delete` rule",
            ),
            Self::SetDefault => (
                "specifies `on_delete=SET_DEFAULT`, but has no default value",
                "fields.E321",
                "set a `default` on the field, or change the `on_delete` rule",
            ),
        }
    }
}

/// the `on_delete` argument of `call`, a call of `callee` in the body of
/// `model`, that django's `ForeignKey._check_on_delete` refuses, with the rule
/// it gives
///
/// django checks the fields of the models it registers, so a model that may be
/// abstract is left alone, and so is a field class of the project's own, which
/// may set `null` or a default, or check `on_delete`, in a way of its own.
/// `DB_SET_NULL` is refused as `SET_NULL` is, but the stubs give it the type
/// every database-level rule has, so it can't be told apart
pub(in crate::types) fn refused_on_delete<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    callee: Type<'db>,
    call: &'a ast::ExprCall,
    expression_type: impl Fn(&ast::Expr) -> Type<'db>,
) -> Option<(RefusedOnDelete, &'a ast::Expr)> {
    if !is_model(db, model) || is_registered_model(db, env, model) != Some(true) {
        return None;
    }
    refused_on_delete_of(db, env, callee, call, expression_type)
}

/// [`refused_on_delete`] of a field of a model django registers, `env` the environment the call
/// is read under
fn refused_on_delete_of<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
    call: &'a ast::ExprCall,
    expression_type: impl Fn(&ast::Expr) -> Type<'db>,
) -> Option<(RefusedOnDelete, &'a ast::Expr)> {
    let field = callee.to_class_type(db)?.class_literal(db).as_static()?;
    if !is_django_module(db, field.file(db)) || !is_relation_field_class(db, field) {
        return None;
    }
    let arguments = FieldConstructorArguments::bind_callee(db, env, callee, call);
    let BoundArgument::Given(on_delete) = arguments.get("on_delete") else {
        return None;
    };
    let Type::FunctionLiteral(rule) = expression_type(on_delete) else {
        return None;
    };
    let declared_by_deletion = file_to_module(
        db,
        crate::types::context::chosen_resolver_file(db, rule.file(db)),
    )
    .is_some_and(|module| module.name(db) == "django.db.models.deletion");
    if !declared_by_deletion {
        return None;
    }
    let refused = match rule.name(db).as_str() {
        // `not self.null`
        "SET_NULL" => {
            let null_is_false = match arguments.get("null") {
                BoundArgument::Absent => true,
                BoundArgument::Given(null) => {
                    expression_type(null).bool(db, env) == Truthiness::AlwaysFalse
                }
                BoundArgument::Set(null) => null.bool(db, env) == Truthiness::AlwaysFalse,
                BoundArgument::Unreadable => false,
            };
            null_is_false.then_some(RefusedOnDelete::SetNull)
        }
        // `not self.has_default()`, which any value given as `default` answers
        "SET_DEFAULT" => matches!(arguments.get("default"), BoundArgument::Absent)
            .then_some(RefusedOnDelete::SetDefault),
        _ => None,
    }?;
    Some((refused, on_delete))
}

/// why django's `RelatedField._check_relation_model_exists` refuses the model a relation field
/// names, which the app registry doesn't hold (`fields.E300`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) enum RefusedRelation<'db> {
    /// an abstract model, which the registry never holds
    Abstract(StaticClassLiteral<'db>),
    /// a lazy reference naming a model of an app that isn't installed, `label` its app label. the
    /// registry holds only the models of the installed apps, whether or not the reference
    /// resolves
    NotInstalled { reference: String, label: String },
}

impl RefusedRelation<'_> {
    /// the model, and why the registry doesn't hold it, as a diagnostic says it
    pub(in crate::types) fn described(&self, db: &dyn Db) -> String {
        match self {
            Self::Abstract(model) => format!("`{}`, which is abstract", model.name(db)),
            Self::NotInstalled { reference, label } => {
                format!("`{reference}`, whose app `{label}` isn't installed")
            }
        }
    }

    pub(in crate::types) fn hint(&self) -> &'static str {
        match self {
            Self::Abstract(_) => "relate the field to a concrete model",
            Self::NotInstalled { .. } => {
                "add the app to `INSTALLED_APPS`, or relate the field to a model of an installed app"
            }
        }
    }
}

/// the `to` argument of `call`, a call of `callee` in the body of `model`, where django's system
/// checks refuse the model it names, with why (see [`RefusedRelation`]). a lazy reference is read
/// as [`lazy_refused_model`] reads it
///
/// as for [`refused_on_delete`], only a model django registers is checked, and only a relation
/// field class of django's own
pub(in crate::types) fn refused_relation_model<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    callee: Type<'db>,
    call: &'a ast::ExprCall,
    expression_type: impl Fn(&ast::Expr) -> Type<'db>,
) -> Option<(RefusedRelation<'db>, &'a ast::Expr)> {
    if !is_model(db, model) || is_registered_model(db, env, model) != Some(true) {
        return None;
    }
    refused_relation_model_of(db, env, model, callee, call, expression_type)
}

/// [`refused_relation_model`] of a field `model`, a model django registers, has, `env` the
/// environment the call is read under
fn refused_relation_model_of<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    callee: Type<'db>,
    call: &'a ast::ExprCall,
    expression_type: impl Fn(&ast::Expr) -> Type<'db>,
) -> Option<(RefusedRelation<'db>, &'a ast::Expr)> {
    let field = callee.to_class_type(db)?.class_literal(db).as_static()?;
    if !is_django_module(db, field.file(db))
        || !(is_relation_field_class(db, field)
            || has_base(db, field, KnownClass::DjangoManyToManyField))
    {
        return None;
    }
    let arguments = FieldConstructorArguments::bind_callee(db, env, callee, call);
    let BoundArgument::Given(to) = arguments.get("to") else {
        return None;
    };
    if let ast::Expr::StringLiteral(reference) = to {
        return Some((lazy_refused_model(db, model, reference.value.to_str())?, to));
    }
    let target = expression_type(to).as_class_literal()?.as_static()?;
    if !is_model(db, target)
        || target.is_known(db, KnownClass::DjangoModel)
        || model_abstractness(db, creation_class(db, target)?) != Some(true)
    {
        return None;
    }
    Some((RefusedRelation::Abstract(target), to))
}

/// why the app registry holds no model `reference`, the lazy reference a relation field of `model`
/// gives, names: django's `resolve_relation` reads `"Model"` as a model of `model`'s app, and
/// `"label.Model"` as a model of the app labelled `label`
///
/// a reference to a model of an app that isn't installed is refused where every installed app is
/// known (`fields.E300`). one to an abstract model is read against the models of the modules
/// django imports as it is set up: the registry never resolves it, and a reference it never
/// resolves stays a string, which `_check_relation_model_exists` refuses (`fields.E300`), as
/// `_check_lazy_references` does (`fields.E307`). `None` where one of the models of that name
/// that isn't certainly abstract may be the model named
///
/// a reference to an installed app naming no model at all is left alone: a model may be made
/// where no class statement makes it, by a field of a library's as its model is prepared among
/// others
fn lazy_refused_model<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    reference: &str,
) -> Option<RefusedRelation<'db>> {
    if reference == RECURSIVE_RELATIONSHIP {
        return None;
    }
    let settings = db.django_settings_file()?;
    let labels = installed_app_labels(db, settings);
    let twin = creation_class(db, model)?;
    let own = || registered_label(db, labels, twin);
    let (label, name) = match reference.split_once('.') {
        Some((label, name)) => (label.to_owned(), name),
        None => (own()?, reference),
    };
    if name.contains('.') {
        return None;
    }
    // `_check_relation_model_exists` reads the fields of the models of the installed apps
    // alone, and a model's `Meta.app_label` may name an app that isn't installed
    if !labels.installs(&label)? {
        if !labels.installs(&own()?)? {
            return None;
        }
        return Some(RefusedRelation::NotInstalled {
            reference: reference.to_owned(),
            label,
        });
    }
    let registry = project_registry(db, settings);
    if !registry.complete {
        return None;
    }
    let program = twin.program_file(db).program(db);
    let name = name.to_lowercase();
    let mut found = None;
    for (file, _) in &registry.modules {
        if is_stub_file(db, *file) || !may_make_models(db, *file) {
            continue;
        }
        for candidate in module_models(db, ProgramFile::new(db, *file, program)) {
            let candidate = candidate.model;
            if candidate.name(db).to_lowercase() != name {
                continue;
            }
            match registered_label(db, labels, candidate) {
                Some(own) if own == label => {}
                Some(_) => continue,
                None => return None,
            }
            if model_abstractness(db, candidate) != Some(true) {
                return None;
            }
            found.get_or_insert(candidate);
        }
    }
    let found = found?;
    // the class as the reading of the field sees it
    Some(RefusedRelation::Abstract(
        class_in_program(db, found, model.program_file(db).program(db)).unwrap_or(found),
    ))
}

/// a field default django's `CheckFieldDefaultMixin._check_default` warns of as `fields.E010`: a
/// value that is neither `None` nor callable, which every instance of the model shares
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) struct SharedDefault {
    /// the name of the field class
    pub(in crate::types) class: Name,
    /// the callable django's hint names in its place
    pub(in crate::types) callable: &'static str,
}

/// the `default` argument of `call`, a call of `callee` in the body of `model`, that django's
/// system checks warn is shared between the model's instances (see [`SharedDefault`])
///
/// django mixes the check into `JSONField`, `ArrayField` and `HStoreField`, and runs it on the
/// fields of the models it registers, so a model that may be abstract is left alone, and so is a
/// field class that overrides the check
pub(in crate::types) fn shared_field_default<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    callee: Type<'db>,
    call: &'a ast::ExprCall,
    expression_type: impl Fn(&ast::Expr) -> Type<'db>,
) -> Option<(SharedDefault, Option<&'a ast::Expr>)> {
    if !is_model(db, model) || is_registered_model(db, env, model) != Some(true) {
        return None;
    }
    shared_field_default_of(db, env, callee, call, expression_type)
}

/// [`shared_field_default`] of a field of a model django registers, `env` the environment the
/// call is read under, with the argument giving the default where the call does
fn shared_field_default_of<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
    call: &'a ast::ExprCall,
    expression_type: impl Fn(&ast::Expr) -> Type<'db>,
) -> Option<(SharedDefault, Option<&'a ast::Expr>)> {
    let field = callee.to_class_type(db)?.class_literal(db).as_static()?;
    if !has_base_named(
        db,
        field,
        "django.db.models.fields.mixins",
        "CheckFieldDefaultMixin",
    ) || !member_definer_is_djangos(db, field, "check")
        || member_definer_module(db, field, "_check_default")
            .is_some_and(|module| !module.starts_with("django."))
    {
        return None;
    }
    // django's `_default_hint` of each class mixing the check in
    let callable = if has_base_named(
        db,
        field,
        "django.contrib.postgres.fields.array",
        "ArrayField",
    ) {
        "list"
    } else {
        "dict"
    };
    let arguments = FieldConstructorArguments::bind_callee(db, env, callee, call);
    let (default, given) = match arguments.get("default") {
        BoundArgument::Given(default) => (expression_type(default), Some(default)),
        BoundArgument::Set(default) => (default, None),
        // stubs that take the rest of the arguments as `**kwargs` say nothing of where they go.
        // each of django's own classes the check is mixed into hands its `**kwargs` on to
        // `Field.__init__` as they are
        BoundArgument::Unreadable
            if is_django_module(db, field.file(db)) && !arguments.has_unpacking =>
        {
            let default = &call.arguments.find_keyword("default")?.value;
            (expression_type(default), Some(default))
        }
        BoundArgument::Absent | BoundArgument::Unreadable => return None,
    };
    let is_shared = |value: Type<'db>| {
        matches!(value, Type::NominalInstance(_) | Type::LiteralValue(_))
            && !value.is_none(db)
            && value.member(db, env, "__call__").place.is_undefined()
    };
    let shared = match default {
        Type::Union(union) => union.elements(db).iter().all(|element| is_shared(*element)),
        default => is_shared(default),
    };
    shared.then(|| {
        (
            SharedDefault {
                class: field.name(db).clone(),
                callable,
            },
            given,
        )
    })
}

/// a clash django's `RelatedField._check_clashes` refuses between a name a relation adds to the
/// model it points at, `target`, and a name the model has already
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) enum ReverseClash {
    /// the reverse accessor `accessor` is the name of a field of `target`, `fields.E302`
    AccessorField { target: Name, accessor: Name },
    /// the reverse query name is the name of the field `field` of `target`, `fields.E303`
    QueryNameField { target: Name, field: Name },
    /// the reverse accessor `accessor` is that of the relation the field `other_field` of
    /// `other_model` declares to `target`, `fields.E304`
    Accessor {
        target: Name,
        accessor: Name,
        other_model: Name,
        other_field: Name,
    },
    /// the reverse query name is the reverse accessor of the relation the field `other_field` of
    /// `other_model` declares to the same model, `fields.E305`
    QueryName {
        other_model: Name,
        other_field: Name,
    },
}

/// the clashes django's system checks refuse between the names the relation the field `field` of
/// `model`'s body declares adds to the model it points at and the names that model has: its
/// fields, and the reverse accessors of the other relations to it
///
/// django runs the check on the fields of the models it registers, for a relation whose `to` it
/// has resolved to a model. only a relation django certainly registers is compared, and only one
/// to exactly that model, by the names it certainly has, so a relation to a parent of it, and a
/// name that can't be read, are never a clash
pub(in crate::types) fn reverse_name_clashes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    field: &str,
) -> Vec<ReverseClash> {
    let mut clashes = Vec::new();
    if !is_ordinary_reading(db, env)
        || !is_model(db, model)
        || is_registered_model(db, env, model) != Some(true)
    {
        return clashes;
    }
    let Some(twin) = creation_class(db, model) else {
        return clashes;
    };
    // the project's relations have a string `to` resolved, which the module's own may not
    let (_, project) = project_relations_for(db, twin);
    let Some(relation) = project
        .into_iter()
        .chain(model_relations(db, twin))
        .find(|relation| relation.source == twin && relation.field.as_deref() == Some(field))
    else {
        return clashes;
    };
    let Some(target) = relation.target.filter(|_| relation.certain) else {
        return clashes;
    };
    if !has_reverse_accessors(db, target) {
        return clashes;
    }
    let accessor = relation
        .accessor_name
        .as_ref()
        .and_then(NamePattern::as_literal);
    let query_name = relation
        .query_name
        .as_ref()
        .and_then(NamePattern::as_literal);
    let target_name = target.name(db);

    // `rel_opts.fields + rel_opts.many_to_many`: the forward fields of the model, inherited ones
    // among them
    let fields = target.fields(db, None, CodeGeneratorKind::Django);
    let is_field = |name: &str| {
        fields
            .get(name)
            .is_some_and(|field| matches!(field.kind, FieldKind::Django { .. }))
    };
    if let Some(accessor) = accessor
        && is_field(accessor)
    {
        clashes.push(ReverseClash::AccessorField {
            target: target_name.clone(),
            accessor: Name::new(accessor),
        });
    }
    if let Some(query_name) = query_name
        && is_field(query_name)
    {
        clashes.push(ReverseClash::QueryNameField {
            target: target_name.clone(),
            field: Name::new(query_name),
        });
    }

    // `rel_opts.related_objects`: the other relations to the model, but for one a related name
    // hides, whose accessor has no name
    // and those of the module of `model`, which django imports where it registers `model`
    let (own, mut others) = project_relations_for(db, target);
    if !own {
        others.extend(module_relations(db, target.program_file(db)).iter());
    }
    if !project_holds_module(db, twin) && (own || twin.program_file(db) != target.program_file(db))
    {
        others.extend(module_relations(db, twin.program_file(db)).iter());
    }
    let mut seen = FxHashSet::default();
    for other in others {
        let Some(other_field) = &other.field else {
            continue;
        };
        if !other.certain
            || other.target != Some(target)
            || (other.source == twin && other_field.as_str() == field)
            || !seen.insert((other.source, other_field.clone()))
        {
            continue;
        }
        let Some(other_accessor) = other
            .accessor_name
            .as_ref()
            .and_then(NamePattern::as_literal)
        else {
            continue;
        };
        let other_model = other.source.name(db);
        if accessor == Some(other_accessor) {
            clashes.push(ReverseClash::Accessor {
                target: target_name.clone(),
                accessor: Name::new(other_accessor),
                other_model: other_model.clone(),
                other_field: other_field.clone(),
            });
        }
        if query_name == Some(other_accessor) {
            clashes.push(ReverseClash::QueryName {
                other_model: other_model.clone(),
                other_field: other_field.clone(),
            });
        }
    }
    clashes
}

/// what django's system checks refuse in the copy of a field a model has from an abstract model
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) enum InheritedRefusal<'db> {
    /// see [`refused_on_delete`]
    OnDelete(RefusedOnDelete),
    /// a relation to a model the app registry doesn't hold, see [`refused_relation_model`]
    Relation(RefusedRelation<'db>),
    /// see [`shared_field_default`]
    SharedDefault(SharedDefault),
}

/// a field the model `model` has as a copy of the field of an abstract model it inherits, that
/// django's system checks refuse
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) struct RefusedInheritedField<'db> {
    pub(in crate::types) name: Name,
    /// the name of the abstract model declaring the field
    pub(in crate::types) declarer: Name,
    pub(in crate::types) refusal: InheritedRefusal<'db>,
}

/// the fields `model` has as copies of those of the abstract models it inherits that django's
/// system checks refuse, read as [`refused_on_delete`] and [`refused_relation_model`] read a
/// field of the model's own body
///
/// django copies the fields of an abstract model into each model inheriting it, and checks the
/// copies of the models it registers. an abstract model isn't registered, so its own field is
/// never checked, nor is the copy an abstract subclass has
pub(in crate::types) fn refused_inherited_fields<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
) -> Vec<RefusedInheritedField<'db>> {
    if !is_model(db, model) || is_registered_model(db, env, model) != Some(true) {
        return Vec::new();
    }
    let Some(twin) = creation_class(db, model) else {
        return Vec::new();
    };
    let body = twin.body_scope(db);
    let reading = ArgumentReading::of_model(db, twin);
    let mut refused = Vec::new();
    for (name, field, certain) in local_field_entries(db, twin) {
        if !certain || !matches!(field.kind, FieldKind::Django { .. }) {
            continue;
        }
        let Some(definition) = field.first_declaration else {
            continue;
        };
        if definition.scope(db) == body {
            continue;
        }
        let module = parsed_module(db, definition.python_file(db)).load(db);
        let Some(declarer) = definition.scope(db).node(db).as_class() else {
            continue;
        };
        let declarer = declarer.node(&module).name.id.clone();
        let value = match definition.kind(db) {
            DefinitionKind::Assignment(assignment) => Some(assignment.value(&module)),
            DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module),
            _ => None,
        };
        let Some(call) = value.and_then(ast::Expr::as_call_expr) else {
            continue;
        };
        let field_env = &reading.environment(db, definition);
        let callee = reading.expression_type(db, definition, &call.func);
        let expression_type =
            |expression: &ast::Expr| reading.expression_type(db, definition, expression);
        let mut refuse = |refusal| {
            refused.push(RefusedInheritedField {
                name: name.clone(),
                declarer: declarer.clone(),
                refusal,
            });
        };
        if let Some((relation, _)) =
            refused_relation_model_of(db, field_env, model, callee, call, expression_type)
        {
            refuse(InheritedRefusal::Relation(relation));
        }
        if let Some((on_delete, _)) =
            refused_on_delete_of(db, field_env, callee, call, expression_type)
        {
            refuse(InheritedRefusal::OnDelete(on_delete));
        }
        if let Some((shared, _)) =
            shared_field_default_of(db, field_env, callee, call, expression_type)
        {
            refuse(InheritedRefusal::SharedDefault(shared));
        }
    }
    refused
}

/// the abstract model `class` is, where calling it reaches django's `Model.__init__`, which
/// raises `TypeError("Abstract models cannot be instantiated.")` for a model whose `Meta` is
/// abstract
///
/// only a call that reaches it is told: the class's `__init__` is django's `Model`'s, its
/// `__new__` `object`'s and its metaclass's `__call__` `type`'s
pub(in crate::types) fn instantiated_abstract_model<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> bool {
    if !is_model(db, class) || class.is_known(db, KnownClass::DjangoModel) {
        return false;
    }
    let declarer_is = |class: StaticClassLiteral<'db>, name: &str, known: KnownClass| {
        first_declaring_class(db, class, name).is_some_and(|owner| owner.is_known(db, known))
    };
    if !declarer_is(class, "__init__", KnownClass::DjangoModel)
        || !declarer_is(class, "__new__", KnownClass::Object)
    {
        return false;
    }
    let Some(metaclass) = class
        .metaclass(db)
        .as_class_literal()
        .and_then(ClassLiteral::as_static)
    else {
        return false;
    };
    declarer_is(metaclass, "__call__", KnownClass::Type)
        && creation_class(db, class).is_some_and(|twin| model_abstractness(db, twin) == Some(true))
}

/// the first class in `class`'s mro whose body declares `name`
fn first_declaring_class<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<StaticClassLiteral<'db>> {
    class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|candidate| candidate.class_literal(db).as_static())
        .find(|candidate| {
            all_end_of_scope_members(db, candidate.body_scope(db))
                .any(|member| member.member.name == name)
        })
}

/// the names `meta`, the `Meta` a class statement in the body of `model`
/// declares, binds that `Options.contribute_to_class` refuses, each with a
/// binding of it, in the order the body first names them
///
/// django takes every name of the `Meta`'s own namespace that doesn't begin
/// with `_` and isn't one of its options, and raises `TypeError` for it as it
/// creates the model, abstract or not. the options are `DEFAULT_NAMES` as the
/// installed django's `django.db.models.options` binds it, since django adds and
/// removes them (`index_together` went in 5.1). a name a branch may leave
/// unbound is left alone, and so is a `Meta` that isn't the one `ModelBase`
/// pops
pub(in crate::types) fn refused_meta_options<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    meta: StaticClassLiteral<'db>,
) -> Vec<(Name, Definition<'db>)> {
    if model_base_makes(db, model) != Some(true) {
        return Vec::new();
    }
    let popped = end_of_scope_binding(db, env, model.body_scope(db), "Meta");
    if !matches!(popped, EndOfBodyBinding::Bound(Type::ClassLiteral(ClassLiteral::Static(bound))) if bound == meta)
    {
        return Vec::new();
    }
    let Some(options) = meta_option_names(db, model.program_file(db)) else {
        return Vec::new();
    };
    let scope = meta.body_scope(db);
    let table = place_table(db, scope);
    let meta_env = ProgramEnvironment::from_scope(scope);
    use_def_map(db, scope)
        .all_end_of_scope_symbol_bindings()
        .filter_map(|(symbol, bindings)| {
            let name = table.symbol(symbol).name();
            if name.starts_with('_') || options.contains(name) {
                return None;
            }
            let binding = bindings.clone().find_map(|binding| match binding.binding {
                DefinitionState::Defined(definition) => Some(definition),
                _ => None,
            })?;
            match place_from_bindings(db, &meta_env, bindings).place {
                Place::Defined(defined) if defined.is_definitely_defined() => {
                    Some((name.clone(), binding))
                }
                _ => None,
            }
        })
        .collect()
}

/// `DEFAULT_NAMES`, the options of a model's `Meta`, as the source of the
/// `django.db.models.options` that `file` imports binds it: a tuple of string
/// literals. `None` where it can't be read so
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn meta_option_names<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Option<Box<[Name]>> {
    let options = resolve_real_module(
        db,
        file.as_importing_file(db),
        &ModuleName::new_static("django.db.models.options")?,
    )?
    .file(db)?;
    let options = ProgramFile::new(db, options, file.program(db));
    let scope = global_scope(db, options);
    let EndOfBodyBinding::Bound(names) = end_of_scope_binding(
        db,
        &ProgramEnvironment::from_scope(scope),
        scope,
        "DEFAULT_NAMES",
    ) else {
        return None;
    };
    let spec = names.exact_tuple_instance_spec(db)?;
    spec.as_fixed_length()?
        .elements_slice()
        .iter()
        .map(|name| Some(Name::new(name.as_string_literal()?.value(db))))
        .collect()
}

/// an argument of a field constructor call, found by the parameter of django's
/// own constructor it reaches
#[derive(Clone, Copy)]
enum BoundArgument<'a, 'db> {
    Absent,
    /// one of the call's own arguments
    Given(&'a ast::Expr),
    /// a value a constructor between the call and django's sets: one a field
    /// class's own `__init__` hands on, a default of one of its parameters, or a
    /// key a constructor sets in the `**kwargs` it hands on
    Set(Type<'db>),
    /// it may be given, but what django reads can't be told: a splat may hold it,
    /// or a constructor hands its arguments on in a way that can't be followed
    Unreadable,
}

impl<'db> BoundArgument<'_, 'db> {
    /// the type of the value django reads, an argument of the call read as `reading` reads it
    fn value_type(
        self,
        db: &'db dyn Db,
        definition: Definition<'db>,
        reading: ArgumentReading,
    ) -> Option<Type<'db>> {
        match self {
            Self::Given(value) => Some(reading.expression_type(db, definition, value)),
            Self::Set(ty) => Some(ty),
            Self::Absent | Self::Unreadable => None,
        }
    }
}

/// the arguments of a field constructor call, bound to the parameters of
/// django's own constructor
struct FieldConstructorArguments<'a, 'db> {
    call: &'a ast::ExprCall,
    /// what reaches the parameters of django's constructors. `None` when the call
    /// doesn't bind, or a constructor of the field class's own hands its arguments
    /// on in a way that can't be followed
    parameters: Option<ReachedParameters<'db>>,
    has_unpacking: bool,
}

/// what reaches the parameters of django's own constructors from a field
/// constructor call: the call's arguments, as the constructors between the call
/// and django's hand them on, and the values those constructors set
///
/// django reads each parameter of its own constructors, so the first of django's
/// constructors a value reaches by a parameter's name decides it
#[derive(Default)]
struct ReachedParameters<'db> {
    parameters: FxHashMap<Name, Reached<'db>>,
    /// whether a parameter none of them names may be given all the same: a
    /// positional value or a splat went where it can't be followed
    open: bool,
}

#[derive(Clone, Copy)]
enum Reached<'db> {
    /// the call's argument at this source-order position
    Argument(usize),
    Set(Type<'db>),
    Unreadable,
}

/// where a value handed to a constructor came from
#[derive(Clone, Copy)]
enum Origin<'db> {
    /// the call's argument at this source-order position
    Argument(usize),
    /// a value a constructor between the call and django's set
    Set(Type<'db>),
    /// the default of a parameter of one of django's constructors, which django
    /// reads as the parameter not being given
    DjangoDefault,
    Unknown,
}

/// a value handed to a constructor, as an argument of the call it is handed by
#[derive(Clone)]
enum Handed<'db> {
    Positional(Origin<'db>),
    Keyword(Name, Origin<'db>),
    /// a `*` splat of values that can't be told
    Variadic,
    /// a `**` splat of keywords that can't be told
    Keywords,
}

impl<'db> Handed<'db> {
    fn origin(&self) -> Origin<'db> {
        match self {
            Self::Positional(origin) | Self::Keyword(_, origin) => *origin,
            Self::Variadic | Self::Keywords => Origin::Unknown,
        }
    }

    fn shape(&self) -> Argument<'_> {
        match self {
            Self::Positional(_) => Argument::Positional,
            Self::Keyword(name, _) => Argument::Keyword(name.as_str()),
            Self::Variadic => Argument::Variadic,
            Self::Keywords => Argument::Keywords,
        }
    }
}

impl<'db> ReachedParameters<'db> {
    fn reach(&mut self, parameter: Name, origin: Origin<'db>) {
        let reached = match origin {
            Origin::Argument(index) => Reached::Argument(index),
            Origin::Set(ty) => Reached::Set(ty),
            Origin::DjangoDefault => return,
            Origin::Unknown => Reached::Unreadable,
        };
        self.parameters.entry(parameter).or_insert(reached);
    }

    /// `handed` goes where it can't be followed. a keyword keeps its name as it is
    /// handed on, so it can only reach a parameter of that name; a positional value
    /// or a splat may reach any
    fn lose(&mut self, handed: impl IntoIterator<Item = Handed<'db>>) {
        for handed in handed {
            match handed {
                Handed::Keyword(_, Origin::DjangoDefault)
                | Handed::Positional(Origin::DjangoDefault) => {}
                Handed::Keyword(name, _) => self.reach(name, Origin::Unknown),
                Handed::Positional(_) | Handed::Variadic | Handed::Keywords => self.open = true,
            }
        }
    }

    /// binds `handed`, the values a call of `callee` is given, to its parameters,
    /// and follows what the constructor hands on to the constructor it extends.
    /// `false` when a constructor not of django's hands its values on in a way that
    /// can't be followed
    fn follow(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        callee: Type<'db>,
        handed: Vec<Handed<'db>>,
        visited: &mut FxHashSet<FunctionType<'db>>,
    ) -> bool {
        let Some(function) = callee_function(db, callee) else {
            self.lose(handed);
            return false;
        };
        if !visited.insert(function) {
            self.lose(handed);
            return false;
        }
        let shapes = CallArguments::from_argument_shapes(handed.iter().map(Handed::shape));
        let Some(matched) = callee
            .bindings(db, env)
            .match_parameters(db, env, &shapes)
            .callee_parameter_names(db, handed.len())
        else {
            self.lose(handed);
            return false;
        };
        let django = is_django_module(db, function.file(db));
        let mut named: FxIndexMap<Name, Origin<'db>> = FxIndexMap::default();
        let mut variadic = Vec::new();
        let mut keywords = Vec::new();
        for (handed, matched) in handed.into_iter().zip(matched) {
            match (matched, handed) {
                (ArgumentParameter::Named(parameter), handed) => {
                    named.insert(parameter, handed.origin());
                }
                (ArgumentParameter::Variadic, handed) => variadic.push(handed),
                (ArgumentParameter::KeywordVariadic, Handed::Keyword(name, origin)) => {
                    keywords.push((name, origin));
                }
                (ArgumentParameter::KeywordVariadic | ArgumentParameter::Other, _) => {
                    self.open = true;
                }
            }
        }
        if django {
            for (parameter, origin) in &named {
                self.reach(parameter.clone(), *origin);
            }
        }
        let forwarding = constructor_forwarding(db, function);
        // django's constructors are read by their parameters, and need following only
        // for what they hand on that no parameter of theirs names
        let sets_keys = forwarding
            .as_ref()
            .is_some_and(|forwarding| !forwarding.keys.is_empty());
        if django && variadic.is_empty() && keywords.is_empty() && !sets_keys {
            return true;
        }
        let Some(forwarding) = forwarding else {
            self.lose(variadic);
            self.lose(
                keywords
                    .into_iter()
                    .map(|(name, origin)| Handed::Keyword(name, origin)),
            );
            if !django {
                self.lose(named.into_values().map(Handed::Positional));
            }
            return django;
        };
        for (key, value) in &forwarding.keys {
            match value {
                KeyChange::Set(ty) => {
                    keywords.retain(|(given, _)| given != key);
                    keywords.push((key.clone(), Origin::Set(*ty)));
                }
                KeyChange::Default(ty) => {
                    if !keywords.iter().any(|(given, _)| given == key) {
                        keywords.push((key.clone(), Origin::Set(*ty)));
                    }
                }
                KeyChange::Delete => keywords.retain(|(given, _)| given != key),
            }
        }
        let source_origin = |source: &ForwardedSource<'db>| match source {
            ForwardedSource::Parameter(parameter) => match named.get(parameter) {
                Some(origin) => *origin,
                None => match forwarding
                    .defaults
                    .iter()
                    .find(|(name, _)| name == parameter)
                {
                    Some(_) if django => Origin::DjangoDefault,
                    Some((_, ty)) => Origin::Set(*ty),
                    None => Origin::Unknown,
                },
            },
            ForwardedSource::Value(ty) => Origin::Set(*ty),
            ForwardedSource::Unknown => Origin::Unknown,
        };
        let mut onward = Vec::new();
        for argument in &forwarding.arguments {
            match argument {
                ForwardedArgument::Positional(source) => {
                    onward.push(Handed::Positional(source_origin(source)));
                }
                ForwardedArgument::Keyword(name, source) => {
                    onward.push(Handed::Keyword(name.clone(), source_origin(source)));
                }
                ForwardedArgument::Args => onward.append(&mut variadic),
                ForwardedArgument::Kwargs => onward.extend(
                    keywords
                        .drain(..)
                        .map(|(name, origin)| Handed::Keyword(name, origin)),
                ),
                ForwardedArgument::Variadic => onward.push(Handed::Variadic),
                ForwardedArgument::Keywords => onward.push(Handed::Keywords),
            }
        }
        self.follow(db, env, forwarding.callee, onward, visited) || django
    }
}

/// the function a call of `callee`, a bound method, runs
fn callee_function<'db>(db: &'db dyn Db, callee: Type<'db>) -> Option<FunctionType<'db>> {
    match callee {
        Type::BoundMethod(method) => method.function(db),
        _ => None,
    }
}

impl<'a, 'db> FieldConstructorArguments<'a, 'db> {
    fn bind(
        db: &'db dyn Db,
        definition: Definition<'db>,
        call: &'a ast::ExprCall,
        reading: ArgumentReading,
    ) -> Self {
        let env = &reading.environment(db, definition);
        let callee = reading.expression_type(db, definition, &call.func);
        Self::bind_callee(db, env, callee, call)
    }

    /// binds the arguments of `call`, a call of `callee`, read under `env`
    fn bind_callee(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        callee: Type<'db>,
        call: &'a ast::ExprCall,
    ) -> Self {
        let has_unpacking = call.arguments.args.iter().any(ast::Expr::is_starred_expr)
            || call
                .arguments
                .keywords
                .iter()
                .any(|keyword| keyword.arg.is_none());
        let parameters = callee
            .to_class_type(db)
            .filter(|class| {
                class
                    .class_literal(db)
                    .as_static()
                    .is_some_and(|class| constructs_by_init(db, env, class))
            })
            .and_then(|class| {
                Type::instance(db, env, class)
                    .member(db, env, "__init__")
                    .place
                    .ignore_possibly_undefined()
            })
            .and_then(|init| {
                let handed = call
                    .arguments
                    .iter_source_order()
                    .enumerate()
                    .map(|(index, argument)| match argument {
                        ast::ArgOrKeyword::Arg(ast::Expr::Starred(_)) => Handed::Variadic,
                        ast::ArgOrKeyword::Arg(_) => Handed::Positional(Origin::Argument(index)),
                        ast::ArgOrKeyword::Keyword(ast::Keyword {
                            arg: Some(name), ..
                        }) => Handed::Keyword(name.id.clone(), Origin::Argument(index)),
                        ast::ArgOrKeyword::Keyword(_) => Handed::Keywords,
                    })
                    .collect();
                let mut reached = ReachedParameters::default();
                reached
                    .follow(db, env, init, handed, &mut FxHashSet::default())
                    .then_some(reached)
            });
        Self {
            call,
            parameters,
            has_unpacking,
        }
    }

    fn get(&self, name: &str) -> BoundArgument<'a, 'db> {
        let Some(parameters) = &self.parameters else {
            return BoundArgument::Unreadable;
        };
        match parameters.parameters.get(name) {
            Some(Reached::Argument(index)) => self
                .call
                .arguments
                .iter_source_order()
                .nth(*index)
                .map_or(BoundArgument::Unreadable, |argument| {
                    BoundArgument::Given(argument.value())
                }),
            Some(Reached::Set(ty)) => BoundArgument::Set(*ty),
            Some(Reached::Unreadable) => BoundArgument::Unreadable,
            None if self.has_unpacking || parameters.open => BoundArgument::Unreadable,
            None => BoundArgument::Absent,
        }
    }
}

/// what a constructor's body hands on to the constructor it extends: the one
/// call of an `__init__` it makes, as a statement of the body itself in a body
/// with no `return`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct ConstructorForwarding<'db> {
    /// what the call calls
    callee: Type<'db>,
    /// the call's arguments in source order
    arguments: Box<[ForwardedArgument<'db>]>,
    /// what the body does to the keys of its `**kwargs` mapping, in order
    keys: Box<[(Name, KeyChange<'db>)]>,
    /// the defaults of the constructor's parameters, past the one it is bound to
    defaults: Box<[(Name, Type<'db>)]>,
}

#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
enum ForwardedArgument<'db> {
    Positional(ForwardedSource<'db>),
    Keyword(Name, ForwardedSource<'db>),
    /// `*args`, the constructor's own variadic parameter
    Args,
    /// `**kwargs`, the constructor's own keyword-variadic parameter
    Kwargs,
    /// a `*` splat of anything else
    Variadic,
    /// a `**` splat of anything else
    Keywords,
}

/// what an argument of the call a constructor hands on holds
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
enum ForwardedSource<'db> {
    /// the value of a parameter of the constructor's own, which its body never rebinds
    Parameter(Name),
    /// a value of the body's: its type there
    Value(Type<'db>),
    /// a parameter the body rebinds
    Unknown,
}

/// what a constructor's body does to a key of its `**kwargs`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
enum KeyChange<'db> {
    /// `kwargs[key] = value`
    Set(Type<'db>),
    /// `kwargs.setdefault(key, value)`, which keeps a value already there
    Default(Type<'db>),
    /// `del kwargs[key]`
    Delete,
}

/// how `function`, a constructor, hands its arguments on: `None` when its body
/// makes no call of an `__init__`, or more than one, or makes it other than as a
/// statement of the body itself, or has a `return`, or does something with its
/// `**kwargs` mapping other than read whether a key is in it, read a key, set or
/// delete a literal key, give one a default and hand the mapping on whole
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn constructor_forwarding<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
) -> Option<ConstructorForwarding<'db>> {
    let overload = function.literal(db).last_definition;
    let module = parsed_module(db, overload.python_file(db)).load(db);
    let node = function.node(db, function.file(db), &module);
    let parameters = &node.parameters;
    // the parameters past the one the method is bound to
    let named: Vec<&ast::ParameterWithDefault> = parameters
        .posonlyargs
        .iter()
        .chain(&parameters.args)
        .skip(1)
        .chain(&parameters.kwonlyargs)
        .collect();
    let mut uses = ConstructorUses {
        parameters: named
            .iter()
            .map(|parameter| &parameter.parameter.name.id)
            .collect(),
        args: parameters
            .vararg
            .as_ref()
            .map(|parameter| &parameter.name.id),
        kwargs: parameters
            .kwarg
            .as_ref()
            .map(|parameter| &parameter.name.id),
        init_calls: Vec::new(),
        keys: Vec::new(),
        rebound: FxHashSet::default(),
        other_kwargs_use: false,
        returns: false,
    };
    uses.visit_body(&node.body);
    let [forwarding] = uses.init_calls[..] else {
        return None;
    };
    if uses.other_kwargs_use || uses.returns {
        return None;
    }
    let made = node.body.iter().any(|statement| {
        statement
            .as_expr_stmt()
            .is_some_and(|statement| statement.value.range() == forwarding.range())
    });
    if !made {
        return None;
    }
    let inference = infer_complete_scope_types(db, overload.body_scope(db));
    let value_type = |expression: &ast::Expr| {
        inference
            .try_expression_type(expression)
            .unwrap_or_else(Type::unknown)
    };
    let source = |expression: &ast::Expr| match expression.as_name_expr() {
        Some(name) if uses.parameters.contains(&name.id) => {
            if uses.rebound.contains(&name.id) {
                ForwardedSource::Unknown
            } else {
                ForwardedSource::Parameter(name.id.clone())
            }
        }
        _ => ForwardedSource::Value(value_type(expression)),
    };
    let is_name = |expression: &ast::Expr, name: Option<&Name>| {
        name.is_some_and(|name| {
            expression
                .as_name_expr()
                .is_some_and(|expression| &expression.id == name)
        })
    };
    let arguments = forwarding
        .arguments
        .iter_source_order()
        .map(|argument| match argument {
            ast::ArgOrKeyword::Arg(ast::Expr::Starred(starred)) => {
                if is_name(&starred.value, uses.args)
                    && !uses.args.is_some_and(|args| uses.rebound.contains(args))
                {
                    ForwardedArgument::Args
                } else {
                    ForwardedArgument::Variadic
                }
            }
            ast::ArgOrKeyword::Arg(value) => ForwardedArgument::Positional(source(value)),
            ast::ArgOrKeyword::Keyword(ast::Keyword {
                arg: Some(name),
                value,
                ..
            }) => ForwardedArgument::Keyword(name.id.clone(), source(value)),
            ast::ArgOrKeyword::Keyword(ast::Keyword { value, .. }) => {
                if is_name(value, uses.kwargs) {
                    ForwardedArgument::Kwargs
                } else {
                    ForwardedArgument::Keywords
                }
            }
        })
        .collect();
    let keys = uses
        .keys
        .iter()
        .map(|(key, change)| {
            let change = match change {
                KeyUse::Set(value) => KeyChange::Set(value_type(value)),
                KeyUse::Default(value) => KeyChange::Default(value_type(value)),
                KeyUse::Delete => KeyChange::Delete,
            };
            (key.clone(), change)
        })
        .collect();
    let definition = function.last_definition(db);
    let defaults = named
        .iter()
        .filter_map(|parameter| {
            let default = parameter.default.as_deref()?;
            Some((
                parameter.parameter.name.id.clone(),
                definition_expression_type(db, definition, default),
            ))
        })
        .collect();
    Some(ConstructorForwarding {
        callee: value_type(&forwarding.func),
        arguments,
        keys,
        defaults,
    })
}

/// what a key of `**kwargs` a constructor's body changes is set to
enum KeyUse<'ast> {
    Set(&'ast ast::Expr),
    Default(&'ast ast::Expr),
    Delete,
}

/// what a constructor's body does with its parameters
struct ConstructorUses<'a, 'ast> {
    /// its named parameters, past the one it is bound to
    parameters: FxHashSet<&'a Name>,
    args: Option<&'a Name>,
    kwargs: Option<&'a Name>,
    /// the calls of an `__init__` it makes
    init_calls: Vec<&'ast ast::ExprCall>,
    keys: Vec<(Name, KeyUse<'ast>)>,
    /// the parameters it binds anew
    rebound: FxHashSet<Name>,
    /// whether it does anything with the `**kwargs` mapping that may change it, or
    /// binds it anew
    other_kwargs_use: bool,
    returns: bool,
}

impl ConstructorUses<'_, '_> {
    fn is_kwargs(&self, expression: &ast::Expr) -> bool {
        self.kwargs.is_some_and(|kwargs| {
            expression
                .as_name_expr()
                .is_some_and(|name| &name.id == kwargs)
        })
    }

    /// the literal key of `kwargs["key"]`
    fn literal_key(&self, expression: &ast::Expr) -> Option<Name> {
        let subscript = expression.as_subscript_expr()?;
        if !self.is_kwargs(&subscript.value) {
            return None;
        }
        let key = subscript.slice.as_string_literal_expr()?;
        Some(Name::new(key.value.to_str()))
    }
}

impl<'ast> Visitor<'ast> for ConstructorUses<'_, 'ast> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        match statement {
            ast::Stmt::Assign(assign)
                if let [target] = &*assign.targets
                    && let Some(key) = self.literal_key(target) =>
            {
                self.keys.push((key, KeyUse::Set(&assign.value)));
                self.visit_expr(&assign.value);
            }
            ast::Stmt::Delete(delete) => {
                for target in &delete.targets {
                    match self.literal_key(target) {
                        Some(key) => self.keys.push((key, KeyUse::Delete)),
                        None => self.visit_expr(target),
                    }
                }
            }
            ast::Stmt::Return(_) => {
                self.returns = true;
                walk_stmt(self, statement);
            }
            _ => walk_stmt(self, statement),
        }
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            ast::Expr::Name(name) => {
                if !name.ctx.is_load() {
                    self.rebound.insert(name.id.clone());
                }
                if self.is_kwargs(expression) {
                    self.other_kwargs_use = true;
                }
            }
            ast::Expr::Call(call)
                if let ast::Expr::Attribute(attribute) = &*call.func
                    && attribute.attr.as_str() == "setdefault"
                    && self.is_kwargs(&attribute.value)
                    && call.arguments.keywords.is_empty()
                    && let [key, default] = &*call.arguments.args
                    && let Some(key) = key.as_string_literal_expr() =>
            {
                self.keys
                    .push((Name::new(key.value.to_str()), KeyUse::Default(default)));
                self.visit_expr(default);
            }
            ast::Expr::Call(call)
                if let ast::Expr::Attribute(attribute) = &*call.func
                    && attribute.attr.as_str() == "get"
                    && self.is_kwargs(&attribute.value) =>
            {
                for argument in call.arguments.iter_source_order() {
                    self.visit_expr(argument.value());
                }
            }
            ast::Expr::Call(call) => {
                if let ast::Expr::Attribute(attribute) = &*call.func
                    && attribute.attr.as_str() == "__init__"
                {
                    self.init_calls.push(call);
                }
                self.visit_expr(&call.func);
                for argument in call.arguments.iter_source_order() {
                    match argument {
                        // a call given `**kwargs` gets a copy of the mapping
                        ast::ArgOrKeyword::Keyword(ast::Keyword {
                            arg: None, value, ..
                        }) if self.is_kwargs(value) => {}
                        _ => self.visit_expr(argument.value()),
                    }
                }
            }
            ast::Expr::Subscript(subscript)
                if subscript.ctx.is_load()
                    && self.is_kwargs(&subscript.value)
                    && subscript.slice.is_string_literal_expr() => {}
            ast::Expr::Compare(compare)
                if let [ast::CmpOp::In | ast::CmpOp::NotIn] = &*compare.ops
                    && let [key, mapping] = &*compare.operands
                    && self.is_kwargs(mapping) =>
            {
                self.visit_expr(key);
            }
            _ => walk_expr(self, expression),
        }
    }
}

/// whether constructing `class` runs its `__init__` alone: the `__new__` it
/// inherits comes from django (or `object`), its metaclass is `type`, and the
/// class defining its `__init__` can be resolved. that `__init__` may be the
/// project's, which [`FieldConstructorArguments`] follows to django's
fn constructs_by_init<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> bool {
    if class.metaclass(db) != KnownClass::Type.to_class_literal(db, env) {
        return false;
    }
    // the class defining `name`, as far as the mro can be resolved
    let definer = |name: &str| {
        class
            .iter_mro(db, None)
            .find_map(|base| match base {
                ClassBase::Class(base) => {
                    let base = base.class_literal(db).as_static()?;
                    place_table(db, base.body_scope(db))
                        .symbol_id(name)
                        .map(|_| Some(base))
                }
                ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => None,
                // a base that can't be resolved may define it
                _ => Some(None),
            })
            .flatten()
    };
    let by_django_or_object = |base: StaticClassLiteral<'db>| {
        base.is_known(db, KnownClass::Object) || is_django_module(db, base.file(db))
    };
    definer("__new__").is_some_and(by_django_or_object) && definer("__init__").is_some()
}

const DISPATCHER_MODULE: &str = "django.dispatch.dispatcher";

/// whether `function` is django's `receiver`, the decorator connecting the function it decorates
/// to a signal, or to each of a list or tuple of them
pub(in crate::types) fn is_django_receiver_decorator(
    db: &dyn Db,
    function: FunctionType<'_>,
) -> bool {
    function.name(db) == "receiver"
        && file_to_module(db, function.program_file(db).resolver_file(db))
            .is_some_and(|module| module.name(db) == DISPATCHER_MODULE)
}

/// whether `signal` is a signal connecting a receiver with django's `Signal.connect`, which
/// refuses one that doesn't take `**kwargs`
pub(in crate::types) fn connects_as_django_signal<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    signal: Type<'db>,
) -> bool {
    instance_static_class(db, env, signal).is_some_and(|class| {
        has_base_named(db, class, DISPATCHER_MODULE, "Signal")
            && member_definer_is_djangos(db, class, "connect")
    })
}

/// whether `bound` is the `connect` of a django signal (see [`connects_as_django_signal`])
pub(in crate::types) fn is_django_signal_connect<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound: BoundMethodType<'db>,
) -> bool {
    bound
        .function(db)
        .is_some_and(|function| function.name(db) == "connect")
        && connects_as_django_signal(db, env, bound.self_instance(db))
}

/// whether a function or method `receiver` is known to take no `**kwargs`, as django's
/// `func_accepts_kwargs` reads it off its signature. `false` for anything else, whose signature
/// can't be told
pub(in crate::types) fn receiver_refuses_kwargs(db: &dyn Db, receiver: Type<'_>) -> bool {
    let function = match receiver {
        Type::FunctionLiteral(function) => function,
        Type::BoundMethod(bound) => match bound.function(db) {
            Some(function) => function,
            None => return false,
        },
        _ => return false,
    };
    if !function.overloads_and_implementation(db).0.is_empty() {
        return false;
    }
    function
        .last_definition_signature(db)
        .parameters()
        .keyword_variadic()
        .is_none()
}

/// whether `file` belongs to the `django` package
fn is_django_module(db: &dyn Db, file: File) -> bool {
    file_to_module(db, crate::types::context::chosen_resolver_file(db, file)).is_some_and(
        |module| {
            let name = module.name(db).as_str();
            name == "django" || name.starts_with("django.")
        },
    )
}

/// whether `ModelBase` makes `class` as a model, popping its `Meta`: it does
/// where it is the metaclass and one of the class's bases is an instance of
/// `ModelBase` in turn. any other class it is the metaclass of, `Model` itself
/// among them, is made as `type` makes any other. `None` when a base can't be
/// resolved
fn model_base_makes<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> Option<bool> {
    if !is_model_base(db, class.metaclass(db))? {
        return Some(false);
    }
    let mut makes = Some(false);
    for base in class.explicit_bases(db) {
        let metaclass = match base {
            Type::ClassLiteral(base) => base.metaclass(db),
            Type::GenericAlias(alias) => ClassType::Generic(*alias).metaclass(db),
            Type::Dynamic(_) | Type::Divergent(_) => {
                makes = None;
                continue;
            }
            _ => continue,
        };
        match is_model_base(db, metaclass) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => makes = None,
        }
    }
    makes
}

/// whether `metaclass` is `ModelBase` or a subclass of it, `None` when it can't
/// be resolved
fn is_model_base<'db>(db: &'db dyn Db, metaclass: Type<'db>) -> Option<bool> {
    match metaclass {
        Type::Dynamic(_) | Type::Divergent(_) => None,
        Type::SubclassOf(subclass_of) if subclass_of.is_dynamic() => None,
        _ => Some(
            metaclass
                .as_class_literal()
                .and_then(ClassLiteral::as_static)
                .is_some_and(|metaclass| {
                    has_base_named(db, metaclass, "django.db.models.base", "ModelBase")
                }),
        ),
    }
}

// ---------------------------------------------------------------------------
// the creation readings
//
// django decides what it adds to a model — the reverse accessors of the
// relations declared to it, the links multi-table inheritance adds, the fields
// it copies from abstract parents, the `Meta` it pops — from values it
// evaluates while each class statement runs: the options of the model's
// `Meta`, the arguments of its fields. such a value sees what the classes
// created before it contributed, and nothing of the model being made or of any
// model made after it
//
// those values are read in the creation readings of `crate::types::creation`.
// what django adds is worked out on the classes those readings share, from the
// values as the reading of each model's own statement reads them, and it
// consults another model only where that reading knows the other is already
// created. every reading, the ordinary one the checker reports on included,
// asks for it through `known`, which tells how much of it the reading knows
// ---------------------------------------------------------------------------

/// the class `class`'s statement makes, as `program` reads it
fn class_in_program<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    program: Program<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let scope = class.body_scope(db);
    let file = ProgramFile::new(db, scope.file(db), program);
    if file == scope.program_file(db) {
        return Some(class);
    }
    let index = semantic_index(db, file);
    let node = index.scope(scope.file_scope_id(db)).node().as_class()?;
    original_class_type(db, index.try_definition(db, node)?)?.as_static()
}

/// `class` as the creation readings read it: the class they all share, on which
/// what django adds to a model is worked out
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn creation_class<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let program = class.program_file(db).program(db);
    if program.creation(db).is_some() {
        return Some(class);
    }
    class_in_program(
        db,
        class,
        program.with_creation(db, Some(CreationReading::Lazy)),
    )
}

/// the reading of the statement that makes `class`, a class of the creation
/// readings: the one its creation-time values are read in
fn creation_env<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> ProgramEnvironment<'db> {
    ProgramEnvironment::from_program(creation::reading_program(
        db,
        class.program_file(db).program(db),
        definition_reading(db, class.definition(db)),
    ))
}

/// how much of the relations declared to a class a reading knows
#[derive(Clone, Copy)]
enum KnownRelations {
    /// those the models of the class's module python has certainly created by
    /// the statement starting at this offset declare
    UpTo(u32),
    /// all of them
    All,
}

impl KnownRelations {
    /// the horizon [`reverse_accessor_up_to`] and [`relations_up_to`] take
    fn horizon(self) -> Option<u32> {
        match self {
            Self::UpTo(offset) => Some(offset),
            Self::All => None,
        }
    }
}

/// whether the creation reading of the statement at `offset` in `file` knows
/// what django adds to `class`, a class of the creation readings: it does for a
/// class of `file` whose class statement python has certainly run by then,
/// which it knows the relations of only as far as the models certainly created
/// before it declare them, and for a class of a module certainly executed
/// before `file`, which it knows all of. `None` for any other class
fn reading_knows<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    class: StaticClassLiteral<'db>,
    file: File,
    offset: u32,
) -> Option<KnownRelations> {
    let statement = class_statement(db, class.definition(db))?;
    if statement.file == file {
        creation::certainly_before(db, program, statement, offset)
            .then_some(KnownRelations::UpTo(offset))
    } else {
        creation::executes_before(db, program, statement.file, file).then_some(KnownRelations::All)
    }
}

/// whether the analysis of `model` may read the creation-time values of `class`,
/// both classes of the creation readings: those of a class `model`'s statement
/// makes as it runs, and those of any class the reading of `model`'s statement
/// knows is created
fn reads_class<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    class: StaticClassLiteral<'db>,
) -> bool {
    creation::made_while_making(db, model.definition(db), class.definition(db))
        || knows(db, model, class)
}

/// whether what django adds to `model` may be worked out from what it adds to
/// `other`, both classes of the creation readings: `other` is `model` itself,
/// or the reading of `model`'s statement knows it is created
///
/// a base, a relation target or a `Meta` may be a class whose creation that
/// reading can't tell has completed, as one a function returns may be: what
/// django adds to such a class can't be told there
fn knows<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    other: StaticClassLiteral<'db>,
) -> bool {
    if model == other {
        return true;
    }
    match definition_reading(db, model.definition(db)) {
        CreationReading::At { file, offset } => {
            reading_knows(db, model.program_file(db).program(db), other, file, offset).is_some()
        }
        CreationReading::Lazy => false,
    }
}

/// how much of what django adds to a class a reading knows
#[derive(Clone, Copy)]
struct Known<'db> {
    /// the class as the creation readings read it
    twin: StaticClassLiteral<'db>,
    /// the program of the class asked about, which answers are given in
    program: Program<'db>,
    /// the offset of the statement the reading reads, where it knows the
    /// relations declared to the class only as far as the models of its module
    /// created before then declare them. `None` where it knows them all
    horizon: Option<u32>,
}

impl<'db> Known<'db> {
    /// `class`, a class of the creation readings, in the program answers are
    /// given in
    fn class(
        self,
        db: &'db dyn Db,
        class: StaticClassLiteral<'db>,
    ) -> Option<StaticClassLiteral<'db>> {
        if self.program.creation(db).is_some() {
            Some(class)
        } else {
            class_in_program(db, class, self.program)
        }
    }
}

/// what the reading of `env` knows of what django adds to `class`, `None` when
/// it knows nothing of it
///
/// the ordinary reading knows all of it. a creation reading of a statement
/// knows it for the classes created before the statement, and a reading of a
/// function body, which may run at any time, for none
fn known<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<Known<'db>> {
    let twin = creation_class(db, class)?;
    let reading = env.program(db);
    let horizon = match reading.creation(db) {
        None => {
            ty_python_core::assert_outside_creation_reading();
            None
        }
        Some(CreationReading::Lazy) => return None,
        Some(CreationReading::At { file, offset }) => {
            reading_knows(db, reading, twin, file, offset)?.horizon()
        }
    };
    Some(Known {
        twin,
        program: class.program_file(db).program(db),
        horizon,
    })
}

/// whether the reading of `env` knows what django adds to `class`
pub(in crate::types) fn knows_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> bool {
    known(db, env, class).is_some()
}

/// the truth of the `abstract` django's `ModelBase` reads off the `Meta` it pops
/// from `class`'s body, `None` when that can't be told: whether it gives `class`
/// its `Meta` back rather than registering it as a model
///
/// `ModelBase` reads `getattr(attr_meta, "abstract", False)`: an inherited
/// `Meta` does not count, but the popped one's own bases do
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn popped_meta_abstractness<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> Option<bool> {
    let _reading = ReadingGuard::enter(db, class.program_file(db).program(db));
    let env = &creation_env(db, class);
    match end_of_body_binding(db, env, class, "Meta") {
        EndOfBodyBinding::Unbound => Some(false),
        EndOfBodyBinding::Bound(meta) => meta_abstractness(db, meta, class),
        EndOfBodyBinding::PossiblyUnbound => None,
    }
}

/// whether `class` is an abstract model, `None` when that can't be told: the
/// `abstract` of the options `ModelBase` reads from the `Meta` it pops, or
/// without one from the `Meta` the class inherits
///
/// that decides whether the models inheriting from `class` copy its fields or
/// link to it, and whether its relations are registered. a model with no `Meta`
/// of its own is registered, but the `Meta` it inherits may still say abstract
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn model_abstractness<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> Option<bool> {
    let _reading = ReadingGuard::enter(db, class.program_file(db).program(db));
    let env = &creation_env(db, class);
    match end_of_body_binding(db, env, class, "Meta") {
        EndOfBodyBinding::Unbound => {}
        EndOfBodyBinding::Bound(_) | EndOfBodyBinding::PossiblyUnbound => {
            return popped_meta_abstractness(db, class);
        }
    }
    let mut mro = Vec::new();
    for base in class.iter_mro(db, None).skip(1) {
        match base {
            ClassBase::Class(base) => mro.push(base.class_literal(db).as_static()?),
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => {}
            _ => return None,
        }
    }
    inherited_meta_abstractness(db, class, &mro)
}

/// the `abstract` of the `Meta` `getattr(class, "Meta")` finds on the first of
/// `mro` whose body binds one, as `ModelBase` reads it for `class`
///
/// a class `ModelBase` made keeps its `Meta` only if it is abstract, and then
/// `ModelBase` has set that `Meta`'s `abstract` to `False`
fn inherited_meta_abstractness<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    mro: &[StaticClassLiteral<'db>],
) -> Option<bool> {
    let env = &creation_env(db, class);
    for (index, base) in mro.iter().copied().enumerate() {
        if place_table(db, base.body_scope(db))
            .symbol_id("Meta")
            .is_none()
        {
            continue;
        }
        if !model_base_makes(db, base)? {
            return match end_of_body_binding(db, env, base, "Meta") {
                EndOfBodyBinding::Unbound => continue,
                EndOfBodyBinding::Bound(meta) => meta_abstractness(db, meta, class),
                EndOfBodyBinding::PossiblyUnbound => None,
            };
        }
        let popped = if knows(db, class, base) {
            popped_meta_abstractness(db, base)
        } else {
            None
        };
        return match popped {
            Some(true) => Some(false),
            Some(false) => continue,
            // the `Meta` it may keep reads as not abstract, so the answer can be
            // told where what is found without it reads so too
            None => inherited_meta_abstractness(db, class, &mro[index + 1..])
                .filter(|abstract_| !abstract_),
        };
    }
    Some(false)
}

/// the mro of `class`, a class of the creation readings, with the bases of each
/// class in it as the class statement's own creation reading evaluates them.
/// `None` where that can't be told: a base that is not a class, one whose
/// creation that reading can't tell has completed, or a class given a
/// `metaclass`, which may build its mro however it likes
///
/// a `Meta` class's bases are values `ModelBase` reads, as `Base.Meta` in
/// `class Meta(Base.Meta)`, which only the creation reading resolves to the
/// `Meta` an earlier abstract model kept
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn creation_mro<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<Box<[StaticClassLiteral<'db>]>> {
    let _reading = ReadingGuard::enter(db, class.program_file(db).program(db));
    if class.has_explicit_metaclass(db) {
        return None;
    }
    let definition = class.definition(db);
    let bases: Vec<StaticClassLiteral<'db>> = match definition_reading(db, definition) {
        CreationReading::At { .. } => {
            let module = parsed_module(db, definition.python_file(db)).load(db);
            let inference = infer_creation_definition_types(db, definition);
            definition
                .kind(db)
                .as_class()?
                .node(&module)
                .bases()
                .iter()
                .map(|base| {
                    inference
                        .try_expression_type(base)?
                        .as_class_literal()?
                        .as_static()
                })
                .collect::<Option<_>>()?
        }
        CreationReading::Lazy => class
            .explicit_bases(db)
            .iter()
            .map(|base| base.as_class_literal()?.as_static())
            .collect::<Option<_>>()?,
    };
    if bases.iter().any(|base| !knows(db, class, *base)) {
        return None;
    }
    let mut sequences: Vec<Vec<StaticClassLiteral<'db>>> = Vec::with_capacity(bases.len() + 1);
    for base in &bases {
        sequences.push(creation_mro(db, *base).as_deref()?.to_vec());
    }
    sequences.push(bases);
    if sequences.iter().all(Vec::is_empty) && !class.is_known(db, KnownClass::Object) {
        let object = KnownClass::Object
            .to_class_literal(db, &creation_env(db, class))
            .as_class_literal()?
            .as_static()?;
        sequences.insert(0, vec![object]);
    }
    // c3: take the first head that is in no other sequence's tail
    let mut mro = vec![class];
    loop {
        sequences.retain(|sequence| !sequence.is_empty());
        if sequences.is_empty() {
            break;
        }
        let head = sequences.iter().map(|sequence| sequence[0]).find(|head| {
            sequences
                .iter()
                .all(|sequence| !sequence[1..].contains(head))
        })?;
        mro.push(head);
        for sequence in &mut sequences {
            if sequence[0] == head {
                sequence.remove(0);
            }
        }
    }
    Some(mro.into_boxed_slice())
}

/// the truth of `getattr(meta, "abstract", False)` when `ModelBase` makes
/// `model`, `None` when that can't be told
///
/// once `ModelBase` has made an abstract model, it sets `abstract = False` on
/// the `Meta` it popped from it, so a `Meta` another model popped before reads
/// as falsy from then on: it was either reset, or it was falsy already when
/// that model was made
fn meta_abstractness<'db>(
    db: &'db dyn Db,
    meta: Type<'db>,
    model: StaticClassLiteral<'db>,
) -> Option<bool> {
    let env = &creation_env(db, model);
    // a `Meta` that is not a class, or whose metaclass is not `type`, may
    // answer `getattr` however it likes
    let meta = meta.as_class_literal()?.as_static()?;
    if !reads_class(db, model, meta) {
        return None;
    }
    let mut mro = creation_mro(db, meta).as_deref()?;
    // making each class of the `Meta`'s mro ran the `__init_subclass__` its own
    // bases define, which may set `abstract` on it
    if mro
        .iter()
        .skip(1)
        .any(|base| defines_init_subclass(db, *base))
    {
        return None;
    }
    // whether a class read so far may have had its `abstract` reset to `False`
    // by a model made before this one, which would make the answer `False`
    let mut may_be_reset = false;
    let mut index = 0;
    while let Some(base) = mro.get(index).copied() {
        index += 1;
        let runtime = runtime_class_for(db, base, "abstract");
        let own_abstract = end_of_body_binding(db, env, base, "abstract");
        match popped_before(db, base, model) {
            PoppedBefore::No => {}
            PoppedBefore::By(other) => {
                if matches!(own_abstract, EndOfBodyBinding::Bound(_)) {
                    return Some(false);
                }
                let popped = if knows(db, model, other) {
                    popped_meta_abstractness(db, other)
                } else {
                    None
                };
                match popped {
                    Some(true) => return Some(false),
                    Some(false) => {}
                    None => may_be_reset = true,
                }
            }
            PoppedBefore::Unknown => may_be_reset = true,
        }
        match own_abstract {
            // the class a stub describes is what `getattr` reads at runtime, so
            // what its body leaves unbound is looked up on its own bases, not on
            // the stub's
            EndOfBodyBinding::Unbound => {
                if let Some(runtime) = runtime {
                    mro = creation_mro(db, runtime).as_deref()?;
                    if mro
                        .iter()
                        .skip(1)
                        .any(|base| defines_init_subclass(db, *base))
                    {
                        return None;
                    }
                    index = 1;
                }
            }
            EndOfBodyBinding::Bound(abstract_value) => {
                return match abstract_value.bool(db, env) {
                    Truthiness::AlwaysFalse => Some(false),
                    Truthiness::AlwaysTrue if !may_be_reset => Some(true),
                    Truthiness::AlwaysTrue | Truthiness::Ambiguous | Truthiness::Uninhabited => {
                        None
                    }
                };
            }
            EndOfBodyBinding::PossiblyUnbound => return None,
        }
    }
    Some(false)
}

/// whether `ModelBase` popped the class `meta` as some model's `Meta` before it
/// makes `model`
enum PoppedBefore<'db> {
    /// it did not: `meta` is the `Meta` `model`'s own body defines
    No,
    /// `meta` is the `Meta` the body of this other model defines, popped when
    /// that model was made
    By(StaticClassLiteral<'db>),
    /// any model may have bound it as its `Meta`
    Unknown,
}

fn popped_before<'db>(
    db: &'db dyn Db,
    meta: StaticClassLiteral<'db>,
    model: StaticClassLiteral<'db>,
) -> PoppedBefore<'db> {
    let scope = meta.definition(db).scope(db);
    let index = semantic_index(db, scope.program_file(db));
    let Some(owner) = index
        .scope(scope.file_scope_id(db))
        .node()
        .as_class()
        .and_then(|class| original_class_type(db, index.try_definition(db, class)?))
        .and_then(ClassLiteral::as_static)
    else {
        return PoppedBefore::Unknown;
    };
    if model_base_makes(db, owner) != Some(true) {
        return PoppedBefore::Unknown;
    }
    if !matches!(
        end_of_body_binding(db, &creation_env(db, model), owner, "Meta"),
        EndOfBodyBinding::Bound(Type::ClassLiteral(ClassLiteral::Static(bound))) if bound == meta
    ) {
        return PoppedBefore::Unknown;
    }
    if owner == model {
        return PoppedBefore::No;
    }
    // nothing outside its owner's body can reach `meta` before the owner is
    // made, but a model nested in that body can
    let model_scope = model.body_scope(db);
    let nested_in_owner = model_scope.program_file(db) == scope.program_file(db)
        && index
            .ancestor_scopes(model_scope.file_scope_id(db))
            .any(|(ancestor, _)| ancestor == scope.file_scope_id(db));
    if nested_in_owner {
        PoppedBefore::Unknown
    } else {
        PoppedBefore::By(owner)
    }
}

/// whether django registers `class` as a model: `ModelBase` makes it, and the
/// `Meta` it pops is not abstract. `None` when that can't be told, as where the
/// reading of `env` doesn't know `class` is created
pub(in crate::types) fn is_registered_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<bool> {
    model_registration(db, known(db, env, class)?.twin)
}

/// `class`, a class of the creation readings, is certainly an abstract model
fn is_abstract_model<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    model_abstractness(db, class) == Some(true)
}

/// what a class body binds a name to at its end, read from its bindings alone,
/// so that a declaration a base makes doesn't stand in for the value
enum EndOfBodyBinding<'db> {
    Unbound,
    Bound(Type<'db>),
    PossiblyUnbound,
}

/// a stub that declares a name with no value, or with the `...` a stub writes
/// for a value it leaves out, says nothing of what the class binds it to, so
/// that is read from the class the stub describes in the runtime module where
/// it can be found there: django-stubs declare `abstract: ClassVar[bool]` on
/// the `Meta` of `AbstractUser`, whose `Meta` in django says `abstract = True`.
/// a stub that doesn't declare the name says nothing of it either: django-stubs'
/// `AuthConfig` declares no `name` or `ready`, which django's binds
fn end_of_body_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> EndOfBodyBinding<'db> {
    if let Some(runtime) = runtime_class_for(db, class, name) {
        let runtime_body = runtime.body_scope(db);
        return end_of_scope_binding(
            db,
            &ProgramEnvironment::from_scope(runtime_body),
            runtime_body,
            name,
        );
    }
    end_of_scope_binding(db, env, class.body_scope(db), name)
}

/// the class the stub's `class` describes in the runtime module, where the stub
/// leaves the value of `name` unsaid or doesn't declare it (see
/// [`end_of_body_binding`]) and the runtime module has that class
fn runtime_class_for<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<StaticClassLiteral<'db>> {
    let body = class.body_scope(db);
    let leaves_out = body.program_file(db).file(db).is_stub(db)
        && place_table(db, body).symbol_id(name).is_none();
    if !leaves_out && !leaves_value_unsaid(db, body, name) {
        return None;
    }
    runtime_class(db, class)
}

/// the class the stub's `class` describes in the runtime module, where that has it
fn runtime_class<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let runtime_body = runtime_class_body(db, class.definition(db))?;
    let index = semantic_index(db, runtime_body.program_file(db));
    let node = index
        .scope(runtime_body.file_scope_id(db))
        .node()
        .as_class()?;
    original_class_type(db, index.try_definition(db, node)?)?.as_static()
}

/// whether the body of `class` defines `__init_subclass__`, which runs as each
/// class inheriting it is made
fn defines_init_subclass(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    !class.is_known(db, KnownClass::Object)
        && place_table(db, class.body_scope(db))
            .symbol_id("__init_subclass__")
            .is_some()
}

/// whether `scope`, a class body, binds `name` at its end through a stub's
/// declaration of it that gives no value
fn leaves_value_unsaid(db: &dyn Db, scope: ScopeId<'_>, name: &str) -> bool {
    let file = scope.program_file(db);
    if !file.file(db).is_stub(db) {
        return false;
    }
    let Some(symbol) = place_table(db, scope).symbol_id(name) else {
        return false;
    };
    let module = parsed_module(db, file.python_file(db)).load(db);
    use_def_map(db, scope)
        .end_of_scope_symbol_bindings(symbol)
        .any(|binding| {
            let DefinitionState::Defined(definition) = binding.binding else {
                return false;
            };
            let DefinitionKind::AnnotatedAssignment(assignment) = definition.kind(db) else {
                return false;
            };
            assignment
                .value(&module)
                .is_none_or(ast::Expr::is_ellipsis_literal_expr)
        })
}

fn end_of_scope_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    name: &str,
) -> EndOfBodyBinding<'db> {
    let Some(symbol) = place_table(db, scope).symbol_id(name) else {
        return EndOfBodyBinding::Unbound;
    };
    let bindings = use_def_map(db, scope).end_of_scope_symbol_bindings(symbol);
    match place_from_bindings(db, env, bindings).place {
        Place::Undefined => EndOfBodyBinding::Unbound,
        Place::Defined(defined) if defined.is_definitely_defined() => {
            EndOfBodyBinding::Bound(defined.ty)
        }
        Place::Defined(_) => EndOfBodyBinding::PossiblyUnbound,
    }
}

/// the `_GT` (instance read) side of a pinned field instance type
fn field_get_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field_ty: Type<'db>,
) -> Option<Type<'db>> {
    let ClassType::Generic(alias) = nominal_class(db, env, field_ty)? else {
        return None;
    };
    let [_, get_ty] = alias.specialization(db).types(db) else {
        return None;
    };
    Some(*get_ty)
}

/// the field django makes a model's primary key, its `_meta.pk`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
enum PrimaryKey<'db> {
    /// the model's field of this name: the first declared `primary_key=True` among those django
    /// gives the model as its own, or else the link it declares to its first concrete parent
    Field(Name),
    /// the link django adds to the model's first concrete parent, holding that parent's key
    ParentLink(StaticClassLiteral<'db>),
    /// the automatic `id`
    Auto,
    /// an abstract model that declares no key, which django gives none
    Absent,
    /// which field it is can't be told
    Unknown,
}

/// the primary key django gives `model`, a class of the creation readings
///
/// `Options.setup_pk` takes the first field added to the model declared `primary_key=True`:
/// `ModelBase` adds the fields of its body before those it copies from its abstract parents, and
/// never those of a concrete parent. a proxy model shares the key of the model it stands for. with
/// no key, `Options._prepare` promotes the link to the first concrete parent, or else adds the
/// automatic `id`, but an abstract model is never prepared
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn primary_key<'db>(db: &'db dyn Db, model: StaticClassLiteral<'db>) -> PrimaryKey<'db> {
    let _reading = ReadingGuard::enter(db, model.program_file(db).program(db));
    if !is_model(db, model) || model.is_known(db, KnownClass::DjangoModel) {
        return PrimaryKey::Unknown;
    }
    match is_proxy_model(db, model) {
        Some(false) => {}
        Some(true) => {
            for parent in direct_model_bases(db, model) {
                match abstractness_for(db, model, parent) {
                    Some(true) => {}
                    Some(false) => return primary_key(db, parent).clone(),
                    None => return PrimaryKey::Unknown,
                }
            }
            return PrimaryKey::Unknown;
        }
        None => return PrimaryKey::Unknown,
    }
    let local = local_fields(db, model);
    let declared_key = local.fields.iter().find(|(_, (field, _))| {
        matches!(
            field.kind,
            FieldKind::Django {
                primary_key: true,
                ..
            }
        )
    });
    if let Some((name, (_, certain))) = declared_key {
        return if *certain {
            PrimaryKey::Field(name.clone())
        } else {
            PrimaryKey::Unknown
        };
    }
    if local.incomplete {
        return PrimaryKey::Unknown;
    }
    match model_abstractness(db, model) {
        Some(false) => {}
        Some(true) => return PrimaryKey::Absent,
        None => return PrimaryKey::Unknown,
    }
    let parent = match first_concrete_parent(db, model, model) {
        FirstParent::None => return PrimaryKey::Auto,
        FirstParent::Unknown => return PrimaryKey::Unknown,
        FirstParent::Parent(parent) => parent,
    };
    // the link to it is the one-to-one field given `parent_link=True` pointing at it that the
    // model has as its own, if any
    let env = &creation_env(db, model);
    for (name, (field, certain)) in &local.fields {
        if !matches!(field.kind, FieldKind::Django { .. }) || !is_one_to_one(db, env, field) {
            continue;
        }
        match creation_parent_link(db, model, field) {
            Some(false) => {}
            Some(true) => match to_one_target(db, env, model, field) {
                Some(target) if target == parent && *certain => {
                    return PrimaryKey::Field(name.clone());
                }
                Some(target) if target != parent => {}
                _ => return PrimaryKey::Unknown,
            },
            None => return PrimaryKey::Unknown,
        }
    }
    PrimaryKey::ParentLink(parent)
}

/// the first of the concrete models a model links to, the first key of its `_meta.parents`
enum FirstParent<'db> {
    None,
    Parent(StaticClassLiteral<'db>),
    Unknown,
}

/// the first concrete model `of`, `model` or an abstract model it inherits from, links to, as what
/// django adds to `model` may read it
///
/// `ModelBase` goes through the direct bases in mro order, linking to a concrete one's concrete
/// model, and taking over the links an abstract one has
fn first_concrete_parent<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    of: StaticClassLiteral<'db>,
) -> FirstParent<'db> {
    for parent in direct_model_bases(db, of) {
        match abstractness_for(db, model, parent) {
            Some(false) => {
                return match parent_link_targets(db, model, parent) {
                    (targets, true) if let [target] = targets[..] => FirstParent::Parent(target),
                    _ => FirstParent::Unknown,
                };
            }
            Some(true) => match first_concrete_parent(db, model, parent) {
                FirstParent::None => {}
                found => return found,
            },
            None => return FirstParent::Unknown,
        }
    }
    FirstParent::None
}

/// the key django gives the model `class`, in the program answers are given in: one of its fields,
/// the link to a parent, the automatic `id`, or none
enum ModelKey<'db> {
    Field(&'db Name, &'db Field<'db>),
    ParentLink(StaticClassLiteral<'db>),
    Auto,
    None,
}

fn model_key<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> ModelKey<'db> {
    let Some(known) = known(db, env, class) else {
        return ModelKey::None;
    };
    match primary_key(db, known.twin) {
        PrimaryKey::Field(name) => class
            .fields(db, None, CodeGeneratorKind::Django)
            .get_key_value(name)
            .map_or(ModelKey::None, |(name, field)| ModelKey::Field(name, field)),
        PrimaryKey::ParentLink(parent) => known
            .class(db, *parent)
            .map_or(ModelKey::None, ModelKey::ParentLink),
        PrimaryKey::Auto => ModelKey::Auto,
        PrimaryKey::Absent | PrimaryKey::Unknown => ModelKey::None,
    }
}

/// the runtime read type of a model's primary key ([`primary_key`]): the key field's value, the
/// value of its `<name>_id` attname for a to-one relation, or `int` for the automatic `id`
fn model_pk_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Type<'db> {
    model_pk_type_visiting(db, env, class, &mut FxHashSet::default())
}

/// [`model_pk_type`], for a key that is reached through the relations from the models in
/// `visiting`
fn model_pk_type_visiting<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    visiting: &mut FxHashSet<StaticClassLiteral<'db>>,
) -> Type<'db> {
    match model_key(db, env, class) {
        // `Model.pk` reads the primary key's attname, which for a to-one relation is the
        // `<name>_id` column holding the target's key rather than the related object
        ModelKey::Field(_, field) => attname_type_visiting(db, env, field, visiting)
            .or_else(|| field_get_type(db, env, field.declared_ty))
            .unwrap_or_else(Type::unknown),
        ModelKey::ParentLink(parent) => model_pk_type_visiting(db, env, parent, visiting),
        ModelKey::Auto => KnownClass::Int.to_instance(db, env),
        ModelKey::None => Type::unknown(),
    }
}

/// an attribute django adds to a model for a value it stores: what an instance reads it as, and
/// what assigning it takes. the two differ as a field's do: a key reads an `int` and is assigned
/// whatever its field converts on saving, an `F(...)` expression included
#[derive(Clone, Copy)]
struct ValueAttribute<'db> {
    read: Type<'db>,
    write: Type<'db>,
}

impl<'db> ValueAttribute<'db> {
    /// the attribute as a member of `class`: a property an instance reads and writes, as django's
    /// own `Model.pk` is one, `property(_get_pk_val, _set_pk_val)`
    fn member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: StaticClassLiteral<'db>,
    ) -> Type<'db> {
        let instance = Type::instance(db, env, class.default_specialization(db));
        let receiver = Parameter::positional_only(Some(Name::new_static("self")))
            .with_annotated_type(instance);
        let getter = Type::single_callable(
            db,
            Signature::new(Parameters::standard([receiver.clone()]), self.read),
        );
        let setter = Type::single_callable(
            db,
            Signature::new(
                Parameters::standard([
                    receiver,
                    Parameter::positional_only(Some(Name::new_static("value")))
                        .with_annotated_type(self.write),
                ]),
                Type::none(db, env),
            ),
        );
        Type::PropertyInstance(PropertyInstanceType::new(
            db,
            Some(getter),
            Some(setter),
            None,
        ))
    }
}

/// `Model.pk`, which reads and writes the primary key's attname: an instance reads the key's
/// value type ([`model_pk_type`]) and is assigned whatever assigning the key field takes
fn primary_key_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> ValueAttribute<'db> {
    ValueAttribute {
        read: model_pk_type(db, env, class),
        write: model_pk_write_type(db, env, class, &mut FxHashSet::default()),
    }
}

/// the automatic `id` of `class`, which reads an `int` and is assigned what the `AutoField`
/// django adds takes
fn auto_key_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> ValueAttribute<'db> {
    ValueAttribute {
        read: KnownClass::Int.to_instance(db, env),
        write: auto_key_write_type(db, env, class),
    }
}

/// the `<name>_id` attname of the to-one relation `field`, which holds the key of the row the
/// relation points at. `None` for a field that is no relation
fn attname_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field: &Field<'db>,
) -> Option<ValueAttribute<'db>> {
    Some(ValueAttribute {
        read: attname_type(db, env, field)?,
        write: attname_write_type(db, env, field, &mut FxHashSet::default())?,
    })
}

/// what assigning the field of type `field_ty` on an instance of `class` takes: what its
/// `__set__` takes
fn field_write_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    field_ty: Type<'db>,
) -> Type<'db> {
    let instance = Type::instance(db, env, class.default_specialization(db));
    match descriptor_setter_domain(db, env, field_ty, instance) {
        DescriptorSetterDomain::Known(ty) => ty,
        DescriptorSetterDomain::Missing => {
            field_get_type(db, env, field_ty).unwrap_or_else(Type::unknown)
        }
        DescriptorSetterDomain::Deferred => Type::unknown(),
    }
}

/// what assigning the automatic `id` of `class` takes. the automatic key is an instance of the
/// class the app's `default_auto_field` names ([`auto_key_field_class`]), and of `AutoField` where
/// that can't be told, pinned the way the constructor call would be
fn auto_key_write_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Type<'db> {
    auto_key_field_class(db, env, class)
        .or_else(|| {
            known_module_symbol(db, env, KnownModule::DjangoDbModelsFields, "AutoField")
                .place
                .ignore_possibly_undefined()
                .and_then(|auto_field| auto_field.as_class_literal()?.as_static())
        })
        .and_then(|auto_field| field_instance_for_model(db, env, auto_field, None, None, None))
        .map_or_else(
            || KnownClass::Int.to_instance(db, env),
            |auto_field| field_write_type(db, env, class, auto_field),
        )
}

/// the setting naming the field class django makes a model's automatic key from
const DEFAULT_AUTO_FIELD_SETTING: &str = "DEFAULT_AUTO_FIELD";

/// the attribute of an app config naming the field class of its models' automatic keys
const AUTO_FIELD_ATTRIBUTE: &str = "default_auto_field";

/// the field class of the automatic key of `class`, or of the model it inherits its key from,
/// which declares the `id` field `class` has. see [`app_auto_field_class`]
fn auto_key_field_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let mut owner = class;
    let mut visited = FxHashSet::default();
    loop {
        match model_key(db, env, owner) {
            ModelKey::Auto => break,
            ModelKey::ParentLink(parent) if visited.insert(parent) => owner = parent,
            _ => return None,
        }
    }
    let settings = db.django_settings_file()?;
    let label = registered_label(
        db,
        installed_app_labels(db, settings),
        creation_class(db, owner)?,
    )?;
    app_auto_field_class(db, env.program(db), Name::new(label))
}

/// the field class django makes the automatic key of a model of the app labelled `label` from,
/// as `Options._get_default_pk_class` imports it: the dotted path the `default_auto_field` of the
/// app's config gives, which is the `DEFAULT_AUTO_FIELD` setting where django's `AppConfig` gives
/// it. read by the ordinary reading, in `program`
///
/// `None` where that can't be told, and where django refuses the class, which must subclass
/// `AutoField`
#[allow(clippy::needless_pass_by_value)]
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn app_auto_field_class<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    label: Name,
) -> Option<StaticClassLiteral<'db>> {
    if program.creation(db).is_some() {
        return None;
    }
    let settings = db.django_settings_file()?;
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let values = Settings::new(db, importing, settings);
    let app = values
        .apps()
        .into_iter()
        .find(|app| app.label == label.as_str())?;
    let path = match app.config {
        Some(config)
            if !member_definer_is_djangos(
                db,
                original_class_type(db, config)?.as_static()?,
                AUTO_FIELD_ATTRIBUTE,
            ) =>
        {
            match class_attribute_value(db, config, AUTO_FIELD_ATTRIBUTE) {
                ClassAttributeValue::String(path) => path,
                _ => return None,
            }
        }
        _ => values.string(DEFAULT_AUTO_FIELD_SETTING)?,
    };
    let (module, name) = path.rsplit_once('.')?;
    let file = resolve_module(db, importing, &ModuleName::new(module)?)?.file(db)?;
    let globals = ProgramFile::new(db, file, program.file_program(db));
    let env = ProgramEnvironment::from_program(program);
    let bound = imported_symbol(db, &env, ModuleGlobals::File(globals), name, None).place;
    if !bound.is_definitely_bound() {
        return None;
    }
    let Some(Type::ClassLiteral(ClassLiteral::Static(class))) = bound.ignore_possibly_undefined()
    else {
        return None;
    };
    // `AutoFieldMeta.__subclasscheck__` takes a subclass of `BigAutoField` or `SmallAutoField`
    // as one of `AutoField`
    ["AutoField", "BigAutoField", "SmallAutoField"]
        .iter()
        .any(|base| has_base_named(db, class, "django.db.models.fields", base))
        .then_some(class)
}

/// what assigning `pk` on an instance of `class` takes: what the primary key field's `__set__`
/// takes, the automatic `AutoField`'s where django adds it. a to-one relation that is the key,
/// the link to a parent included, is written through its `<name>_id` attname, whose column takes
/// what the key it holds takes
fn model_pk_write_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    visiting: &mut FxHashSet<StaticClassLiteral<'db>>,
) -> Type<'db> {
    match model_key(db, env, class) {
        ModelKey::Field(_, field) => attname_write_type(db, env, field, visiting)
            .unwrap_or_else(|| field_write_type(db, env, class, field.declared_ty)),
        ModelKey::ParentLink(parent) => model_pk_write_type(db, env, parent, visiting),
        ModelKey::Auto => auto_key_write_type(db, env, class),
        ModelKey::None => Type::unknown(),
    }
}

/// what the column of a to-one relation field's `<name>_id` attname takes: what the target
/// model's `to_field=` field takes, or its primary key without one, `| None` when the field is
/// nullable. `None` for a field that is no relation
fn attname_write_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field: &Field<'db>,
    visiting: &mut FxHashSet<StaticClassLiteral<'db>>,
) -> Option<Type<'db>> {
    let FieldKind::Django { null, to_field, .. } = &field.kind else {
        return None;
    };
    if !is_relation_field_instance(db, env, field.declared_ty) {
        return None;
    }
    let Some(target_class) =
        to_one_pinned_target(db, env, field).and_then(|target| as_model(db, env, target))
    else {
        return Some(Type::unknown());
    };
    let target_value = match to_field {
        Some(to_field) => {
            match target_class
                .fields(db, None, CodeGeneratorKind::Django)
                .get(&**to_field)
            {
                Some(target_field) => match attname_write_type(db, env, target_field, visiting) {
                    Some(ty) => ty,
                    None => {
                        let instance =
                            Type::instance(db, env, target_class.default_specialization(db));
                        match descriptor_setter_domain(db, env, target_field.declared_ty, instance)
                        {
                            DescriptorSetterDomain::Known(ty) => ty,
                            DescriptorSetterDomain::Missing | DescriptorSetterDomain::Deferred => {
                                Type::unknown()
                            }
                        }
                    }
                },
                None => field_ref(db, env, target_class, to_field)
                    .map_or_else(Type::unknown, |target_field| target_field.set_type),
            }
        }
        None if visiting.insert(target_class) => {
            model_pk_write_type(db, env, target_class, visiting)
        }
        None => Type::unknown(),
    };
    Some(if *null {
        UnionType::from_two_elements(db, env, target_value, Type::none(db, env))
    } else {
        target_value
    })
}

/// the type of a to-one relation field's `<name>_id` attname: the value of
/// the target model's `to_field=` field, or of its primary key without one,
/// with `None` only when the field is nullable
fn attname_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field: &Field<'db>,
) -> Option<Type<'db>> {
    attname_type_visiting(db, env, field, &mut FxHashSet::default())
}

/// [`attname_type`], for a field reached through the relations from the models in `visiting`
fn attname_type_visiting<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field: &Field<'db>,
    visiting: &mut FxHashSet<StaticClassLiteral<'db>>,
) -> Option<Type<'db>> {
    let FieldKind::Django { null, to_field, .. } = &field.kind else {
        return None;
    };
    if !is_relation_field_instance(db, env, field.declared_ty) {
        return None;
    }
    // django gives the field its column whatever model it points at. what the column holds is
    // the stubs' to say: django's own field classes take no type parameters
    let Some(target_class) =
        to_one_pinned_target(db, env, field).and_then(|target| as_model(db, env, target))
    else {
        return Some(Type::unknown());
    };
    let target_value = match to_field {
        // the column holds the target field's own value, which for a relation
        // is in turn its target's key. a name the target doesn't resolve
        // leaves nothing to type it by
        Some(to_field) => field_ref(db, env, target_class, to_field)
            .map_or_else(Type::unknown, |target_field| target_field.value_type),
        // primary keys that are relations to one another, which django refuses, leave no key
        // to type the column by
        None if visiting.insert(target_class) => {
            model_pk_type_visiting(db, env, target_class, visiting)
        }
        None => Type::unknown(),
    };
    Some(if *null {
        UnionType::from_two_elements(db, env, target_value, Type::none(db, env))
    } else {
        // the column of a relation that isn't nullable is never `NULL`, even where the field it
        // points at is
        target_value.filter_union(db, env, |ty| !ty.is_none(db))
    })
}

/// the members django adds to a concrete model at runtime: the attributes of
/// [`synthesized_field_attribute`], the methods of [`synthesized_model_method`]
/// and the reverse accessors of the relations declared to it. abstract models
/// (and `Model` itself) get nothing — their concrete subclasses do
///
/// a reading that doesn't know `class` is created can't tell what django adds
/// to it, so any member may be there
pub(in crate::types) fn synthesized_model_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    fields: &FxIndexMap<Name, Field<'db>>,
    name: &str,
) -> Option<Type<'db>> {
    if class.is_known(db, KnownClass::DjangoModel) {
        return None;
    }
    let Some(known) = known(db, env, class) else {
        return Some(Type::unknown());
    };
    synthesized_field_attribute(db, env, known, class, fields, name)
        .or_else(|| synthesized_model_method(db, env, known, class, fields, name))
        .or_else(|| reverse_accessor_type(db, env, known, name))
        .or_else(|| synthesized_creation_member(db, env, known, class, name))
}

/// what an attribute `name` read off `value` that nothing declares is, where it may still be
/// a reverse accessor django adds: `Unknown`, on a concrete model or an instance of one whose
/// reverse accessors can't all be told (see [`reverse_accessors_open`])
pub(crate) fn open_model_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value: Type<'db>,
    name: &str,
) -> Option<Type<'db>> {
    // a reverse accessor is never a dunder
    if name.starts_with("__") || !is_ordinary_reading(db, env) {
        return None;
    }
    let class = match value {
        Type::ClassLiteral(ClassLiteral::Static(class)) => class,
        _ => instance_static_class(db, env, value)?,
    };
    if !is_model(db, class) || class.is_known(db, KnownClass::DjangoModel) {
        return None;
    }
    let twin = creation_class(db, class)?;
    (has_reverse_accessors(db, twin) && reverse_accessors_open(db, twin)).then(Type::unknown)
}

/// the attributes `ModelBase` sets on a class it makes besides those of its fields and
/// relations: `_meta` on every model, the `DoesNotExist`, `MultipleObjectsReturned` and
/// `NotUpdated` exceptions on a model it registers, and the `objects` manager on a
/// registered model with no manager of its own or of a model it inherits from
///
/// django-stubs declare these on `Model` and `ModelBase`, and those declarations stand.
/// django's own `Model` declares none of them, so where the checker reads `Model` from
/// django's source they are given here, typed by the values `ModelBase` sets
fn synthesized_creation_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known: Known<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<Type<'db>> {
    if !inherits_model_from_source(db, class) {
        return None;
    }
    let (holds, ty) = match name {
        "_meta" => (
            model_base_makes(db, known.twin),
            model_base_module_class(db, env, "Options")
                .map(|options| Type::instance(db, env, options)),
        ),
        // `subclass_exception` makes each with `type(name, bases, …)`, from the exception of
        // the same name of each registered parent, or without one from these bases. ty reads
        // that call as a single class, which would make every model's exception the same
        // class, so each is read as a subclass of the bases instead
        "DoesNotExist" => (
            model_registration(db, known.twin),
            subclass_of_model_base_classes(db, env, &["ObjectDoesNotExist"]),
        ),
        "MultipleObjectsReturned" => (
            model_registration(db, known.twin),
            subclass_of_model_base_classes(db, env, &["MultipleObjectsReturned"]),
        ),
        "NotUpdated" => (
            model_registration(db, known.twin),
            subclass_of_model_base_classes(db, env, &["ObjectNotUpdated", "DatabaseError"]),
        ),
        "objects" => (
            adds_default_manager(db, known.twin),
            model_base_module_class(db, env, "Manager")
                .map(|manager| Type::instance(db, env, manager)),
        ),
        _ => return None,
    };
    match holds {
        Some(true) => Some(ty.unwrap_or_else(Type::unknown)),
        Some(false) => None,
        None => Some(Type::unknown()),
    }
}

/// the names of the attributes [`synthesized_creation_member`] gives `class`
fn synthesized_creation_member_names<'db>(
    db: &'db dyn Db,
    known: Known<'db>,
    class: StaticClassLiteral<'db>,
) -> Vec<Name> {
    if !inherits_model_from_source(db, class) {
        return Vec::new();
    }
    let mut names = Vec::new();
    if model_base_makes(db, known.twin) != Some(false) {
        names.push(Name::new_static("_meta"));
    }
    if model_registration(db, known.twin) != Some(false) {
        names.extend(
            ["DoesNotExist", "MultipleObjectsReturned", "NotUpdated"].map(Name::new_static),
        );
    }
    if adds_default_manager(db, known.twin) != Some(false) {
        names.push(Name::new_static("objects"));
    }
    names
}

/// whether the `Model` `class` inherits from is django's own class, read from its source,
/// rather than one a stub declares
fn inherits_model_from_source(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
        .find(|base| base.is_known(db, KnownClass::DjangoModel))
        .is_some_and(|model| !model.body_scope(db).file(db).is_stub(db))
}

/// the class `name` binds in `django.db.models.base`, the module `ModelBase` runs in
fn model_base_module_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
) -> Option<ClassType<'db>> {
    known_module_symbol(db, env, KnownModule::DjangoDbModelsBase, name)
        .place
        .ignore_possibly_undefined()?
        .to_class_type(db)
}

/// `type[A] & type[B] & …` of the classes `names` bind in `django.db.models.base`, `None`
/// where one of them doesn't resolve
fn subclass_of_model_base_classes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    names: &[&str],
) -> Option<Type<'db>> {
    let classes = names
        .iter()
        .map(|name| {
            model_base_module_class(db, env, name).map(|class| SubclassOfType::from(db, env, class))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(IntersectionType::from_elements(db, env, classes))
}

/// whether django registers `class`, a class of the creation readings, as a model: `ModelBase`
/// makes it, and the `Meta` it pops is not abstract. `None` when that can't be told
fn model_registration<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> Option<bool> {
    if !model_base_makes(db, class)? {
        return Some(false);
    }
    popped_meta_abstractness(db, class).map(|abstract_| !abstract_)
}

/// whether `ModelBase` gives `model`, a class of the creation readings, an `objects` manager
/// of its own, `None` when that can't be told
///
/// it does for a model it registers that has no managers by then: those are the managers each
/// model in its mro has added, a model's body adding those it binds and a registered model
/// those it has, the one django gives it included. a registered model `model` inherits from
/// has one, and `model` reads its `objects` through that model
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn adds_default_manager<'db>(db: &'db dyn Db, model: StaticClassLiteral<'db>) -> Option<bool> {
    let _reading = ReadingGuard::enter(db, model.program_file(db).program(db));
    let registered = model_registration(db, model);
    if registered == Some(false) {
        return Some(false);
    }
    let mut has_managers = vec![declares_manager(db, model, model)];
    for class in mro_after(db, model) {
        // a class that can't be resolved may be a model with managers
        let Some(class) = class else {
            has_managers.push(None);
            continue;
        };
        if class.is_known(db, KnownClass::DjangoModel) {
            continue;
        }
        match model_base_makes(db, class) {
            Some(false) => continue,
            Some(true) if knows(db, model, class) => {}
            _ => {
                has_managers.push(None);
                continue;
            }
        }
        has_managers.push(model_registration(db, class));
        has_managers.push(declares_manager(db, model, class));
    }
    let adds = any_holds(has_managers).map(|has| !has);
    match (registered, adds) {
        (Some(true), adds) => adds,
        (_, Some(false)) => Some(false),
        _ => None,
    }
}

/// whether the body of `class` binds a manager, which `ModelBase` hands to its
/// `contribute_to_class` to add to the managers of the model it makes. `None` when a binding
/// may be one. the bindings are read as the statement making `model` reads them
fn declares_manager<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<bool> {
    let env = &creation_env(db, model);
    let scope = class.body_scope(db);
    any_holds(
        use_def_map(db, scope)
            .all_end_of_scope_symbol_bindings()
            .map(
                |(_, bindings)| match place_from_bindings(db, env, bindings).place {
                    Place::Undefined => Some(false),
                    Place::Defined(defined) => match is_manager(db, env, defined.ty) {
                        Some(true) if !defined.is_definitely_defined() => None,
                        is_manager => is_manager,
                    },
                },
            ),
    )
}

/// a manager django's `Model` reads off the model's `_meta`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize)]
enum MetaManager {
    /// `_default_manager`, `Options.default_manager`
    Default,
    /// `_base_manager`, `Options.base_manager`
    Base,
}

impl MetaManager {
    fn of_attribute(name: &str) -> Option<Self> {
        match name {
            "_default_manager" => Some(Self::Default),
            "_base_manager" => Some(Self::Base),
            _ => None,
        }
    }

    const fn option(self) -> &'static str {
        match self {
            Self::Default => "default_manager_name",
            Self::Base => "base_manager_name",
        }
    }
}

/// a manager name a `Meta` option gives
enum MetaManagerName {
    Unset,
    Set(Name),
}

/// the manager name `option` of `model`'s `Meta` gives, `None` where it can't be told
fn meta_manager_name<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    option: &str,
) -> Option<MetaManagerName> {
    match meta_option(db, model, option) {
        MetaOption::Unset => Some(MetaManagerName::Unset),
        MetaOption::Set(value) if value.is_none(db) => Some(MetaManagerName::Unset),
        MetaOption::Set(value) => Some(MetaManagerName::Set(Name::new(
            value.as_string_literal()?.value(db),
        ))),
        MetaOption::Unreadable => None,
    }
}

/// the name of the manager of `model`, a class of the creation readings, that its `_meta`
/// gives as `which`, by the attribute of the model holding it. `None` where it can't be told,
/// and for `_base_manager` without a `base_manager_name`, which is a plain `Manager` django
/// makes for the model
///
/// a name the model's `Meta` gives, or else the first parent's that its `_meta` has, names it:
/// for the default manager, the first parent's only for a model with no managers of its own.
/// the default manager is otherwise the first of the managers the models of the mro add, nearest
/// first, and each model's in the order django made them, which `Options.managers` sorts by
#[salsa::tracked(returns(clone), heap_size=ruff_memory_usage::heap_size)]
fn meta_manager_attribute<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    which: MetaManager,
) -> Option<Name> {
    let _reading = ReadingGuard::enter(db, model.program_file(db).program(db));
    if !model_registration(db, model)? {
        return None;
    }
    // the models of the mro, each with whether it's `model` itself
    let mut models = Vec::new();
    for class in std::iter::once(Some(model)).chain(mro_after(db, model)) {
        let class = class?;
        if class.is_known(db, KnownClass::DjangoModel) {
            continue;
        }
        match model_base_makes(db, class)? {
            false => continue,
            true if knows(db, model, class) => models.push(class),
            true => return None,
        }
    }
    let mut name = meta_manager_name(db, model, which.option())?;
    let own_managers = local_managers(db, model, model)?;
    if matches!(name, MetaManagerName::Unset)
        && (which == MetaManager::Base || own_managers.is_empty())
        && let Some(parent) = models.get(1)
    {
        name = meta_manager_name(db, *parent, which.option())?;
    }
    match (name, which) {
        (MetaManagerName::Set(name), _) => Some(name),
        (MetaManagerName::Unset, MetaManager::Base) => None,
        (MetaManagerName::Unset, MetaManager::Default) => {
            for class in models {
                let managers = local_managers(db, model, class)?;
                if let Some(first) = managers.into_iter().next() {
                    return Some(first);
                }
                if adds_default_manager(db, class)? {
                    return Some(Name::new_static("objects"));
                }
            }
            None
        }
    }
}

/// the managers the body of `class` binds, which `ModelBase` adds to the managers of the model it
/// makes, in the order django made them. `None` where that can't be told: a binding may be a
/// manager, or one that isn't made by the statement binding it is among several, so its place in
/// the order isn't known. the bindings are read as the statement making `model` reads them
fn local_managers<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<Vec<Name>> {
    let env = &creation_env(db, model);
    let scope = class.body_scope(db);
    let table = place_table(db, scope);
    let reading = ArgumentReading::of_model(db, model);
    let mut managers = Vec::new();
    let mut ordered = true;
    for (symbol, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
        let definitions: Vec<_> = bindings
            .clone()
            .filter_map(|binding| match binding.binding {
                DefinitionState::Defined(definition) => Some(definition),
                _ => None,
            })
            .collect();
        let defined = match place_from_bindings(db, env, bindings).place {
            Place::Undefined => continue,
            Place::Defined(defined) => defined,
        };
        match is_manager(db, env, defined.ty)? {
            false => continue,
            true if !defined.is_definitely_defined() => return None,
            true => {}
        }
        let [definition] = definitions[..] else {
            return None;
        };
        ordered &= makes_manager(db, reading, definition);
        let module = parsed_module(db, definition.python_file(db)).load(db);
        managers.push((
            definition.full_range(db, &module).range().start(),
            table.symbol(symbol).name().clone(),
        ));
    }
    if managers.len() > 1 && !ordered {
        return None;
    }
    managers.sort_by_key(|(start, _)| *start);
    Some(managers.into_iter().map(|(_, name)| name).collect())
}

/// whether the value `definition` binds is a manager the statement makes: a call of a manager
/// class, or of django's `QuerySet.as_manager`
fn makes_manager<'db>(
    db: &'db dyn Db,
    reading: ArgumentReading,
    definition: Definition<'db>,
) -> bool {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => Some(assignment.value(&module)),
        DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module),
        _ => None,
    };
    let Some(call) = value.and_then(ast::Expr::as_call_expr) else {
        return false;
    };
    match reading.expression_type(db, definition, &call.func) {
        Type::ClassLiteral(_) | Type::GenericAlias(_) => true,
        Type::BoundMethod(bound) => {
            bound
                .function(db)
                .is_some_and(|function| function.name(db) == "as_manager")
                && class_object(db, bound.self_instance(db)).is_some_and(|receiver| {
                    first_declarer(db, receiver, "as_manager").is_some_and(|declarer| {
                        is_class_named(db, declarer, "django.db.models.query", "QuerySet")
                    })
                })
        }
        _ => false,
    }
}

/// what `_default_manager` or `_base_manager` read off `ty`, a model class, gives: django's
/// `ModelBase` declares each as a property giving the manager the model's `_meta` holds, which is
/// read here as the attribute of the model naming it
///
/// `None` where which manager that is can't be told, where the attribute isn't a manager, for a
/// plain `Manager` django makes, which the declaration already gives, and for `type[M]`, which
/// may be a model of another manager
pub(in crate::types) fn model_meta_manager<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    name: &str,
) -> Option<Type<'db>> {
    let which = MetaManager::of_attribute(name)?;
    let Type::ClassLiteral(ClassLiteral::Static(class)) = ty else {
        return None;
    };
    if !is_model(db, class) || class.is_known(db, KnownClass::DjangoModel) {
        return None;
    }
    let declarer = first_declarer(db, class_object(db, class.metaclass(db))?, name)?;
    if !is_class_named(db, declarer, "django.db.models.base", "ModelBase") {
        return None;
    }
    let manager = meta_manager_attribute(db, known(db, env, class)?.twin, which)?;
    let manager = ty
        .member(db, env, &manager)
        .place
        .ignore_possibly_undefined()?;
    (is_manager(db, env, manager) == Some(true)).then_some(manager)
}

/// whether `ty` is an instance of a manager class, `None` when it may be
fn is_manager<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> Option<bool> {
    match ty {
        Type::Dynamic(_) | Type::Divergent(_) => None,
        Type::Union(union) => {
            let answers: Vec<_> = union
                .elements(db)
                .iter()
                .map(|element| is_manager(db, env, *element))
                .collect();
            if answers.iter().all(|answer| *answer == Some(false)) {
                Some(false)
            } else if answers.iter().all(|answer| *answer == Some(true)) {
                Some(true)
            } else {
                None
            }
        }
        _ => {
            let Some(class) = nominal_class(db, env, ty) else {
                return Some(false);
            };
            is_manager_class(db, class)
        }
    }
}

/// whether `class` is a manager class, `None` when it may be
fn is_manager_class(db: &dyn Db, class: ClassType<'_>) -> Option<bool> {
    let mut may_be = false;
    for base in class.iter_mro(db) {
        let base = match base {
            ClassBase::Class(base) => base,
            ClassBase::Any | ClassBase::Dynamic(_) => {
                may_be = true;
                continue;
            }
            _ => continue,
        };
        // django's `Manager` derives from a class `BaseManager.from_queryset` builds, so
        // `BaseManager` may not show in the mro of a class deriving from it
        if base.is_known(db, KnownClass::DjangoManager)
            || is_class_named(db, base, "django.db.models.manager", "BaseManager")
        {
            return Some(true);
        }
    }
    if may_be { None } else { Some(false) }
}

/// whether `class` is the class declared as `name` in the module `module`
fn is_class_named(db: &dyn Db, class: ClassType<'_>, module: &str, name: &str) -> bool {
    class
        .class_literal(db)
        .as_static()
        .is_some_and(|literal| is_literal_named(db, literal, module, name))
}

/// whether `literal` is the class declared as `name` in the module `module`
fn is_literal_named(
    db: &dyn Db,
    literal: StaticClassLiteral<'_>,
    module: &str,
    name: &str,
) -> bool {
    literal.name(db) == name
        && file_to_module(db, literal.program_file(db).resolver_file(db))
            .is_some_and(|literal_module| literal_module.name(db) == module)
}

// ---------------------------------------------------------------------------
// querysets and managers generic over their model
//
// django-stubs' mypy plugin reads a `QuerySet` or manager subclass whose header writes its
// generic queryset or manager base without type arguments as generic over that base's type
// parameters (`reparameterize_any_queryset_hook`, `reparameterize_any_manager_hook`):
//
//     class PlainQuerySet(models.QuerySet): ...
//
// is read as `class PlainQuerySet(models.QuerySet[_Model, _Row])`, so a manager of `Box` hands out
// `PlainQuerySet[Box, Box]`. a class that is generic otherwise, through its own type parameters or
// through another base, is left as written
// ---------------------------------------------------------------------------

/// the position of the base `class`'s header writes without type arguments that django-stubs'
/// mypy plugin reads as subscripted with the base's own type parameters, and that subscript, its
/// type parameters bound by `class`. `bases` are the bases the header writes, as they are
/// inherited
///
/// the base is the first that is a manager class, where one is, and otherwise the first that is a
/// queryset class. `None` where that base is written with type arguments or isn't generic, and
/// where `class` is generic otherwise
pub(in crate::types) fn implicitly_generic_base<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    bases: &[Type<'db>],
) -> Option<(usize, Type<'db>)> {
    // most classes write no generic class without type arguments, so this is asked first
    if !bases.iter().any(
        |base| matches!(base, Type::ClassLiteral(literal) if literal.generic_context(db).is_some()),
    ) {
        return None;
    }
    if class.has_pep_695_type_params(db)
        || bases.iter().any(|base| {
            matches!(
                base,
                Type::KnownInstance(
                    KnownInstanceType::SubscriptedGeneric(_)
                        | KnownInstanceType::SubscriptedProtocol(_)
                )
            )
        })
        || GenericContext::from_base_classes(
            db,
            class.definition(db),
            bases
                .iter()
                .copied()
                .filter(|base| matches!(base, Type::GenericAlias(_))),
        )
        .is_some()
    {
        return None;
    }
    let base_class = |base: Type<'db>| match base {
        Type::ClassLiteral(literal) => Some(literal.default_specialization(db)),
        Type::GenericAlias(alias) => Some(ClassType::Generic(alias)),
        _ => None,
    };
    let is_manager = |base: Type<'db>| {
        base_class(base).is_some_and(|class| is_manager_class(db, class) == Some(true))
    };
    let is_queryset = |base: Type<'db>| {
        base_class(base).is_some_and(|class| {
            class
                .iter_mro(db)
                .filter_map(ClassBase::into_class)
                .any(|base| base.is_known(db, KnownClass::DjangoQuerySet))
        })
    };
    let index = match bases.iter().position(|base| is_manager(*base)) {
        Some(index) => index,
        None => bases.iter().position(|base| is_queryset(*base))?,
    };
    let Type::ClassLiteral(parent) = bases[index] else {
        return None;
    };
    let generic_context = parent.generic_context(db)?;
    // only a legacy type variable is found as `class`'s own once it is bound by `class`
    let definition = class.definition(db);
    let parameters = generic_context
        .variables(db)
        .map(|variable| {
            matches!(variable.kind(db), TypeVarKind::LegacyTypeVar)
                .then(|| Type::TypeVar(variable.typevar(db).with_binding_context(db, definition)))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((
        index,
        Type::from(parent.apply_specialization(db, |generic_context| {
            generic_context.specialize(db, parameters)
        })),
    ))
}

// ---------------------------------------------------------------------------
// generic views, model forms and model admins over the model django reads off the class
//
// django-stubs declare django's generic views, model forms and model admins generic over the
// model they serve, and django code writes them without the argument, since django's classes take
// no subscript as the class is made. django itself reads the model off the class: a view's
// `get_queryset` returns its `queryset`, or else a queryset of its `model`, an edit view's
// `get_form_class` its `form_class`, or else the model form `modelform_factory` makes, and
// `ModelFormMetaclass` reads `Meta.model`. an admin site hands a `ModelAdmin` the model it is
// registered for as it makes an instance of it, one for each model, so its model is the models
// the registrations that run as django is set up name it for
//
//     class PostDetail(DetailView):
//         model = Post
//
// is read as `class PostDetail(DetailView[Post])`. where what django reads can't be told, or a
// `get_queryset` or `get_form_class` of the class's own replaces django's, the base is left as
// written
// ---------------------------------------------------------------------------

/// how django reads the type argument of one of the classes a view, a form or an admin derives
/// from
#[derive(Clone, Copy)]
enum ModelReading {
    /// `SingleObjectMixin.get_queryset` and `MultipleObjectMixin.get_queryset`: `queryset` where
    /// it isn't `None`, or else `model`
    Queryset,
    /// `ModelFormMetaclass`: `model` of the class's `Meta`
    FormMeta,
    /// `AdminSite.register`: the models instances of a `ModelAdmin` are made for, each instance
    /// for one of them
    Registration,
    /// `FormMixin.get_form_class`: `form_class`, and where that is unset in a `ModelFormMixin`,
    /// the form `modelform_factory` makes of the model the view reads
    FormClass,
}

/// the classes django reads a type argument of through, by where they are declared, each generic
/// over that one argument
const MODEL_READERS: [(&str, &str, ModelReading); 5] = [
    (
        "django.views.generic.detail",
        "SingleObjectMixin",
        ModelReading::Queryset,
    ),
    (
        "django.views.generic.list",
        "MultipleObjectMixin",
        ModelReading::Queryset,
    ),
    (
        "django.forms.models",
        "BaseModelForm",
        ModelReading::FormMeta,
    ),
    (
        "django.views.generic.edit",
        "FormMixin",
        ModelReading::FormClass,
    ),
    (
        "django.contrib.admin.options",
        "ModelAdmin",
        ModelReading::Registration,
    ),
];

/// the view class whose `get_form_class` makes a model form where no form class is given
const MODEL_FORM_MIXIN: (&str, &str) = ("django.views.generic.edit", "ModelFormMixin");

/// the class the form `modelform_factory` makes derives from
const MODEL_FORM: (&str, &str) = ("django.forms.models", "ModelForm");

/// each base `class`'s header writes without type arguments that django reads its type arguments
/// for, with its position and the base subscripted with what django reads off `class`. `bases`
/// are the bases the header writes, as they are inherited
pub(in crate::types) fn bases_of_read_model<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    bases: &[Type<'db>],
) -> Vec<(usize, Type<'db>)> {
    // most classes write no generic class without type arguments, so this is asked first
    if !bases.iter().any(
        |base| matches!(base, Type::ClassLiteral(literal) if literal.generic_context(db).is_some()),
    ) {
        return Vec::new();
    }
    let env = &ProgramEnvironment::from_file(class.program_file(db));
    let mut solved = Vec::new();
    for (index, base) in bases.iter().enumerate() {
        let Type::ClassLiteral(ClassLiteral::Static(literal)) = *base else {
            continue;
        };
        let Some(generic_context) = literal.generic_context(db) else {
            continue;
        };
        let reading = Reading {
            db,
            env,
            class,
            bases: &bases[..=index],
            declaring: literal.identity_specialization(db),
        };
        let overrides: Vec<Override<'db>> = reading
            .declaring
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .filter_map(|ancestor| {
                let (_, _, how) = MODEL_READERS
                    .iter()
                    .find(|(module, name, _)| is_class_named(db, ancestor, module, name))?;
                let argument = reading.argument(*how)?;
                let read = ancestor
                    .class_literal(db)
                    .as_static()?
                    .apply_specialization(db, |generic_context| {
                        generic_context.specialize(db, vec![argument])
                    });
                Some(Override {
                    declared: Type::instance(db, env, ancestor),
                    written: Type::instance(db, env, read),
                    fit: TypeVarVariance::Invariant,
                })
            })
            .collect();
        if let Some(specialization) =
            solved_specialization(db, env, class, generic_context, &overrides)
        {
            solved.push((
                index,
                Type::from(literal.apply_specialization(db, |_| specialization)),
            ));
        }
    }
    solved
}

/// what django reads off a class through one base its header writes without type arguments
struct Reading<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    /// the bases the header writes up to the one read through, which are looked in after the
    /// class's own body, in order, each up to the first of django's own classes it derives from
    bases: &'a [Type<'db>],
    /// the base read through, specialized by its own type parameters
    declaring: ClassType<'db>,
}

impl<'db> Reading<'_, 'db> {
    /// what django reads the way `how` says, as the instance type it is the type argument of,
    /// where it reads one class
    fn argument(&self, how: ModelReading) -> Option<Type<'db>> {
        let (db, env) = (self.db, self.env);
        let class = match how {
            ModelReading::FormClass => self.form_class()?,
            ModelReading::Registration => return self.registered_models(),
            ModelReading::Queryset | ModelReading::FormMeta => {
                self.model(how)?.default_specialization(db)
            }
        };
        Some(Type::instance(db, env, class))
    }

    /// the models the registrations that run make instances of the class for, as the union of
    /// their instance types, each instance serving one of them. `None` where they can't all be
    /// told, and where none is
    fn registered_models(&self) -> Option<Type<'db>> {
        let (db, env) = (self.db, self.env);
        // the registrations are read from what the modules django imports mean, which a creation
        // reading never reaches
        if env.program(db).creation(db).is_some() {
            return None;
        }
        let settings = db.django_settings_file()?;
        let program_file = self.class.program_file(db);
        let file = program_file.file(db);
        let models = admin_instances(db, settings).models_of(file, self.class.focus_range(db))?;
        if models.is_empty() {
            return None;
        }
        let importing = ImportingFile::File(file, program_file.resolver_environment(db));
        let models = models
            .iter()
            .map(|model| {
                let class =
                    original_class_type(db, model.definition(db, importing)?)?.as_static()?;
                is_model(db, class)
                    .then(|| Type::instance(db, env, class.default_specialization(db)))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(UnionType::from_elements(db, env, models))
    }

    /// the model django reads the way `how` says, where it reads one model class
    fn model(&self, how: ModelReading) -> Option<StaticClassLiteral<'db>> {
        let (db, env) = (self.db, self.env);
        match how {
            ModelReading::Queryset => {
                // a `get_queryset` of the project's own returns whatever it likes
                if self.read("get_queryset").ok()?.is_some() {
                    return None;
                }
                let model = self.read("model").ok()?.filter(|model| !model.is_none(db));
                match self
                    .read("queryset")
                    .ok()?
                    .filter(|queryset| !queryset.is_none(db))
                {
                    Some(queryset) => {
                        let read = queryset_or_manager_model(db, env, queryset)?;
                        // `model` is declared as a class of the queryset's model, so one naming
                        // another model leaves the base as written
                        match model {
                            Some(model) => (model_class(db, model)? == read).then_some(read),
                            None => Some(read),
                        }
                    }
                    None => model_class(db, model?),
                }
            }
            ModelReading::FormMeta => {
                let Type::ClassLiteral(meta) = self.read("Meta").ok()?? else {
                    return None;
                };
                let model = Type::ClassLiteral(meta)
                    .member(db, env, "model")
                    .place
                    .ignore_possibly_undefined()?;
                model_class(db, model)
            }
            ModelReading::FormClass | ModelReading::Registration => None,
        }
    }

    /// the form class `FormMixin.get_form_class` returns: `form_class`, or where that is unset in
    /// a `ModelFormMixin`, a `ModelForm` of the model the view reads
    fn form_class(&self) -> Option<ClassType<'db>> {
        let db = self.db;
        // a `get_form_class` of the project's own returns whatever it likes
        if self.read("get_form_class").ok()?.is_some() {
            return None;
        }
        match self
            .read("form_class")
            .ok()?
            .filter(|form| !form.is_none(db))
        {
            Some(Type::ClassLiteral(ClassLiteral::Static(form)))
                if form.generic_context(db).is_none() =>
            {
                Some(form.default_specialization(db))
            }
            Some(_) => None,
            None => {
                let makes_model_form = self
                    .declaring
                    .iter_mro(db)
                    .filter_map(ClassBase::into_class)
                    .any(|ancestor| {
                        is_class_named(db, ancestor, MODEL_FORM_MIXIN.0, MODEL_FORM_MIXIN.1)
                    });
                if !makes_model_form {
                    return None;
                }
                let model = self.model(ModelReading::Queryset)?;
                let model = Type::instance(db, self.env, model.default_specialization(db));
                Some(
                    self.model_form()?
                        .apply_specialization(db, |generic_context| {
                            generic_context.specialize(db, vec![model])
                        }),
                )
            }
        }
    }

    /// django's `ModelForm`, as the module declaring the class finds it
    fn model_form(&self) -> Option<StaticClassLiteral<'db>> {
        let db = self.db;
        let program_file = self.class.program_file(db);
        let module = resolve_module(
            db,
            program_file.as_importing_file(db),
            &ModuleName::new(MODEL_FORM.0)?,
        )?
        .file(db)?;
        let globals = ProgramFile::new(db, module, program_file.program(db));
        match imported_symbol(
            db,
            self.env,
            ModuleGlobals::File(globals),
            MODEL_FORM.1,
            None,
        )
        .place
        .ignore_possibly_undefined()?
        {
            Type::ClassLiteral(ClassLiteral::Static(form)) => Some(form),
            _ => None,
        }
    }

    fn read(&self, name: &str) -> Result<Option<Type<'db>>, Unreadable> {
        read_attribute(self.db, self.env, self.class, self.bases, name)
    }
}

/// the model class `ty` is, where it is one written out
fn model_class<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<StaticClassLiteral<'db>> {
    match ty {
        Type::ClassLiteral(ClassLiteral::Static(model))
            if model.generic_context(db).is_none() && is_model(db, model) =>
        {
            Some(model)
        }
        _ => None,
    }
}

/// a binding of a name django reads that can't be read: one that may not run, bindings that
/// disagree, or a base whose mro isn't known
struct Unreadable;

/// the value django reads as `getattr(cls, name)`: `class`'s own binding of `name`, or else the
/// first of `bases`, in order, whose mro binds it before reaching one of django's own classes,
/// which declare what django reads without a value of the project's. `None` where nothing before
/// django's classes binds `name`
fn read_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    bases: &[Type<'db>],
    name: &str,
) -> Result<Option<Type<'db>>, Unreadable> {
    if let Some(bound) = own_binding(db, env, class, name)? {
        return Ok(Some(bound));
    }
    for base in bases {
        let base = match base {
            Type::ClassLiteral(literal) => literal.default_specialization(db),
            Type::GenericAlias(alias) => ClassType::Generic(*alias),
            _ => return Err(Unreadable),
        };
        for ancestor in base.iter_mro(db) {
            let ClassBase::Class(ancestor) = ancestor else {
                // `typing.Generic` and `Protocol` bind nothing django reads
                if matches!(ancestor, ClassBase::Generic | ClassBase::Protocol) {
                    continue;
                }
                return Err(Unreadable);
            };
            let Some(literal) = ancestor.class_literal(db).as_static() else {
                return Err(Unreadable);
            };
            let is_djangos = file_to_module(db, literal.program_file(db).resolver_file(db))
                .is_some_and(|module| module.name(db).as_str().starts_with("django."));
            if is_djangos || literal.is_known(db, KnownClass::Object) {
                break;
            }
            if let Some(bound) = own_binding(db, env, literal, name)? {
                return Ok(Some(bound));
            }
        }
    }
    Ok(None)
}

/// what `class`'s own body binds `name` to once it has run, `None` where it doesn't bind it
fn own_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Result<Option<Type<'db>>, Unreadable> {
    let body_scope = class.body_scope(db);
    let Some(symbol) = place_table(db, body_scope).symbol_id(name) else {
        return Ok(None);
    };
    let use_def = use_def_map(db, body_scope);
    let mut bound = None;
    let mut unbound = false;
    for binding in use_def.end_of_scope_symbol_bindings(symbol) {
        let DefinitionState::Defined(definition) = binding.binding else {
            unbound = true;
            continue;
        };
        let candidate = binding_type_in(db, env, definition);
        if bound.is_some_and(|bound| bound != candidate) {
            return Err(Unreadable);
        }
        bound = Some(candidate);
    }
    match bound {
        Some(_) if unbound => Err(Unreadable),
        bound => Ok(bound),
    }
}

// ---------------------------------------------------------------------------
// managers made from a queryset
//
// `BaseManager.from_queryset(Q)` makes a manager class with `type(name, (cls,), namespace)`: the
// manager class it is called on is the base, and the namespace holds `_queryset_class = Q` and a
// method for each function of `Q` the base lacks that is public or marked `queryset_only = False`,
// and not marked `queryset_only = True`. each of those methods calls the method of its name on
// `self.get_queryset()`, and `get_queryset()` returns an instance of `_queryset_class`.
// `QuerySet.as_manager()` returns an instance of `Manager.from_queryset(Q)`, and django's `Manager`
// is itself `BaseManager.from_queryset(QuerySet)`
//
// the stubs declare `from_queryset` as returning `type[Self]` and `as_manager` as returning
// `Manager[M]`, which loses `Q`. such a call is read here as making the class django makes, a
// dynamic class with the namespace django builds
// ---------------------------------------------------------------------------

/// the class a call of django's `BaseManager.from_queryset` makes, and whether the call returns an
/// instance of it, as `QuerySet.as_manager` does
pub(in crate::types) struct QuerysetManager<'db> {
    pub(in crate::types) name: Name,
    pub(in crate::types) base: ClassType<'db>,
    pub(in crate::types) namespace: Box<[(Name, Type<'db>)]>,
    /// the type parameters of the class, those of the manager class it derives from, where that
    /// is generic and the call doesn't write its type arguments
    pub(in crate::types) generic_context: Option<GenericContext<'db>>,
    pub(in crate::types) returns: QuerysetManagerReturns<'db>,
}

/// what a call of `from_queryset` or `as_manager` returns
pub(in crate::types) enum QuerysetManagerReturns<'db> {
    /// the class made, as `from_queryset` does
    Class,
    /// an instance of the class made, as `as_manager` does: of the class specialized by the
    /// specialization given, where the class is generic
    Instance(Option<Specialization<'db>>),
}

/// the manager class a call of `callable` makes, where `callable` is django's `from_queryset` or
/// `as_manager` called on a class the call names: `None` for any other call, and where the
/// queryset class or what it gives the manager can't be told
///
/// a manager class `from_queryset` already made is not made from another queryset here
pub(in crate::types) fn queryset_manager<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callable: Type<'db>,
    arguments: &ast::Arguments,
    argument_type: impl Fn(&ast::Expr) -> Option<Type<'db>>,
    return_ty: Type<'db>,
) -> Option<QuerysetManager<'db>> {
    let Type::BoundMethod(bound) = callable else {
        return None;
    };
    let function = bound.function(db)?;
    let method = function.name(db).as_str();
    if !matches!(method, "from_queryset" | "as_manager") {
        return None;
    }
    // `cls.from_queryset(…)` in a classmethod may be called on any subclass of `cls`
    let receiver_type = bound.self_instance(db);
    let receiver = class_object(db, receiver_type)?;
    if arguments.args.iter().any(ast::Expr::is_starred_expr)
        || arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
    {
        return None;
    }
    let (name, base, queryset_type, generic, returns_instance) = match method {
        "from_queryset" => {
            if !first_declarer(db, receiver, "from_queryset").is_some_and(|declarer| {
                is_class_named(db, declarer, "django.db.models.manager", "BaseManager")
            }) || arguments.len() > 2
            {
                return None;
            }
            let queryset_type = argument_type(arguments.find_argument_value("queryset_class", 0)?)?;
            let queryset = class_object(db, queryset_type)?;
            let Type::SubclassOf(made) = return_ty else {
                return None;
            };
            let base = made.subclass_of().into_class(db, env)?;
            let name = match arguments.find_argument_value("class_name", 1) {
                None => default_manager_name(db, base, queryset),
                Some(class_name) => match argument_type(class_name)? {
                    ty if ty.is_none(db) => default_manager_name(db, base, queryset),
                    ty => ty.as_string_literal().map_or_else(
                        || Name::new_static("<unknown>"),
                        |literal| Name::new(literal.value(db)),
                    ),
                },
            };
            // a receiver written with type arguments makes a class of the manager it names
            let generic = matches!(receiver_type, Type::ClassLiteral(_));
            (name, base, queryset_type, generic, false)
        }
        "as_manager" => {
            if !first_declarer(db, receiver, "as_manager").is_some_and(|declarer| {
                is_class_named(db, declarer, "django.db.models.query", "QuerySet")
            }) || !arguments.is_empty()
            {
                return None;
            }
            let base = nominal_class(db, env, return_ty)?;
            (
                default_manager_name(db, base, receiver),
                base,
                receiver_type,
                true,
                true,
            )
        }
        _ => return None,
    };
    let queryset = class_object(db, queryset_type)?;
    if !queryset
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .any(|class| class.is_known(db, KnownClass::DjangoQuerySet))
        || base
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .any(|class| matches!(class.class_literal(db), ClassLiteral::Dynamic(_)))
    {
        return None;
    }
    // django-stubs' mypy plugin makes the class generic over the type parameters of the manager
    // class it derives from, and derives it from that class subscripted with them
    let generic_context = base
        .class_literal(db)
        .generic_context(db)
        .filter(|_| generic);
    let (base, specialization) = match (generic_context, base) {
        (Some(_), ClassType::Generic(alias)) => (
            alias.origin(db).identity_specialization(db),
            Some(alias.specialization(db)),
        ),
        _ => (base, None),
    };
    // a queryset class written with type arguments is of the model they name
    let queryset = match queryset_type {
        Type::ClassLiteral(literal) => queryset_of_manager_model(db, base, literal),
        _ => queryset,
    };
    Some(QuerysetManager {
        name,
        base,
        namespace: from_queryset_namespace(db, env, base, queryset)?,
        generic_context: generic_context.filter(|_| specialization.is_some()),
        returns: if returns_instance {
            QuerysetManagerReturns::Instance(specialization)
        } else {
            QuerysetManagerReturns::Class
        },
    })
}

/// the queryset class `queryset` as the manager class `manager` gives it out: django's
/// `get_queryset()` makes it with `model=self.model`, so the type parameter `queryset` gives the
/// model of `QuerySet` is the type `manager` gives the model of `BaseManager`, and every other one
/// takes its default
fn queryset_of_manager_model<'db>(
    db: &'db dyn Db,
    manager: ClassType<'db>,
    queryset: ClassLiteral<'db>,
) -> ClassType<'db> {
    let first_argument_of = |class: ClassType<'db>, base: &dyn Fn(ClassType<'db>) -> bool| {
        let Some(ClassType::Generic(alias)) = class
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .find(|ancestor| base(*ancestor))
        else {
            return None;
        };
        alias.specialization(db).types(db).first().copied()
    };
    let model = first_argument_of(manager, &|ancestor| {
        is_class_named(db, ancestor, "django.db.models.manager", "BaseManager")
    });
    let parameter = first_argument_of(queryset.identity_specialization(db), &|ancestor| {
        ancestor.is_known(db, KnownClass::DjangoQuerySet)
    });
    let (Some(generic_context), Some(model), Some(Type::TypeVar(parameter))) =
        (queryset.generic_context(db), model, parameter)
    else {
        return queryset.default_specialization(db);
    };
    queryset.apply_specialization(db, |_| {
        generic_context.specialize_partial(
            db,
            generic_context
                .variables(db)
                .map(|variable| (variable == parameter).then_some(model))
                .collect::<Vec<_>>(),
        )
    })
}

/// the class a type of a class object is
fn class_object<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<ClassType<'db>> {
    match ty {
        Type::ClassLiteral(class) => Some(class.default_specialization(db)),
        Type::GenericAlias(alias) => Some(ClassType::Generic(alias)),
        _ => None,
    }
}

/// the name `from_queryset` gives the class it makes without a `class_name`
fn default_manager_name(db: &dyn Db, manager: ClassType<'_>, queryset: ClassType<'_>) -> Name {
    Name::new(format!("{}From{}", manager.name(db), queryset.name(db)))
}

/// the first class in the mro of `class` whose body binds or declares `name`
fn first_declarer<'db>(
    db: &'db dyn Db,
    class: ClassType<'db>,
    name: &str,
) -> Option<ClassType<'db>> {
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find(|candidate| {
            candidate
                .class_literal(db)
                .as_static()
                .is_some_and(|literal| body_has(db, literal.body_scope(db), name))
        })
}

fn body_has(db: &dyn Db, body: ScopeId<'_>, name: &str) -> bool {
    let table = place_table(db, body);
    table.symbol_id(name).is_some_and(|symbol| {
        let symbol = table.symbol(symbol);
        symbol.is_bound() || symbol.is_declared()
    })
}

/// the namespace `from_queryset` gives the class it makes on `manager` from `queryset`
///
/// besides what django puts in it, it gives the methods each call `get_queryset()` that the class
/// would otherwise read from `manager`: those `BaseManager.from_queryset(QuerySet)` made, which
/// the stubs declare in the body of `Manager`, and `BaseManager`'s own `get_queryset()` and
/// `all()`. on the class made, each returns what the method of `queryset` returns
fn from_queryset_namespace<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    manager: ClassType<'db>,
    queryset: ClassType<'db>,
) -> Option<Box<[(Name, Type<'db>)]>> {
    let queryset_instance = Type::instance(db, env, queryset);
    let mut namespace = vec![(Name::new_static("_queryset_class"), Type::from(queryset))];
    namespace.extend(queryset_methods(
        db,
        env,
        manager,
        queryset,
        queryset_instance,
    )?);

    let get_queryset = Type::function_like_callable(
        db,
        Signature::new(
            Parameters::standard([Parameter::positional_only(Some(Name::new_static("self")))]),
            queryset_instance,
        ),
    );
    let mut seen = FxHashSet::default();
    for class in manager.iter_mro(db).filter_map(ClassBase::into_class) {
        let literal = class.class_literal(db).as_static()?;
        let body = literal.body_scope(db);
        let in_stub = body.file(db).is_stub(db);
        let made_by_from_queryset = in_stub && class.is_known(db, KnownClass::DjangoManager);
        let base_manager =
            in_stub && is_class_named(db, class, "django.db.models.manager", "BaseManager");
        for symbol in place_table(db, body).symbols() {
            let name = symbol.name();
            if !(symbol.is_bound() || symbol.is_declared()) || !seen.insert(name.clone()) {
                continue;
            }
            let method = if made_by_from_queryset {
                queryset_attribute(db, env, queryset_instance, name)
            } else if base_manager && matches!(name.as_str(), "get_queryset" | "all") {
                Some(get_queryset)
            } else {
                None
            };
            if let Some(method) = method {
                namespace.push((name.clone(), method));
            }
        }
        if made_by_from_queryset && let Some(methods) = stub_manager_queryset_methods(db, literal) {
            for (name, _) in methods {
                if seen.insert(name.clone()) {
                    namespace.push((
                        name.clone(),
                        queryset_attribute(db, env, queryset_instance, name)?,
                    ));
                }
            }
        }
    }
    Some(namespace.into_boxed_slice())
}

/// whether `class` is the class `from_queryset` or `as_manager` makes: its one base and its
/// `_queryset_class` give it exactly the namespace [`from_queryset_namespace`] gives
fn made_by_from_queryset<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: DynamicClassLiteral<'db>,
) -> bool {
    let [base] = class.explicit_bases(db) else {
        return false;
    };
    let Some(base) = base.to_class_type(db) else {
        return false;
    };
    let Some(queryset) = class
        .members(db)
        .iter()
        .find_map(|(name, ty)| (name == "_queryset_class").then_some(*ty))
        .and_then(|queryset| class_object(db, queryset))
    else {
        return false;
    };
    from_queryset_namespace(db, env, base, queryset)
        .is_some_and(|namespace| *namespace == *class.members(db))
}

/// the methods django's `_get_queryset_methods` copies from `queryset` onto a manager class
/// deriving from `manager`: the functions `inspect.getmembers` finds on the queryset class that
/// the manager class lacks. each calls the method of `receiver`, what the manager's
/// `get_queryset()` returns
fn queryset_methods<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    manager: ClassType<'db>,
    queryset: ClassType<'db>,
    receiver: Type<'db>,
) -> Option<Vec<(Name, Type<'db>)>> {
    let queryset_object = Type::from(queryset);
    let manager_object = Type::from(manager);
    let mut methods = Vec::new();
    let mut seen = FxHashSet::default();
    for class in queryset.iter_mro(db).filter_map(ClassBase::into_class) {
        let literal = class.class_literal(db).as_static()?;
        let body = literal.body_scope(db);
        for symbol in place_table(db, body).symbols() {
            let name = symbol.name();
            if !(symbol.is_bound() || symbol.is_declared()) || !seen.insert(name.clone()) {
                continue;
            }
            // only a name the manager class lacks is copied, and only a function: not a
            // classmethod, a property or any other attribute
            if !manager_object.member(db, env, name).place.is_undefined()
                || !matches!(
                    queryset_object
                        .member(db, env, name)
                        .place
                        .ignore_possibly_undefined(),
                    Some(Type::FunctionLiteral(_))
                )
            {
                continue;
            }
            let copied = match (
                queryset_only_marker(db, literal, name),
                name.starts_with('_'),
            ) {
                (QuerysetOnly::Set(queryset_only), _) => !queryset_only,
                (QuerysetOnly::Unset, private) => !private,
                (QuerysetOnly::Unknown, true) => false,
                (QuerysetOnly::Unknown, false) => return None,
            };
            if copied {
                methods.push((name.clone(), queryset_attribute(db, env, receiver, name)?));
            }
        }
    }

    Some(methods)
}

/// the methods django's `Manager` gets from `BaseManager.from_queryset(QuerySet)` that the stubs
/// leave out of its body, `QuerySet.fetch_mode()` among them, as a project's `from_queryset()`
/// class gets them (see [`queryset_methods`]). each calls the method of what `get_queryset()`
/// returns
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(in crate::types) fn stub_manager_queryset_methods<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<Box<[(Name, Type<'db>)]>> {
    let body = class.body_scope(db);
    if class.known(db) != Some(KnownClass::DjangoManager) || !body.file(db).is_stub(db) {
        return None;
    }
    let env = &ProgramEnvironment::from_file(class.program_file(db));
    let manager = class.identity_specialization(db);
    let base_manager = manager
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find(|ancestor| {
            is_class_named(db, *ancestor, "django.db.models.manager", "BaseManager")
        })?;
    let queryset = KnownClass::DjangoQuerySet
        .to_class_literal(db, env)
        .as_class_literal()?;
    let queryset = queryset_of_manager_model(db, manager, queryset);
    // read off `BaseManager`, as a lookup on `Manager` would come back here
    let receiver = manager_queryset(db, env, Type::instance(db, env, base_manager))?;
    Some(
        queryset_methods(db, env, base_manager, queryset, receiver)?
            .into_iter()
            .filter(|(name, _)| !body_has(db, body, name))
            .collect(),
    )
}

/// the attribute `name` of a queryset instance, as a method of the manager made from it gives it:
/// it calls that attribute, so a static method is not bound to the manager
fn queryset_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    queryset_instance: Type<'db>,
    name: &str,
) -> Option<Type<'db>> {
    match queryset_instance
        .member(db, env, name)
        .place
        .ignore_possibly_undefined()?
    {
        Type::FunctionLiteral(function) => Some(Type::Callable(
            function.into_callable_type(db).into_regular(db),
        )),
        attribute => Some(attribute),
    }
}

/// what the `queryset_only` attribute django reads off a method of a queryset says
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuerysetOnly {
    /// the attribute isn't set
    Unset,
    Set(bool),
    /// whether, or to what, it is set can't be told
    Unknown,
}

/// what the `queryset_only` attribute django reads off the function `name` of `class` says
///
/// a stub can't set it, so for a class a stub declares it is read from the class the stub
/// describes in the runtime module. a private method is copied only where it is set to `False`,
/// so one whose marker can't be read is not
fn queryset_only_marker(db: &dyn Db, class: StaticClassLiteral<'_>, name: &str) -> QuerysetOnly {
    let body = class.body_scope(db);
    let body = if body.file(db).is_stub(db) {
        match runtime_class_body(db, class.definition(db)) {
            Some(runtime) => runtime,
            None => return QuerysetOnly::Unknown,
        }
    } else {
        body
    };
    let table = place_table(db, body);
    let marker = format!("{name}.queryset_only");
    let Some(place) = table
        .members_of_symbol(name)
        .find(|place| table.place(*place).to_string() == marker)
    else {
        return QuerysetOnly::Unset;
    };
    let env = ProgramEnvironment::from_scope(body);
    match place_from_bindings(db, &env, use_def_map(db, body).end_of_scope_bindings(place)).place {
        Place::Undefined => QuerysetOnly::Unset,
        Place::Defined(defined) if defined.is_definitely_defined() => defined
            .ty
            .as_bool_literal()
            .map_or(QuerysetOnly::Unknown, QuerysetOnly::Set),
        Place::Defined(_) => QuerysetOnly::Unknown,
    }
}

/// the attributes that hold a field's value: the auto `id` primary key, the
/// `pk` alias, one `<field>_id` attname per to-one relation field, the parent
/// links multi-table inheritance adds with their attnames, and a field whose
/// `name=` differs from the attribute it is assigned to, which django installs
/// under that name instead
fn synthesized_field_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known: Known<'db>,
    class: StaticClassLiteral<'db>,
    fields: &FxIndexMap<Name, Field<'db>>,
    name: &str,
) -> Option<Type<'db>> {
    if class.is_known(db, KnownClass::DjangoModel) {
        return None;
    }
    if let Some(field) = fields.get(name)
        && is_renamed_field(db, field, name)
        && !is_abstract_model(db, known.twin)
    {
        return Some(field.declared_ty);
    }
    match synthesized_value(db, env, known, class, fields, name)? {
        SynthesizedValue::Column(column) => Some(column.read),
        SynthesizedValue::KeyAlias(key) => Some(key.member(db, env, class)),
        SynthesizedValue::ParentLink(parent) => {
            Some(Type::instance(db, env, parent.default_specialization(db)))
        }
        SynthesizedValue::PossibleParentLink => Some(Type::unknown()),
    }
}

/// a name django adds to a model for a value it stores
enum SynthesizedValue<'db> {
    /// the automatic `id` or an attname: a column's value, which django keeps in the row as it
    /// was assigned (`DeferredAttribute` has no `__set__`, and `ForeignKeyDeferredAttribute`'s
    /// stores its argument), so a read after an assignment is the value assigned
    Column(ValueAttribute<'db>),
    /// `pk`, the property that reads and writes the key's column
    KeyAlias(ValueAttribute<'db>),
    /// the link to this parent, which reads as the parent's row
    ParentLink(StaticClassLiteral<'db>),
    /// a parent link django may add, or its attname
    PossibleParentLink,
}

/// what the name `name` django adds to the model `class` for a value holds: see
/// [`synthesized_field_attribute`]. an abstract model has `pk` alone, where it declares a key
fn synthesized_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known: Known<'db>,
    class: StaticClassLiteral<'db>,
    fields: &FxIndexMap<Name, Field<'db>>,
    name: &str,
) -> Option<SynthesizedValue<'db>> {
    if is_abstract_model(db, known.twin) {
        return (name == "pk" && has_declared_primary_key(db, known))
            .then(|| SynthesizedValue::KeyAlias(primary_key_attribute(db, env, class)));
    }
    match parent_link_name(db, known, name) {
        ParentLinkName::Link(parent) => return Some(SynthesizedValue::ParentLink(parent)),
        ParentLinkName::Attname(parent) => {
            return Some(SynthesizedValue::Column(primary_key_attribute(
                db, env, parent,
            )));
        }
        ParentLinkName::Possible => return Some(SynthesizedValue::PossibleParentLink),
        ParentLinkName::None => {}
    }
    let column = match name {
        "pk" => {
            return Some(SynthesizedValue::KeyAlias(primary_key_attribute(
                db, env, class,
            )));
        }
        "id" => {
            if has_explicit_primary_key(fields) {
                return None;
            }
            auto_key_attribute(db, env, class)
        }
        _ => attname_attribute(db, env, fields.get(name.strip_suffix("_id")?)?)?,
    };
    Some(SynthesizedValue::Column(column))
}

/// what assigning the attribute `name` of an instance of `class` takes, where it is a column
/// django adds to the model, the automatic `id` or an attname: such an attribute reads as the
/// column's value and is assigned whatever the column's field converts on saving
pub(in crate::types) fn column_write_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<Type<'db>> {
    if !is_model(db, class) || class.is_known(db, KnownClass::DjangoModel) {
        return None;
    }
    let fields = class.fields(db, None, CodeGeneratorKind::Django);
    if fields.contains_key(name) {
        return None;
    }
    match synthesized_value(db, env, known(db, env, class)?, class, fields, name)? {
        SynthesizedValue::Column(column) => Some(column.write),
        SynthesizedValue::KeyAlias(_)
        | SynthesizedValue::ParentLink(_)
        | SynthesizedValue::PossibleParentLink => None,
    }
}

/// the methods django adds per field: `get_<field>_display()` for a field
/// declared with `choices`, and `get_next_by_<field>()` /
/// `get_previous_by_<field>()` for a date field that isn't nullable
fn synthesized_model_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known: Known<'db>,
    class: StaticClassLiteral<'db>,
    fields: &FxIndexMap<Name, Field<'db>>,
    name: &str,
) -> Option<Type<'db>> {
    if class.is_known(db, KnownClass::DjangoModel) || is_abstract_model(db, known.twin) {
        return None;
    }
    if let Some(field_name) = name.strip_circumfix("get_", "_display")
        && fields.get(field_name).is_some_and(has_display_method)
    {
        return Some(display_method(db, env, class));
    }
    let field_name = name
        .strip_prefix("get_next_by_")
        .or_else(|| name.strip_prefix("get_previous_by_"))?;
    let field = fields.get(field_name)?;
    has_date_navigation_methods(db, env, field).then(|| date_navigation_method(db, env, class))
}

/// whether django makes one of the fields of the model `known` is about its primary key, which an
/// abstract model has only where it declares one
fn has_declared_primary_key(db: &dyn Db, known: Known<'_>) -> bool {
    matches!(primary_key(db, known.twin), PrimaryKey::Field(_))
}

/// a model's fields include one declared `primary_key=True`, which replaces
/// the auto `id`
fn has_explicit_primary_key(fields: &FxIndexMap<Name, Field<'_>>) -> bool {
    fields.values().any(|field| {
        matches!(
            &field.kind,
            FieldKind::Django {
                primary_key: true,
                ..
            }
        )
    })
}

/// `field` is known as `name` but its class body binds no attribute of that
/// name: its `name=` replaced the attribute it was assigned to
fn is_renamed_field(db: &dyn Db, field: &Field<'_>, name: &str) -> bool {
    field.first_declaration.is_some_and(|definition| {
        place_table(db, definition.scope(db))
            .symbol_id(name)
            .is_none()
    })
}

fn has_display_method(field: &Field<'_>) -> bool {
    matches!(
        &field.kind,
        FieldKind::Django {
            has_choices: true,
            ..
        }
    )
}

/// django adds `get_next_by_<field>` / `get_previous_by_<field>` for every
/// `DateField`, `DateTimeField` included, that is not `null=True`
fn has_date_navigation_methods<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field: &Field<'db>,
) -> bool {
    matches!(&field.kind, FieldKind::Django { null: false, .. })
        && instance_static_class(db, env, field.declared_ty)
            .is_some_and(|class| has_base(db, class, KnownClass::DjangoDateField))
}

/// the `() -> str` bound method django synthesizes for a choices field's
/// `get_<field>_display`
fn display_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Type<'db> {
    let self_ty = Type::instance(db, env, class.default_specialization(db));
    let signature = Signature::new(
        Parameters::standard([
            Parameter::positional_or_keyword(Name::new_static("self")).with_annotated_type(self_ty)
        ]),
        KnownClass::Str.to_instance(db, env),
    );
    Type::function_like_callable(db, signature)
}

/// the `get_next_by_<field>` / `get_previous_by_<field>` method django
/// synthesizes for a date field: `(self: Self, /, **kwargs: Any) -> Self`. the
/// keyword arguments are lookups that filter the candidates, and the instance
/// found is of the class the method is called on
fn date_navigation_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Type<'db> {
    let self_typevar = BoundTypeVarInstance::synthetic_self(
        db,
        SelfTypeVarOrigin::Class(class.into()),
        Type::instance(db, env, class.default_specialization(db)),
        BindingContext::Synthetic(env.program(db)),
    );
    let self_ty = Type::TypeVar(self_typevar);
    let generic_context = GenericContext::from_typevar_instances(db, env, [self_typevar]);
    let signature = Signature::new_generic(
        Some(generic_context),
        Parameters::standard([
            Parameter::positional_only(Some(Name::new_static("self"))).with_annotated_type(self_ty),
            Parameter::keyword_variadic(Name::new_static("kwargs"))
                .with_annotated_type(Type::any()),
        ]),
        self_ty,
    );
    Type::function_like_callable(db, signature)
}

/// a name django builds by `%`-formatting an argument with the declaring
/// model's names. the fragments are literal text, and between each two of them
/// stands an `%(app_label)s` whose label the model's `Meta` doesn't give: it
/// comes from the app registry then, so it is the one placeholder that can't be
/// filled statically
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct NamePattern {
    fragments: Box<[Box<str>]>,
}

impl NamePattern {
    fn literal(name: &str) -> Self {
        Self {
            fragments: Box::new([name.into()]),
        }
    }

    /// django's `template % {"class": …, "model_name": …, "app_label": …}`, with
    /// `class` and `model_name` both the model's lowercased class name.
    /// `related_query_name` is formatted without `model_name`, so
    /// `allow_model_name` is false there. `None` for anything else `%` would
    /// do to the template
    fn format(
        template: &str,
        class_name: &str,
        app_label: Option<&str>,
        allow_model_name: bool,
    ) -> Option<Self> {
        let mut fragments = Vec::new();
        let mut fragment = String::new();
        let mut rest = template;
        while let Some(percent) = rest.find('%') {
            fragment.push_str(&rest[..percent]);
            rest = &rest[percent + 1..];
            if let Some(after) = rest.strip_prefix('%') {
                fragment.push('%');
                rest = after;
                continue;
            }
            let (key, after) = rest.strip_prefix('(')?.split_once(')')?;
            rest = after.strip_prefix('s')?;
            match key {
                "class" => fragment.push_str(class_name),
                "model_name" if allow_model_name => fragment.push_str(class_name),
                "app_label" => match app_label {
                    Some(app_label) => fragment.push_str(app_label),
                    None => fragments.push(std::mem::take(&mut fragment).into_boxed_str()),
                },
                _ => return None,
            }
        }
        fragment.push_str(rest);
        fragments.push(fragment.into_boxed_str());
        Some(Self {
            fragments: fragments.into_boxed_slice(),
        })
    }

    /// the literal text, an app label standing between each two of its pieces
    pub(crate) fn fragments(&self) -> &[Box<str>] {
        &self.fragments
    }

    /// the name with `label` in each of its app label's places
    fn with_label(&self, label: &str) -> Self {
        Self::literal(&self.fragments.join(label))
    }

    /// the name, when it holds no placeholder
    fn as_literal(&self) -> Option<&str> {
        match &*self.fragments {
            [name] => Some(name),
            _ => None,
        }
    }

    /// the reverse accessor a related name of this pattern names. django's
    /// `ForeignObjectRel.hidden`: one ending in `+` hides it, and an app label,
    /// an identifier, can't end in one
    fn accessor(&self) -> Option<Self> {
        let last = self.fragments.last()?;
        (!last.ends_with('+')).then(|| self.clone())
    }

    /// whether some app label makes the pattern spell `name`
    fn matches(&self, name: &str) -> bool {
        let Some((first, rest)) = self.fragments.split_first() else {
            return false;
        };
        let Some(mut remaining) = name.strip_prefix(&**first) else {
            return false;
        };
        let Some((last, middle)) = rest.split_last() else {
            return remaining.is_empty();
        };
        for fragment in middle {
            let Some(position) = remaining.find(&**fragment) else {
                return false;
            };
            remaining = &remaining[position + fragment.len()..];
        }
        remaining.ends_with(&**last)
    }
}

/// a relation a concrete model declares, as django registers it on the model
/// it points at
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(in crate::types) struct DeclaredRelation<'db> {
    /// the concrete model the relation belongs to
    source: StaticClassLiteral<'db>,
    /// the model the relation points at. `None` when which one can't be told:
    /// a string reference to a model other than the declaring one, or a target that
    /// is not a model class
    target: Option<StaticClassLiteral<'db>>,
    /// the models the relation may point at in place of `target`: for the parent
    /// link to a base whose concrete model can't be told, those the base
    /// inherits from
    alternative_targets: Box<[StaticClassLiteral<'db>]>,
    /// whether django certainly registers the relation on its target. where
    /// the model, or an abstract model it inherits the field from, may be
    /// abstract or concrete, the relation may belong to another model, or to
    /// none
    certain: bool,
    /// the reverse accessor django adds to the target and what it reads as.
    /// `None` for a hidden relation, or one whose name can't be read
    accessor: Option<(NamePattern, Accessor<'db>)>,
    /// the attribute of the field declaring the relation. `None` for a parent
    /// link django adds itself
    field: Option<Name>,
    /// the name of the reverse accessor django adds to the target, whatever it
    /// reads as. `None` for a hidden relation, or one whose name can't be read
    accessor_name: Option<NamePattern>,
    /// whether the related name hides the relation: django adds no accessor for it, and
    /// `Options.get_fields()` leaves it out
    hidden: bool,
    /// the name a lookup on the target spans the relation by. `None` when it
    /// can't be read
    query_name: Option<NamePattern>,
    /// whether the relation links a model to a concrete parent: the one-to-one
    /// field multi-table inheritance adds, or a field given `parent_link=True`.
    /// `None` when that can't be told
    parent_link: Option<bool>,
    /// what `to` names the model by where it names it by name: a string, or a setting
    /// holding one, that django resolves by the app registry once every model is registered
    reference: Option<LazyReference>,
    /// whether django certainly registers the relation for its model, whatever model it
    /// points at: `certain`, before what can't be told of its target is taken into account
    source_certain: bool,
}

/// a model as a relation's `to` names it by name, which django looks up in its app registry
/// once every model is registered
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
enum LazyReference {
    /// `"Model"` or `"app_label.Model"`
    Name(Box<str>),
    /// a setting of `django.conf.settings` holding such a string: `AUTH_USER_MODEL`
    Setting(Name),
}

impl<'db> DeclaredRelation<'db> {
    /// whether the relation may point at `model`. one whose target can't be told
    /// may point at any model
    fn may_point_at(&self, model: StaticClassLiteral<'db>) -> bool {
        self.target
            .is_none_or(|target| target == model || self.alternative_targets.contains(&model))
    }
}

/// what a reverse accessor reads as
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
enum Accessor<'db> {
    /// the instance of the declaring model a one-to-one relation leads to
    Instance,
    /// a `RelatedManager` of the declaring model
    Manager,
    /// a `ManyRelatedManager` of the declaring model, through this model, or
    /// through one django creates
    ManyManager {
        through: Option<StaticClassLiteral<'db>>,
    },
}

/// the fields django gives a model as its own, its `_meta.local_fields`: those
/// its body declares, those `ModelBase` copies to it from the abstract models
/// among its direct bases, and the links multi-table inheritance adds to it
#[derive(Debug, Clone, Default, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct LocalFields<'db> {
    /// the model's fields that are its own, each with whether django certainly
    /// gives it the field
    fields: FxIndexMap<Name, (Field<'db>, bool)>,
    /// the one-to-one fields linking the model to the concrete models it
    /// inherits from directly, those it copies from an abstract model included
    links: Box<[ParentLink<'db>]>,
    /// whether the model may have fields and links beyond these: those of a
    /// parent whose creation the reading of the model's statement can't tell
    /// has completed
    incomplete: bool,
}

impl LocalFields<'_> {
    /// whether one of them is named `name`, `None` when that can't be told
    fn has(&self, db: &dyn Db, name: &str) -> Option<bool> {
        has_local_field(db, &self.fields, &self.links, self.incomplete, name)
    }
}

fn has_local_field<'db>(
    db: &'db dyn Db,
    fields: &FxIndexMap<Name, (Field<'db>, bool)>,
    links: &[ParentLink<'db>],
    incomplete: bool,
    name: &str,
) -> Option<bool> {
    let named = fields
        .get(name)
        .map(|(_, certain)| *certain)
        .into_iter()
        .chain(links.iter().flat_map(|link| {
            std::iter::once((link.target, link.certain))
                .chain(
                    link.alternatives
                        .iter()
                        .map(|alternative| (*alternative, false)),
                )
                .filter(|(target, _)| is_parent_link_name(db, *target, name))
                .map(|(_, certain)| certain)
        }));
    let found = any_holds(named.map(|certain| if certain { Some(true) } else { None }));
    if incomplete && found == Some(false) {
        None
    } else {
        found
    }
}

/// whether any of `answers` holds: `Some(true)` as soon as one certainly does,
/// `None` when none does but one may
fn any_holds(answers: impl IntoIterator<Item = Option<bool>>) -> Option<bool> {
    let mut answer = Some(false);
    for holds in answers {
        match holds {
            Some(true) => return Some(true),
            Some(false) => {}
            None => answer = None,
        }
    }
    answer
}

/// `if_holds` where `holds`, else what `otherwise` gives, either where that
/// can't be told and the two disagree
fn decide(
    holds: Option<bool>,
    if_holds: Option<bool>,
    otherwise: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    match holds {
        Some(true) => if_holds,
        Some(false) => otherwise(),
        None => {
            let otherwise = otherwise();
            if otherwise == if_holds {
                otherwise
            } else {
                None
            }
        }
    }
}

/// the classes after `class` in its mro, each `None` where it can't be resolved
fn mro_after<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Vec<Option<StaticClassLiteral<'db>>> {
    class
        .iter_mro(db, None)
        .skip(1)
        .filter_map(|base| match base {
            ClassBase::Class(base) => Some(base.class_literal(db).as_static()),
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => None,
            _ => Some(None),
        })
        .collect()
}

/// [`model_abstractness`] of `other`, as what django adds to `model` may read
/// it: `None` where the reading of `model`'s statement doesn't know `other` is
/// created
fn abstractness_for<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    other: StaticClassLiteral<'db>,
) -> Option<bool> {
    if knows(db, model, other) {
        model_abstractness(db, other)
    } else {
        None
    }
}

/// [`local_fields`] of `other`, as what django adds to `model` may read them:
/// `None` where the reading of `model`'s statement doesn't know `other` is
/// created
fn local_fields_for<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    other: StaticClassLiteral<'db>,
) -> Option<&'db LocalFields<'db>> {
    knows(db, model, other).then(|| local_fields(db, other))
}

/// [`is_proxy_model`] of `other`, as what django adds to `model` may read it
fn proxy_for<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    other: StaticClassLiteral<'db>,
) -> Option<bool> {
    if knows(db, model, other) {
        is_proxy_model(db, other)
    } else {
        None
    }
}

/// whether `name` is among the attributes the namespace of `class` holds when
/// `model`, inheriting from it, is made: those its body binds, and for a model
/// the fields it has as its own, whose descriptors django sets on it
fn holds_attribute<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<bool> {
    let env = &creation_env(db, model);
    match end_of_body_binding(db, env, class, name) {
        EndOfBodyBinding::Bound(_) => Some(true),
        EndOfBodyBinding::PossiblyUnbound => None,
        EndOfBodyBinding::Unbound if !is_model(db, class) => Some(false),
        EndOfBodyBinding::Unbound => local_fields_for(db, model, class)?.has(db, name),
    }
}

/// whether `ModelBase` copies to `model` a field named `name` that an abstract
/// model among its direct bases has, `None` when that can't be told
///
/// it goes through the model's mro, and copies the field from the first
/// abstract parent that has it, unless the model's body binds the name, or a
/// class before that parent has it: a class that is not a parent among its
/// attributes, a concrete parent among the fields it has as its own. so a field
/// an abstract model declares is not copied to a model that inherits it through
/// a concrete parent coming first
fn copies_from_abstract_parent<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    parents: &[StaticClassLiteral<'db>],
    mro: &[Option<StaticClassLiteral<'db>>],
    name: &str,
) -> Option<bool> {
    let bound = match end_of_body_binding(db, env, model, name) {
        EndOfBodyBinding::Unbound => Some(false),
        EndOfBodyBinding::Bound(_) => Some(true),
        EndOfBodyBinding::PossiblyUnbound => None,
    };
    // only an abstract parent that may have the field gives it, so the walk
    // ends at the last of those in the mro
    let end = parents
        .iter()
        .filter(|parent| {
            abstractness_for(db, model, **parent) != Some(false)
                && local_fields_for(db, model, **parent).and_then(|fields| fields.has(db, name))
                    != Some(false)
        })
        .filter_map(|parent| mro.iter().position(|class| *class == Some(*parent)))
        .max();
    let Some(end) = end else {
        return Some(false);
    };
    decide(bound, Some(false), || {
        first_holder_is_abstract_parent(db, model, parents, &mro[..=end], name)
    })
}

fn first_holder_is_abstract_parent<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    parents: &[StaticClassLiteral<'db>],
    mro: &[Option<StaticClassLiteral<'db>>],
    name: &str,
) -> Option<bool> {
    let Some((first, rest)) = mro.split_first() else {
        return Some(false);
    };
    // a class that can't be resolved may have it
    let class = (*first)?;
    let (holds, if_holds) = if parents.contains(&class) {
        (
            local_fields_for(db, model, class).and_then(|fields| fields.has(db, name)),
            abstractness_for(db, model, class),
        )
    } else {
        (holds_attribute(db, model, class, name), Some(false))
    };
    decide(holds, if_holds, || {
        first_holder_is_abstract_parent(db, model, parents, rest, name)
    })
}

/// the fields django gives `model` as its own, each with whether it certainly
/// does
fn local_field_entries<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
) -> impl Iterator<Item = (&'db Name, &'db Field<'db>, bool)> {
    local_fields(db, model)
        .fields
        .iter()
        .map(|(name, (field, certain))| (name, field, *certain))
}

/// the truth of the `parent_link` django reads off `field`'s constructor call
/// as the class statement holding it runs, for `model`. `None` when that can't
/// be told
fn creation_parent_link<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    field: &Field<'db>,
) -> Option<bool> {
    match field.first_declaration {
        Some(definition) => creation_field_facts(db, model, definition).parent_link,
        None => match &field.kind {
            FieldKind::Django { parent_link, .. } => *parent_link,
            _ => Some(false),
        },
    }
}

/// the fields and parent links django gives `model` as its own
///
/// the field listing of a model reads these, and reading the fields of a model's body may read the
/// fields of another model, so the fixpoint starts from knowing none of them, and not all
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| LocalFields {
        incomplete: true,
        ..LocalFields::default()
    },
    heap_size = ruff_memory_usage::heap_size,
)]
fn local_fields<'db>(db: &'db dyn Db, model: StaticClassLiteral<'db>) -> LocalFields<'db> {
    let _reading = ReadingGuard::enter(db, model.program_file(db).program(db));
    if !is_model(db, model) || model.is_known(db, KnownClass::DjangoModel) {
        return LocalFields::default();
    }
    let env = &creation_env(db, model);
    let mro = mro_after(db, model);
    let parents: Vec<_> = direct_model_bases(db, model).collect();
    let body = model.body_scope(db);
    let copies = |name: &str| copies_from_abstract_parent(db, env, model, &parents, &mro, name);
    let incomplete = parents.iter().any(|parent| !knows(db, model, *parent));

    // the fields its body declares, and those `ModelBase` copies to it from the
    // fields each abstract parent has as its own
    let mut fields: FxIndexMap<Name, (Field<'db>, bool)> = model
        .own_fields(db, None, CodeGeneratorKind::Django)
        .iter()
        .filter(|(_, field)| {
            field
                .first_declaration
                .is_some_and(|definition| definition.scope(db) == body)
        })
        .map(|(name, field)| (name.clone(), (field.clone(), true)))
        .collect();
    for parent in &parents {
        if abstractness_for(db, model, *parent) == Some(false) {
            continue;
        }
        let Some(parent_fields) = local_fields_for(db, model, *parent) else {
            continue;
        };
        for (name, (field, _)) in &parent_fields.fields {
            if fields.contains_key(name) {
                continue;
            }
            let own = copies(name);
            if own != Some(false) {
                fields.insert(name.clone(), (field.clone(), own == Some(true)));
            }
        }
    }

    // `ModelBase` copies the links an abstract parent has as it copies its
    // other fields
    let mut links: Vec<ParentLink<'db>> = Vec::new();
    for parent in &parents {
        if abstractness_for(db, model, *parent) == Some(false) {
            continue;
        }
        let Some(parent_fields) = local_fields_for(db, model, *parent) else {
            continue;
        };
        for link in &parent_fields.links {
            if links.iter().any(|copied| copied.target == link.target) {
                continue;
            }
            let copied = copies(&parent_link_name_of(db, link.target));
            if copied == Some(false) && link.alternatives.is_empty() {
                continue;
            }
            links.push(ParentLink {
                target: link.target,
                alternatives: link.alternatives.clone(),
                certain: link.certain && copied == Some(true),
            });
        }
    }

    // the links the model declares, which `ModelBase` reads from the fields of
    // its body and of each abstract parent: each with the model it points at,
    // `None` for one that may point at any, and whether it is certainly one
    let declare = |field: &Field<'db>, certain: bool| {
        if !matches!(field.kind, FieldKind::Django { .. }) || !is_one_to_one(db, env, field) {
            return None;
        }
        match creation_parent_link(db, model, field) {
            Some(true) => Some((to_one_target(db, env, model, field), certain)),
            None => Some((None, false)),
            Some(false) => None,
        }
    };
    let mut declared: Vec<(Option<StaticClassLiteral<'db>>, bool)> = model
        .own_fields(db, None, CodeGeneratorKind::Django)
        .values()
        .filter_map(|field| declare(field, true))
        .collect();
    for parent in &parents {
        let parent_abstractness = abstractness_for(db, model, *parent);
        if parent_abstractness == Some(false) {
            continue;
        }
        let Some(parent_fields) = local_fields_for(db, model, *parent) else {
            continue;
        };
        let certain = parent_abstractness == Some(true);
        declared.extend(
            local_field_entries(db, *parent)
                .filter_map(|(_, field, field_certain)| declare(field, certain && field_certain)),
        );
        for link in &parent_fields.links {
            let link_certain = certain && link.certain;
            declared.push((Some(link.target), link_certain));
            declared.extend(
                link.alternatives
                    .iter()
                    .map(|target| (Some(*target), false)),
            );
        }
    }

    // a model is linked to each concrete parent by the link it declares to its
    // concrete model, or else by one django adds. a proxy model gets none
    let is_proxy = is_proxy_model(db, model);
    if is_proxy != Some(true) {
        for parent in &parents {
            if !knows(db, model, *parent) {
                continue;
            }
            let parent_abstractness = model_abstractness(db, *parent);
            if parent_abstractness == Some(true) {
                continue;
            }
            let (candidates, determined) = parent_link_targets(db, model, *parent);
            let Some((&target, alternatives)) = candidates.split_first() else {
                continue;
            };
            let determined = determined && alternatives.is_empty();
            if determined && declared.contains(&(Some(target), true)) {
                continue;
            }
            let may_be_declared = declared.iter().any(|(declared, _)| {
                declared.is_none_or(|declared| candidates.contains(&declared))
            });
            // django adds the link only where `getattr` finds nothing of its
            // name on the model
            let name = parent_link_name_of(db, target);
            let held =
                any_holds(
                    [
                        match end_of_body_binding(db, env, model, &name) {
                            EndOfBodyBinding::Unbound => Some(false),
                            EndOfBodyBinding::Bound(_) => Some(true),
                            EndOfBodyBinding::PossiblyUnbound => None,
                        },
                        has_local_field(db, &fields, &links, incomplete, &name),
                    ]
                    .into_iter()
                    .chain(mro.iter().map(|class| {
                        class.and_then(|class| holds_attribute(db, model, class, &name))
                    })),
                );
            if held == Some(true) && alternatives.is_empty() {
                continue;
            }
            links.push(ParentLink {
                target,
                alternatives: alternatives.into(),
                certain: parent_abstractness.is_some()
                    && is_proxy.is_some()
                    && determined
                    && !may_be_declared
                    && held == Some(false),
            });
        }
    }

    fields.shrink_to_fit();
    LocalFields {
        fields,
        links: links.into_boxed_slice(),
        incomplete,
    }
}

/// whether `model` has the field `name` that `declaring`, a model in its mro, declares in its body,
/// `false` only where django certainly doesn't give it
///
/// a concrete model's fields reach the models inheriting from it through the links multi-table
/// inheritance adds. an abstract model's reach only the models `ModelBase` copies them to, and it
/// doesn't copy one whose name the inheriting model's body binds (`title = None`), or that a class
/// before the abstract parent in its mro holds ([`copies_from_abstract_parent`]). such a field is
/// `model`'s where `model`, or a concrete model it inherits from, may have it as its own
pub(in crate::types) fn has_declared_field<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    declaring: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    if model == declaring || !is_model(db, model) {
        return true;
    }
    let (Some(model), Some(declaring)) = (creation_class(db, model), creation_class(db, declaring))
    else {
        return true;
    };
    if model_abstractness(db, declaring) != Some(true) {
        return true;
    }
    std::iter::once(Some(model))
        .chain(mro_after(db, model))
        .any(|class| {
            // a class that can't be resolved may be a concrete model holding it
            let Some(class) = class else {
                return true;
            };
            is_model(db, class)
                && (class == model || model_abstractness(db, class) != Some(true))
                && may_have_as_own(db, class, declaring, name)
        })
}

/// whether `model` may have the field `name` of the abstract model `declaring` as its own, `false`
/// where django certainly doesn't copy it to `model`
///
/// [`local_fields`] lists what is copied from a parent whose fields it knows. a parent whose
/// creation the reading of `model`'s statement can't tell has completed, or one that may have the
/// field without listing it, may still give it, unless `model` certainly doesn't copy that name
fn may_have_as_own<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    declaring: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    if let Some((field, _)) = local_fields(db, model).fields.get(name) {
        return field
            .first_declaration
            .is_none_or(|definition| definition.scope(db) == declaring.body_scope(db));
    }
    let parents: Vec<_> = direct_model_bases(db, model).collect();
    let gives = |parent: StaticClassLiteral<'db>| {
        if abstractness_for(db, model, parent) == Some(false) {
            return false;
        }
        if parent != declaring
            && !mro_after(db, parent)
                .into_iter()
                .any(|class| class.is_none_or(|class| class == declaring))
        {
            return false;
        }
        match local_fields_for(db, model, parent) {
            None => true,
            Some(fields) => {
                !fields.fields.contains_key(name) && may_have_as_own(db, parent, declaring, name)
            }
        }
    };
    parents.iter().any(|parent| gives(*parent))
        && copies_from_abstract_parent(
            db,
            &creation_env(db, model),
            model,
            &parents,
            &mro_after(db, model),
            name,
        ) != Some(false)
}

/// the models other than `Model` among the bases a class statement lists for
/// `class`: those `ModelBase` takes as its parents
fn direct_model_bases<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> impl Iterator<Item = StaticClassLiteral<'db>> {
    class.explicit_bases(db).iter().filter_map(move |base| {
        let base = match base {
            Type::ClassLiteral(base) => base.as_static()?,
            Type::GenericAlias(alias) => alias.origin(db).as_static()?,
            _ => return None,
        };
        (is_model(db, base) && !base.is_known(db, KnownClass::DjangoModel)).then_some(base)
    })
}

/// an option of a model's `Meta`
#[derive(PartialEq, Eq)]
enum MetaOption<'db> {
    Unset,
    Set(Type<'db>),
    /// what it is set to can't be told
    Unreadable,
}

/// an option of `model`'s `Meta` as django's `ModelBase` reads it
///
/// the options come from the model's own `Meta`, or else the first one it
/// inherits — a concrete model does not keep its `Meta`, so that is an abstract
/// model's, or one on a class that is not a model — and an option is looked up
/// on that `Meta` as an ordinary attribute, through its own bases
fn meta_option<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    option: &str,
) -> MetaOption<'db> {
    let mro: Vec<_> = model
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
        .collect();
    meta_option_from(db, model, &mro, option)
}

/// [`meta_option`], read from the `Meta` of the first class of `mro` that keeps
/// one
fn meta_option_from<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    mro: &[StaticClassLiteral<'db>],
    option: &str,
) -> MetaOption<'db> {
    for (index, base) in mro.iter().copied().enumerate() {
        if place_table(db, base.body_scope(db))
            .symbol_id("Meta")
            .is_none()
        {
            continue;
        }
        let keeps_meta = if base == model {
            Some(true)
        } else {
            match model_base_makes(db, base) {
                Some(true) if knows(db, model, base) => popped_meta_abstractness(db, base),
                Some(true) | None => None,
                Some(false) => Some(true),
            }
        };
        return match keeps_meta {
            Some(true) => own_meta_option(db, model, base, option),
            Some(false) => continue,
            // whether the model keeps this `Meta` for the next to inherit can't be
            // told, but either way may give the same answer
            None => {
                let kept = own_meta_option(db, model, base, option);
                if kept == meta_option_from(db, model, &mro[index + 1..], option) {
                    kept
                } else {
                    MetaOption::Unreadable
                }
            }
        };
    }
    MetaOption::Unset
}

/// an option as the `Meta` `holder`'s body binds gives it, as `ModelBase` reads
/// it when it makes `model`
fn own_meta_option<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    holder: StaticClassLiteral<'db>,
    option: &str,
) -> MetaOption<'db> {
    let env = &creation_env(db, model);
    let Some(meta) = own_body_binding(db, env, holder, "Meta")
        .and_then(Type::as_class_literal)
        .and_then(ClassLiteral::as_static)
    else {
        return MetaOption::Unreadable;
    };
    if !reads_class(db, model, meta) {
        return MetaOption::Unreadable;
    }
    let Some(mro) = creation_mro(db, meta) else {
        return MetaOption::Unreadable;
    };
    let Some(declarer) = mro.iter().copied().find(|base| {
        place_table(db, base.body_scope(db))
            .symbol_id(option)
            .is_some()
    }) else {
        return MetaOption::Unset;
    };
    own_body_binding(db, env, declarer, option).map_or(MetaOption::Unreadable, MetaOption::Set)
}

/// the class whose body binds `option` in the `Meta` django's `ModelBase` reads the options of
/// `model` from, a class of the creation readings: see [`meta_option`]. `None` where no `Meta`
/// binds it, or which one does can't be told
fn meta_option_declarer<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    option: &str,
) -> Option<StaticClassLiteral<'db>> {
    let env = &creation_env(db, model);
    for base in model
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
    {
        if place_table(db, base.body_scope(db))
            .symbol_id("Meta")
            .is_none()
        {
            continue;
        }
        let keeps_meta = if base == model {
            true
        } else {
            match model_base_makes(db, base)? {
                true if knows(db, model, base) => popped_meta_abstractness(db, base)?,
                true => return None,
                false => true,
            }
        };
        if !keeps_meta {
            continue;
        }
        let meta = own_body_binding(db, env, base, "Meta")?
            .as_class_literal()?
            .as_static()?;
        if !reads_class(db, model, meta) {
            return None;
        }
        return creation_mro(db, meta)
            .as_ref()?
            .iter()
            .copied()
            .find(|declarer| {
                place_table(db, declarer.body_scope(db))
                    .symbol_id(option)
                    .is_some()
            });
    }
    None
}

/// the models of the project's installed apps that django registers as their modules are
/// imported, classes of the creation readings of `program`. `None` where the project names no
/// settings module
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn project_models<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
) -> Option<Box<[StaticClassLiteral<'db>]>> {
    let settings = db.django_settings_file()?;
    let registry = project_registry(db, settings);
    Some(
        registry
            .modules
            .iter()
            .filter(|(file, _)| !is_stub_file(db, *file) && may_make_models(db, *file))
            .flat_map(|(file, _)| module_models(db, ProgramFile::new(db, *file, program)).iter())
            .filter(|model| {
                model.statement.is_some() && model_registration(db, model.model) == Some(true)
            })
            .map(|model| model.model)
            .collect(),
    )
}

/// the models django registers that read the option `option` from `meta`, the `Meta` of
/// `declaring`, as the reading of `env` sees them: the models of the project whose options come
/// from it. `None` where `declaring` isn't certainly an abstract model, whose own options django
/// reads for it alone
pub(in crate::types) fn abstract_meta_readers<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    declaring: StaticClassLiteral<'db>,
    meta: StaticClassLiteral<'db>,
    option: &str,
) -> Option<Vec<StaticClassLiteral<'db>>> {
    // a creation reading knows nothing of what django makes of the classes it reads
    if !is_ordinary_reading(db, env) {
        return None;
    }
    let twin = known(db, env, declaring)?.twin;
    if !is_abstract_model(db, twin) {
        return None;
    }
    let meta = creation_class(db, meta)?;
    let Some(models) = project_models(db, twin.program_file(db).program(db)) else {
        return Some(Vec::new());
    };
    Some(
        models
            .iter()
            .filter(|model| meta_option_declarer(db, **model, option) == Some(meta))
            .filter_map(|model| class_in_program(db, *model, env.program(db)))
            .collect(),
    )
}

/// the `Meta.default_related_name` django reads for `model`
fn default_related_name<'db>(db: &'db dyn Db, model: StaticClassLiteral<'db>) -> StringArgument {
    match meta_option(db, model, "default_related_name") {
        MetaOption::Unset => StringArgument::Absent,
        MetaOption::Set(value) => value
            .as_string_literal()
            .map_or(StringArgument::Dynamic, |literal| {
                StringArgument::Literal(literal.value(db).into())
            }),
        MetaOption::Unreadable => StringArgument::Dynamic,
    }
}

/// whether `model` is a proxy model, `None` when that can't be told
fn is_proxy_model<'db>(db: &'db dyn Db, model: StaticClassLiteral<'db>) -> Option<bool> {
    match meta_option(db, model, "proxy") {
        MetaOption::Unset => Some(false),
        MetaOption::Set(value) if value == Type::bool_literal(true) => Some(true),
        MetaOption::Set(value) if value == Type::bool_literal(false) => Some(false),
        MetaOption::Set(_) | MetaOption::Unreadable => None,
    }
}

/// the model whose table a model's rows live in: itself, or for a proxy model
/// the first concrete model it inherits from. `None` when that can't be told
fn concrete_model<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    for base in model
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
    {
        if base.is_known(db, KnownClass::DjangoModel) {
            return None;
        }
        if !is_model(db, base) || abstractness_for(db, model, base)? {
            continue;
        }
        if !proxy_for(db, model, base)? {
            return Some(base);
        }
    }
    None
}

/// a model a class statement of a module makes
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct ModuleModel<'db> {
    model: StaticClassLiteral<'db>,
    /// the class statement, where python runs it as it executes the module: in
    /// the module's body, a class body or a block of a compound statement.
    /// `None` for one in a function body, which makes a model only when the
    /// function is called, if it ever is, and as often as it is
    statement: Option<Statement>,
}

/// the models of the module `file`, a file of the creation readings: every
/// class statement of it whose class is a model, in the order they stand in
///
/// django registers each model class python creates, wherever its statement
/// is and whatever name ends up bound to it, so each class statement is one
/// model, a class nested in another's body and one whose name is bound again
/// later included
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn module_models<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Box<[ModuleModel<'db>]> {
    let _reading = ReadingGuard::enter(db, file.program(db));
    let module = parsed_module(db, file.python_file(db)).load(db);
    let index = semantic_index(db, file);
    let mut statements = ClassStatements::default();
    statements.visit_body(module.suite());
    let models: Vec<ModuleModel<'db>> = statements
        .classes
        .into_iter()
        .filter_map(|class| {
            let definition = index.try_definition(db, class)?;
            let Type::ClassLiteral(ClassLiteral::Static(model)) = binding_type(db, definition)
            else {
                return None;
            };
            (is_model(db, model) && !model.is_known(db, KnownClass::DjangoModel)).then(|| {
                ModuleModel {
                    model,
                    statement: class_statement(db, definition),
                }
            })
        })
        .collect();
    models.into_boxed_slice()
}

/// every class statement of a module, at any depth
#[derive(Default)]
struct ClassStatements<'ast> {
    classes: Vec<&'ast ast::StmtClassDef>,
}

impl<'ast> StatementVisitor<'ast> for ClassStatements<'ast> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        if let ast::Stmt::ClassDef(class) = statement {
            self.classes.push(class);
        }
        statement_visitor::walk_stmt(self, statement);
    }
}

/// the relations `source`, a class of the creation readings, declares when it
/// is a concrete model, the fields it inherits from abstract models included
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn model_relations<'db>(
    db: &'db dyn Db,
    source: StaticClassLiteral<'db>,
) -> Box<[DeclaredRelation<'db>]> {
    let _reading = ReadingGuard::enter(db, source.program_file(db).program(db));
    if !is_model(db, source) || source.is_known(db, KnownClass::DjangoModel) {
        return Box::default();
    }
    let env = &creation_env(db, source);
    let mut relations = Vec::new();
    {
        let abstractness = model_abstractness(db, source);
        if abstractness == Some(true) {
            return Box::default();
        }
        let class_name = source.name(db).to_lowercase();
        let app_label = meta_app_label(db, source);
        let app_label = app_label.as_deref();
        let mut default_related = None;

        for (field_name, field, field_certain) in local_field_entries(db, source) {
            let certain = abstractness.is_some() && field_certain;
            if !matches!(field.kind, FieldKind::Django { .. }) {
                continue;
            }
            // django reads the arguments as the class statement declaring the
            // field runs
            let facts = field
                .first_declaration
                .map(|definition| creation_field_facts(db, source, definition));
            let (related_name, related_query_name, parent_link) = match (&facts, &field.kind) {
                (Some(facts), _) => (
                    &facts.related_name,
                    &facts.related_query_name,
                    facts.parent_link,
                ),
                (
                    None,
                    FieldKind::Django {
                        related_name,
                        related_query_name,
                        parent_link,
                        ..
                    },
                ) => (related_name, related_query_name, *parent_link),
                (None, _) => continue,
            };
            let field_class = instance_static_class(db, env, field.declared_ty);
            let is_m2m = is_many_to_many_instance(db, env, field.declared_ty);
            let is_foreign_key = is_relation_field_instance(db, env, field.declared_ty);
            let is_foreign_object = field_class.is_some_and(|field_class| {
                has_base_named(
                    db,
                    field_class,
                    "django.db.models.fields.related",
                    "ForeignObject",
                )
            });
            if !is_m2m && !is_foreign_key && !is_foreign_object {
                continue;
            }
            let is_generic_relation = field_class.is_some_and(|field_class| {
                has_base_named(
                    db,
                    field_class,
                    "django.contrib.contenttypes.fields",
                    "GenericRelation",
                )
            });

            // the target of a foreign key is its `_GT`; for a many-to-many field
            // it is the first (`_To`) specialization argument, and the second
            // (`_Through`) carries the through model. any other `ForeignObject`
            // (a `GenericRelation` among them) is specialized over no model, so
            // its target is the `to` argument its constructor call gives
            let (target, through) = if is_m2m {
                match m2m_target_and_through(db, env, field.declared_ty) {
                    Some((target, through)) => {
                        (Some(target), Some(instance_static_class(db, env, through)))
                    }
                    // a field class that is not generic over its models, as django's own
                    // source is without its stubs, names the through model only in its
                    // `through` argument
                    None => {
                        let through = field.first_declaration.and_then(|definition| {
                            constructor_model_argument(
                                db,
                                env,
                                definition,
                                ArgumentReading::of_model(db, source),
                                "through",
                            )
                        });
                        (
                            None,
                            Some(
                                through.and_then(|through| instance_static_class(db, env, through)),
                            ),
                        )
                    }
                }
            } else if is_foreign_key {
                (to_one_pinned_target(db, env, field), None)
            } else {
                let target = field.first_declaration.and_then(|definition| {
                    constructor_target(db, env, definition, ArgumentReading::of_model(db, source))
                });
                (target, None)
            };
            let target = if is_m2m || is_foreign_key {
                relation_target(db, env, source, field, target)
            } else {
                target.and_then(|target| as_model(db, env, target))
            };
            // a string `to` django resolves against the model the field is contributed to,
            // the concrete model a field copied from an abstract one is copied to
            let (target, names_source) = match (target, facts.as_ref()) {
                (None, Some(facts)) => match facts
                    .lazy_to
                    .as_deref()
                    .and_then(|to| names_model(db, source, to))
                {
                    Some(NamesModel::Certainly) => (Some(source), true),
                    Some(NamesModel::Possibly) => (Some(source), false),
                    None => (None, true),
                },
                (target, _) => (target, true),
            };
            // django registers a relation, and adds its accessor, on the concrete
            // model of the one it points at: a relation to a proxy model belongs to
            // the model the proxy stands for, and so to each of its proxies. where
            // which model that is can't be told, as of one whose creation the
            // reading of `source`'s statement can't tell has completed, it may be
            // any model the target is or inherits from
            let (target, alternative_targets, determined) = match target {
                None => (None, Box::default(), true),
                Some(target) => match knows(db, source, target)
                    .then(|| concrete_model(db, target))
                    .flatten()
                {
                    Some(concrete) => (Some(concrete), Box::default(), true),
                    None => (Some(target), model_ancestors(db, target), false),
                },
            };
            let field_certain_for_source = certain;
            let certain = certain && determined && names_source;
            let one_to_one = is_one_to_one(db, env, field);

            // a `GenericRelation` builds its `GenericRel` with `related_query_name or
            // "+"` as the related name, whatever else it is given, so without a
            // related query name the relation is hidden
            let related_name = if is_generic_relation {
                match related_query_name {
                    StringArgument::Absent => Cow::Owned(StringArgument::Literal("+".into())),
                    StringArgument::Literal(value) if value.is_empty() => {
                        Cow::Owned(StringArgument::Literal("+".into()))
                    }
                    given => Cow::Borrowed(given),
                }
            } else {
                Cow::Borrowed(related_name)
            };

            // the related name in effect: the field's own, or else the model's
            // `Meta.default_related_name`
            let related_name = match related_name.related_name(&class_name, app_label, true) {
                RelatedName::Absent => default_related
                    .get_or_insert_with(|| default_related_name(db, source))
                    .related_name(&class_name, app_label, true),
                given => given,
            };
            // a symmetrical many-to-many to its own model has no reverse side: django's
            // `contribute_to_class` hides it as `<field>_rel_+`, whatever related name it
            // was given, and `get_accessor_name` answers none for it
            let related_name = if is_m2m {
                match symmetrical_to_itself(source, target, facts.as_ref()) {
                    Some(true) => {
                        RelatedName::Known(NamePattern::literal(&format!("{field_name}_rel_+")))
                    }
                    Some(false) => related_name,
                    None => RelatedName::Unreadable,
                }
            } else {
                related_name
            };

            let accessor_name = match &related_name {
                RelatedName::Known(name) => name.accessor(),
                RelatedName::Unreadable => None,
                RelatedName::Absent if one_to_one => Some(NamePattern::literal(&class_name)),
                RelatedName::Absent => Some(NamePattern::literal(&format!("{class_name}_set"))),
            };
            let accessor = accessor_name.clone().and_then(|name| {
                let accessor = if is_m2m {
                    // the reverse of a many-to-many is itself a many-to-many manager
                    Accessor::ManyManager { through: through? }
                } else if one_to_one {
                    Accessor::Instance
                } else {
                    Accessor::Manager
                };
                Some((name, accessor))
            });

            let hidden = related_name.hides();
            // django's `related_query_name or related_name or model_name`
            let query_name = match related_query_name.related_name(&class_name, app_label, false) {
                RelatedName::Absent => related_name.query_name(&class_name),
                given => given.query_name(&class_name),
            };

            let reference = match field.first_declaration {
                Some(definition) => match structure_relation_target(db, env, source, definition) {
                    StructureRelationTarget::Lazy(name) => Some(LazyReference::Name(name)),
                    StructureRelationTarget::Setting(name) => Some(LazyReference::Setting(name)),
                    StructureRelationTarget::Model(_) | StructureRelationTarget::Unknown => None,
                },
                None => None,
            };
            relations.push(DeclaredRelation {
                source,
                target,
                alternative_targets,
                source_certain: field_certain_for_source,
                certain,
                accessor,
                field: Some(field_name.clone()),
                accessor_name,
                hidden,
                query_name,
                parent_link,
                reference,
            });
        }

        // multi-table inheritance: each link to a parent, one copied from an
        // abstract model included, is a relation of the model's to it
        for link in &local_fields(db, source).links {
            let related_name = default_related
                .get_or_insert_with(|| default_related_name(db, source))
                .related_name(&class_name, app_label, true);
            let accessor_name = match &related_name {
                RelatedName::Known(name) => name.accessor(),
                RelatedName::Unreadable => None,
                RelatedName::Absent => Some(NamePattern::literal(&class_name)),
            };
            relations.push(DeclaredRelation {
                source,
                target: Some(link.target),
                alternative_targets: link.alternatives.clone(),
                certain: link.certain && abstractness.is_some(),
                accessor: accessor_name.clone().map(|name| (name, Accessor::Instance)),
                field: None,
                accessor_name,
                hidden: related_name.hides(),
                query_name: related_name.query_name(&class_name),
                parent_link: Some(true),
                reference: None,
                source_certain: link.certain && abstractness.is_some(),
            });
        }
    }
    relations.into_boxed_slice()
}

/// whether a many-to-many field of `source` is symmetrical and points at `source` itself, its
/// target as [`model_relations`] resolves it. `None` when that can't be told
fn symmetrical_to_itself<'db>(
    source: StaticClassLiteral<'db>,
    target: Option<StaticClassLiteral<'db>>,
    facts: Option<&FieldFacts>,
) -> Option<bool> {
    if target.is_some_and(|target| target != source) {
        return Some(false);
    }
    let facts = facts?;
    if !facts.symmetrical? {
        return Some(false);
    }
    match target {
        Some(_) => Some(true),
        // a string that names another model, or a `to` that can't be read
        None => facts.lazy_to.as_ref().map(|_| false),
    }
}

/// whether the string `to` of a relation field contributed to `model` names `model` itself:
/// django's `resolve_relation` reads `"self"` as the model, and a name without an app label as
/// one of the model's own app, and the app registry looks a model up by its label and its name
/// in lower case. the app label is the model's `Meta.app_label`, or else the label of the app
/// containing its module, which the app registry decides
///
/// `None` when it names another model, or nothing django accepts
fn names_model(db: &dyn Db, model: StaticClassLiteral<'_>, to: &str) -> Option<NamesModel> {
    if to == RECURSIVE_RELATIONSHIP {
        return Some(NamesModel::Certainly);
    }
    let names_class = |name: &str| name.to_lowercase() == model.name(db).to_lowercase();
    match to.split_once('.') {
        None => names_class(to).then_some(NamesModel::Certainly),
        // django refuses a reference with more than one dot
        Some((_, name)) if name.contains('.') => None,
        Some((label, name)) => {
            if !names_class(name) {
                return None;
            }
            match meta_app_label(db, model) {
                Some(own) => (&*own == label).then_some(NamesModel::Certainly),
                None => Some(NamesModel::Possibly),
            }
        }
    }
}

/// the app label of `model` where its `Meta` gives it as a literal string. otherwise it is
/// the label of the app containing its module, which the app registry decides
fn meta_app_label(db: &dyn Db, model: StaticClassLiteral<'_>) -> Option<Box<str>> {
    match meta_option(db, model, "app_label") {
        MetaOption::Set(value) => value
            .as_string_literal()
            .map(|label| label.value(db).into()),
        MetaOption::Unset | MetaOption::Unreadable => None,
    }
}

/// how surely a string reference names a model
#[derive(Clone, Copy)]
enum NamesModel {
    Certainly,
    /// it names the model if the app label it gives is the model's own
    Possibly,
}

/// the models other than `Model` that `model` inherits from, as far as its mro
/// can be resolved
fn model_ancestors<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
) -> Box<[StaticClassLiteral<'db>]> {
    model
        .iter_mro(db, None)
        .skip(1)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
        .filter(|base| is_model(db, *base) && !base.is_known(db, KnownClass::DjangoModel))
        .collect()
}

/// the instance type of the model the `to` argument of the field constructor
/// call `definition` assigns names, read from the bound call
fn constructor_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    reading: ArgumentReading,
) -> Option<Type<'db>> {
    constructor_model_argument(db, env, definition, reading, "to")
}

/// the instance type of the model the argument of the field constructor call
/// `definition` assigns that binds to django's `parameter` names
fn constructor_model_argument<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    reading: ArgumentReading,
    parameter: &str,
) -> Option<Type<'db>> {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => assignment.value(&module),
        DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module)?,
        _ => return None,
    };
    let call = value.as_call_expr()?;
    let argument = FieldConstructorArguments::bind(db, definition, call, reading)
        .get(parameter)
        .value_type(db, definition, reading)?;
    model_target_instance(db, env, argument)
}

/// `target`, the type a relation field's model is read from, as the model class
/// it is an instance of
fn as_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    target: Type<'db>,
) -> Option<StaticClassLiteral<'db>> {
    instance_static_class(db, env, target).filter(|target| is_model(db, *target))
}

/// the model a to-one relation field's pinned `_GT` reads as
fn to_one_pinned_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field: &Field<'db>,
) -> Option<Type<'db>> {
    field_get_type(db, env, field.declared_ty)
        .map(|target| target.filter_union(db, env, |element| !element.is_none(db)))
}

/// the model a foreign key or many-to-many field points at: the one `pinned`,
/// read from its specialization, names, or where another argument that can't
/// be read left that unpinned, the one its `to` argument gives
fn relation_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    field: &Field<'db>,
    pinned: Option<Type<'db>>,
) -> Option<StaticClassLiteral<'db>> {
    pinned
        .and_then(|target| as_model(db, env, target))
        .or_else(|| {
            field
                .first_declaration
                .and_then(|definition| {
                    constructor_target(db, env, definition, ArgumentReading::of_model(db, model))
                })
                .and_then(|target| as_model(db, env, target))
        })
}

fn is_one_to_one<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, field: &Field<'db>) -> bool {
    instance_static_class(db, env, field.declared_ty)
        .is_some_and(|field_class| has_base(db, field_class, KnownClass::DjangoOneToOneField))
}

/// a one-to-one field linking a model to a concrete model it inherits from
/// directly, that `ModelBase` adds named after that model, or copies from an
/// abstract model
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct ParentLink<'db> {
    /// the concrete model the link points at, or where which model the parent
    /// stands for can't be told, the first it may stand for
    target: StaticClassLiteral<'db>,
    /// the models the link may point at in place of `target`
    alternatives: Box<[StaticClassLiteral<'db>]>,
    /// whether django certainly gives the model the link. where whether the
    /// model is a proxy, or whether a parent is abstract or which model it
    /// stands for, can't be told, or a link the model declares or an attribute
    /// of the link's name may stand in for it, it may not
    certain: bool,
}

/// the models the link to `parent` may point at, given that `parent` is
/// concrete: its concrete model, which is `parent` itself unless it is a proxy
/// model, and then the first concrete model it inherits from. with whether
/// which one it is can be told
fn parent_link_targets<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    parent: StaticClassLiteral<'db>,
) -> (Vec<StaticClassLiteral<'db>>, bool) {
    let mut candidates = Vec::new();
    for (index, base) in parent.iter_mro(db, None).enumerate() {
        let base = match base {
            ClassBase::Class(base) => match base.class_literal(db).as_static() {
                Some(base) => base,
                None => return (candidates, false),
            },
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            _ => return (candidates, false),
        };
        if base.is_known(db, KnownClass::DjangoModel) {
            break;
        }
        if !is_model(db, base) {
            continue;
        }
        let abstractness = if index == 0 {
            Some(false)
        } else {
            abstractness_for(db, model, base)
        };
        if abstractness == Some(true) {
            continue;
        }
        let is_proxy = proxy_for(db, model, base);
        if is_proxy != Some(true) {
            candidates.push(base);
        }
        if abstractness == Some(false) && is_proxy == Some(false) {
            return (candidates, true);
        }
    }
    (candidates, false)
}

/// the model a one-to-one field points at, as its `to` names it
fn to_one_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    field: &Field<'db>,
) -> Option<StaticClassLiteral<'db>> {
    relation_target(db, env, model, field, to_one_pinned_target(db, env, field))
}

/// the name django gives the link to `parent`
fn parent_link_name_of(db: &dyn Db, parent: StaticClassLiteral<'_>) -> Name {
    Name::new(format!("{}_ptr", parent.name(db).to_lowercase()))
}

/// whether `name` is the name django gives the link to `parent`
fn is_parent_link_name(db: &dyn Db, parent: StaticClassLiteral<'_>, name: &str) -> bool {
    name.strip_suffix("_ptr").is_some_and(|model_name| {
        parent
            .name(db)
            .chars()
            .flat_map(char::to_lowercase)
            .eq(model_name.chars())
    })
}

/// the names of the automatic parent links `model` has, its own and those the
/// models it inherits from have, which are fields of its parents: each with
/// the model it points at, or `None` where django may not add it
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn parent_link_names<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
) -> FxIndexMap<Name, Option<StaticClassLiteral<'db>>> {
    let _reading = ReadingGuard::enter(db, model.program_file(db).program(db));
    let mut names: FxIndexMap<Name, Option<StaticClassLiteral<'db>>> = FxIndexMap::default();
    // a link django certainly adds outranks one it may add under the same name
    let mut add = |name: Name, target: Option<StaticClassLiteral<'db>>| {
        let entry = names.entry(name).or_insert(target);
        if entry.is_none() {
            *entry = target;
        }
    };
    for link in &local_fields(db, model).links {
        add(
            parent_link_name_of(db, link.target),
            link.certain.then_some(link.target),
        );
        for alternative in &link.alternatives {
            add(parent_link_name_of(db, *alternative), None);
        }
    }
    for base in direct_model_bases(db, model) {
        if !knows(db, model, base) {
            continue;
        }
        for (name, target) in parent_link_names(db, base) {
            add(name.clone(), *target);
        }
    }
    names.shrink_to_fit();
    names
}

/// what an automatic parent link `model` has is named `name`
enum ParentLinkName<'db> {
    /// the link to this parent
    Link(StaticClassLiteral<'db>),
    /// the `_id` attribute of the link to this parent
    Attname(StaticClassLiteral<'db>),
    /// a link django may add is named so
    Possible,
    None,
}

/// what an automatic parent link of the model `known` is about is named `name`,
/// with the parent in the program answers are given in
fn parent_link_name<'db>(db: &'db dyn Db, known: Known<'db>, name: &str) -> ParentLinkName<'db> {
    let names = parent_link_names(db, known.twin);
    let target = |target: &Option<StaticClassLiteral<'db>>| {
        target.and_then(|target| known.class(db, target))
    };
    if let Some(found) = names.get(name) {
        return target(found).map_or(ParentLinkName::Possible, ParentLinkName::Link);
    }
    if let Some(link) = name.strip_suffix("_id")
        && let Some(found) = names.get(link)
    {
        return target(found).map_or(ParentLinkName::Possible, ParentLinkName::Attname);
    }
    // a model whose parents can't all be told may have a link of any name
    if local_fields(db, known.twin).incomplete
        && (name.ends_with("_ptr") || name.ends_with("_ptr_id"))
    {
        return ParentLinkName::Possible;
    }
    ParentLinkName::None
}

/// the names of the automatic parent links of the model `known` is about, each
/// with the parent in the program answers are given in where django certainly
/// adds it
fn known_parent_link_names<'db>(
    db: &'db dyn Db,
    known: Known<'db>,
) -> impl Iterator<Item = (&'db Name, Option<StaticClassLiteral<'db>>)> {
    parent_link_names(db, known.twin)
        .iter()
        .map(move |(name, target)| (name, target.and_then(|target| known.class(db, target))))
}

/// same-module reverse accessors for `class`, a class of the creation readings:
/// the accessor each relation declared to it in its own module adds — the
/// related name, or `<source>_set` (bare `<source>` for one-to-one) — with the
/// model declaring the relation and what the accessor reads as. those of the
/// relations other modules declare are [`project_accessors`]
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn reverse_accessors<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> FxIndexMap<Name, (StaticClassLiteral<'db>, Accessor<'db>)> {
    let _reading = ReadingGuard::enter(db, class.program_file(db).program(db));
    let mut accessors = FxIndexMap::default();
    if !has_reverse_accessors(db, class) {
        return accessors;
    }
    // an accessor django may add is given too, where no certain one has its name
    let relations = module_relations(db, class.program_file(db));
    for certain in [true, false] {
        for relation in relations {
            if relation.certain == certain
                && let Some((pattern, accessor)) = reverse_accessor_of(relation, class)
                && let Some(name) = pattern.as_literal()
            {
                accessors
                    .entry(Name::new(name))
                    .or_insert((relation.source, accessor));
            }
        }
    }
    accessors.shrink_to_fit();
    accessors
}

/// whether django may add reverse accessors to `class`, a class of the creation
/// readings: it adds none to `Model` itself, nor to an abstract model
fn has_reverse_accessors<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    !class.is_known(db, KnownClass::DjangoModel) && !is_abstract_model(db, class)
}

/// the reverse accessor `relation` may add to `class`, with its name
fn reverse_accessor_of<'a, 'db>(
    relation: &'a DeclaredRelation<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<(&'a NamePattern, Accessor<'db>)> {
    if relation.target.is_none() || !relation.may_point_at(class) {
        return None;
    }
    let (name, accessor) = relation.accessor.as_ref()?;
    Some((name, *accessor))
}

/// the reverse accessor named `name` of `class`, a class of the creation
/// readings, as [`reverse_accessors`] gives it, for the relations of the models
/// python has certainly created by the statement starting at `horizon`, or of
/// all of them without one
///
/// those models lead every list of the module's [`module_model_index`] they are
/// in, so the relations of theirs that add an accessor named `name` are found
/// in the runs of [`accessor_run`] that make up those leading parts, without
/// reading any model made later, which may itself read this accessor
fn reverse_accessor_up_to<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    horizon: Option<u32>,
    name: &str,
) -> Option<(StaticClassLiteral<'db>, Accessor<'db>)> {
    let Some(horizon) = horizon else {
        return reverse_accessors(db, class).get(name).copied();
    };
    if !has_reverse_accessors(db, class) {
        return None;
    }
    let file = class.program_file(db);
    let mut candidates = Vec::new();
    for (list, length) in module_model_index(db, file).prefixes(db, file.python_file(db), horizon) {
        for (level, offset) in creation::aligned_runs(length) {
            if let Some(found) = accessor_run(db, file, list, level, offset).get(name) {
                candidates.extend(found.iter().copied());
            }
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    let models = module_models(db, file);
    let mut uncertain = None;
    for (model, relation) in candidates {
        let Some(model) = models.get(model) else {
            continue;
        };
        let Some(relation) = model_relations(db, model.model).get(relation) else {
            continue;
        };
        let Some((_, accessor)) = reverse_accessor_of(relation, class) else {
            continue;
        };
        if relation.certain {
            return Some((relation.source, accessor));
        }
        uncertain.get_or_insert((relation.source, accessor));
    }
    uncertain
}

/// the relations of the models of a run of a list of [`module_model_index`]
/// that add a reverse accessor, by its name, each as the model's position in
/// [`module_models`] and the relation's among [`model_relations`], in order. a
/// run of level `n` is the entries `offset * 2^n` up to `(offset + 1) * 2^n` of
/// the list (see [`creation::aligned_runs`])
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn accessor_run<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    list: RunList,
    level: u32,
    offset: usize,
) -> FxHashMap<Name, Box<[(usize, usize)]>> {
    let _reading = ReadingGuard::enter(db, file.program(db));
    let mut accessors: FxHashMap<Name, Vec<(usize, usize)>> = FxHashMap::default();
    if let Some(level) = level.checked_sub(1) {
        for half in [offset * 2, offset * 2 + 1] {
            #[expect(
                clippy::iter_over_hash_type,
                reason = "each name's relations are appended a run at a time, in order"
            )]
            for (name, found) in accessor_run(db, file, list, level, half) {
                accessors
                    .entry(name.clone())
                    .or_default()
                    .extend(found.iter().copied());
            }
        }
    } else if let Some(position) = module_model_index(db, file).entry(list, offset)
        && let Some(model) = module_models(db, file).get(position)
    {
        for (index, relation) in model_relations(db, model.model).iter().enumerate() {
            if let Some((pattern, _)) = &relation.accessor
                && let Some(name) = pattern.as_literal()
            {
                accessors
                    .entry(Name::new(name))
                    .or_default()
                    .push((position, index));
            }
        }
    }
    let mut accessors: FxHashMap<Name, Box<[(usize, usize)]>> = accessors
        .into_iter()
        .map(|(name, found)| (name, found.into_boxed_slice()))
        .collect();
    accessors.shrink_to_fit();
    accessors
}

/// the names of the reverse accessors of `class`, a class of the creation
/// readings, as [`reverse_accessor_up_to`] reads them
fn reverse_accessor_names_up_to<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    horizon: Option<u32>,
) -> Vec<Name> {
    let Some(horizon) = horizon else {
        return reverse_accessors(db, class).keys().cloned().collect();
    };
    if !has_reverse_accessors(db, class) {
        return Vec::new();
    }
    let names: FxIndexSet<Name> = relations_up_to(db, class, Some(horizon))
        .into_iter()
        .filter_map(|relation| reverse_accessor_of(relation, class))
        .filter_map(|(pattern, _)| pattern.as_literal().map(Name::new))
        .collect();
    names.into_iter().collect()
}

/// the relations the models of the module of `class`, a class of the creation
/// readings, declare: those of the models python has certainly created by the
/// statement starting at `horizon`, or of all of them without one
fn relations_up_to<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    horizon: Option<u32>,
) -> Vec<&'db DeclaredRelation<'db>> {
    let file = class.program_file(db);
    let Some(horizon) = horizon else {
        return module_relations(db, file).iter().collect();
    };
    let models = module_models(db, file);
    module_model_index(db, file)
        .run_before(db, file.python_file(db), horizon)
        .into_iter()
        .filter_map(|position| models.get(position))
        .flat_map(|model| model_relations(db, model.model).iter())
        .collect()
}

/// the models of the module `file`, a file of the creation readings, indexed by
/// their class statements (see [`creation::CertainlyRunIndex`])
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn module_model_index<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> CertainlyRunIndex {
    let _reading = ReadingGuard::enter(db, file.program(db));
    CertainlyRunIndex::new(
        db,
        file.python_file(db),
        module_models(db, file)
            .iter()
            .enumerate()
            .filter_map(|(position, model)| Some((position, model.statement?))),
    )
}

/// the relations the modules django imports as it is set up declare, as the app registry has
/// them once every model is registered: each with the model a string names resolved, and with
/// whether django certainly registers it. `None` where the project names no settings module
/// django can be set up from, or while that is being worked out
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct ProjectRelations<'db> {
    /// whether these are all the relations django registers. an installed app that can't be
    /// read may declare relations to any model
    complete: bool,
    /// the modules these are the relations of
    files: Box<[File]>,
    relations: Box<[DeclaredRelation<'db>]>,
}

/// the relations of the project django is set up for, read in `program`, the creation readings'
/// program of the class asking. see [`ProjectRelations`]
///
/// what the modules django imports run is read through what the code means, and a module's
/// meaning may read the reverse accessors these give, so the fixpoint starts from knowing none
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn project_relations<'db>(db: &'db dyn Db, program: Program<'db>) -> Option<ProjectRelations<'db>> {
    let settings = db.django_settings_file()?;
    let registry = project_registry(db, settings);
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let files: Vec<(File, bool)> = registry
        .modules
        .iter()
        .copied()
        .filter(|(file, _)| !is_stub_file(db, *file) && may_make_models(db, *file))
        .collect();

    // the app registry's models, by `app_label.model_name` in lower case, as `apps.get_model`
    // finds the one a string names
    let mut models: FxHashMap<String, StaticClassLiteral<'db>> = FxHashMap::default();
    for (file, _) in &files {
        let program_file = ProgramFile::new(db, *file, program);
        let module = file_to_module(db, program_file.resolver_file(db))
            .map(|module| module.name(db).to_string());
        for model in module_models(db, program_file) {
            let label = match meta_option(db, model.model, "app_label") {
                MetaOption::Unset => module
                    .as_deref()
                    .and_then(|module| registry.label_of_module(module))
                    .map(str::to_owned),
                MetaOption::Set(value) => value
                    .as_string_literal()
                    .map(|label| label.value(db).to_owned()),
                MetaOption::Unreadable => None,
            };
            let (Some(label), Some(seen)) = (label, as_seen(db, program, importing, model.model))
            else {
                continue;
            };
            models
                .entry(format!("{label}.{}", model.model.name(db)).to_lowercase())
                .or_insert(seen);
        }
    }
    let label_of = |model: StaticClassLiteral<'db>| -> Option<String> {
        match meta_option(db, model, "app_label") {
            MetaOption::Unset => {
                let module = file_to_module(db, model.program_file(db).resolver_file(db))?;
                registry
                    .label_of_module(module.name(db).as_str())
                    .map(str::to_owned)
            }
            MetaOption::Set(value) => value
                .as_string_literal()
                .map(|label| label.value(db).to_owned()),
            MetaOption::Unreadable => None,
        }
    };
    let setting_values = Settings::new(db, importing, settings);

    let mut relations = Vec::new();
    for (file, certainly_runs) in &files {
        for relation in module_relations(db, ProgramFile::new(db, *file, program)) {
            let mut relation = relation.clone();
            relation.certain &= *certainly_runs;
            let label = label_of(relation.source);
            if let Some(source) = as_seen(db, program, importing, relation.source) {
                relation.source = source;
            }
            // django's `resolve_relation`: `"self"` is the declaring model, and a name without
            // an app label one of the declaring model's own app
            let full = match &relation.reference {
                Some(LazyReference::Name(name)) if &**name == RECURSIVE_RELATIONSHIP => None,
                Some(LazyReference::Name(name)) => Some(name.to_string()),
                Some(LazyReference::Setting(setting)) => setting_values.string(setting),
                None => None,
            }
            .and_then(|name| {
                if name.contains('.') {
                    Some(name)
                } else {
                    Some(format!("{}.{name}", label.as_deref()?))
                }
            });
            if let Some(target) = full.and_then(|full| models.get(&full.to_lowercase())) {
                let (target, alternatives, determined) = match concrete_model(db, *target) {
                    Some(concrete) => (concrete, Box::default(), true),
                    None => (*target, model_ancestors(db, *target), false),
                };
                relation.target = Some(target);
                relation.alternative_targets = alternatives;
                relation.certain = relation.source_certain && *certainly_runs && determined;
            }
            // a related name's `%(app_label)s`, which the app registry gives
            if let Some(label) = &label {
                if let Some((pattern, accessor)) = &relation.accessor {
                    relation.accessor = Some((pattern.with_label(label), *accessor));
                }
                relation.accessor_name = relation
                    .accessor_name
                    .as_ref()
                    .map(|pattern| pattern.with_label(label));
                relation.query_name = relation
                    .query_name
                    .as_ref()
                    .map(|pattern| pattern.with_label(label));
            }
            relations.push(relation);
        }
    }
    Some(ProjectRelations {
        complete: registry.complete,
        files: files.into_iter().map(|(file, _)| file).collect(),
        relations: relations.into_boxed_slice(),
    })
}

/// the field a relation field constructor call `call` makes, of the class `callee`, where its
/// `to` or its `through` names a model by name: a string, `"self"`, `"Model"` or
/// `"app_label.Model"`, or a setting of `django.conf.settings` holding one, as
/// `ForeignKey(settings.AUTH_USER_MODEL, ...)`. django resolves the name by the app registry once
/// every model is registered, so the field reads as one given that model. `expression_type`
/// gives the type of an expression of the call, read under `env`, the ordinary reading, and
/// `declaring_model` the model the call's field is contributed to: the class whose body assigns
/// it, which django resolves a string against
///
/// `None` for any other call, or where the model or the field's other arguments can't be told,
/// which leaves the field unpinned
pub(in crate::types) fn lazy_relation_instance_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
    call: &ast::ExprCall,
    expression_type: impl Fn(&ast::Expr) -> Type<'db>,
    declaring_model: impl FnOnce() -> Option<StaticClassLiteral<'db>>,
) -> Option<Type<'db>> {
    if !is_ordinary_reading(db, env) {
        return None;
    }
    let class = callee.as_class_literal()?.as_static()?;
    // a field class that is not generic over its models, as django's own source is without its
    // stubs, has nothing to pin
    if (!is_relation_field_class(db, class)
        && !has_base(db, class, KnownClass::DjangoManyToManyField))
        || class
            .generic_context(db)
            .is_none_or(|generic_context| generic_context.len(db) != 2)
    {
        return None;
    }
    let arguments = FieldConstructorArguments::bind_callee(db, env, callee, call);
    let value = |name: &str| match arguments.get(name) {
        BoundArgument::Absent => Ok(None),
        BoundArgument::Given(value) => Ok(Some(expression_type(value))),
        BoundArgument::Set(ty) => Ok(Some(ty)),
        BoundArgument::Unreadable => Err(()),
    };
    let setting_of = |argument: BoundArgument<'_, 'db>| {
        let BoundArgument::Given(expression) = argument else {
            return None;
        };
        let attribute = expression.as_attribute_expr()?;
        crate::django_settings::is_settings_instance(db, env, expression_type(&attribute.value))
            .then(|| attribute.attr.id.clone())
    };
    let mut declaring_model = Some(declaring_model);
    let mut declaring = None;
    // what an argument naming a model gives: the model it names by name, which may not be
    // found, or else the value itself
    let mut named = |name: &str| -> Result<Option<Named<'db>>, ()> {
        let argument = arguments.get(name);
        if let Some(setting) = setting_of(argument) {
            return Ok(Some(Named::Lazily(setting_model(
                db,
                env.program(db),
                setting,
            ))));
        }
        let Some(ty) = value(name)? else {
            return Ok(None);
        };
        let Some(reference) = ty.as_string_literal() else {
            return Ok(Some(Named::Value(ty)));
        };
        if let Some(model) = declaring_model.take() {
            declaring = model();
        }
        Ok(Some(Named::Lazily(declaring.and_then(|model| {
            lazy_reference_model(db, model, Name::new(reference.value(db)))
        }))))
    };
    let to = named("to").ok()??;
    let through = named("through").ok()?;
    if !matches!(to, Named::Lazily(_)) && !matches!(through, Some(Named::Lazily(_))) {
        // nothing is named by name: the constructor's own binding pins the field
        return None;
    }
    let to = to.into_type()?;
    let through = through.and_then(Named::into_type);
    field_instance_for_model(db, env, class, Some(to), value("null").ok()?, through)
}

/// what a `to` or `through` argument of a relation field gives
#[derive(Clone, Copy)]
enum Named<'db> {
    /// a model named by name, as django's app registry resolves it. `None` where which model
    /// that is can't be told
    Lazily(Option<StaticClassLiteral<'db>>),
    /// the value itself
    Value(Type<'db>),
}

impl<'db> Named<'db> {
    /// the type the field is pinned from, a model class, or `None` where that can't be told
    fn into_type(self) -> Option<Type<'db>> {
        match self {
            Self::Lazily(model) => {
                model.map(|model| Type::ClassLiteral(ClassLiteral::Static(model)))
            }
            Self::Value(ty) => Some(ty),
        }
    }
}

/// the class whose body assigns the call `call`, in the scope `scope`, as the whole value of one
/// of its statements: the model a field the call makes is contributed to. `None` for a call
/// anywhere else, whose field may be contributed to any model, or to none
pub(in crate::types) fn class_assigning_call<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    module: &ParsedModuleRef,
    call: &ast::ExprCall,
) -> Option<StaticClassLiteral<'db>> {
    let class_node = scope.node(db).as_class()?;
    let mut assigned = AssignedCall {
        call: call.range(),
        found: false,
    };
    assigned.visit_body(&class_node.node(module).body);
    if !assigned.found {
        return None;
    }
    let index = semantic_index(db, scope.program_file(db));
    original_class_type(db, index.expect_single_definition(db, class_node))?.as_static()
}

/// finds whether a statement of a class body, outside the functions and classes it defines,
/// assigns the call at `call` as its whole value
struct AssignedCall {
    call: TextRange,
    found: bool,
}

impl StatementVisitor<'_> for AssignedCall {
    fn visit_stmt(&mut self, statement: &ast::Stmt) {
        match statement {
            ast::Stmt::FunctionDef(_) | ast::Stmt::ClassDef(_) => {}
            ast::Stmt::Assign(assign) => self.found |= assign.value.range() == self.call,
            ast::Stmt::AnnAssign(assign) => {
                self.found |= assign
                    .value
                    .as_deref()
                    .is_some_and(|value| value.range() == self.call);
            }
            _ => statement_visitor::walk_stmt(self, statement),
        }
    }
}

/// the model the string `reference` names as the `to` of a relation field `model`'s body
/// declares, as django's `resolve_relation` reads it and the app registry finds it: `"self"` is
/// `model`, `"Model"` a model of `model`'s own app, and `"app_label.Model"` one of the app of
/// that label. read by the ordinary reading
///
/// a field of an abstract model is contributed to each concrete model inheriting it, which
/// django resolves the string against in turn, each in its own app. so the field is pinned only
/// where `model` is certainly concrete
///
/// `None` where that can't be told: `model` may be abstract, the project names no settings
/// module or its app can't be told, or the app registry holds no such model (see
/// [`registered_model`])
#[allow(clippy::needless_pass_by_value)]
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
fn lazy_reference_model<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    reference: Name,
) -> Option<StaticClassLiteral<'db>> {
    let program = model.program_file(db).program(db);
    if program.creation(db).is_some() {
        return None;
    }
    let twin = creation_class(db, model)?;
    if model_abstractness(db, twin) != Some(false) {
        return None;
    }
    if reference == RECURSIVE_RELATIONSHIP {
        return Some(model);
    }
    let settings = db.django_settings_file()?;
    let apps = installed_app_labels(db, settings);
    let (label, name) = match reference.split_once('.') {
        Some((label, name)) => (Cow::Borrowed(label), name),
        None => (
            Cow::Owned(registered_label(db, apps, twin)?),
            reference.as_str(),
        ),
    };
    registered_model(
        db,
        program,
        settings,
        &label,
        name,
        Some(model.program_file(db).file(db)),
    )
}

/// the setting naming the model django authenticates users as
const USER_MODEL_SETTING: &str = "AUTH_USER_MODEL";

/// the module of the alias django-stubs declare the user model by
const USER_MODEL_PLACEHOLDER_MODULE: &str = "django.contrib.auth.models";

/// the alias django-stubs declare the user model by: `_User: TypeAlias = AbstractBaseUser`, which
/// the stubs say stands for the model `AUTH_USER_MODEL` names wherever they spell it, as
/// `get_user_model()`'s `type[_User]` and `HttpRequest.user`'s `_User | AnonymousUser`
const USER_MODEL_PLACEHOLDER: &str = "_User";

/// the model the alias django-stubs declare the user model by stands for, where `definition`,
/// assigning `target`, is that alias: the model `AUTH_USER_MODEL` names, which django's
/// `get_user_model()` returns. `None` where that can't be told, which leaves the stubs'
/// `AbstractBaseUser`
pub(crate) fn user_model_placeholder<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    target: &ast::Expr,
) -> Option<StaticClassLiteral<'db>> {
    if target.as_name_expr()?.id != USER_MODEL_PLACEHOLDER {
        return None;
    }
    let file = definition.file(db);
    if !is_stub_file(db, file)
        || file_to_module(db, definition.program_file(db).resolver_file(db))
            .is_none_or(|module| module.name(db) != USER_MODEL_PLACEHOLDER_MODULE)
    {
        return None;
    }
    setting_model(db, env.program(db), Name::new_static(USER_MODEL_SETTING))
}

/// the model the setting `setting` names once django is set up, as `apps.get_model` finds the
/// one an `"app_label.Model"` string names: `get_user_model()` is
/// `apps.get_model(settings.AUTH_USER_MODEL)`. read by the ordinary reading, in `program`
///
/// `None` where that can't be told: the project names no settings module, the setting's value
/// can't be read or isn't such a string, or the app registry holds no such model (see
/// [`registered_model`])
#[allow(clippy::needless_pass_by_value)]
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _, _| None,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn setting_model<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    setting: Name,
) -> Option<StaticClassLiteral<'db>> {
    if program.creation(db).is_some() {
        return None;
    }
    let settings = db.django_settings_file()?;
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let value = Settings::new(db, importing, settings).string(&setting)?;
    let (label, name) = value.split_once('.')?;
    registered_model(db, program, settings, label, name, None)
}

/// the model django's app registry holds as `label.name` once it is set up with the settings
/// module `settings`, as `apps.get_model` finds it: the app labelled `label` as written, and a
/// model of it whose name is `name` in lower case. read by the ordinary reading, in `program`
///
/// django imports each installed app's `models` module as it is set up, so a model that module
/// binds under its own name is registered to the app it is a model of. that is where it is
/// looked for, and in `declaring_module`, the module of a model whose field names it: that module
/// has run where the field is made, so a model it binds is registered as well. what the model
/// is then never waits on what the other modules django imports mean, which may in turn read the
/// model this gives
///
/// `None` where that can't be told, or django refuses the model: django refuses a label no
/// installed app has, a name no model of that app has (one with another dot among them), two
/// models of one name in an app, an abstract model, and a model swapped out for another by its
/// `swappable` setting. a model registered only from a module neither of those binds it in, and
/// a model whose app can't be told, are not found
fn registered_model<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    settings: File,
    label: &str,
    name: &str,
    declaring_module: Option<File>,
) -> Option<StaticClassLiteral<'db>> {
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let apps = installed_app_labels(db, settings);
    let models_module = apps.app_labelled(label).and_then(|app| {
        let module = ModuleName::new(&format!("{app}.{MODELS_MODULE}"))?;
        resolve_module(db, importing, &module)?.file(db)
    });
    let env = ProgramEnvironment::from_program(program);
    // the app registry looks a model up by its name in lower case
    let name = name.to_lowercase();
    let mut found = None;
    for file in models_module.into_iter().chain(declaring_module) {
        let globals = ProgramFile::new(db, file, program.file_program(db));
        for symbol in place_table(db, global_scope(db, globals)).symbols() {
            if symbol.name().to_lowercase() != name {
                continue;
            }
            let bound =
                imported_symbol(db, &env, ModuleGlobals::File(globals), symbol.name(), None).place;
            if !bound.is_definitely_bound() {
                continue;
            }
            let Some(Type::ClassLiteral(ClassLiteral::Static(model))) =
                bound.ignore_possibly_undefined()
            else {
                continue;
            };
            if !is_model(db, model)
                || model.is_known(db, KnownClass::DjangoModel)
                || model.name(db).to_lowercase() != name
                || !is_registered_as(db, importing, settings, apps, model, label)
            {
                continue;
            }
            // django refuses a second model of the same name in an app
            if found.is_some_and(|found| found != model) {
                return None;
            }
            found = Some(model);
        }
    }
    found
}

/// whether django registers `model`, a model whose name is the one looked up, in the app
/// labelled `label`, and resolves a relation to it there: not abstract, and not swapped out
fn is_registered_as<'db>(
    db: &'db dyn Db,
    importing: ImportingFile<'db>,
    settings: File,
    apps: &InstalledAppLabels,
    model: StaticClassLiteral<'db>,
    label: &str,
) -> bool {
    // what django makes of the class statement is read on the class the creation readings share
    let Some(twin) = creation_class(db, model) else {
        return false;
    };
    if registered_label(db, apps, twin).is_none_or(|own| own != label)
        || model_abstractness(db, twin) == Some(true)
    {
        return false;
    }
    // `Options.swapped`: a model whose `swappable` setting names another model is swapped out
    match meta_option(db, twin, "swappable") {
        MetaOption::Unset => true,
        MetaOption::Set(swappable) => {
            let Some(swappable) = swappable.as_string_literal() else {
                return false;
            };
            let swappable = swappable.value(db);
            let values = Settings::new(db, importing, settings);
            let swapped_for = values.value(swappable).cloned();
            if values
                .into_undecided()
                .iter()
                .any(|undecided| undecided == swappable)
            {
                return false;
            }
            match swapped_for {
                None | Some(SettingValue::None) => true,
                Some(SettingValue::Str(swapped_for, _)) if swapped_for.is_empty() => true,
                Some(SettingValue::Str(swapped_for, _)) => {
                    swapped_for.split_once('.').is_some_and(|(own, object)| {
                        own == label && object.to_lowercase() == model.name(db).to_lowercase()
                    })
                }
                Some(_) => false,
            }
        }
        MetaOption::Unreadable => false,
    }
}

/// the label of the app django registers `model`, a class of the creation readings, to: its
/// `Meta.app_label`, or else the label of the installed app containing its module. `None` where
/// that can't be told
fn registered_label(
    db: &dyn Db,
    apps: &InstalledAppLabels,
    model: StaticClassLiteral<'_>,
) -> Option<String> {
    match meta_option(db, model, "app_label") {
        MetaOption::Unset => {
            let module = file_to_module(db, model.program_file(db).resolver_file(db))?;
            apps.label_of_module(module.name(db).as_str())
                .map(str::to_owned)
        }
        MetaOption::Set(value) => Some(value.as_string_literal()?.value(db).to_owned()),
        MetaOption::Unreadable => None,
    }
}

/// `model`, a model of `program` read from the module python runs, as the code of `program`
/// sees it: the class of the same name in its module as the program resolves the module, which
/// is a stub of it where there is one. django names a model by its module and class name
fn as_seen<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    importing: ImportingFile<'db>,
    model: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let program_file = model.program_file(db);
    let module = file_to_module(db, program_file.resolver_file(db))?;
    let seen = resolve_module(db, importing, module.name(db))?.file(db)?;
    if seen == program_file.file(db) {
        return Some(model);
    }
    let definition =
        module_global_definition(db, ProgramFile::new(db, seen, program), model.name(db))?;
    match binding_type(db, definition) {
        Type::ClassLiteral(ClassLiteral::Static(seen)) => Some(seen),
        _ => None,
    }
}

/// whether a class statement of `file` may make a model: a module none of whose class statements
/// makes one declares no relation, and its classes need no creation reading. so an `admin.py` or
/// a `views.py` the walk reaches is not read again, along with the parts of django its classes
/// inherit from
///
/// django's `ModelBase.__new__` runs from the class statement itself, decided by its bases and
/// metaclass, before any decorator runs, and the class it makes is a model where one of its
/// bases is. so this reads each statement's bases, and never its decorators or its body, which
/// keeps it from changing as a method body is edited. it may only say a module makes no model
/// where it can show that: whatever it can't tell counts as a model
///
/// reading a base of another module may read a model's reverse accessors, which the relations
/// this filters give, so the fixpoint starts from a module that may make one
#[salsa::tracked(
    returns(copy),
    cycle_initial = |_, _, _, _| true,
    heap_size = ruff_memory_usage::heap_size,
)]
fn may_make_models(db: &dyn Db, file: File) -> bool {
    let program_file = db.program_file(file);
    let module = parsed_module(db, program_file.python_file(db)).load(db);
    let model = SemanticModel::new(db, program_file);
    let mut statements = ClassStatements::default();
    statements.visit_body(module.suite());
    let mut reading = BaseReading {
        db,
        model: &model,
        module: &module,
        file,
        visiting: FxHashSet::default(),
    };
    statements
        .classes
        .into_iter()
        .any(|class| reading.class_may_make_model(class))
}

/// reads the bases of the class statements of one module for [`may_make_models`]
struct BaseReading<'a, 'db> {
    db: &'db dyn Db,
    model: &'a SemanticModel<'db>,
    module: &'a ParsedModuleRef,
    file: File,
    /// the class statements of the module whose bases are being read, against a class graph
    /// that loops, as `class A(B)` and `class B(A)` in code that never runs do
    visiting: FxHashSet<TextRange>,
}

impl BaseReading<'_, '_> {
    /// whether the class `class` makes may be a model
    fn class_may_make_model(&mut self, class: &ast::StmtClassDef) -> bool {
        // a basedpython class's injected base, and a metaclass, are not read here
        if class.has_injected_base()
            || class
                .arguments
                .as_deref()
                .is_some_and(|arguments| arguments.find_keyword("metaclass").is_some())
        {
            return true;
        }
        if !self.visiting.insert(class.range()) {
            // a statement whose bases are already being read adds nothing to what they say
            return false;
        }
        let may = class
            .bases()
            .iter()
            .any(|base| self.base_may_be_model(base));
        self.visiting.remove(&class.range());
        may
    }

    /// whether the class `base`, a base of a class statement of the module, names may be a model
    fn base_may_be_model(&mut self, base: &ast::Expr) -> bool {
        let db = self.db;
        match base {
            ast::Expr::Name(name) => {
                let definitions = definitions_for_name(
                    self.model,
                    name.id.as_str(),
                    ast::AnyNodeRef::ExprName(name),
                    ImportAliasResolution::ResolveAliases,
                );
                // a name nothing binds may be anything
                definitions.is_empty()
                    || definitions
                        .iter()
                        .any(|definition| self.definition_may_be_model(definition))
            }
            ast::Expr::Attribute(attribute) => {
                let ast::Expr::Name(value) = &*attribute.value else {
                    return true;
                };
                let definitions = definitions_for_name(
                    self.model,
                    value.id.as_str(),
                    ast::AnyNodeRef::ExprName(value),
                    ImportAliasResolution::ResolveAliases,
                );
                let [ResolvedDefinition::Module(module)] = definitions.as_slice() else {
                    return true;
                };
                module_global_definition(db, *module, attribute.attr.as_str()).is_none_or(
                    |definition| {
                        self.definition_may_be_model(&ResolvedDefinition::Definition(definition))
                    },
                )
            }
            _ => true,
        }
    }

    /// whether what `definition`, a binding reaching a base, binds may be a model
    fn definition_may_be_model(&mut self, definition: &ResolvedDefinition<'_>) -> bool {
        let db = self.db;
        let ResolvedDefinition::Definition(definition) = definition else {
            return true;
        };
        if definition.file(db) == self.file {
            // a class statement of this module is read through its own bases. any other
            // binding, an assignment or an import among them, may bind anything
            return match definition.kind(db) {
                DefinitionKind::Class(class) => {
                    let module = self.module;
                    self.class_may_make_model(class.node(module))
                }
                _ => true,
            };
        }
        // another module's class, as the ordinary reading reads it
        match binding_type(db, *definition) {
            Type::ClassLiteral(ClassLiteral::Static(class)) => is_model(db, class),
            _ => true,
        }
    }
}

fn is_stub_file(db: &dyn Db, file: File) -> bool {
    matches!(file.path(db).extension(), Some("pyi" | "byi"))
}

/// the reverse accessors the relations [`project_relations_for`] gives add to `class`, a class
/// of the creation readings, once django is set up, each with the model declaring the relation
/// and what the accessor reads as: an accessor django may add is given where no certain one has
/// its name. read only by the ordinary reading, which alone knows the modules django imports
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn project_accessors<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> FxIndexMap<Name, (StaticClassLiteral<'db>, Accessor<'db>)> {
    let mut accessors = FxIndexMap::default();
    if !has_reverse_accessors(db, class) {
        return accessors;
    }
    let (_, relations) = project_relations_for(db, class);
    for certain in [true, false] {
        for relation in &relations {
            if relation.certain == certain
                && let Some((pattern, accessor)) = reverse_accessor_of(relation, class)
                && let Some(name) = pattern.as_literal()
            {
                accessors
                    .entry(Name::new(name))
                    .or_insert((relation.source, accessor));
            }
        }
    }
    accessors.shrink_to_fit();
    accessors
}

/// the relations of the modules django imports that the ordinary reading adds to those of the
/// module of `class`, a class of the creation readings: where that module is among them, all of
/// them, with every string `to` resolved, which stand for its own; otherwise those of the other
/// modules. with whether they stand for the module's own
fn project_relations_for<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> (bool, Vec<&'db DeclaredRelation<'db>>) {
    let file = class.program_file(db);
    let own_file = file.file(db);
    let Some(project) = project_relations(db, file.program(db)).as_ref() else {
        return (false, Vec::new());
    };
    if project.files.contains(&own_file) {
        return (true, project.relations.iter().collect());
    }
    (
        false,
        project
            .relations
            .iter()
            .filter(|relation| relation.source.program_file(db).file(db) != own_file)
            .collect(),
    )
}

/// whether the ordinary reading reads the relations of the module of `class` from the modules
/// django imports, rather than from the module alone
fn project_holds_module<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    let file = class.program_file(db);
    project_relations(db, file.program(db))
        .as_ref()
        .is_some_and(|project| project.files.contains(&file.file(db)))
}

/// whether `env` is the ordinary reading, the one that knows the modules django imports
fn is_ordinary_reading(db: &dyn Db, env: &ProgramEnvironment<'_>) -> bool {
    env.program(db).creation(db).is_none()
}

/// whether a name `class`, a class of the creation readings, does not have may still be a
/// reverse accessor django adds to it: where the settings module the project is set up from
/// can't be read, or not all of the apps it installs, a module the checker doesn't read may
/// declare a relation to any model
fn reverse_accessors_open<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    project_relations(db, class.program_file(db).program(db))
        .as_ref()
        .is_none_or(|project| !project.complete)
}

/// the relations every model of the module `file`, a file of the creation
/// readings, declares
///
/// a model a function body makes is made only if the function is called, so
/// django may or may not register its relations
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn module_relations<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Box<[DeclaredRelation<'db>]> {
    let _reading = ReadingGuard::enter(db, file.program(db));
    module_models(db, file)
        .iter()
        .flat_map(|model| {
            let made_at_import = model.statement.is_some();
            model_relations(db, model.model)
                .iter()
                .map(move |relation| DeclaredRelation {
                    certain: relation.certain && made_at_import,
                    ..relation.clone()
                })
        })
        .collect()
}

/// the model declaring the relation whose reverse accessor named `name` django adds to the model
/// `known` is about, a class of the creation readings, and what the accessor reads as
fn reverse_accessor_source<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known: Known<'db>,
    name: &str,
) -> Option<(StaticClassLiteral<'db>, Accessor<'db>)> {
    let ordinary = is_ordinary_reading(db, env);
    let from_project = || {
        ordinary
            .then(|| project_accessors(db, known.twin).get(name).copied())
            .flatten()
    };
    if ordinary && project_holds_module(db, known.twin) {
        from_project()
    } else {
        reverse_accessor_up_to(db, known.twin, known.horizon, name)
            .or_else(|| labelled_reverse_accessor(db, known.twin, known.horizon, name))
            .or_else(from_project)
    }
}

/// the declarations of the fields django adds the member `name` of the model `class` for, where
/// nothing declares the member itself: the field an attname (`author_id`) holds the column of, the
/// field a `get_<field>_display()`, `get_next_by_<field>()` or `get_previous_by_<field>()` method
/// is added for, a field whose `name=` installs it under `name`, and the relation field another
/// model declares whose reverse accessor is `name`
pub(in crate::types) fn synthesized_member_declaration<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<Definition<'db>> {
    if !is_model(db, class) || class.is_known(db, KnownClass::DjangoModel) {
        return None;
    }
    let known = known(db, env, class)?;
    let fields = class.fields(db, None, CodeGeneratorKind::Django);
    if fields.contains_key(name) && !is_renamed_field(db, &fields[name], name) {
        return None;
    }
    let field_named = |field_name: &str| fields.get(field_name)?.first_declaration;
    if synthesized_field_attribute(db, env, known, class, fields, name).is_some() {
        if let Some(field) = fields.get(name) {
            return field.first_declaration;
        }
        return attname_declaration(db, env, class, name);
    }
    if synthesized_model_method(db, env, known, class, fields, name).is_some() {
        return field_named(
            name.strip_circumfix("get_", "_display")
                .or_else(|| name.strip_prefix("get_next_by_"))
                .or_else(|| name.strip_prefix("get_previous_by_"))?,
        );
    }
    let (source, _) = reverse_accessor_source(db, env, known, name)?;
    let mut declaring = relations_declared_by(db, env, known, source)
        .filter(|relation| {
            relation.target.is_some()
                && relation.may_point_at(known.twin)
                && relation
                    .accessor
                    .as_ref()
                    .is_some_and(|(pattern, _)| pattern.matches(name))
        })
        .map(|relation| relation.field.clone());
    let field = declaring.next()??;
    if declaring.any(|other| other.as_ref() != Some(&field)) {
        return None;
    }
    field_declaration(db, source, &field).map(|(definition, _)| definition)
}

/// the declaration of the to-one relation of the model `class` whose attname is `name`, `author`
/// for `author_id`, where nothing declares `name` itself. django's attname is always
/// `<name>_id`, whatever the relation's `db_column` says
pub(in crate::types) fn attname_declaration<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<Definition<'db>> {
    if !is_model(db, class) || class.is_known(db, KnownClass::DjangoModel) {
        return None;
    }
    let fields = class.fields(db, None, CodeGeneratorKind::Django);
    if fields.contains_key(name) {
        return None;
    }
    match synthesized_value(db, env, known(db, env, class)?, class, fields, name)? {
        SynthesizedValue::Column(_) => fields.get(name.strip_suffix("_id")?)?.first_declaration,
        SynthesizedValue::KeyAlias(_)
        | SynthesizedValue::ParentLink(_)
        | SynthesizedValue::PossibleParentLink => None,
    }
}

/// the declaration of the field the member `name` django adds to the model `class` is spelled
/// from, where nothing declares the member itself, with the range of the field's name in `name`:
/// `author` in `author_id`, `color` in `get_color_display` and `published` in
/// `get_next_by_published`. django spells an attname, `get_<name>_display()`,
/// `get_next_by_<name>()` and `get_previous_by_<name>()` from the field's name, so a rename of the
/// field respells them
pub(in crate::types) fn field_spelled_member_declaration<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Option<(Definition<'db>, Range<usize>)> {
    if let Some(declaration) = attname_declaration(db, env, class, name) {
        return Some((declaration, 0..name.strip_suffix("_id")?.len()));
    }
    // the members of a field's own, the attname read above aside
    FIELD_SPELLED_MEMBERS.iter().find_map(|(prefix, suffix)| {
        let field = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
        if prefix.is_empty() || field.is_empty() {
            return None;
        }
        let declaration = synthesized_member_declaration(db, env, class, name)?;
        let fields = class.fields(db, None, CodeGeneratorKind::Django);
        (fields.get(field)?.first_declaration? == declaration)
            .then_some((declaration, prefix.len()..prefix.len() + field.len()))
    })
}

/// the prefixes and suffixes django spells a member it adds for a field with around the field's
/// name: the attname `<name>_id`, `get_<name>_display()`, `get_next_by_<name>()` and
/// `get_previous_by_<name>()`
pub const FIELD_SPELLED_MEMBERS: [(&str, &str); 4] = [
    ("", "_id"),
    ("get_", "_display"),
    ("get_next_by_", ""),
    ("get_previous_by_", ""),
];

/// the relations the model `source`, a class of the creation readings, declares, among those the
/// reading of `known`'s model knows
fn relations_declared_by<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known: Known<'db>,
    source: StaticClassLiteral<'db>,
) -> impl Iterator<Item = &'db DeclaredRelation<'db>> + 'a
where
    'db: 'a,
{
    let project = if is_ordinary_reading(db, env) {
        project_relations_for(db, known.twin).1
    } else {
        Vec::new()
    };
    project
        .into_iter()
        .chain(module_relations(db, source.program_file(db)).iter())
        .filter(move |relation| relation.source == source)
}

/// the type of the reverse accessor named `name` of the model `known` is about:
/// `RelatedManager[Source]`, `Source` for one-to-one, `ManyRelatedManager[Source,
/// Through]` for a many-to-many
fn reverse_accessor_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known: Known<'db>,
    name: &str,
) -> Option<Type<'db>> {
    let (source, accessor) = reverse_accessor_source(db, env, known, name)?;
    let source = known.class(db, source)?;
    let source_instance = Type::instance(db, env, source.default_specialization(db));
    match accessor {
        Accessor::Instance => Some(source_instance),
        // django builds each manager class as it adds the accessor, so its type is
        // the stubs' to give: without them it is unknown, though the accessor is there
        Accessor::Manager => {
            Some(related_manager_instance(db, env, source_instance).unwrap_or_else(Type::unknown))
        }
        Accessor::ManyManager { through } => {
            let through = match through {
                Some(through) => Type::instance(
                    db,
                    env,
                    known.class(db, through)?.default_specialization(db),
                ),
                None => Type::unknown(),
            };
            Some(
                many_related_manager_instance(db, env, source_instance, through)
                    .unwrap_or_else(Type::unknown),
            )
        }
    }
}

/// the reverse accessor named `name` that a relation whose related name holds an
/// `%(app_label)s` may add to `class`, a class of the creation readings, for the relations
/// [`relations_up_to`] reads: whether it does depends on the label the app registry gives the
/// declaring model, so it is given wherever some label makes the related name spell `name`
fn labelled_reverse_accessor<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    horizon: Option<u32>,
    name: &str,
) -> Option<(StaticClassLiteral<'db>, Accessor<'db>)> {
    if !has_reverse_accessors(db, class) {
        return None;
    }
    relations_up_to(db, class, horizon)
        .into_iter()
        .find_map(|relation| {
            let (pattern, accessor) = reverse_accessor_of(relation, class)?;
            (pattern.as_literal().is_none() && pattern.matches(name))
                .then_some((relation.source, accessor))
        })
}

/// what a lookup segment that names no field of a model can still name: a
/// relation another model declares to it
enum ReverseRelation<'db> {
    /// a relation `source` declares; the lookup continues on `source`. `listed` is whether
    /// `Options.get_fields()` lists it, which leaves a hidden relation out, `false` too where
    /// whether it is hidden can't be read
    Known {
        source: StaticClassLiteral<'db>,
        listed: bool,
        /// the attribute of `source` declaring the relation, `None` for a parent link django
        /// adds itself
        field: Option<Name>,
    },
    /// a relation in the model's own module might be named so, but which model
    /// it points at, or what its name is, can't be told
    Undetermined,
    /// nothing in the model's module is named so
    None,
}

/// the models whose reverse relations [`reverse_relation`] finds for `known_model`: the concrete
/// models of its mro up to `Model`, itself included, each with the relations the reading knows to
/// be declared in the modules that may declare one to it. `None` for a model the reading doesn't
/// know, whose relations can't be told
fn reverse_relation_holders<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known_model: Known<'db>,
) -> Vec<(
    StaticClassLiteral<'db>,
    Option<Vec<&'db DeclaredRelation<'db>>>,
)> {
    let ordinary = is_ordinary_reading(db, env);
    let mut holders = Vec::new();
    for ancestor in known_model
        .twin
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
    {
        if ancestor.is_known(db, KnownClass::DjangoModel) {
            break;
        }
        if !is_model(db, ancestor) {
            continue;
        }
        let Some(known_ancestor) = known(db, env, ancestor) else {
            holders.push((ancestor, None));
            continue;
        };
        if is_abstract_model(db, ancestor) {
            continue;
        }
        let relations = if ordinary {
            let (own, mut from_project) = project_relations_for(db, ancestor);
            if !own {
                from_project.extend(relations_up_to(db, ancestor, known_ancestor.horizon));
            }
            from_project
        } else {
            relations_up_to(db, ancestor, known_ancestor.horizon)
        };
        holders.push((ancestor, Some(relations)));
    }
    holders
}

/// the query names spelled out by the relations [`reverse_relation`] reads for `model`, each
/// once, in the order the relations are declared. [`reverse_relation`] tells which of them a
/// lookup spans
fn reverse_query_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
) -> Vec<Name> {
    let Some(known_model) = known(db, env, model) else {
        return Vec::new();
    };
    let mut names = FxIndexSet::default();
    for (ancestor, relations) in reverse_relation_holders(db, env, known_model) {
        for relation in relations.into_iter().flatten() {
            if relation.may_point_at(ancestor)
                && !relation.hidden
                && let Some(name) = relation
                    .query_name
                    .as_ref()
                    .and_then(NamePattern::as_literal)
            {
                names.insert(Name::new(name));
            }
        }
    }
    names.into_iter().collect()
}

/// the names a segment of a field path read on `model` may be: the fields it declares or
/// inherits, the members django adds to it (`pk`, `id`, the attnames, the parent links, the
/// reverse accessors, the display methods) and the query names of the relations declared to it,
/// each once. which of them a reading takes is the reading's to say
fn segment_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
) -> Vec<Name> {
    let fields = model.fields(db, None, CodeGeneratorKind::Django);
    let mut names: FxIndexSet<Name> = fields.keys().cloned().collect();
    names.extend(synthesized_member_names(db, env, model, fields));
    names.extend(reverse_query_names(db, env, model));
    names.into_iter().collect()
}

/// the reverse relation `name` spans in a lookup on `model`. django's
/// `Options.get_field` finds the relations declared to the model itself and to
/// the concrete models it inherits from, under each relation's query name
///
/// of a parent's relations, `Options._get_fields` leaves out each parent link
/// that points at a model other than the one the lookup is on (its concrete
/// model): a child does not span its parent's links to its other children, nor
/// its own parent's link to itself
///
/// the reading of `env` knows the relations declared to a model as far as it
/// knows what django adds to it: a relation it can't tell is registered may be
/// the one named so
fn reverse_relation<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> ReverseRelation<'db> {
    reverse_relation_named(db, env, model, name, RelationName::Query)
}

/// the reverse relation whose accessor django adds to `model` as `name`, as [`reverse_relation`]
/// finds one by its query name
fn reverse_relation_by_accessor<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> ReverseRelation<'db> {
    reverse_relation_named(db, env, model, name, RelationName::Accessor)
}

/// the name a relation another model declares is read by
#[derive(Clone, Copy)]
enum RelationName {
    /// the query name a lookup spans it by
    Query,
    /// the name of the accessor django adds to the model, which `prefetch_related()` reads
    Accessor,
}

/// [`reverse_relation`], for the relation named `name` by its `by` name
fn reverse_relation_named<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
    by: RelationName,
) -> ReverseRelation<'db> {
    let Some(known_model) = known(db, env, model) else {
        return ReverseRelation::Undetermined;
    };
    let concrete = concrete_model(db, known_model.twin);
    let ordinary = is_ordinary_reading(db, env);
    let mut undetermined = false;
    for (ancestor, relations) in reverse_relation_holders(db, env, known_model) {
        let Some(relations) = relations else {
            undetermined = true;
            continue;
        };
        for relation in relations {
            let relation_name = match by {
                RelationName::Query => relation.query_name.as_ref(),
                RelationName::Accessor if relation.hidden => continue,
                RelationName::Accessor => relation.accessor_name.as_ref(),
            };
            let names_it = relation_name.is_none_or(|relation_name| relation_name.matches(name));
            if !names_it || !relation.may_point_at(ancestor) {
                continue;
            }
            let visible = match relation.parent_link {
                Some(false) => Some(true),
                _ if concrete == Some(ancestor) => Some(true),
                Some(true) if concrete.is_some() => Some(false),
                _ => None,
            };
            match visible {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    undetermined = true;
                    continue;
                }
            }
            match relation.target {
                Some(_)
                    if relation.certain
                        && relation_name.and_then(NamePattern::as_literal) == Some(name) =>
                {
                    match known_model.class(db, relation.source) {
                        Some(source) => {
                            return ReverseRelation::Known {
                                source,
                                // a related name that hides the relation names no accessor
                                listed: relation.accessor_name.is_some(),
                                field: relation.field.clone(),
                            };
                        }
                        None => undetermined = true,
                    }
                }
                // a string reference may point here, and a relation django may
                // not register may be named so
                Some(_) | None => undetermined = true,
            }
        }
    }
    if undetermined || (ordinary && reverse_accessors_open(db, known_model.twin)) {
        ReverseRelation::Undetermined
    } else {
        ReverseRelation::None
    }
}

/// the `(_To, _Through)` specialization of a `ManyToManyField` instance — its
/// target model and through model (the latter `Unknown` for an implicit table)
fn m2m_target_and_through<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field_ty: Type<'db>,
) -> Option<(Type<'db>, Type<'db>)> {
    let ClassType::Generic(alias) = nominal_class(db, env, field_ty)? else {
        return None;
    };
    let [target, through] = alias.specialization(db).types(db) else {
        return None;
    };
    Some((*target, *through))
}

/// `ManyRelatedManager[source, through]` from the stubs' `related_descriptors`
/// module, or `None` when it doesn't resolve (degrade to no accessor)
fn many_related_manager_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    source: Type<'db>,
    through: Type<'db>,
) -> Option<Type<'db>> {
    let manager = known_module_symbol(
        db,
        env,
        KnownModule::DjangoDbModelsFieldsRelatedDescriptors,
        "ManyRelatedManager",
    )
    .place
    .ignore_possibly_undefined()?;
    let class = manager.as_class_literal()?.as_static()?;
    let generic_context = class.generic_context(db)?;
    let args = match generic_context.len(db) {
        1 => vec![source],
        2 => vec![source, through],
        _ => return None,
    };
    let class_type =
        class.apply_specialization(db, |generic_context| generic_context.specialize(db, args));
    Some(Type::instance(db, env, class_type))
}

/// `RelatedManager[source]` from the stubs' `related_descriptors` module,
/// or `None` when it doesn't resolve (degrade to no accessor)
fn related_manager_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    source: Type<'db>,
) -> Option<Type<'db>> {
    let manager = known_module_symbol(
        db,
        env,
        KnownModule::DjangoDbModelsFieldsRelatedDescriptors,
        "RelatedManager",
    )
    .place
    .ignore_possibly_undefined()?;
    let class = manager.as_class_literal()?.as_static()?;
    let generic_context = class.generic_context(db)?;
    // later stubs give the manager the queryset class it makes as a type parameter of its own,
    // after the model's, whose default is the model's own queryset
    let mut variables = generic_context.variables(db);
    variables.next()?;
    if !variables.all(|variable| variable.default_type(db).is_some()) {
        return None;
    }
    let types: Vec<_> = std::iter::once(Some(source))
        .chain(std::iter::repeat_n(None, generic_context.len(db) - 1))
        .collect();
    let class_type = class.apply_specialization(db, |generic_context| {
        generic_context.specialize_partial(db, types)
    });
    Some(Type::instance(db, env, class_type))
}

/// the member names `synthesized_model_attribute` can synthesize for
/// `class`, for member listing (IDE completions)
pub(in crate::types) fn synthesized_member_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    fields: &FxIndexMap<Name, Field<'db>>,
) -> Vec<Name> {
    let Some(known) = known(db, env, class) else {
        return Vec::new();
    };
    if class.is_known(db, KnownClass::DjangoModel) {
        return Vec::new();
    }
    let mut names = synthesized_creation_member_names(db, known, class);
    if is_abstract_model(db, known.twin) {
        if has_declared_primary_key(db, known) {
            names.push(Name::new_static("pk"));
        }
        return names;
    }
    names.push(Name::new_static("pk"));
    if !has_explicit_primary_key(fields) {
        names.push(Name::new_static("id"));
    }
    for (name, field) in fields {
        if is_renamed_field(db, field, name) {
            names.push(name.clone());
        }
        if is_relation_field_instance(db, env, field.declared_ty) {
            names.push(Name::new(format!("{name}_id")));
        }
        if has_display_method(field) {
            names.push(Name::new(format!("get_{name}_display")));
        }
        if has_date_navigation_methods(db, env, field) {
            names.push(Name::new(format!("get_next_by_{name}")));
            names.push(Name::new(format!("get_previous_by_{name}")));
        }
    }
    for (name, target) in known_parent_link_names(db, known) {
        if target.is_some() {
            names.push(name.clone());
            names.push(Name::new(format!("{name}_id")));
        }
    }
    let ordinary = is_ordinary_reading(db, env);
    if !(ordinary && project_holds_module(db, known.twin)) {
        names.extend(reverse_accessor_names_up_to(db, known.twin, known.horizon));
    }
    if ordinary {
        names.extend(project_accessors(db, known.twin).keys().cloned());
    }
    names
}

/// extra keyword parameters django's `Model.__init__` accepts beyond the
/// names of the fields the model declares: the automatic `id`, the `pk` alias,
/// the `<field>_id` attnames, the parent links with their attnames, and the
/// properties with a setter. each takes what assigning the attribute does. all
/// optional, and all but the properties none-able — requiredness is a `save`
/// concern
pub(in crate::types) fn extra_constructor_parameters<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    fields: &FxIndexMap<Name, Field<'db>>,
) -> Vec<(Name, Type<'db>)> {
    let mut extras = Vec::new();
    let Some(known) = known(db, env, class) else {
        return extras;
    };
    let optional = |ty| UnionType::from_two_elements(db, env, ty, Type::none(db, env));
    if !fields.contains_key("id")
        && let Some(SynthesizedValue::Column(id)) =
            synthesized_value(db, env, known, class, fields, "id")
    {
        extras.push((Name::new_static("id"), optional(id.write)));
    }
    if !fields.contains_key("pk") {
        extras.push((
            Name::new_static("pk"),
            optional(primary_key_attribute(db, env, class).write),
        ));
    }
    for (name, field) in fields {
        let Some(attname) = attname_attribute(db, env, field) else {
            continue;
        };
        let attname_name = Name::new(format!("{name}_id"));
        if fields.contains_key(&attname_name) {
            continue;
        }
        extras.push((attname_name, optional(attname.write)));
    }
    for (link, target) in known_parent_link_names(db, known) {
        // a link django may not add is given too, taking anything
        let (link_ty, attname_ty) = match target {
            Some(target) => (
                Type::instance(db, env, target.default_specialization(db)),
                primary_key_attribute(db, env, target).write,
            ),
            None => (Type::unknown(), Type::unknown()),
        };
        let attname = Name::new(format!("{link}_id"));
        for (name, ty) in [(link.clone(), link_ty), (attname, attname_ty)] {
            if fields.contains_key(&name) || extras.iter().any(|(extra, _)| *extra == name) {
                continue;
            }
            extras.push((name, optional(ty)));
        }
    }
    extras.extend(property_constructor_parameters(db, env, class));
    extras
}

/// the properties `Model.__init__` sets from the keywords left over once the fields have taken
/// theirs: the names `_meta._property_names` gives, each the first a class of the mro binds,
/// where what it binds is a `property`. each takes what assigning the property does. one without
/// a setter is no parameter: django's `setattr` raises `AttributeError` for it
///
/// django reads the classes as they run, so a class a stub declares is read from the class the
/// stub describes in the runtime module, and one without such a class adds no name
fn property_constructor_parameters<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Vec<(Name, Type<'db>)> {
    let instance = Type::instance(db, env, class.default_specialization(db));
    let mut parameters = Vec::new();
    let mut seen = FxHashSet::default();
    for base in class.iter_mro(db, None).filter_map(ClassBase::into_class) {
        let Some(literal) = base.class_literal(db).as_static() else {
            continue;
        };
        let body = literal.body_scope(db);
        let (body, body_env) = if body.file(db).is_stub(db) {
            let Some(runtime) = runtime_class_body(db, literal.definition(db)) else {
                continue;
            };
            (runtime, ProgramEnvironment::from_scope(runtime))
        } else {
            (body, env.clone())
        };
        let property = KnownClass::Property.to_instance(db, &body_env);
        let table = place_table(db, body);
        let use_def = use_def_map(db, body);
        for (symbol, bindings) in use_def.all_end_of_scope_symbol_bindings() {
            let name = table.symbol(symbol).name();
            let Some(ty) = place_from_bindings(db, &body_env, bindings)
                .place
                .ignore_possibly_undefined()
            else {
                continue;
            };
            if !seen.insert(name.clone()) || !ty.is_subtype_of(db, &body_env, property) {
                continue;
            }
            if let Type::PropertyInstance(property) = ty
                && property.setter(db).is_none()
            {
                continue;
            }
            let write = attribute_write_requirement(db, env, instance, name, None)
                .write_type(db, env)
                .unwrap_or_else(Type::unknown);
            parameters.push((name.clone(), write));
        }
    }
    parameters
}

// ---------------------------------------------------------------------------
// queryset / manager call validation
//
// django's `filter`/`get`/`create`/… accept `**kwargs: Any` in the stubs; the
// mypy plugin validates them against the model's fields at the call site. we
// re-derive the same checks statically from the field list. everything here is
// deliberately conservative — an unrecognized lookup, a relation to a model we
// can't resolve, or a non-literal key all degrade to "no problem" rather than
// risk a false positive on valid code (custom lookups, lazy references)
// ---------------------------------------------------------------------------

/// the `M` of the `Manager[M]` or `QuerySet[M, _]` the class of a manager or queryset instance
/// derives from, `class ItemQuerySet(QuerySet[Item])` and the class `from_queryset` makes from it
/// included
fn queryset_or_manager_model_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    self_instance: Type<'db>,
) -> Option<Type<'db>> {
    let (self_instance, _) = split_added_names(db, env, self_instance);
    let class = nominal_class(db, env, self_instance)?;
    let base = class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find(|base| {
            base.is_known(db, KnownClass::DjangoManager)
                || base.is_known(db, KnownClass::DjangoQuerySet)
        })?;
    let ClassType::Generic(alias) = base else {
        return None;
    };
    alias
        .specialization(db)
        .types(db)
        .first()
        .map(|model| model.erase_restriction(db))
}

/// the model a manager or queryset instance is of, where that is one model: `None` for a queryset
/// of a type variable, which is of whichever model the variable stands for
pub(in crate::types) fn queryset_or_manager_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    self_instance: Type<'db>,
) -> Option<StaticClassLiteral<'db>> {
    match queryset_or_manager_model_type(db, env, self_instance)? {
        Type::TypeVar(_) => None,
        model_instance => instance_model(db, env, model_instance),
    }
}

/// the models a lookup through a manager or queryset instance is checked against: the model it is
/// of, and for a queryset of a type variable, the model the variable is bound to, or each model
/// it is constrained to, as attribute access on a value of the variable is checked
///
/// a type variable django-stubs' mypy plugin gave a queryset or manager class that names no model
/// (`class CrateQuerySet(models.QuerySet)`) stands for whichever model the class is used with, so
/// a lookup through it is checked against none, as the plugin checks it against none
pub(in crate::types) fn queryset_or_manager_lookup_models<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    self_instance: Type<'db>,
) -> Vec<StaticClassLiteral<'db>> {
    let Some(model_instance) = queryset_or_manager_model_type(db, env, self_instance) else {
        return Vec::new();
    };
    let Type::TypeVar(variable) = model_instance else {
        return instance_model(db, env, model_instance)
            .into_iter()
            .collect();
    };
    if is_implicit_model_parameter(db, variable) {
        return Vec::new();
    }
    match variable.typevar(db).bound_or_constraints(db, env) {
        Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
            instance_model(db, env, bound).into_iter().collect()
        }
        Some(TypeVarBoundOrConstraints::Constraints(constraints)) => constraints
            .elements(db)
            .iter()
            .filter_map(|constraint| instance_model(db, env, *constraint))
            .collect(),
        None => Vec::new(),
    }
}

/// the model class `model_instance` is an instance of
fn instance_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model_instance: Type<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let model = instance_static_class(db, env, model_instance)?;
    is_model(db, model).then_some(model)
}

/// whether `variable` is a type parameter of a queryset or manager class that names no model,
/// one django-stubs' mypy plugin gave it with the type parameters of the base its header writes
/// without type arguments ([`implicitly_generic_base`])
fn is_implicit_model_parameter<'db>(db: &'db dyn Db, variable: BoundTypeVarInstance<'db>) -> bool {
    let Some(definition) = variable.binding_context(db).definition() else {
        return false;
    };
    matches!(definition.kind(db), DefinitionKind::Class(_))
        && original_class_type(db, definition)
            .and_then(ClassLiteral::as_static)
            .is_some_and(|class| class.implicitly_generic_base_index(db).is_some())
}

/// how a `Manager`/`QuerySet` method treats its arguments, for validation
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum QuerysetMethodKind {
    /// `**kwargs` are field lookups (`name__startswith="x"`)
    Lookup,
    /// `**kwargs` are field assignments (`create(name="x")`)
    Create,
    /// positional `*args` are literal field-name strings (`order_by("name")`)
    FieldNames,
    /// `**kwargs` are field assignments `update()` makes in the database
    Update,
    /// the `fields` argument lists the fields `bulk_update()` writes
    BulkUpdate,
    /// positional `*args` are relation paths `select_related` follows
    SelectRelated,
    /// positional `*args` are attribute paths, or `Prefetch` objects, `prefetch_related` follows
    PrefetchRelated,
    /// `**kwargs` name the expressions `annotate()` and `alias()` add
    Annotate,
    /// `**kwargs` name the aggregates `aggregate()` computes
    Aggregate,
    /// `update_fields` and `unique_fields` name the fields `bulk_create()` resolves a conflict on
    BulkCreate,
    /// `field_name` names the field `in_bulk()` keys the rows by
    InBulk,
    /// the first argument names the field `dates()` and `datetimes()` truncate
    Dates,
}

fn queryset_method_kind(name: &str) -> Option<QuerysetMethodKind> {
    match name {
        "filter" | "get" | "exclude" | "get_or_create" | "update_or_create" | "aget"
        | "aget_or_create" | "aupdate_or_create" => Some(QuerysetMethodKind::Lookup),
        "create" | "acreate" => Some(QuerysetMethodKind::Create),
        "update" | "aupdate" => Some(QuerysetMethodKind::Update),
        "bulk_update" | "abulk_update" => Some(QuerysetMethodKind::BulkUpdate),
        "order_by" | "only" | "defer" | "values" | "values_list" | "earliest" | "latest"
        | "aearliest" | "alatest" | "distinct" => Some(QuerysetMethodKind::FieldNames),
        "select_related" => Some(QuerysetMethodKind::SelectRelated),
        "prefetch_related" => Some(QuerysetMethodKind::PrefetchRelated),
        "annotate" | "alias" => Some(QuerysetMethodKind::Annotate),
        "aggregate" | "aaggregate" => Some(QuerysetMethodKind::Aggregate),
        "bulk_create" | "abulk_create" => Some(QuerysetMethodKind::BulkCreate),
        "in_bulk" | "ain_bulk" => Some(QuerysetMethodKind::InBulk),
        "dates" | "datetimes" => Some(QuerysetMethodKind::Dates),
        _ => None,
    }
}

/// the modules django's queryset and manager classes are declared in
const QUERY_MODULE: &str = "django.db.models.query";
const MANAGER_MODULE: &str = "django.db.models.manager";

/// whether `function` is one django's queryset or manager module defines, rather than one a
/// class of the project's overrides it with
fn is_django_queryset_function(db: &dyn Db, function: FunctionType<'_>) -> bool {
    file_to_module(db, function.program_file(db).resolver_file(db))
        .is_some_and(|module| matches!(module.name(db).as_str(), QUERY_MODULE | MANAGER_MODULE))
}

/// whether `value_ty` may be a queryset subscripted through django's `QuerySet.__getitem__`,
/// which refuses a negative index, or a slice with a negative bound, with a `ValueError`
pub(in crate::types) fn subscripts_as_django_queryset<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value_ty: Type<'db>,
) -> bool {
    let is_queryset = |ty: Type<'db>| {
        let Type::NominalInstance(instance) = ty else {
            return false;
        };
        first_declarer(db, instance.class(db, env), "__getitem__")
            .is_some_and(|declarer| is_class_named(db, declarer, QUERY_MODULE, "QuerySet"))
    };
    match value_ty {
        Type::Union(union) => union
            .elements(db)
            .iter()
            .any(|element| is_queryset(*element)),
        Type::Intersection(intersection) => intersection.iter_positive(db).any(is_queryset),
        _ => is_queryset(value_ty),
    }
}

/// how django's own queryset method reads the arguments of a call of `bound_method`, `None`
/// where what the call runs isn't django's, or isn't a method whose arguments are read here
///
/// a queryset class may override `filter` or `order_by` and read its arguments in any way, so
/// a call is read as django reads it only where the function it calls is django's. a manager's
/// method calls the method of that name on what its `get_queryset()` returns, so that method
/// must be django's too, and a related manager is of the class of the related model's default
/// manager
pub(in crate::types) fn django_queryset_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound_method: BoundMethodType<'db>,
) -> Option<(&'db Name, QuerysetMethodKind)> {
    let function = bound_method.function(db)?;
    let name = function.name(db);
    let kind = queryset_method_kind(name.as_str())?;
    runs_django_queryset_method(db, env, bound_method).then_some((name, kind))
}

/// whether a call of `bound_method` runs a method django's queryset or manager module defines
pub(in crate::types) fn runs_django_queryset_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound_method: BoundMethodType<'db>,
) -> bool {
    bound_method.function(db).is_some_and(|function| {
        is_django_queryset_function(db, function)
            && manager_runs_django_method(
                db,
                env,
                bound_method.self_instance(db),
                function.name(db).as_str(),
            )
    })
}

/// whether a call of the method `name` on `receiver` runs django's own, where `receiver` is a
/// manager instance. a receiver that isn't one runs the function the call names
fn manager_runs_django_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
    name: &str,
) -> bool {
    if is_manager(db, env, receiver) != Some(true) {
        return true;
    }
    if !is_related_manager(db, env, receiver) {
        return manager_queryset_runs_django_method(db, env, receiver, name);
    }
    // django makes the class of a related manager from the class of the related model's
    // default manager, which is one of the managers the model declares or inherits, and
    // django's own `Manager` where there is none
    let Some(model) = queryset_or_manager_model(db, env, receiver) else {
        return true;
    };
    declared_managers(db, env, model).is_some_and(|managers| {
        managers
            .iter()
            .all(|manager| manager_queryset_runs_django_method(db, env, *manager, name))
    })
}

/// whether the method `name` of every queryset the `get_queryset()` of the manager instance
/// `manager` returns is django's own
fn manager_queryset_runs_django_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    manager: Type<'db>,
    name: &str,
) -> bool {
    let Some(queryset) = manager_queryset(db, env, manager) else {
        // a manager class with no `get_queryset` has only the methods it declares
        return true;
    };
    let runs_django_method = |queryset: Type<'db>| {
        matches!(
            queryset.member(db, env, name).place.ignore_possibly_undefined(),
            Some(Type::BoundMethod(method))
                if method.function(db).is_some_and(|function| is_django_queryset_function(db, function))
        )
    };
    match queryset {
        Type::Union(union) => union.elements(db).iter().copied().all(runs_django_method),
        queryset => runs_django_method(queryset),
    }
}

/// what the `get_queryset()` of the manager instance `manager` returns, `None` where its class
/// has no such method
///
/// an override written without a return type that can't be read from its body returns what
/// the method it overrides does
fn manager_queryset<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    manager: Type<'db>,
) -> Option<Type<'db>> {
    let returned = |instance: Type<'db>| {
        let get_queryset = instance
            .member(db, env, "get_queryset")
            .place
            .ignore_possibly_undefined()?;
        Some(
            get_queryset
                .try_call(db, env, &CallArguments::none())
                .map_or_else(
                    |_| Type::unknown(),
                    |bindings| bindings.return_type(db, env),
                ),
        )
    };
    let queryset = returned(manager)?;
    if !queryset.is_dynamic() {
        return Some(queryset);
    }
    let overridden = nominal_class(db, env, manager).and_then(|class| {
        class
            .iter_mro(db)
            .skip(1)
            .filter_map(ClassBase::into_class)
            .filter_map(|base| returned(Type::instance(db, env, base)))
            .find(|queryset| !queryset.is_dynamic())
    });
    Some(overridden.unwrap_or(queryset))
}

/// whether `manager` is an instance of one of the classes the stubs declare for the managers
/// django makes for the far side of a relation
fn is_related_manager<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    manager: Type<'db>,
) -> bool {
    nominal_class(db, env, manager).is_some_and(|class| {
        class
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .any(|base| {
                is_class_named(db, base, RELATED_DESCRIPTORS_MODULE, "RelatedManager")
                    || is_class_named(db, base, RELATED_DESCRIPTORS_MODULE, "ManyRelatedManager")
            })
    })
}

const RELATED_DESCRIPTORS_MODULE: &str = "django.db.models.fields.related_descriptors";

/// the managers the bodies of `model` and of the models it inherits from bind, `None` where
/// a binding may be a manager that can't be read
fn declared_managers<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
) -> Option<Vec<Type<'db>>> {
    let mut managers = Vec::new();
    for class in std::iter::once(Some(model)).chain(mro_after(db, model)) {
        let class = class?;
        if !is_model(db, class) || class.is_known(db, KnownClass::DjangoModel) {
            continue;
        }
        let scope = class.body_scope(db);
        for (_, bindings) in use_def_map(db, scope).all_end_of_scope_symbol_bindings() {
            let Place::Defined(defined) = place_from_bindings(db, env, bindings).place else {
                continue;
            };
            if is_manager(db, env, defined.ty)? {
                managers.push(defined.ty);
            }
        }
    }
    Some(managers)
}

// ---------------------------------------------------------------------------
// the names a queryset's chain adds
//
// `annotate()`, `alias()` and `values()` give a queryset names beside its model's fields, and
// the methods called on it afterwards resolve them as they do a field's. a queryset the chain
// gave names is the intersection of its own type with `DjangoQueryNames[A, R, S, P]`, a class of
// `ty_extensions._internal` that is covariant in each argument: `A` holds the names of the
// expressions added and `R` those of the `FilteredRelation`s, a relation alias a path continues
// through. each is `Never` for none, the literal names where every call wrote them out, and
// `str` where a call added one it doesn't write (`annotate(Count("tags"))`, whose name comes
// from the expression, and `annotate(**names)`). a queryset typed without the class has none
//
// `S` holds, as `A` does, the names the `select` of `extra()` adds, which only the methods that
// read the query's `extra_select` resolve (`order_by()`, `values()`)
//
// `P` is what a row of the model has beside its fields: django's `ModelIterable` sets an
// attribute on each row for every name in the query's `annotation_select`, which `annotate()`
// adds to and `alias()` takes from, and in its `extra_select`, and `prefetch_related()` one for
// each `to_attr`. it is a protocol of those attributes, `object` for none, and a row the
// queryset gives is the intersection of its model with it
// ---------------------------------------------------------------------------

const QUERY_NAMES_MODULE: &str = "ty_extensions._internal";
const QUERY_NAMES_CLASS: &str = "DjangoQueryNames";
const QUERY_UTILS_MODULE: &str = "django.db.models.query_utils";

/// the names a queryset's chain added, as the arguments of its `DjangoQueryNames`
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::types) struct AddedNames<'db> {
    annotations: Type<'db>,
    relations: Type<'db>,
    selects: Type<'db>,
    rows: Type<'db>,
}

/// which of the names a chain added a queryset method resolves
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum AddedNamesRead {
    /// none: the method reads the model's own fields alone
    None,
    /// the filtered relations
    Relations,
    /// the expressions and the filtered relations
    All,
    /// the expressions, the filtered relations and the names the `select` of `extra()` adds
    Selected,
}

impl<'db> AddedNames<'db> {
    const NONE: Self = Self {
        annotations: Type::Never,
        relations: Type::Never,
        selects: Type::Never,
        rows: Type::object(),
    };

    /// whether `name`, the first segment of a path, is one of the names `read`, `None` where
    /// those aren't all known and it isn't among the ones that are
    fn has(self, db: &'db dyn Db, read: AddedNamesRead, name: &str) -> Option<bool> {
        let sets: &[Type<'db>] = match read {
            AddedNamesRead::None => &[],
            AddedNamesRead::Relations => &[self.relations],
            AddedNamesRead::All | AddedNamesRead::Selected => &[self.annotations, self.relations],
        };
        let mut all_known = true;
        for set in sets {
            match name_set_has(db, *set, name) {
                Some(true) => return Some(true),
                Some(false) => {}
                None => all_known = false,
            }
        }
        all_known.then_some(false)
    }

    /// the names among those `read` that are spelled out, each once. where a set's names aren't
    /// all known, only those that are
    fn spelled(self, db: &'db dyn Db, read: AddedNamesRead) -> Vec<Name> {
        let sets: &[Type<'db>] = match read {
            AddedNamesRead::None => &[],
            AddedNamesRead::Relations => &[self.relations],
            AddedNamesRead::All => &[self.annotations, self.relations],
            AddedNamesRead::Selected => &[self.annotations, self.relations, self.selects],
        };
        let mut names = FxIndexSet::default();
        for set in sets {
            let elements = match set {
                Type::Union(union) => union.elements(db),
                set => std::slice::from_ref(set),
            };
            names.extend(
                elements
                    .iter()
                    .filter_map(|element| element.as_string_literal())
                    .map(|literal| Name::new(literal.value(db))),
            );
        }
        names.into_iter().collect()
    }

    fn union(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>, other: Self) -> Self {
        Self {
            annotations: UnionType::from_two_elements(db, env, self.annotations, other.annotations),
            relations: UnionType::from_two_elements(db, env, self.relations, other.relations),
            selects: UnionType::from_two_elements(db, env, self.selects, other.selects),
            rows: IntersectionType::from_two_elements(db, env, self.rows, other.rows),
        }
    }
}

/// the attributes the protocol `rows` of a [`AddedNames`] gives a row, by name
fn row_attributes<'db>(db: &'db dyn Db, rows: Type<'db>) -> Vec<(Name, Type<'db>)> {
    let Type::ProtocolInstance(protocol) = rows else {
        return Vec::new();
    };
    protocol
        .interface(db)
        .members(db)
        .filter_map(|member| match member.inline_form()? {
            InlineProtocolMemberForm::Attribute(ty) => Some((Name::new(member.name()), ty)),
            _ => None,
        })
        .collect()
}

/// the protocol of the attributes `attributes` a row has beside its model's fields, `object`
/// for none
fn row_attributes_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    attributes: Vec<(Name, Type<'db>)>,
) -> Type<'db> {
    if attributes.is_empty() {
        return Type::object();
    }
    Type::inline_protocol(
        db,
        env,
        attributes
            .into_iter()
            .map(|(name, ty)| (name, InlineProtocolMember::Attribute(ty))),
        Box::default(),
    )
}

/// whether the set of names `set` holds `name`, `None` where it may hold a name it doesn't
/// spell and doesn't spell `name`
fn name_set_has<'db>(db: &'db dyn Db, set: Type<'db>, name: &str) -> Option<bool> {
    let spells = |element: Type<'db>| {
        element
            .as_string_literal()
            .map(|literal| literal.value(db) == name)
    };
    match set {
        Type::Never => Some(false),
        Type::Union(union) => {
            let mut all_known = true;
            for element in union.elements(db) {
                match spells(*element) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => all_known = false,
                }
            }
            all_known.then_some(false)
        }
        set => spells(set),
    }
}

/// the names a `DjangoQueryNames[A, R, S, P]` instance holds, `None` for any other type
fn query_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<AddedNames<'db>> {
    let class = nominal_class(db, env, ty)?;
    let ClassType::Generic(alias) = class else {
        return None;
    };
    if !is_class_named(db, class, QUERY_NAMES_MODULE, QUERY_NAMES_CLASS) {
        return None;
    }
    let [annotations, relations, selects, rows] = alias.specialization(db).types(db) else {
        return None;
    };
    Some(AddedNames {
        annotations: *annotations,
        relations: *relations,
        selects: *selects,
        rows: *rows,
    })
}

/// the `DjangoQueryNames[A, R, S, P]` instance that holds `names`
fn query_names_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    names: AddedNames<'db>,
) -> Option<Type<'db>> {
    let class = known_module_symbol(
        db,
        env,
        KnownModule::TyExtensionsInternal,
        QUERY_NAMES_CLASS,
    )
    .place
    .ignore_possibly_undefined()?
    .as_class_literal()?
    .as_static()?;
    let generic_context = class.generic_context(db)?;
    if generic_context.len(db) != 4 {
        return None;
    }
    let class_type = class.apply_specialization(db, |generic_context| {
        generic_context.specialize(
            db,
            Cow::Owned(vec![
                names.annotations,
                names.relations,
                names.selects,
                names.rows,
            ]),
        )
    });
    Some(Type::instance(db, env, class_type))
}

/// a queryset type split into the queryset's own type and the names its chain added
fn split_added_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    queryset: Type<'db>,
) -> (Type<'db>, AddedNames<'db>) {
    let Type::Intersection(intersection) = queryset else {
        return (queryset, AddedNames::NONE);
    };
    let mut names = None;
    let mut sliced = false;
    let mut own = Vec::new();
    for element in intersection.iter_positive(db) {
        match query_names(db, env, element) {
            Some(added) => {
                names =
                    Some(names.map_or(added, |names: AddedNames<'db>| names.union(db, env, added)));
            }
            None if is_sliced_marker(db, env, element) => sliced = true,
            None => own.push(element),
        }
    }
    match (names, own.as_slice()) {
        (Some(names), [own]) => (*own, names),
        (None, [own]) if sliced => (*own, AddedNames::NONE),
        _ => (queryset, AddedNames::NONE),
    }
}

// ---------------------------------------------------------------------------
// a sliced queryset
//
// a slice with a limit or an offset sets the queryset's `query.is_sliced`, which every queryset
// cloned from it keeps, and django refuses to change such a query. a sliced queryset is the
// intersection of its own type with `DjangoSlicedQuery`, a class of `ty_extensions._internal`.
// django's `union()`, `intersection()` and `difference()` clear the limits, and `&`, `|` and `^`
// may return the other queryset, so what each returns isn't sliced
// ---------------------------------------------------------------------------

const SLICED_QUERY_CLASS: &str = "DjangoSlicedQuery";

/// whether `ty` is an instance of `DjangoSlicedQuery`
fn is_sliced_marker<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    nominal_class(db, env, ty)
        .is_some_and(|class| is_class_named(db, class, QUERY_NAMES_MODULE, SLICED_QUERY_CLASS))
}

/// whether the queryset type `queryset` is that of a sliced queryset
fn is_sliced_queryset<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    queryset: Type<'db>,
) -> bool {
    match queryset {
        Type::Intersection(intersection) => intersection
            .iter_positive(db)
            .any(|element| is_sliced_marker(db, env, element)),
        _ => false,
    }
}

/// what the subscript `value_ty[lower:upper:step]` of a queryset gives, where it gives a sliced
/// queryset: `result_ty` intersected with `DjangoSlicedQuery`. each bound is the type of what the
/// slice writes there, `None` for nothing
///
/// django's `__getitem__` sets the limits of a clone of the queryset, which is then sliced
/// unless it has no stop and its start is `0`, and gives a list for a step. a stop that is an
/// `int` and a start that is an `int` other than `0` are what's read here
pub(in crate::types) fn sliced_queryset<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value_ty: Type<'db>,
    result_ty: Type<'db>,
    [lower, upper, step]: [Option<Type<'db>>; 3],
) -> Option<Type<'db>> {
    let int = KnownClass::Int.to_instance(db, env);
    let limited = upper
        .is_some_and(|upper| !upper.is_dynamic() && upper.is_assignable_to(db, env, int))
        || lower
            .and_then(Type::as_int_literal)
            .is_some_and(|start| start != 0);
    if !limited || step.is_some_and(|step| !step.is_none(db)) {
        return None;
    }
    let (own, _) = split_added_names(db, env, value_ty);
    if !matches!(own, Type::NominalInstance(_))
        || !subscripts_as_django_queryset(db, env, own)
        || !queryset_is_own(db, env, result_ty)
    {
        return None;
    }
    let marker = known_module_symbol(
        db,
        env,
        KnownModule::TyExtensionsInternal,
        SLICED_QUERY_CLASS,
    )
    .place
    .ignore_possibly_undefined()?
    .as_class_literal()?;
    let marker = Type::instance(db, env, marker.default_specialization(db));
    Some(IntersectionType::from_two_elements(
        db, env, result_ty, marker,
    ))
}

/// whether `ty` is the type of a queryset, besides what its chain records
fn queryset_is_own<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    nominal_class(db, env, split_added_names(db, env, ty).0).is_some_and(|class| {
        class
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .any(|base| base.is_known(db, KnownClass::DjangoQuerySet))
    })
}

/// what a call of django's queryset method `method` returns where it isn't sliced although its
/// receiver is: `return_ty` without `DjangoSlicedQuery`, `None` where nothing changes
pub(in crate::types) fn without_slicing<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    method: &str,
    return_ty: Type<'db>,
) -> Option<Type<'db>> {
    if !matches!(
        method,
        "union" | "intersection" | "difference" | "__and__" | "__or__" | "__xor__"
    ) || !is_sliced_queryset(db, env, return_ty)
    {
        return None;
    }
    let Type::Intersection(intersection) = return_ty else {
        return None;
    };
    let mut builder = IntersectionBuilder::new(db, env);
    for element in intersection.iter_positive(db) {
        if !is_sliced_marker(db, env, element) {
            builder.add_positive_in_place(element);
        }
    }
    for element in intersection.iter_negative(db) {
        builder.add_negative_in_place(element);
    }
    Some(builder.build())
}

/// whether django raises for a call of `bound_method` on a sliced queryset: `delete()`,
/// `update()`, `order_by()`, `distinct()`, `extra()`, `earliest()`, `latest()`, `in_bulk()` and
/// `last()`, which reorders, and `filter()`, `exclude()` and `get()` given a lookup. `reverse()`
/// is left alone: a queryset that has fetched its rows gives a list for a slice, whose `reverse()`
/// is fine, while each of the others raises on a list too
pub(in crate::types) fn refused_on_sliced_queryset<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound_method: BoundMethodType<'db>,
    arguments: &ast::Arguments,
) -> bool {
    let Some(function) = bound_method.function(db) else {
        return false;
    };
    let refused = match function.name(db).as_str() {
        "delete" | "update" | "order_by" | "distinct" | "extra" | "earliest" | "latest"
        | "in_bulk" | "last" => true,
        // a `*` or `**` argument may be empty
        "filter" | "exclude" | "get" => {
            arguments
                .args
                .iter()
                .any(|argument| !argument.is_starred_expr())
                || arguments
                    .keywords
                    .iter()
                    .any(|keyword| keyword.arg.is_some())
        }
        _ => false,
    };
    refused
        && is_sliced_queryset(db, env, bound_method.self_instance(db))
        && runs_django_queryset_method(db, env, bound_method)
}

/// the names the chain of the queryset `receiver` added
pub(in crate::types) fn added_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
) -> AddedNames<'db> {
    split_added_names(db, env, receiver).1
}

/// what a call of django's queryset method on `bound_method`'s receiver returns where the rows it
/// gives have the attributes its chain added (see [`AddedNames`]): `return_ty`, the type the
/// matched overload `overload` returns, with its rows intersected with them. `None` where the
/// rows have none, or where the overload's return isn't the declared one specialized by the
/// receiver's `QuerySet[_Model, _Row]` alone, as `filter() -> Self` isn't
///
/// what `get()`, `first()`, iteration and the like give is the stubs' `_Row`, and what
/// `create()` and `get_or_create()` give is `_Model`, a row django makes or reads otherwise, so
/// only `_Row` is given the attributes. `in_bulk()` is the exception: it maps each key to a row
/// it reads from the queryset itself (`for obj in qs`), which the stubs spell `_Model` and is a
/// `_Row` where the rows are models
pub(in crate::types) fn rows_with_added_attributes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound_method: BoundMethodType<'db>,
    overload: usize,
    return_ty: Type<'db>,
) -> Option<Type<'db>> {
    let receiver = bound_method.self_instance(db);
    let (own, names) = split_added_names(db, env, receiver);
    if names.rows.is_object()
        || !rows_are_models(db, env, receiver)
        || !runs_django_queryset_method(db, env, bound_method)
    {
        return None;
    }
    let ClassType::Generic(alias) = nominal_class(db, env, own)?
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find(|base| base.is_known(db, KnownClass::DjangoQuerySet))?
    else {
        return None;
    };
    let [model, row] = alias.specialization(db).types(db) else {
        return None;
    };
    let generic_context = alias.origin(db).generic_context(db)?;
    let function = bound_method.function(db)?;
    let declared = function
        .without_updated_signatures(db)
        .signature(db)
        .overloads
        .get(overload)?
        .return_ty;
    let returns = |model: Type<'db>, row: Type<'db>| {
        declared.apply_specialization(
            db,
            generic_context.specialize(db, Cow::Owned(vec![model, row])),
        )
    };
    if returns(*model, *row) != return_ty {
        return None;
    }
    let row_with_attributes = IntersectionType::from_two_elements(db, env, *row, names.rows);
    let model = if matches!(function.name(db).as_str(), "in_bulk" | "ain_bulk") {
        row_with_attributes
    } else {
        *model
    };
    let refined = returns(model, row_with_attributes);
    (refined != return_ty).then_some(refined)
}

/// whether the rows of the queryset type `queryset` have attributes its chain added. ty iterates
/// and subscripts an intersection one element at a time, and the element that gives the rows
/// knows nothing of them, so such a queryset is iterated and subscripted through its own
/// `__iter__` and `__getitem__`, bound to the whole of it
pub(in crate::types) fn rows_have_added_attributes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    queryset: Type<'db>,
) -> bool {
    !split_added_names(db, env, queryset).1.rows.is_object()
}

/// what `queryset[index]` gives where the rows of the queryset have attributes its chain added
/// and `index` is an `int`: what its `__getitem__` gives, bound to the whole queryset (see
/// [`rows_have_added_attributes`])
pub(in crate::types) fn subscripted_row<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    queryset: Type<'db>,
    index: Type<'db>,
) -> Option<Type<'db>> {
    if !rows_have_added_attributes(db, env, queryset)
        || index.is_dynamic()
        || !index.is_assignable_to(db, env, KnownClass::Int.to_instance(db, env))
    {
        return None;
    }
    queryset
        .try_call_dunder(
            db,
            env,
            "__getitem__",
            CallArguments::positional([index]),
            TypeContext::default(),
        )
        .ok()
        .map(|bindings| bindings.return_type(db, env))
}

/// which of the names a chain added django's queryset method `method` resolves
///
/// a lookup, an ordering and a `values()` column resolve an annotation and a filtered relation
/// before the model's fields (`Query.solve_lookup_type`, `add_ordering`, `set_values`), and so do
/// the lookups of a `Q` `annotate()` adds. `select_related()` and `defer()` follow a filtered
/// relation, and `only()`, a row that is written and `prefetch_related()` read the model alone
pub(in crate::types) fn added_names_read(kind: QuerysetMethodKind, method: &str) -> AddedNamesRead {
    match kind {
        QuerysetMethodKind::Lookup
        | QuerysetMethodKind::Annotate
        | QuerysetMethodKind::Aggregate => AddedNamesRead::All,
        QuerysetMethodKind::FieldNames => match method {
            "only" => AddedNamesRead::None,
            "defer" => AddedNamesRead::Relations,
            // `add_ordering()` and `set_values()` take a name of the query's `extra_select`
            "order_by" | "values" | "values_list" | "earliest" | "latest" | "aearliest"
            | "alatest" => AddedNamesRead::Selected,
            _ => AddedNamesRead::All,
        },
        QuerysetMethodKind::SelectRelated => AddedNamesRead::Relations,
        // `dates()` and `datetimes()` read their field as an `F()`, which resolves an annotation
        QuerysetMethodKind::Dates => AddedNamesRead::All,
        QuerysetMethodKind::Create
        | QuerysetMethodKind::Update
        | QuerysetMethodKind::BulkUpdate
        | QuerysetMethodKind::PrefetchRelated
        | QuerysetMethodKind::BulkCreate
        | QuerysetMethodKind::InBulk => AddedNamesRead::None,
    }
}

/// whether a queryset or manager instance hands back rows of its model: whether the queryset,
/// or the one a manager's `get_queryset()` returns, is a `QuerySet[M, M]`
///
/// a queryset's rows are of its model until `values()` or `values_list()` sets its `_fields`,
/// and each of those types its rows otherwise
pub(in crate::types) fn rows_are_models<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    self_instance: Type<'db>,
) -> bool {
    let row_is_model = |queryset: Type<'db>| {
        let (queryset, _) = split_added_names(db, env, queryset);
        let class = nominal_class(db, env, queryset)?;
        let base = class
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .find(|base| base.is_known(db, KnownClass::DjangoQuerySet))?;
        let ClassType::Generic(alias) = base else {
            return Some(false);
        };
        let [model, row] = alias.specialization(db).types(db) else {
            return Some(false);
        };
        Some(!model.is_dynamic() && model.erase_restriction(db) == row.erase_restriction(db))
    };
    row_is_model(self_instance).unwrap_or_else(|| {
        manager_queryset(db, env, self_instance)
            .and_then(row_is_model)
            .unwrap_or(false)
    })
}

/// whether `name` is the name or the attname of a field `Options.get_fields()` lists for `model`,
/// the names `QuerySet._annotate` refuses an annotation: `None` where that can't be told
///
/// it lists the model's forward fields, those of its parents and the links to them among them,
/// and the relations other models declare to it under their query names, a hidden one left out.
/// `pk` names a field without being one
pub(in crate::types) fn names_listed_field<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<bool> {
    let known = known(db, env, model)?;
    let fields = model.fields(db, None, CodeGeneratorKind::Django);
    if fields.contains_key(name) {
        return Some(true);
    }
    match synthesized_value(db, env, known, model, fields, name) {
        Some(SynthesizedValue::Column(_) | SynthesizedValue::ParentLink(_)) => return Some(true),
        Some(SynthesizedValue::PossibleParentLink) => return None,
        Some(SynthesizedValue::KeyAlias(_)) | None => {}
    }
    match reverse_relation(db, env, model, name) {
        ReverseRelation::Known { listed, .. } => listed.then_some(true),
        ReverseRelation::Undetermined => None,
        ReverseRelation::None => Some(false),
    }
}

/// whether a queryset method resolves the first name of `path` to one the chain added, rather
/// than against the model: one of the `names` it `read`s, or, where those aren't all known, a
/// name none of `models` has
///
/// the name of an annotation may hold `__`: `annotate(tags__n=...)` names one so, and django
/// names `annotate(Count("tags"))` `tags__count`, after the path the expression reads. a lookup
/// resolves the longest of its leading names an annotation has (`Query.refs_expression`), and an
/// ordering the whole of it, so a path one of whose leading names may be an annotation is too
pub(in crate::types) fn resolves_added_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    names: AddedNames<'db>,
    read: AddedNamesRead,
    models: &[StaticClassLiteral<'db>],
    path: &str,
) -> bool {
    let root = path.split_once("__").map_or(path, |(root, _)| root);
    let mut longer_prefixes = path
        .match_indices("__")
        .map(|(end, _)| &path[..end])
        .chain(std::iter::once(path))
        .skip(1);
    if matches!(read, AddedNamesRead::All | AddedNamesRead::Selected)
        && longer_prefixes.any(|prefix| name_set_has(db, names.annotations, prefix) != Some(false))
    {
        return true;
    }
    // a name of the `extra_select` is taken whole, never as the start of a path
    let select = || match read {
        AddedNamesRead::Selected => name_set_has(db, names.selects, path),
        _ => Some(false),
    };
    let has = match (names.has(db, read, root), select()) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    };
    has.unwrap_or_else(|| {
        models.iter().all(|model| {
            matches!(
                resolve_lookup(db, env, *model, root, PathEnd::Unchecked),
                FieldResolution::Unknown { .. }
            )
        })
    })
}

/// whether django's queryset method `method` returns a queryset with names its arguments
/// add, or one the stubs type by its class rather than as `Self`, which loses the names the
/// receiver's chain added
pub(in crate::types) fn adds_queryset_names(method: &str) -> bool {
    matches!(
        method,
        "annotate"
            | "alias"
            | "values"
            | "values_list"
            | "dates"
            | "datetimes"
            | "extra"
            | "prefetch_related"
    )
}

/// what a call of django's `QuerySet.extra()` on `receiver` returns, which the stubs give as
/// `QuerySet[Any, Any]`: `self._chain()`, as `all()` returns, a queryset of the receiver's class,
/// model and rows. `None` where the receiver's `all()` isn't django's own
pub(in crate::types) fn extra_queryset<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
) -> Option<Type<'db>> {
    let all = receiver
        .member(db, env, "all")
        .place
        .ignore_possibly_undefined()?;
    let Type::BoundMethod(method) = all else {
        return None;
    };
    if !runs_django_queryset_method(db, env, method) {
        return None;
    }
    let bindings = all.try_call(db, env, &CallArguments::none()).ok()?;
    Some(bindings.return_type(db, env))
}

/// whether a value of type `ty` is a `FilteredRelation`, `None` where it may be
fn is_filtered_relation<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<bool> {
    match ty {
        Type::Union(union) => {
            let mut elements = union
                .elements(db)
                .iter()
                .map(|element| is_filtered_relation(db, env, *element));
            let first = elements.next()??;
            elements
                .all(|element| element == Some(first))
                .then_some(first)
        }
        ty if ty.is_dynamic() => None,
        ty => instance_static_class(db, env, ty)
            .map(|class| has_base_named(db, class, QUERY_UTILS_MODULE, "FilteredRelation")),
    }
}

/// how the `__init__` a call of a function class reaches hands its arguments on to
/// `Func.__init__`, whose positional arguments are the function's source expressions, and which
/// makes an `F()` of each string among them
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
enum FuncSources {
    /// `Func.__init__` or `Aggregate.__init__` itself, or one handing on every positional
    /// argument, as `Coalesce`'s and `Concat`'s do: the call's positional arguments
    Positional,
    /// an `__init__` handing on its first argument, `expression`, alone among those it is
    /// given as strings, as `BitAggregate`'s, `Cast`'s and `Trunc`'s do
    Expression,
    /// `Count.__init__`, which hands on its one `expression` alone, as `Star()` where it is `"*"`
    Count,
}

/// how the `__init__` a call of one of django's expression classes reaches hands on the strings
/// it is given to be read as `F()`s
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
enum ExpressionSources {
    Func(FuncSources),
    /// `Window.__init__`, which hands its `partition_by` to an `ExpressionList`, a `Func`, and its
    /// `order_by` to an `OrderByList`, which reads a leading `-` as descending: each a string or a
    /// list or tuple of them
    Window,
}

/// what `init`, a class of django's own module that defines `__init__`, hands on, where it is one
/// of the constructors [`ExpressionSources`] reads
fn constructor_sources(db: &dyn Db, init: StaticClassLiteral<'_>) -> Option<ExpressionSources> {
    use ExpressionSources::{Func, Window};
    use FuncSources::{Count, Expression, Positional};
    let constructors: [(&str, &[&str], ExpressionSources); 12] = [
        (EXPRESSIONS_MODULE, &["Func"], Func(Positional)),
        (EXPRESSIONS_MODULE, &["Window"], Window),
        (AGGREGATES_MODULE, &["Aggregate"], Func(Positional)),
        (AGGREGATES_MODULE, &["Count"], Func(Count)),
        (
            AGGREGATES_MODULE,
            &["BitAggregate", "StdDev", "Variance"],
            Func(Expression),
        ),
        (
            "django.db.models.functions.comparison",
            &["Coalesce", "Greatest", "Least"],
            Func(Positional),
        ),
        (
            "django.db.models.functions.comparison",
            &["Cast", "Collate"],
            Func(Expression),
        ),
        (
            "django.db.models.functions.text",
            &["Concat"],
            Func(Positional),
        ),
        (
            "django.db.models.functions.text",
            &["Left", "LPad", "Repeat", "Replace", "Substr"],
            Func(Expression),
        ),
        (
            "django.db.models.functions.datetime",
            &["Extract", "TruncBase", "Trunc"],
            Func(Expression),
        ),
        (
            "django.db.models.functions.math",
            &["Round"],
            Func(Expression),
        ),
        (
            "django.db.models.functions.window",
            &["LagLeadFunction", "NthValue"],
            Func(Expression),
        ),
    ];
    constructors
        .into_iter()
        .find_map(|(module, names, sources)| {
            names
                .iter()
                .any(|name| is_literal_named(db, init, module, name))
                .then_some(sources)
        })
}

/// [`ExpressionSources`] of a call of `class`, where it is, or inherits from, one of django's
/// expression classes: `None` where a class of the project's before django's makes or resolves
/// the source expressions otherwise (its own `__init__`, `__new__`, `_parse_expressions`,
/// `get_source_expressions` or `resolve_expression`), and where the constructor django's class
/// reaches isn't one [`ExpressionSources`] reads, as `JSONObject`'s and `KeyTransform`'s aren't
///
/// the stubs don't say how django's constructors hand on their arguments, so that is read off the
/// class the stub describes in django's own module
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn expression_sources<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<ExpressionSources> {
    let mut djangos = None;
    for base in class.iter_mro(db, None) {
        let base = match base {
            ClassBase::Class(base) => base,
            ClassBase::Generic | ClassBase::Protocol => continue,
            _ => return None,
        };
        let literal = base.class_literal(db).as_static()?;
        let module = file_to_module(db, literal.program_file(db).resolver_file(db))?;
        if module.name(db).as_str().starts_with("django.") {
            djangos = Some(literal);
            break;
        }
        let body = literal.body_scope(db);
        if [
            "__init__",
            "__new__",
            "_parse_expressions",
            "get_source_expressions",
            "resolve_expression",
        ]
        .iter()
        .any(|member| body_has(db, body, member))
        {
            return None;
        }
    }
    let djangos = djangos?;
    let runtime = if djangos.program_file(db).file(db).is_stub(db) {
        runtime_class(db, djangos)?
    } else {
        djangos
    };
    let init = runtime
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
        .find(|base| body_has(db, base.body_scope(db), "__init__"))?;
    constructor_sources(db, init)
}

/// what django's `Aggregate.default_alias` reads off an aggregate class: its `name`, in lower
/// case, and how its constructor hands on the source expressions
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
struct AggregateAlias {
    suffix: Box<str>,
    sources: FuncSources,
}

/// [`AggregateAlias`] of `class`, a class inheriting django's `Aggregate`: `None` where a class of
/// the project's makes the aggregate or its alias otherwise (its own `__init__`, `__new__`,
/// `_parse_expressions`, `default_alias` or `get_source_expressions`), where its `name` isn't a
/// string literal, and
/// where the constructor django's class reaches isn't one of those [`FuncSources`] reads
///
/// the stubs don't say django's `name`s, nor how its constructors hand on their arguments, so
/// those are read off the class the stub describes in django's own module
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn aggregate_alias<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> Option<AggregateAlias> {
    // the string a class body binds `name` to, where it binds it once to a string literal
    let literal_name = |class: StaticClassLiteral<'db>| -> Option<Box<str>> {
        let body = class.body_scope(db);
        let symbol = place_table(db, body).symbol_id("name")?;
        let mut bindings = use_def_map(db, body).end_of_scope_symbol_bindings(symbol);
        let (Some(binding), None) = (bindings.next(), bindings.next()) else {
            return None;
        };
        let DefinitionState::Defined(definition) = binding.binding else {
            return None;
        };
        let module = parsed_module(db, definition.python_file(db)).load(db);
        let value = match definition.kind(db) {
            DefinitionKind::Assignment(assignment)
                if assignment.unpack().is_none()
                    && matches!(assignment.target(&module), ast::Expr::Name(_)) =>
            {
                assignment.value(&module)
            }
            DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module)?,
            _ => return None,
        };
        Some(value.as_string_literal_expr()?.value.to_str().into())
    };
    // the first class of the mro of `class` whose body binds `name`
    let binder = |class: StaticClassLiteral<'db>, name: &str| {
        class
            .iter_mro(db, None)
            .filter_map(ClassBase::into_class)
            .filter_map(|base| base.class_literal(db).as_static())
            .find(|base| body_has(db, base.body_scope(db), name))
    };
    let is_aggregates = |class: StaticClassLiteral<'db>, name: &str| {
        class.name(db) == name
            && file_to_module(db, class.program_file(db).resolver_file(db))
                .is_some_and(|module| module.name(db) == AGGREGATES_MODULE)
    };

    let mut name = None;
    let mut djangos = None;
    for base in class.iter_mro(db, None) {
        let base = match base {
            ClassBase::Class(base) => base,
            ClassBase::Generic | ClassBase::Protocol => continue,
            _ => return None,
        };
        let literal = base.class_literal(db).as_static()?;
        let module = file_to_module(db, literal.program_file(db).resolver_file(db))?;
        if module.name(db).as_str().starts_with("django.") {
            djangos = Some(literal);
            break;
        }
        let body = literal.body_scope(db);
        if [
            "__init__",
            "__new__",
            "_parse_expressions",
            "default_alias",
            "get_source_expressions",
        ]
        .iter()
        .any(|member| body_has(db, body, member))
        {
            return None;
        }
        if name.is_none() && body_has(db, body, "name") {
            name = Some(literal_name(literal)?);
        }
    }
    let djangos = djangos?;
    let runtime = if djangos.program_file(db).file(db).is_stub(db) {
        runtime_class(db, djangos)?
    } else {
        djangos
    };
    if !binder(runtime, "default_alias").is_some_and(|class| is_aggregates(class, "Aggregate"))
        || !binder(runtime, "get_source_expressions")
            .is_some_and(|class| is_aggregates(class, "Aggregate"))
    {
        return None;
    }
    let init = binder(runtime, "__init__")?;
    let Some(ExpressionSources::Func(sources)) = constructor_sources(db, init) else {
        return None;
    };
    let name = match name {
        Some(name) => name,
        None => literal_name(binder(runtime, "name")?)?,
    };
    // `str.lower()`, which `to_ascii_lowercase` is for an ascii name
    if !name.is_ascii() {
        return None;
    }
    Some(AggregateAlias {
        suffix: name.to_ascii_lowercase().into_boxed_str(),
        sources,
    })
}

/// a string a call of one of django's expression classes reads as the name of an `F()`
pub(in crate::types) struct SourceString<'a> {
    literal: &'a ast::ExprStringLiteral,
    /// whether it is an entry of an `OrderByList`, which reads a leading `-` as descending
    ordered: bool,
}

impl<'a> SourceString<'a> {
    /// the name the `F()` is made of
    fn path(&self) -> &'a str {
        let value = self.literal.value.to_str();
        if self.ordered {
            value.strip_prefix('-').unwrap_or(value)
        } else {
            value
        }
    }
}

/// the strings `call`, a call of `class`, gives its expression to be read as `F()`s, as
/// [`expression_sources`] says it hands them on: each positional argument, or the one
/// `expression`, but the `"*"` `Count()` counts as `Star()`, and a `Window`'s `partition_by` and
/// `order_by`. none where `class` hands its arguments on in a way that isn't read
pub(in crate::types) fn expression_string_sources<'a>(
    db: &dyn Db,
    class: StaticClassLiteral<'_>,
    call: &'a ast::ExprCall,
) -> Vec<SourceString<'a>> {
    let arguments = &call.arguments;
    let name = |literal| SourceString {
        literal,
        ordered: false,
    };
    match expression_sources(db, class) {
        None => Vec::new(),
        Some(ExpressionSources::Func(FuncSources::Positional)) => arguments
            .args
            .iter()
            .filter_map(ast::Expr::as_string_literal_expr)
            .map(name)
            .collect(),
        Some(ExpressionSources::Func(sources @ (FuncSources::Expression | FuncSources::Count))) => {
            arguments
                .find_argument_value("expression", 0)
                .and_then(ast::Expr::as_string_literal_expr)
                .filter(|literal| sources != FuncSources::Count || literal.value.to_str() != "*")
                .map(name)
                .into_iter()
                .collect()
        }
        Some(ExpressionSources::Window) => {
            let strings = |keyword, position, ordered| {
                let value = arguments.find_argument_value(keyword, position);
                let entries = match value {
                    Some(ast::Expr::List(list)) => &list.elts[..],
                    Some(ast::Expr::Tuple(tuple)) => &tuple.elts[..],
                    Some(value) => std::slice::from_ref(value),
                    None => &[],
                };
                entries
                    .iter()
                    .filter_map(ast::Expr::as_string_literal_expr)
                    .map(move |literal| SourceString { literal, ordered })
            };
            strings("partition_by", 1, false)
                .chain(strings("order_by", 2, true))
                .collect()
        }
    }
}

/// the name `annotate()` and `alias()` give `argument`, one of their positional arguments: its
/// `default_alias`, where that is known (see [`positional_aggregate_alias`])
pub(in crate::types) fn positional_annotation_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    argument: &ast::Expr,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Option<Name> {
    match positional_aggregate_alias(db, env, argument, expression_type) {
        PositionalAlias::Named(name) => Some(name),
        PositionalAlias::Refused(_) | PositionalAlias::Unknown => None,
    }
}

/// what django's `Aggregate.default_alias` gives a positional argument of `annotate()`,
/// `alias()` or `aggregate()`, which names it
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) enum PositionalAlias {
    Named(Name),
    /// `default_alias` raises `TypeError`, and so does the call given the argument
    Refused(UnnamedAggregate),
    /// what it gives can't be told
    Unknown,
}

/// why an aggregate has no `default_alias`: it has a source expression that has no `name`, or
/// more than one
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) enum UnnamedAggregate {
    /// `Count("*")` counts `Star()`, which has no `name`
    Star,
    /// the aggregate's `filter` is a source expression beside the one it aggregates
    Filtered,
    /// the source expression is made in place, of a class whose instances have no `name`
    Nameless(Name),
}

/// [`PositionalAlias`] of `argument`, a positional argument of `annotate()`, `alias()` or
/// `aggregate()`. `expression_type` gives the type of an expression of it
///
/// django's `Aggregate.default_alias` is `"{source}__{name.lower()}"` for an aggregate with one
/// source expression that has a `name`: a string, which `Func` makes an `F()` of, or an `F()`.
/// `filter` and `order_by` are source expressions too where they aren't `None`. it raises for
/// any other, which is only told where the call certainly makes the aggregate: `Count("*")`,
/// an aggregate given a `filter` that is certainly not `None`, and one of an expression made in
/// place whose class gives it no `name` ([`made_expression_class`], [`has_no_name`]), each given
/// no other keyword
pub(in crate::types) fn positional_aggregate_alias<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    argument: &ast::Expr,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> PositionalAlias {
    let static_class = |ty: Type<'db>| match ty {
        Type::ClassLiteral(class) => class.as_static(),
        Type::GenericAlias(alias) => alias.origin(db).as_static(),
        _ => None,
    };
    let Some(call) = argument.as_call_expr() else {
        return PositionalAlias::Unknown;
    };
    let Some(class) = expression_type(&call.func).and_then(static_class) else {
        return PositionalAlias::Unknown;
    };
    if !has_base_named(db, class, AGGREGATES_MODULE, "Aggregate") {
        return PositionalAlias::Unknown;
    }
    let Some(alias) = aggregate_alias(db, class).as_ref() else {
        return PositionalAlias::Unknown;
    };
    let arguments = &call.arguments;
    if arguments.args.iter().any(ast::Expr::is_starred_expr)
        || arguments.keywords.iter().any(|keyword| {
            keyword
                .arg
                .as_ref()
                .is_none_or(|name| name == "order_by" && !keyword.value.is_none_literal_expr())
        })
    {
        return PositionalAlias::Unknown;
    }
    let source = match alias.sources {
        FuncSources::Positional => match &*arguments.args {
            [source] => source,
            _ => return PositionalAlias::Unknown,
        },
        FuncSources::Expression | FuncSources::Count => {
            match (&*arguments.args, arguments.find_keyword("expression")) {
                ([source], None) => source,
                ([], Some(keyword)) => &keyword.value,
                _ => return PositionalAlias::Unknown,
            }
        }
    };
    // `Aggregate.__init__` refuses some keywords on some classes, so the aggregate is certainly
    // made only where it is given none but `filter`
    let made = arguments.keywords.iter().all(|keyword| {
        keyword
            .arg
            .as_ref()
            .is_some_and(|name| name == "filter" || name == "expression")
    });
    let filter = match arguments.find_keyword("filter") {
        None => Some(false),
        Some(keyword) if keyword.value.is_none_literal_expr() => Some(false),
        Some(keyword) => expression_type(&keyword.value)
            .filter(|ty| !Type::none(db, env).is_assignable_to(db, env, *ty))
            .map(|_| true),
    };
    let star = alias.sources == FuncSources::Count
        && source
            .as_string_literal_expr()
            .is_some_and(|literal| literal.value.to_str() == "*");
    match filter {
        // `Count.__init__` raises `ValueError` for `"*"` given a `filter`
        Some(true) if made && !star => return PositionalAlias::Refused(UnnamedAggregate::Filtered),
        Some(false) if made && star => return PositionalAlias::Refused(UnnamedAggregate::Star),
        Some(false) if !star => {}
        _ => return PositionalAlias::Unknown,
    }
    let source_name = match source {
        ast::Expr::StringLiteral(literal) => literal.value.to_str(),
        ast::Expr::Call(f_call)
            if f_call.arguments.keywords.is_empty()
                && let [ast::Expr::StringLiteral(literal)] = &*f_call.arguments.args
                && expression_type(&f_call.func)
                    .and_then(static_class)
                    .is_some_and(|class| {
                        class.name(db) == "F"
                            && file_to_module(db, class.program_file(db).resolver_file(db))
                                .is_some_and(|module| module.name(db) == EXPRESSIONS_MODULE)
                    }) =>
        {
            literal.value.to_str()
        }
        source => {
            return made_expression_class(db, env, source, expression_type)
                .filter(|class| made && has_no_name(db, *class))
                .map_or(PositionalAlias::Unknown, |class| {
                    PositionalAlias::Refused(UnnamedAggregate::Nameless(class.name(db).clone()))
                });
        }
    };
    PositionalAlias::Named(Name::new(format!("{source_name}__{}", alias.suffix)))
}

/// the class of the value `expr` makes, where that is certainly the class and not one inheriting
/// it: a call of a class that makes its instances as `type` does, and an arithmetic operator
/// django's `Combinable` makes a `CombinedExpression` for, of such a value on the left and a
/// literal or another such value on the right. `expression_type` gives the type of an expression
/// of it
fn made_expression_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    expr: &ast::Expr,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Option<StaticClassLiteral<'db>> {
    let is_combinables = |class: &StaticClassLiteral<'db>| {
        class.name(db) == "Combinable"
            && file_to_module(db, class.program_file(db).resolver_file(db))
                .is_some_and(|module| module.name(db) == EXPRESSIONS_MODULE)
    };
    // whether `Combinable` alone gives the operator's method of `class` and the `_combine` it
    // calls, which makes a `CombinedExpression` of whatever the other operand is
    let combines = |class: StaticClassLiteral<'db>, method: &str| {
        runtime_classes(db, class).is_some_and(|classes| {
            [method, "_combine"].iter().all(|member| {
                let mut binders = classes
                    .iter()
                    .filter(|class| body_has(db, class.body_scope(db), member));
                binders.next().is_some_and(is_combinables) && binders.next().is_none()
            })
        })
    };
    let combined = |expr: &ast::Expr| {
        let class = instance_static_class(db, env, expression_type(expr)?)?;
        (class.name(db) == "CombinedExpression"
            && file_to_module(db, class.program_file(db).resolver_file(db))
                .is_some_and(|module| module.name(db) == EXPRESSIONS_MODULE))
        .then_some(class)
    };

    match expr {
        ast::Expr::Call(call) => {
            let Type::ClassLiteral(class) = expression_type(&call.func)? else {
                return None;
            };
            let class = class.as_static()?;
            let made_as_type_makes = runtime_classes(db, class).is_some_and(|classes| {
                classes.iter().all(|class| {
                    matches!(
                        class.metaclass(db),
                        Type::ClassLiteral(meta) if meta.is_known(db, KnownClass::Type)
                    ) && !body_has(db, class.body_scope(db), "__new__")
                })
            });
            made_as_type_makes.then_some(class)
        }
        ast::Expr::BinOp(binary) => {
            let (method, reflected) = match binary.op {
                ast::Operator::Add => ("__add__", "__radd__"),
                ast::Operator::Sub => ("__sub__", "__rsub__"),
                ast::Operator::Mult => ("__mul__", "__rmul__"),
                ast::Operator::Div => ("__truediv__", "__rtruediv__"),
                ast::Operator::Mod => ("__mod__", "__rmod__"),
                ast::Operator::Pow => ("__pow__", "__rpow__"),
                _ => return None,
            };
            let left = made_expression_class(db, env, &binary.left, expression_type)?;
            // python asks the right operand first where its class inherits the left's and has
            // a reflected method of its own, so it must combine too unless it is a literal
            let right_combines = match &*binary.right {
                ast::Expr::NumberLiteral(_)
                | ast::Expr::StringLiteral(_)
                | ast::Expr::BooleanLiteral(_) => true,
                right => made_expression_class(db, env, right, expression_type)
                    .is_some_and(|right| combines(right, reflected)),
            };
            (combines(left, method) && right_combines)
                .then(|| combined(expr))
                .flatten()
        }
        ast::Expr::UnaryOp(unary) if unary.op == ast::UnaryOp::USub => {
            let operand = made_expression_class(db, env, &unary.operand, expression_type)?;
            combines(operand, "__neg__")
                .then(|| combined(expr))
                .flatten()
        }
        _ => None,
    }
}

/// every class an instance of `class` finds its attributes on as it runs, but `object`: `class`
/// and the bases each of them is written with, django's as its own modules define them rather
/// than as the stubs describe them. `None` where a base isn't a class whose body is read
#[salsa::tracked(returns(as_deref), heap_size = ruff_memory_usage::heap_size)]
fn runtime_classes<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<Box<[StaticClassLiteral<'db>]>> {
    let mut found = Vec::new();
    let mut pending = vec![class];
    while let Some(class) = pending.pop() {
        if class.is_known(db, KnownClass::Object) {
            continue;
        }
        let class = if class.program_file(db).file(db).is_stub(db) {
            let is_djangos = file_to_module(db, class.program_file(db).resolver_file(db))
                .is_some_and(|module| module.name(db).as_str().starts_with("django."));
            if !is_djangos {
                return None;
            }
            runtime_class(db, class)?
        } else {
            class
        };
        if found.contains(&class) {
            continue;
        }
        found.push(class);
        for base in class.explicit_bases(db) {
            pending.push(match base {
                Type::ClassLiteral(base) => base.as_static()?,
                Type::GenericAlias(alias) => alias.origin(db).as_static()?,
                _ => return None,
            });
        }
    }
    Some(found.into_boxed_slice())
}

/// whether an instance of `class` has no attribute `name`: no class it finds its attributes on
/// ([`runtime_classes`]) binds `name` in its body or to `self.name` in a method, nor answers for
/// the attributes it lacks with `__getattr__` or `__getattribute__`
#[salsa::tracked(returns(copy))]
fn has_no_name<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>) -> bool {
    runtime_classes(db, class).is_some_and(|classes| {
        classes.iter().all(|class| {
            let body = class.body_scope(db);
            !["name", "__getattr__", "__getattribute__"]
                .iter()
                .any(|member| body_has(db, body, member))
                && !class
                    .implicit_attribute_definition_names(db)
                    .iter()
                    .any(|attribute| attribute == "name")
        })
    })
}

/// an argument of a call of a queryset method that adds names, as [`with_added_names`] reads it:
/// its kind, its type, and, for a positional argument, the name django gives it where that is
/// known (see [`positional_annotation_name`])
pub(in crate::types) struct AddedNamesArgument<'a, 'db> {
    pub(in crate::types) kind: Argument<'a>,
    pub(in crate::types) ty: Option<Type<'db>>,
    pub(in crate::types) name: Option<Name>,
    /// the type of the attribute `annotate()` gives a row for the argument, `None` for `Unknown`
    /// (see [`annotation_attribute_type`])
    pub(in crate::types) attribute: Option<Type<'db>>,
}

/// the type of the attribute django sets on a row for `value`, an expression `annotate()` adds
/// to the queryset `receiver`: what django's resolution of the expression's `output_field` gives
/// where that is certain from the code, and `None` otherwise. `expression_type` gives the type
/// of an expression of it
///
/// only django's own classes are read, as a subclass may resolve its `output_field` or convert
/// its value otherwise:
///
/// - `Count()` is an `IntegerField` that gives `0` for no rows
/// - `Sum()`, `Max()` and `Min()` take the field of their source, a field of the model or one a
///   path through relations reaches, and give `None` for no rows unless given a `default` that
///   isn't `None`. `Sum()` is read for a numeric field alone, as a database sums another as it
///   likes
/// - `Avg()` gives a `float` of an `IntegerField` or a `FloatField`, and a `Decimal` of a
///   `DecimalField` (`NumericOutputFieldMixin`)
/// - `Value()` gives the field its value's class resolves to: a `str`, `bool`, `int` or `float`
/// - `F()` of a field of the model gives what the field reads as, and of a name an earlier
///   `annotate()` added what that attribute is. a path may reach a field through a relation no
///   row has, which reads as `None`, so it isn't read
pub(in crate::types) fn annotation_attribute_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
    value: &ast::Expr,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Option<Type<'db>> {
    const FIELDS_MODULE: &str = "django.db.models.fields";
    let model = queryset_or_manager_model(db, env, receiver)?;
    let rows = added_names(db, env, receiver).rows;
    let call = value.as_call_expr()?;
    let Type::ClassLiteral(class) = expression_type(&call.func)? else {
        return None;
    };
    let class = class.as_static()?;
    let is = |module: &str, name: &str| is_literal_named(db, class, module, name);
    let arguments = &call.arguments;
    // the one positional argument a call is given, where it has no `*` or `**` argument and no
    // keyword but those of `keywords`
    let only_argument = |keywords: &[&str]| -> Option<&ast::Expr> {
        let [argument] = &*arguments.args else {
            return None;
        };
        (!argument.is_starred_expr()
            && arguments.keywords.iter().all(|keyword| {
                keyword
                    .arg
                    .as_ref()
                    .is_some_and(|name| keywords.contains(&name.as_str()))
            }))
        .then_some(argument)
    };
    // the field a string literal, or an `F()` of one, names: a concrete field of `model`, or of
    // a model a path through its relations reaches
    let source_field = |source: &ast::Expr| -> Option<FieldRef<'db>> {
        let source = match source {
            ast::Expr::Call(call) => {
                let Type::ClassLiteral(class) = expression_type(&call.func)? else {
                    return None;
                };
                let class = class.as_static()?;
                if !is_literal_named(db, class, EXPRESSIONS_MODULE, "F")
                    || !call.arguments.keywords.is_empty()
                {
                    return None;
                }
                let [name] = &*call.arguments.args else {
                    return None;
                };
                name
            }
            source => source,
        };
        let path = source.as_string_literal_expr()?.value.to_str();
        let segments: Vec<&str> = path.split("__").collect();
        let (last, through) = segments.split_last()?;
        let mut model = model;
        for segment in through {
            model = match LookupField::resolve(db, env, model, segment) {
                LookupField::Field(field) if field.is_relation => field.relation_model?,
                // a many-to-many field, which the model reads as a manager, is a relation to
                // its `_To`
                LookupField::Field(FieldRef {
                    declared_type: Some(declared),
                    ..
                }) if is_many_to_many_instance(db, env, declared) => {
                    let (target, _) = m2m_target_and_through(db, env, declared)?;
                    as_model(db, env, target)?
                }
                LookupField::Reverse { source, .. } => source,
                _ => return None,
            };
        }
        let field = field_ref(db, env, model, last)?;
        (!field.is_relation && !field.value_type.is_dynamic()).then_some(field)
    };
    let field_class_is = |field: &FieldRef<'db>, name: &str| {
        field
            .declared_type
            .and_then(|ty| instance_static_class(db, env, ty))
            .is_some_and(|class| has_base_named(db, class, FIELDS_MODULE, name))
    };
    // what an aggregate gives over no rows: `None`, unless its `default` certainly isn't
    let or_empty = |ty: Type<'db>| {
        let default = arguments
            .find_keyword("default")
            .and_then(|keyword| expression_type(&keyword.value));
        if default.is_some_and(|default| {
            !default.is_dynamic() && !default.is_assignable_to(db, env, Type::none(db, env))
        }) {
            ty
        } else {
            UnionType::from_two_elements(db, env, ty, Type::none(db, env))
        }
    };
    let not_none = |ty: Type<'db>| ty.filter_union(db, env, |element| !element.is_none(db));
    let aggregate_keywords = ["distinct", "filter", "default"];

    if is(AGGREGATES_MODULE, "Count") {
        return Some(KnownClass::Int.to_instance(db, env));
    }
    if is(AGGREGATES_MODULE, "Max") || is(AGGREGATES_MODULE, "Min") {
        let field = source_field(only_argument(&aggregate_keywords)?)?;
        return Some(or_empty(not_none(field.value_type)));
    }
    if is(AGGREGATES_MODULE, "Sum") {
        let field = source_field(only_argument(&aggregate_keywords)?)?;
        return ["IntegerField", "FloatField", "DecimalField"]
            .iter()
            .any(|name| field_class_is(&field, name))
            .then(|| or_empty(not_none(field.value_type)));
    }
    if is(AGGREGATES_MODULE, "Avg") {
        let field = source_field(only_argument(&aggregate_keywords)?)?;
        let average = if field_class_is(&field, "DecimalField") {
            not_none(field.value_type)
        } else if field_class_is(&field, "IntegerField") || field_class_is(&field, "FloatField") {
            KnownClass::Float.to_instance(db, env)
        } else {
            return None;
        };
        return Some(or_empty(average));
    }
    if is(EXPRESSIONS_MODULE, "Value") {
        let value = expression_type(only_argument(&[])?)?;
        if value.is_dynamic() {
            return None;
        }
        // the order `Value._resolve_output_field` tries the classes in
        return [
            KnownClass::Str,
            KnownClass::Bool,
            KnownClass::Int,
            KnownClass::Float,
        ]
        .into_iter()
        .map(|class| class.to_instance(db, env))
        .find(|class| value.is_assignable_to(db, env, *class));
    }
    if is(EXPRESSIONS_MODULE, "F") {
        let name = only_argument(&[])?.as_string_literal_expr()?.value.to_str();
        if let Some((_, ty)) = row_attributes(db, rows)
            .into_iter()
            .find(|(attribute, _)| attribute == name)
        {
            return Some(ty);
        }
        if name.contains("__") {
            return None;
        }
        return source_field(only_argument(&[])?).map(|field| field.value_type);
    }
    None
}

/// the type a call of django's queryset method `method` returns, with the names the receiver's
/// chain added and the ones the call adds: `None` where that is the type it returns already,
/// or isn't a queryset
///
/// `annotate()`, `alias()` and `values()` add each keyword's name, as a filtered relation where
/// its value is a `FilteredRelation`. `annotate()` and `alias()` add the name a positional
/// expression has where its argument gives it, and otherwise one that isn't known, as do the
/// names of a `**` argument, which come from a mapping. `dates()` and `datetimes()` annotate with
/// names of django's own
///
/// each name `annotate()` adds but a `FilteredRelation`'s is an attribute of the rows, and a name
/// `alias()` adds is none, even one an earlier `annotate()` added
pub(in crate::types) fn with_added_names<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    method: &str,
    receiver: Type<'db>,
    arguments: impl IntoIterator<Item = AddedNamesArgument<'a, 'db>>,
    return_ty: Type<'db>,
) -> Option<Type<'db>> {
    let any_name = KnownClass::Str.to_instance(db, env);
    let mut names = added_names(db, env, receiver);
    let add = |set: &mut Type<'db>, name: Type<'db>| {
        *set = UnionType::from_two_elements(db, env, *set, name);
    };
    // `values()` reads a positional argument as a field name, and `values_list()` does unless
    // it is an expression, which it then names itself
    let names_field =
        |ty: Option<Type<'db>>| ty.is_some_and(|ty| ty.is_assignable_to(db, env, any_name));
    match method {
        "dates" | "datetimes" => names.annotations = any_name,
        // `prefetch_related(None)` clears the lookups, and each other lookup is one more
        "prefetch_related" => {
            let mut rows = row_attributes(db, names.rows);
            let arguments: Vec<_> = arguments.into_iter().collect();
            if let [argument] = arguments.as_slice()
                && matches!(argument.kind, Argument::Positional)
                && argument.ty.is_some_and(|ty| ty.is_none(db))
            {
                // what an annotation or a `select` set stays, and every other attribute is a
                // `to_attr`
                rows.retain(|(name, _)| {
                    [names.annotations, names.selects]
                        .iter()
                        .any(|set| name_set_has(db, *set, name.as_str()) != Some(false))
                });
            } else if let Some(model) = queryset_or_manager_model(db, env, receiver) {
                for argument in &arguments {
                    if let (Argument::Positional, Some(ty)) = (argument.kind, argument.ty)
                        && let Some((name, ty)) = prefetched_attribute(db, env, model, ty)
                    {
                        rows.retain(|(existing, _)| *existing != name);
                        rows.push((name, ty));
                    }
                }
            }
            names.rows = row_attributes_type(db, env, rows);
        }
        // `extra()` adds the names its `select`, its first parameter, gives, which are read where
        // the call's expressions are (`extra_select_names`), so here they aren't known
        "extra" => {
            let mut positional = 0;
            for argument in arguments {
                let select = match argument.kind {
                    Argument::Positional => {
                        positional += 1;
                        positional == 1
                    }
                    Argument::Keyword(name) => name == "select",
                    Argument::Variadic | Argument::Keywords => true,
                    Argument::Synthetic => false,
                };
                if select && !argument.ty.is_some_and(|ty| ty.is_none(db)) {
                    names.selects = any_name;
                }
            }
        }
        _ => {
            let mut rows = row_attributes(db, names.rows);
            // the attribute a row has for the name `name` a call adds: `None` for none
            let mut set_row_attribute = |name: &str, attribute: Option<Type<'db>>| {
                rows.retain(|(existing, _)| existing != name);
                if method == "annotate" {
                    rows.extend(attribute.map(|ty| (Name::new(name), ty)));
                }
            };
            for argument in arguments {
                let ty = argument.ty;
                match argument.kind {
                    Argument::Synthetic => {}
                    // `flat` and `named`, its only keywords
                    Argument::Keyword(_) | Argument::Keywords if method == "values_list" => {}
                    Argument::Keyword(keyword) => {
                        let name = Type::string_literal(db, keyword);
                        let relation = ty.and_then(|ty| is_filtered_relation(db, env, ty));
                        if relation != Some(true) {
                            add(&mut names.annotations, name);
                        }
                        if relation != Some(false) {
                            add(&mut names.relations, name);
                        }
                        set_row_attribute(
                            keyword,
                            (relation != Some(true))
                                .then(|| argument.attribute.unwrap_or_else(Type::unknown)),
                        );
                    }
                    Argument::Keywords => {
                        names.annotations = any_name;
                        names.relations = any_name;
                    }
                    Argument::Positional if matches!(method, "values" | "values_list") => {
                        if !names_field(ty) {
                            names.annotations = any_name;
                        }
                    }
                    Argument::Variadic if matches!(method, "values" | "values_list") => {
                        let element =
                            ty.map(|ty| ty.iterate(db, env).homogeneous_element_type(db, env));
                        if !names_field(element) {
                            names.annotations = any_name;
                        }
                    }
                    Argument::Positional
                        if matches!(method, "annotate" | "alias")
                            && let Some(name) = &argument.name =>
                    {
                        add(&mut names.annotations, Type::string_literal(db, name));
                        set_row_attribute(
                            name,
                            Some(argument.attribute.unwrap_or_else(Type::unknown)),
                        );
                    }
                    Argument::Positional | Argument::Variadic => names.annotations = any_name,
                }
            }
            if matches!(method, "annotate" | "alias") {
                names.rows = row_attributes_type(db, env, rows);
            }
        }
    }

    with_names(db, env, names, return_ty)
}

/// the queryset `extra(select=...)` returns, `return_ty`, on the queryset `receiver`, where the
/// `select` is a dict display with the names `keys`: each a name the query's `extra_select`
/// has, and an attribute of the rows, which the expression's SQL leaves `Unknown`
pub(in crate::types) fn with_extra_select_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
    keys: &[Name],
    return_ty: Type<'db>,
) -> Option<Type<'db>> {
    let mut names = added_names(db, env, receiver);
    let mut rows = row_attributes(db, names.rows);
    for key in keys {
        names.selects =
            UnionType::from_two_elements(db, env, names.selects, Type::string_literal(db, key));
        rows.retain(|(existing, _)| existing != key);
        rows.push((key.clone(), Type::unknown()));
    }
    names.rows = row_attributes_type(db, env, rows);
    with_names(db, env, names, return_ty)
}

/// `return_ty`, a queryset type, with the names `names` in place of those it has, `None` where
/// it has them already or isn't a queryset
fn with_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    names: AddedNames<'db>,
    return_ty: Type<'db>,
) -> Option<Type<'db>> {
    let (returned, returned_names) = split_added_names(db, env, return_ty);
    if names == returned_names {
        return None;
    }
    let is_queryset = nominal_class(db, env, returned).is_some_and(|class| {
        class
            .iter_mro(db)
            .filter_map(ClassBase::into_class)
            .any(|base| base.is_known(db, KnownClass::DjangoQuerySet))
    });
    if !is_queryset {
        return None;
    }
    let names = query_names_instance(db, env, names)?;
    let refined = match return_ty {
        Type::Intersection(intersection) => {
            let mut builder = IntersectionBuilder::new(db, env);
            for element in intersection.iter_positive(db) {
                if query_names(db, env, element).is_none() {
                    builder.add_positive_in_place(element);
                }
            }
            for element in intersection.iter_negative(db) {
                builder.add_negative_in_place(element);
            }
            builder.add_positive(names).build()
        }
        return_ty => IntersectionType::from_two_elements(db, env, return_ty, names),
    };
    // a `@final` queryset class has no instance that is also a `DjangoQueryNames`
    (!refined.is_never()).then_some(refined)
}

/// the attribute a `Prefetch` of type `prefetch`, given to `prefetch_related()` on a queryset of
/// `model`, has django set on each row, by its `to_attr`: `None` where it sets none, or the
/// `to_attr` isn't a literal
///
/// django sets it on the objects the lookup ends at, so a row has it only for a lookup of a
/// single attribute. it is the object the attribute's relation leads to, `None` where there is
/// none, for a forward relation, and a `list` of them for a relation a manager reads. they are
/// rows of the `Prefetch`'s `queryset`, which the stubs type as a queryset of django's `Model`
/// where none is given, and otherwise rows of the related model's own
fn prefetched_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    prefetch: Type<'db>,
) -> Option<(Name, Type<'db>)> {
    let class = nominal_class(db, env, prefetch)?;
    if !is_class_named(db, class, "django.db.models.query", "Prefetch") {
        return None;
    }
    let ClassType::Generic(alias) = class else {
        return None;
    };
    let [lookup, queryset, to_attr] = alias.specialization(db).types(db) else {
        return None;
    };
    let to_attr = Name::new(to_attr.as_string_literal()?.value(db));
    let lookup = lookup.as_string_literal()?.value(db);
    if lookup.contains("__") {
        return None;
    }
    let rows_of =
        |related: StaticClassLiteral<'db>| match queryset_or_manager_model(db, env, *queryset) {
            Some(given) if given == related => {
                queryset.iterate(db, env).homogeneous_element_type(db, env)
            }
            Some(given) if given.is_known(db, KnownClass::DjangoModel) => {
                Type::instance(db, env, related.default_specialization(db))
            }
            _ => Type::unknown(),
        };
    let accessor = Type::instance(db, env, model.default_specialization(db))
        .member(db, env, lookup)
        .place
        .ignore_possibly_undefined();
    let ty = match accessor {
        Some(accessor) if is_manager(db, env, accessor) == Some(true) => {
            queryset_or_manager_model(db, env, accessor).map_or_else(Type::unknown, |related| {
                KnownClass::List.to_specialized_instance(db, env, &[rows_of(related)])
            })
        }
        Some(accessor) => {
            let related = accessor.filter_union(db, env, |element| !element.is_none(db));
            instance_model(db, env, related).map_or_else(Type::unknown, |related| {
                UnionType::from_two_elements(db, env, rows_of(related), Type::none(db, env))
            })
        }
        None => Type::unknown(),
    };
    Some((to_attr, ty))
}

/// whether `key` is a keyword the method `method` declares itself, rather than
/// a field lookup. the `*_or_create` family carries the values to apply on
/// create in `defaults` (and, since django 5.0, `create_defaults` on
/// `update_or_create`), so those names are django's own
pub(in crate::types) fn is_method_own_keyword(method: &str, key: &str) -> bool {
    match method {
        "get_or_create" | "aget_or_create" => key == "defaults",
        "update_or_create" | "aupdate_or_create" => key == "defaults" || key == "create_defaults",
        _ => false,
    }
}

/// how a queryset method reads a keyword naming a field of its model
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum KeywordRead {
    /// a lookup, as `filter()` reads its keywords and those of the `Q`s it is given
    Lookup,
    /// a field the row is created with, which `create()` hands to the model
    Create,
    /// a field `update()` sets
    Update,
}

/// a keyword of a queryset method call that names a field of the model
pub(in crate::types) struct FieldKeyword<'a> {
    pub(in crate::types) keyword: &'a ast::Keyword,
    pub(in crate::types) name: &'a ast::Identifier,
    pub(in crate::types) read: KeywordRead,
}

/// the keywords of a call of django's queryset method `method` that name fields of
/// the model, each with how the method reads it: the call's own keywords, a keyword the method
/// declares itself aside, and the lookups of the `Q`s the expressions it resolves hold (see
/// [`collect_q_lookup_keywords`]): those of a lookup method's positional arguments, of the value
/// of a lookup or of a field `update()` sets, of the expressions `order_by()` and the like are
/// given positionally, and of the expressions `annotate()`, `alias()`, `aggregate()` and
/// `values()` add (see [`added_expression_q_keywords`])
///
/// `names` are the names the queryset's chain added and `models` the models the call reads its
/// keywords against. a keyword that resolves to a name the chain added is left out, as that
/// resolves before the model's fields do
pub(in crate::types) fn queryset_call_keywords<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    method: &str,
    arguments: &'a ast::Arguments,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    names: AddedNames<'db>,
    models: &[StaticClassLiteral<'db>],
) -> Vec<FieldKeyword<'a>> {
    let Some(kind) = queryset_method_kind(method) else {
        return Vec::new();
    };
    let is_added =
        |read: AddedNamesRead, path: &str| resolves_added_name(db, env, names, read, models, path);
    // a `Q` resolves as a lookup does, an expression or a filtered relation the chain added
    // before the model's fields
    let is_added_to_q = |path: &str| is_added(AddedNamesRead::All, path);
    let q_keywords = |keywords: Vec<&'a ast::Keyword>| {
        keywords.into_iter().filter_map(|keyword| {
            let name = keyword.arg.as_ref()?;
            (!is_added_to_q(name.as_str())).then_some(FieldKeyword {
                keyword,
                name,
                read: KeywordRead::Lookup,
            })
        })
    };
    let read = match kind {
        QuerysetMethodKind::Lookup => KeywordRead::Lookup,
        QuerysetMethodKind::Create => KeywordRead::Create,
        QuerysetMethodKind::Update => KeywordRead::Update,
        QuerysetMethodKind::Annotate => {
            return added_expression_q_keywords(
                db,
                env,
                arguments,
                expression_type,
                &is_added_to_q,
                AddedFirst::Positional,
            );
        }
        QuerysetMethodKind::Aggregate => {
            return added_expression_q_keywords(
                db,
                env,
                arguments,
                expression_type,
                &is_added_to_q,
                AddedFirst::Keywords,
            );
        }
        QuerysetMethodKind::FieldNames => {
            let mut lookups = Vec::new();
            for argument in &arguments.args {
                collect_q_lookup_keywords(db, env, argument, expression_type, &mut lookups);
            }
            let mut found: Vec<FieldKeyword<'a>> = q_keywords(lookups).collect();
            // `values()` hands its keywords to `annotate()`
            if method == "values" {
                found.extend(added_expression_q_keywords(
                    db,
                    env,
                    arguments,
                    expression_type,
                    &is_added_to_q,
                    AddedFirst::Keywords,
                ));
            }
            return found;
        }
        _ => return Vec::new(),
    };
    let own_read = added_names_read(kind, method);
    let named = |keyword: &'a ast::Keyword| Some((keyword, keyword.arg.as_ref()?));
    let mut found: Vec<FieldKeyword<'a>> = arguments
        .keywords
        .iter()
        .filter_map(named)
        .filter(|(_, name)| {
            read == KeywordRead::Update
                || !(is_method_own_keyword(method, name.as_str())
                    || is_added(own_read, name.as_str()))
        })
        .map(|(keyword, name)| FieldKeyword {
            keyword,
            name,
            read,
        })
        .collect();
    let mut lookups = Vec::new();
    if read == KeywordRead::Lookup {
        lookups.extend(q_lookup_keywords(
            db,
            env,
            method,
            arguments,
            expression_type,
        ));
    }
    // the value of a lookup, and of a field `update()` sets, is resolved as an expression. the
    // values `create()` is given are the row's
    if read != KeywordRead::Create {
        for (keyword, name) in arguments.keywords.iter().filter_map(named) {
            if !is_method_own_keyword(method, name.as_str()) {
                collect_q_lookup_keywords(db, env, &keyword.value, expression_type, &mut lookups);
            }
        }
    }
    found.extend(q_keywords(lookups));
    found
}

/// which of the arguments of a queryset method that adds expressions it adds first
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddedFirst {
    /// `QuerySet._annotate` adds the expressions given positionally before the keywords
    Positional,
    /// `QuerySet.aggregate` adds them after
    Keywords,
}

/// the lookups of the `Q`s the expressions `annotate()`, `alias()`, `aggregate()` or `values()`
/// adds hold, which resolve against the query as a lookup does: `place` in
/// `annotate(n=Q(place="a"))` and in `aggregate(n=Count("id", filter=Q(place="a")))`. each
/// expression is followed as [`collect_q_lookup_keywords`] follows one
///
/// the method adds the expressions one by one, and a lookup resolves the names added before it
/// ahead of the model's fields. so a `Q` sees the names of the keywords before its own, and a dict
/// unpacked into the keywords adds names that can't be told, which leaves the `Q`s after it alone.
/// an expression given positionally is added under its default alias, which isn't read, so where
/// that is added `first` leaves every `Q` alone. its own `Q`s are never resolved: an expression
/// holding one has no default alias, which the method refuses with a `TypeError`
fn added_expression_q_keywords<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    arguments: &'a ast::Arguments,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    is_added: &dyn Fn(&str) -> bool,
    first: AddedFirst,
) -> Vec<FieldKeyword<'a>> {
    let mut found = Vec::new();
    if first == AddedFirst::Positional && !arguments.args.is_empty() {
        return found;
    }
    let mut own_names: Vec<&str> = Vec::new();
    for keyword in &arguments.keywords {
        let Some(added) = &keyword.arg else {
            break;
        };
        let mut lookups = Vec::new();
        collect_q_lookup_keywords(db, env, &keyword.value, expression_type, &mut lookups);
        found.extend(lookups.into_iter().filter_map(|keyword| {
            let name = keyword.arg.as_ref()?;
            let root = name
                .split_once("__")
                .map_or(name.as_str(), |(root, _)| root);
            (!own_names.contains(&root) && !is_added(name.as_str())).then_some(FieldKeyword {
                keyword,
                name,
                read: KeywordRead::Lookup,
            })
        }));
        own_names.push(added.as_str());
    }
    found
}

/// the outcome of resolving one lookup / field-name key against a model
pub(in crate::types) enum FieldResolution<'db> {
    /// the leading segment names no field of `model`
    Unknown { model: Box<str>, segment: Box<str> },
    /// `Query.build_lookup` refuses `lookups`, the names after a field from the first it refuses,
    /// applied to an expression whose output field is of the class `field`
    UnsupportedLookup { lookups: Box<str>, field: Box<str> },
    /// `Query.setup_joins` refuses the transforms after the field `field`, which it names by
    /// `segment`, the first of them
    JoinNotPermitted { segment: Box<str>, field: Box<str> },
    /// resolved; `operand` is what the lookup expects of its value, or `None`
    /// when the lookup has no statically-checkable operand (relations,
    /// chained transforms, custom lookups)
    Resolved { operand: Option<LookupOperand<'db>> },
}

/// what a lookup expects of the value it is given
///
/// django's `Query.build_lookup` refuses `None` as the value of every lookup but `exact` and
/// `iexact`, which it builds as `isnull=True`, with `ValueError: Cannot use None as a query value`,
/// where the lookup's preparation leaves it `None`
pub(in crate::types) enum LookupOperand<'db> {
    /// a value assignable to the type. a lookup's isn't `None`, whatever the type
    Value(Type<'db>),
    /// what `exact` and `iexact` take: `None`, or a value assignable to the type
    ValueOrNone(Type<'db>),
    /// any value but `None`
    NotNone,
    /// what django's `in` and `range` lookups take: an expression, which django resolves, or
    /// else an iterable it reads the values of. anything else raises a `TypeError`
    Iterable,
}

/// the first of the models a lookup is checked against that it fails for, and how
pub(in crate::types) enum LookupFailure<'db> {
    /// the segment names no field of `model`
    Unknown { model: Box<str>, segment: Box<str> },
    /// see [`FieldResolution::UnsupportedLookup`]
    UnsupportedLookup { lookups: Box<str>, field: Box<str> },
    /// see [`FieldResolution::JoinNotPermitted`]
    JoinNotPermitted { segment: Box<str>, field: Box<str> },
    /// the value, of type `value_ty`, isn't assignable to the `operand` the lookup on `model`
    /// expects
    Value {
        model: Box<str>,
        value_ty: Type<'db>,
        operand: Type<'db>,
    },
    /// the value, of type `value_ty`, is neither an expression nor an iterable, which the
    /// lookup on `model` expects
    NotIterable {
        model: Box<str>,
        value_ty: Type<'db>,
    },
    /// the value, of type `value_ty`, may be `None`, which the lookup on `model` refuses
    NoneValue {
        model: Box<str>,
        value_ty: Type<'db>,
    },
}

/// the first of `models` a lookup fails for, and how: `resolve` resolves its key against a model,
/// and `value_ty` is the type of the value it is given, where it is given one. the value of a
/// `lookup` may be `None` only where its operand takes it (see [`LookupOperand`]); a `create()` or
/// `update()` assignment's may where the field's type takes it
pub(in crate::types) fn lookup_failure<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    models: &[StaticClassLiteral<'db>],
    resolve: impl Fn(StaticClassLiteral<'db>) -> FieldResolution<'db>,
    value_ty: Option<Type<'db>>,
    lookup: bool,
) -> Option<LookupFailure<'db>> {
    let may_be_none = |value_ty: Type<'db>| match value_ty {
        Type::Union(union) => union.elements(db).iter().any(|element| element.is_none(db)),
        _ => value_ty.is_none(db),
    };
    let none_value = |model: StaticClassLiteral<'db>, value_ty: Type<'db>| {
        (lookup && may_be_none(value_ty)).then(|| LookupFailure::NoneValue {
            model: model.name(db).as_str().into(),
            value_ty,
        })
    };
    models.iter().find_map(|model| match resolve(*model) {
        FieldResolution::Unknown { model, segment } => {
            Some(LookupFailure::Unknown { model, segment })
        }
        FieldResolution::UnsupportedLookup { lookups, field } => {
            Some(LookupFailure::UnsupportedLookup { lookups, field })
        }
        FieldResolution::JoinNotPermitted { segment, field } => {
            Some(LookupFailure::JoinNotPermitted { segment, field })
        }
        FieldResolution::Resolved {
            operand: Some(LookupOperand::Iterable),
        } => {
            let value_ty = value_ty?;
            // django's `In` and `Range` take a value with a `resolve_expression` as it is, and
            // iterate any other
            let fails = |element: Type<'db>| {
                element.try_iterate(db, env).is_err()
                    && element
                        .member(db, env, "resolve_expression")
                        .place
                        .is_undefined()
            };
            let fails = match value_ty {
                Type::Union(union) => union.elements(db).iter().any(|element| fails(*element)),
                _ => fails(value_ty),
            };
            fails.then(|| LookupFailure::NotIterable {
                model: model.name(db).as_str().into(),
                value_ty,
            })
        }
        FieldResolution::Resolved {
            operand: Some(LookupOperand::NotNone),
        } => none_value(*model, value_ty?),
        FieldResolution::Resolved {
            operand: Some(LookupOperand::Value(operand)),
        } => {
            let value_ty = value_ty?;
            if let Some(failure) = none_value(*model, value_ty) {
                return Some(failure);
            }
            (!value_ty.is_assignable_to(db, env, operand)).then(|| LookupFailure::Value {
                model: model.name(db).as_str().into(),
                value_ty,
                operand,
            })
        }
        FieldResolution::Resolved {
            operand: Some(LookupOperand::ValueOrNone(operand)),
        } => {
            let value_ty = value_ty?;
            let operand = UnionType::from_two_elements(db, env, operand, Type::none(db, env));
            (!value_ty.is_assignable_to(db, env, operand)).then(|| LookupFailure::Value {
                model: model.name(db).as_str().into(),
                value_ty,
                operand,
            })
        }
        FieldResolution::Resolved { operand: None } => None,
    })
}

/// a field reachable by name from a model, for path walking
#[derive(Clone)]
struct FieldRef<'db> {
    relation_model: Option<StaticClassLiteral<'db>>,
    is_relation: bool,
    /// the type accepted when writing / filtering the field: what its `__set__` takes
    set_type: Type<'db>,
    /// the type read back from a `values()`/`values_list()` row — the field's
    /// `_GT` for a concrete field, the target pk for a bare relation
    value_type: Type<'db>,
    /// the field descriptor's own declared type (`CharField[str, str]`), for the
    /// questions only the field *class* answers. `None` for a name the model
    /// declares no field for — `pk`, and the synthesized `<fk>_id` attnames
    declared_type: Option<Type<'db>>,
    /// the to-one relation the name is the attname of: `author` for `author_id`
    attname_of: Option<Name>,
}

impl<'db> FieldRef<'db> {
    /// a reverse relation, which reads back as rows of the model declaring it
    fn reverse(source: StaticClassLiteral<'db>) -> Self {
        Self {
            relation_model: Some(source),
            is_relation: true,
            set_type: Type::unknown(),
            value_type: Type::unknown(),
            declared_type: None,
            attname_of: None,
        }
    }

    /// the model a path goes on to through the field, the one the relation points at. `None`
    /// for a field that is no relation
    ///
    /// a many-to-many field, which the model reads as a manager, is a relation to its `_To`
    fn followed_model(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<RelationTarget<'db>> {
        let target = if self.is_relation {
            self.relation_model
        } else {
            let ty = self
                .declared_type
                .filter(|ty| is_many_to_many_instance(db, env, *ty))?;
            m2m_target_and_through(db, env, ty).and_then(|(target, _)| as_model(db, env, target))
        };
        Some(target.map_or(RelationTarget::Untold, RelationTarget::Model))
    }
}

/// the model a relation points at, as a path through the relation reaches it
#[derive(Clone, Copy)]
enum RelationTarget<'db> {
    Model(StaticClassLiteral<'db>),
    /// a lazy reference, or a target that is no model
    Untold,
}

impl<'db> RelationTarget<'db> {
    fn model(self) -> Option<StaticClassLiteral<'db>> {
        match self {
            Self::Model(model) => Some(model),
            Self::Untold => None,
        }
    }
}

/// resolve `name` (a real field, `pk`, `id`, or an `<fk>_id` attname) on
/// `model` to a reference for path walking
fn field_ref<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<FieldRef<'db>> {
    let fields = model.fields(db, None, CodeGeneratorKind::Django);
    let known = known(db, env, model);

    if name == "pk" {
        let pk = primary_key_attribute(db, env, model);
        return Some(FieldRef {
            relation_model: None,
            is_relation: false,
            set_type: pk.write,
            value_type: pk.read,
            declared_type: None,
            attname_of: None,
        });
    }

    if let Some(field) = fields.get(name) {
        if is_relation_field_instance(db, env, field.declared_ty) {
            let target = field_get_type(db, env, field.declared_ty)
                .map(|ty| ty.filter_union(db, env, |element| !element.is_none(db)));
            let relation_model = target
                .and_then(|target| instance_static_class(db, env, target))
                .filter(|target| is_model(db, *target));
            // a bare relation in a `values()` row reads as the target's pk
            let value_type =
                relation_model.map_or_else(Type::unknown, |target| model_pk_type(db, env, target));
            return Some(FieldRef {
                relation_model,
                is_relation: true,
                set_type: Type::unknown(),
                value_type,
                declared_type: Some(field.declared_ty),
                attname_of: None,
            });
        }
        return Some(FieldRef {
            relation_model: None,
            is_relation: false,
            set_type: field_write_type(db, env, model, field.declared_ty),
            value_type: field_get_type(db, env, field.declared_ty).unwrap_or_else(Type::unknown),
            declared_type: Some(field.declared_ty),
            attname_of: None,
        });
    }

    // what django adds to a model the reading doesn't know is created can't be
    // told: any name may be a relation to a model that can't be told
    let Some(known) = known else {
        return Some(FieldRef {
            relation_model: None,
            is_relation: true,
            set_type: Type::unknown(),
            value_type: Type::unknown(),
            declared_type: None,
            attname_of: None,
        });
    };
    match parent_link_name(db, known, name) {
        ParentLinkName::Link(parent) => {
            return Some(FieldRef {
                relation_model: Some(parent),
                is_relation: true,
                set_type: Type::unknown(),
                value_type: model_pk_type(db, env, parent),
                declared_type: None,
                attname_of: None,
            });
        }
        // a link django may add is a relation to a model that can't be told
        ParentLinkName::Possible => {
            return Some(FieldRef {
                relation_model: None,
                is_relation: true,
                set_type: Type::unknown(),
                value_type: Type::unknown(),
                declared_type: None,
                attname_of: None,
            });
        }
        ParentLinkName::Attname(_) | ParentLinkName::None => {}
    }

    // the automatic key is a field of the class the app's `default_auto_field` names, whose
    // lookups prepare their values as it does
    if name == "id"
        && let Some(auto_field) = auto_key_field_class(db, env, model)
        && let Some(declared) = field_instance_for_model(db, env, auto_field, None, None, None)
    {
        return Some(FieldRef {
            relation_model: None,
            is_relation: false,
            set_type: field_write_type(db, env, model, declared),
            value_type: KnownClass::Int.to_instance(db, env),
            declared_type: Some(declared),
            attname_of: None,
        });
    }

    // synthesized names: the auto `id`, the `<fk>_id` attnames and those of the
    // parent links. a synthesized method such as `get_<field>_display` is not a
    // field, so no lookup names one
    let Some(SynthesizedValue::Column(attribute) | SynthesizedValue::KeyAlias(attribute)) =
        synthesized_value(db, env, known, model, fields, name)
    else {
        return None;
    };
    Some(FieldRef {
        relation_model: None,
        is_relation: false,
        set_type: attribute.write,
        value_type: attribute.read,
        declared_type: None,
        // every name here but the automatic `id` is an attname
        attname_of: name.strip_suffix("_id").map(Name::new),
    })
}

/// what a lookup segment names on a model
enum LookupField<'db> {
    /// a field the model declares, `pk`, or a synthesized attname
    Field(FieldRef<'db>),
    /// a relation another model declares to this one, spanned by its query
    /// name; the lookup continues on `source`. `field` is the attribute of
    /// `source` declaring it
    Reverse {
        source: StaticClassLiteral<'db>,
        field: Option<Name>,
    },
    /// a relation in the model's module might be named so, but can't be
    /// resolved
    Undetermined,
    /// nothing the model has is named so
    Unknown,
}

impl<'db> LookupField<'db> {
    fn resolve(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        model: StaticClassLiteral<'db>,
        name: &str,
    ) -> Self {
        // django's `Options.get_field` looks among the forward fields first
        if let Some(field) = field_ref(db, env, model, name) {
            return Self::Field(field);
        }
        match reverse_relation(db, env, model, name) {
            ReverseRelation::Known { source, field, .. } => Self::Reverse { source, field },
            ReverseRelation::Undetermined => Self::Undetermined,
            ReverseRelation::None => Self::Unknown,
        }
    }

    /// what the segment `name` of a lookup names on `model`: the field django's query reads it
    /// as
    ///
    /// `Query.names_to_path` replaces `pk` with the name of the model's key, and asks
    /// `Options.get_field`, which knows a to-one relation by its attname too. so `pk` on a model
    /// whose key is a relation, and `author_id`, are the relation itself: they take the values
    /// it takes, a row of the model it points at included, and a lookup goes on through them
    fn resolve_segment(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        model: StaticClassLiteral<'db>,
        name: &str,
    ) -> Self {
        Self::resolve_segment_named(db, env, model, name).0
    }

    /// [`Self::resolve_segment`], with what the segment names: the key's field for `pk`, the
    /// relation for its attname
    fn resolve_segment_named(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        model: StaticClassLiteral<'db>,
        name: &str,
    ) -> (Self, SegmentNames<'db>) {
        let name = if name == "pk" {
            match model_key(db, env, model) {
                ModelKey::Field(name, _) => name.clone(),
                ModelKey::ParentLink(parent) => parent_link_name_of(db, parent),
                ModelKey::Auto => Name::new_static("id"),
                // a key that can't be told is what `pk` alone says of it
                ModelKey::None => Name::new(name),
            }
        } else {
            Name::new(name)
        };
        match Self::resolve(db, env, model, &name) {
            Self::Field(FieldRef {
                attname_of: Some(relation),
                ..
            }) => {
                let found = Self::resolve(db, env, model, &relation);
                let names = match found {
                    Self::Field(_) => SegmentNames::Attname(relation),
                    _ => SegmentNames::of_lookup_field(&found, relation),
                };
                (found, names)
            }
            found => {
                let names = SegmentNames::of_lookup_field(&found, name);
                (found, names)
            }
        }
    }

    /// whether a lookup can traverse into, or end on, what this names
    fn is_found(&self) -> bool {
        matches!(self, Self::Field(_) | Self::Reverse { .. })
    }
}

/// the operand a single recognized lookup expects on a concrete field whose lookups take
/// `set_type`; `None` for lookups without a checkable operand. `prepares_none` is whether the
/// field's own `get_prep_value`, which the lookups that prepare their value call, may make
/// something else of `None`
fn concrete_lookup_operand<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    set_type: Type<'db>,
    containment: ContainmentLookups,
    prepares_none: bool,
    lookups: &[&str],
) -> Option<LookupOperand<'db>> {
    // chained transforms (`date__year`) can't be resolved statically here
    let [lookup] = lookups else {
        return None;
    };
    let prepared = |value| {
        if prepares_none {
            LookupOperand::ValueOrNone(value)
        } else {
            LookupOperand::Value(value)
        }
    };
    let value = match (*lookup, containment) {
        ("in" | "range", _) => return Some(LookupOperand::Iterable),
        ("exact" | "iexact", _) => return Some(LookupOperand::ValueOrNone(set_type)),
        ("gt" | "gte" | "lt" | "lte", _)
        | ("contains" | "contained_by", ContainmentLookups::Value) => {
            return Some(prepared(set_type));
        }
        ("contains", ContainmentLookups::Unchecked) => {
            return (!prepares_none).then_some(LookupOperand::NotNone);
        }
        ("contained_by", _) => return None,
        // django's `PatternLookup` makes a string of its value with `str()`
        ("contains" | "icontains" | "startswith" | "istartswith" | "endswith" | "iendswith", _) => {
            KnownClass::Object.to_instance(db, env)
        }
        ("regex" | "iregex" | "search" | "trigram_similar", _) => {
            KnownClass::Str.to_instance(db, env)
        }
        ("isnull", _) => KnownClass::Bool.to_instance(db, env),
        // date/time transforms chain further — skip rather than risk a false positive
        _ => return None,
    };
    Some(LookupOperand::Value(value))
}

/// the classes of the `contains` and `contained_by` lookups django registers on a field
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainmentLookups {
    /// `Field`'s own: `contains` is a text `LIKE`, and no `contained_by` is registered
    Text,
    /// `JSONField`'s `DataContains` and `ContainedBy`, `ArrayField`'s `ArrayContains` and
    /// `ArrayContainedBy`, and `HStoreField`'s `DataContains` and `ContainedBy`, which prepare
    /// their value as the field prepares its own
    Value,
    /// `RangeField`'s `RangeContains`, which takes an element of the range as well as a range
    Unchecked,
}

impl ContainmentLookups {
    /// read off the nearest class of the field's mro that registers lookups of its own
    fn of<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, field: &FieldRef<'db>) -> Self {
        field
            .declared_type
            .and_then(|ty| nominal_class(db, env, ty))
            .and_then(|class| {
                class
                    .iter_mro(db)
                    .filter_map(ClassBase::into_class)
                    .find_map(|ancestor| {
                        let named = |module, name| is_class_named(db, ancestor, module, name);
                        if named("django.db.models.fields.json", "JSONField")
                            || named("django.contrib.postgres.fields.array", "ArrayField")
                            || named("django.contrib.postgres.fields.hstore", "HStoreField")
                        {
                            Some(Self::Value)
                        } else if named("django.contrib.postgres.fields.ranges", "RangeField") {
                            Some(Self::Unchecked)
                        } else {
                            None
                        }
                    })
            })
            .unwrap_or(Self::Text)
    }
}

/// how the code reading a field path reads the names after the field the path reaches
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum PathEnd {
    /// as `Query.build_lookup` reads those of a filter's keyword: transforms, then a lookup
    Lookup,
    /// as `Query.setup_joins` reads those of `values()`, `order_by()` and `F()`: transforms alone
    Transform,
    /// as the reading of a lookup's names that django's checks or a library do, which only a
    /// relation's are read for
    Unchecked,
}

impl PathEnd {
    fn chain_end(self) -> lookups::ChainEnd {
        match self {
            Self::Transform => lookups::ChainEnd::Transform,
            Self::Lookup | Self::Unchecked => lookups::ChainEnd::Lookup,
        }
    }
}

/// the class of the field whose lookups and transforms django reads the names after a relation
/// of `model`, `found` by `name`, with, as `end` reads them. a forward relation answers them
/// itself, a reverse one asks the forward field for a lookup, and `setup_joins` applies a
/// transform to the key of the model the reverse relation reaches. a many-to-many relation ends
/// on the foreign key of its through model, which for one django makes is a `ForeignKey`. `None`
/// where the class can't be told
fn relation_names_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
    found: &LookupField<'db>,
    end: PathEnd,
) -> Option<lookups::ClassKey> {
    let field_class = |field: &FieldRef<'db>| instance_static_class(db, env, field.declared_type?);
    // the link multi-table inheritance adds is a `OneToOneField`, whose reverse relation asks it
    let one_to_one = || lookups::ClassKey::named("django.db.models.fields.related.OneToOneField");
    match found {
        LookupField::Field(field) if field.declared_type.is_none() => {
            let is_parent_link = known(db, env, model).is_some_and(|known| {
                matches!(parent_link_name(db, known, name), ParentLinkName::Link(_))
            });
            is_parent_link.then(one_to_one).flatten()
        }
        LookupField::Field(field) => {
            let class = field_class(field)?;
            if has_base(db, class, KnownClass::DjangoManyToManyField) {
                return many_to_many_link_class(db, env, model, name, false);
            }
            lookups::ClassKey::of(db, class)
        }
        LookupField::Reverse { source, field } => {
            // the forward field's class, `None` for a parent link django adds
            let class = match field {
                Some(field_name) => {
                    let class = field_class(&field_ref(db, env, *source, field_name)?)?;
                    if has_base(db, class, KnownClass::DjangoManyToManyField) {
                        return many_to_many_link_class(db, env, *source, field_name, true);
                    }
                    Some(class)
                }
                None => None,
            };
            match end {
                PathEnd::Transform => {
                    let key = match model_key(db, env, *source) {
                        ModelKey::Field(_, key) => instance_static_class(db, env, key.declared_ty),
                        ModelKey::Auto => auto_key_field_class(db, env, *source),
                        ModelKey::ParentLink(_) | ModelKey::None => None,
                    }?;
                    lookups::ClassKey::of(db, key)
                }
                // the reverse relation django makes, a `ManyToOneRel` or a `OneToOneRel`, asks
                // the forward field
                PathEnd::Lookup | PathEnd::Unchecked => match class {
                    Some(class) => member_definer_is_djangos(db, class, "rel_class")
                        .then(|| lookups::ClassKey::of(db, class))
                        .flatten(),
                    None => one_to_one(),
                },
            }
        }
        LookupField::Undetermined | LookupField::Unknown => None,
    }
}

/// the class of the field a path through the many-to-many field `name` of `model` ends on, which
/// django reads the lookups after the path from: the through model's relation to the model the
/// field points at, or for a path from that model (`reverse`), to `model`. django makes the
/// through model of a field given none with a `ForeignKey` to each side
fn many_to_many_link_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
    reverse: bool,
) -> Option<lookups::ClassKey> {
    if !many_to_many_gives(db, env, model, name, "through")? {
        return lookups::ClassKey::named("django.db.models.fields.related.ForeignKey");
    }
    // with `through_fields` the through model may relate to a side more than once
    if many_to_many_gives(db, env, model, name, "through_fields")? {
        return None;
    }
    let field = field_ref(db, env, model, name)?;
    let target = field.followed_model(db, env)?.model()?;
    // a field relating a model to itself relates the through model to it twice
    if target == model {
        return None;
    }
    let linked = if reverse { model } else { target };
    let (_, through) = m2m_target_and_through(db, env, field.declared_type?)?;
    let through = as_model(db, env, through)?;
    let fields = through.fields(db, None, CodeGeneratorKind::Django);
    let mut links = Vec::new();
    for name in fields.keys() {
        let field = field_ref(db, env, through, name.as_str())?;
        match field.relation_model {
            Some(model) if field.is_relation && model == linked => links.push(field),
            // a relation to a model that can't be told may be the link
            None if field.is_relation => return None,
            _ => {}
        }
    }
    // django refuses a through model relating to the side more than once
    match links.as_slice() {
        [link] => field_class_key(db, env, link),
        _ => None,
    }
}

/// whether the call declaring the many-to-many field `name` of `model` gives `argument`, read
/// only where django's field class contributes the field
fn many_to_many_gives<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
    argument: &str,
) -> Option<bool> {
    let fields = model.fields(db, None, CodeGeneratorKind::Django);
    let field = fields.get(name)?;
    let definition = field.first_declaration?;
    let class = instance_static_class(db, env, field.declared_ty)?;
    if !member_definer_is_djangos(db, class, "contribute_to_class") {
        return None;
    }
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => Some(assignment.value(&module)),
        DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module),
        _ => None,
    };
    let call = value.and_then(ast::Expr::as_call_expr)?;
    Some(!matches!(
        FieldConstructorArguments::bind(db, definition, call, ArgumentReading::Ordinary)
            .get(argument),
        BoundArgument::Absent
    ))
}

/// the field class `field` is an instance of, as the reading of lookups keys it
fn field_class_key<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field: &FieldRef<'db>,
) -> Option<lookups::ClassKey> {
    lookups::ClassKey::of(db, instance_static_class(db, env, field.declared_type?)?)
}

/// the names django takes after `path`, read against `model` as `end` reads it: the lookups and
/// transforms of the field it reaches, after the transforms it applies to the field. where `last`,
/// the name is the last of the path, which for [`PathEnd::Lookup`] may be a lookup
fn lookup_names_after<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    path: &str,
    end: PathEnd,
    last: bool,
) -> Vec<Name> {
    let walk = walk_lookup(db, env, model, path, end);
    if !matches!(walk.resolution, FieldResolution::Resolved { .. }) {
        return Vec::new();
    }
    let segments: Vec<&str> = path.split("__").collect();
    let Some(field_segment) = walk
        .segments
        .iter()
        .rev()
        .find(|segment| segment.names != SegmentNames::Lookup)
    else {
        return Vec::new();
    };
    let Some(&name) = segments.get(field_segment.index) else {
        return Vec::new();
    };
    let before = segments.get(field_segment.index + 1..).unwrap_or_default();
    let (found, names) = LookupField::resolve_segment_named(db, env, field_segment.model, name);
    let declared = match &names {
        SegmentNames::Field(declared) | SegmentNames::Attname(declared) => declared.as_str(),
        _ => name,
    };
    let class = match &found {
        LookupField::Field(field) if field.followed_model(db, env).is_none() => {
            field_class_key(db, env, field)
        }
        LookupField::Field(_) | LookupField::Reverse { .. } => {
            relation_names_class(db, env, field_segment.model, declared, &found, end)
        }
        LookupField::Undetermined | LookupField::Unknown => None,
    };
    let Some(class) = class else {
        return Vec::new();
    };
    lookups::names_after(
        db,
        env.resolver_environment(db),
        class,
        before,
        end.chain_end(),
        last,
    )
    .into_iter()
    .map(|name| Name::new(name.as_str()))
    .collect()
}

/// whether each class `chain` finds the last name as is one of django's own, which the operand of
/// a lookup is read off by its name for
fn found_djangos(chain: &lookups::Chain) -> bool {
    matches!(
        chain,
        lookups::Chain::Taken { lookup: Some(classes) }
            if classes.iter().all(lookups::ClassKey::is_djangos)
    )
}

/// resolve a lookup key (`author__name__startswith`) against `model`, the names after its field
/// read as `end` reads them
pub(in crate::types) fn resolve_lookup<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    key: &str,
    end: PathEnd,
) -> FieldResolution<'db> {
    walk_lookup(db, env, model, key, end).resolution
}

/// what one `__`-separated segment of a field path names, on the model it is read on
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) enum SegmentNames<'db> {
    /// a field of the model, by the name the model declares it under: the key's for `pk`
    Field(Name),
    /// a to-one relation of the model, by the name the model declares it under, named by its
    /// attname: `author` for `author_id`
    Attname(Name),
    /// the relation `source` declares to the model, by the attribute declaring it
    Reverse {
        source: StaticClassLiteral<'db>,
        field: Option<Name>,
    },
    /// a member django adds to the model, spelled from the name of the field `field` with
    /// `prefix` before it and `suffix` after it: `get_color_display` for `color`
    Spelled {
        field: Name,
        prefix: Box<str>,
        suffix: Box<str>,
    },
    /// an attribute of the model that is no field: a method or a property
    Attribute(Name),
    /// a field the class reading the string declares itself, a form's or a serializer's
    Declared {
        class: StaticClassLiteral<'db>,
        name: Name,
    },
    /// a lookup or a transform applied to the field before it
    Lookup,
    /// what the model may have under the name can't be told
    Undetermined,
    /// nothing of the model's is named so
    Unknown,
}

/// one segment of a field path, as a walk of it reads it
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) struct WalkedSegment<'db> {
    /// the segment's position among the path's `__`-separated segments
    pub(in crate::types) index: usize,
    /// the model the segment is read on
    pub(in crate::types) model: StaticClassLiteral<'db>,
    pub(in crate::types) names: SegmentNames<'db>,
}

/// a lookup key read segment by segment, with what [`resolve_lookup`] makes of it
pub(in crate::types) struct LookupWalk<'db> {
    resolution: FieldResolution<'db>,
    /// the segments the walk reached, in order
    segments: Vec<WalkedSegment<'db>>,
}

impl<'db> SegmentNames<'db> {
    fn of_lookup_field(found: &LookupField<'db>, name: Name) -> Self {
        match found {
            LookupField::Field(_) => Self::Field(name),
            LookupField::Reverse { source, field } => Self::Reverse {
                source: *source,
                field: field.clone(),
            },
            LookupField::Undetermined => Self::Undetermined,
            LookupField::Unknown => Self::Unknown,
        }
    }
}

/// read a lookup key (`author__name__startswith`) against `model` segment by segment: the fields
/// it names through relations, then the lookups and transforms applied to the last of them, as
/// `end` reads them
pub(in crate::types) fn walk_lookup<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    key: &str,
    end: PathEnd,
) -> LookupWalk<'db> {
    let environment = env.resolver_environment(db);
    let segments: Vec<&str> = key.split("__").collect();
    let mut walked = Vec::new();
    let mut model = model;
    let mut index = 0;
    let done = |resolution, walked| LookupWalk {
        resolution,
        segments: walked,
    };

    loop {
        let segment = segments[index];
        let is_last = index + 1 == segments.len();

        // only the leading segment is unambiguously a field position; a later
        // unknown segment was already classified as a lookup below
        let (found, names) = LookupField::resolve_segment_named(db, env, model, segment);
        let declared_name = match &names {
            SegmentNames::Field(name) | SegmentNames::Attname(name) => Some(name.clone()),
            _ => None,
        };
        walked.push(WalkedSegment {
            index,
            model,
            names,
        });
        let field = match &found {
            LookupField::Field(field) => field.clone(),
            LookupField::Reverse { source, .. } => FieldRef::reverse(*source),
            LookupField::Undetermined => {
                return done(FieldResolution::Resolved { operand: None }, walked);
            }
            LookupField::Unknown => {
                return done(
                    FieldResolution::Unknown {
                        model: model.name(db).as_str().into(),
                        segment: segment.into(),
                    },
                    walked,
                );
            }
        };

        if let Some(relation_model) = field.followed_model(db, env) {
            if is_last {
                // `filter(author=…)` accepts an instance or a pk — skip typing
                return done(FieldResolution::Resolved { operand: None }, walked);
            }
            let RelationTarget::Model(target) = relation_model else {
                // lazy / unresolved relation target — can't validate further
                return done(FieldResolution::Resolved { operand: None }, walked);
            };
            let next = segments[index + 1];
            // after a relation hop the next segment is expected to be a field
            // on the target model — traverse into it
            let next_field = LookupField::resolve_segment(db, env, target, next);
            if next_field.is_found() {
                model = target;
                index += 1;
                continue;
            }
            let mut next_segment = |names| {
                walked.push(WalkedSegment {
                    index: index + 1,
                    model: target,
                    names,
                });
            };
            // otherwise the names after it are the relation's lookups and transforms
            // (`author__isnull`)
            let rest = segments.get(index + 1..).unwrap_or_default();
            let chain = declared_name
                .as_deref()
                .or(Some(segment))
                .and_then(|name| relation_names_class(db, env, model, name, &found, end))
                .map_or(lookups::Chain::Open, |class| {
                    lookups::read_chain(db, environment, class, rest, end.chain_end())
                });
            // what the relation's lookups answer can't be read, so the name may be one of them
            if matches!(chain, lookups::Chain::Open) {
                next_segment(SegmentNames::Undetermined);
                return done(FieldResolution::Resolved { operand: None }, walked);
            }
            if matches!(chain, lookups::Chain::Taken { .. }) {
                walked.extend((index + 1..segments.len()).map(|index| WalkedSegment {
                    index,
                    model: target,
                    names: SegmentNames::Lookup,
                }));
                let operand = match (rest, found_djangos(&chain)) {
                    (["isnull"], true) => {
                        Some(LookupOperand::Value(KnownClass::Bool.to_instance(db, env)))
                    }
                    (["in"], true) => Some(LookupOperand::Iterable),
                    // a relation's lookups prepare their value with the field it points at
                    (["gt" | "gte" | "lt" | "lte"], true) => Some(LookupOperand::NotNone),
                    _ => None,
                };
                return done(FieldResolution::Resolved { operand }, walked);
            }
            if matches!(next_field, LookupField::Undetermined) {
                next_segment(SegmentNames::Undetermined);
                return done(FieldResolution::Resolved { operand: None }, walked);
            }
            next_segment(SegmentNames::Unknown);
            return done(
                FieldResolution::Unknown {
                    model: target.name(db).as_str().into(),
                    segment: next.into(),
                },
                walked,
            );
        }

        let value_type = lookup_value_type(db, env, &field);
        if is_last {
            return done(
                FieldResolution::Resolved {
                    operand: Some(LookupOperand::ValueOrNone(value_type)),
                },
                walked,
            );
        }
        walked.extend((index + 1..segments.len()).map(|index| WalkedSegment {
            index,
            model,
            names: SegmentNames::Lookup,
        }));
        let rest = segments.get(index + 1..).unwrap_or_default();
        let chain = match end {
            PathEnd::Unchecked => None,
            PathEnd::Lookup | PathEnd::Transform => Some(
                field_class_key(db, env, &field).map_or(lookups::Chain::Open, |class| {
                    lookups::read_chain(db, environment, class, rest, end.chain_end())
                }),
            ),
        };
        match (&chain, end) {
            (
                Some(lookups::Chain::Refused {
                    index: refused,
                    field,
                }),
                PathEnd::Lookup,
            ) => {
                return done(
                    FieldResolution::UnsupportedLookup {
                        lookups: rest.get(*refused..).unwrap_or_default().join("__").into(),
                        field: field.name().into(),
                    },
                    walked,
                );
            }
            (Some(lookups::Chain::Refused { .. }), _) => {
                return done(
                    FieldResolution::JoinNotPermitted {
                        segment: rest.first().copied().unwrap_or_default().into(),
                        field: segment.into(),
                    },
                    walked,
                );
            }
            (Some(lookups::Chain::Taken { .. } | lookups::Chain::Open), PathEnd::Lookup)
                if !chain.as_ref().is_some_and(found_djangos) =>
            {
                return done(FieldResolution::Resolved { operand: None }, walked);
            }
            _ => {}
        }
        let containment = ContainmentLookups::of(db, env, &field);
        let prepares_none = field
            .declared_type
            .and_then(|ty| instance_static_class(db, env, ty))
            .is_none_or(|class| !member_definer_is_djangos(db, class, "get_prep_value"));
        let operand = concrete_lookup_operand(
            db,
            env,
            value_type,
            containment,
            prepares_none,
            &segments[index + 1..],
        );
        return done(FieldResolution::Resolved { operand }, walked);
    }
}

/// what a lookup takes on the concrete field `field`: what its `__set__` takes, and what the
/// field's own preparation of a lookup's value takes besides (see [`LookupPreparation`]). the
/// stubs declare `to_python` and `get_prep_value` as taking anything, so this is read off django's
/// own class, and only where no class before it overrides how the value is prepared. an
/// assignment isn't widened: the instance keeps the value it was given, which a read then gives
fn lookup_value_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field: &FieldRef<'db>,
) -> Type<'db> {
    let preparation = field
        .declared_type
        .and_then(|ty| nominal_class(db, env, ty))
        .and_then(|class| {
            class
                .iter_mro(db)
                .filter_map(ClassBase::into_class)
                .find_map(|ancestor| {
                    if let Some(preparation) = LookupPreparation::of(db, ancestor) {
                        return Some(Some(preparation));
                    }
                    let body = ancestor.class_literal(db).as_static()?.body_scope(db);
                    ["to_python", "get_prep_value", "get_db_prep_value"]
                        .iter()
                        .any(|name| body_has(db, body, name))
                        .then_some(None)
                })
                .flatten()
        });
    match preparation {
        None => field.set_type,
        Some(LookupPreparation::Uuid) => UnionType::from_two_elements(
            db,
            env,
            field.set_type,
            KnownClass::Int.to_instance(db, env),
        ),
        Some(LookupPreparation::Boolean) => UnionType::from_elements(
            db,
            env,
            [field.set_type, Type::int_literal(0), Type::int_literal(1)]
                .into_iter()
                .chain(
                    ["t", "True", "1", "f", "False", "0"]
                        .into_iter()
                        .map(|value| Type::string_literal(db, value)),
                ),
        ),
        Some(LookupPreparation::Str) => KnownClass::Object.to_instance(db, env),
        Some(LookupPreparation::Number(number)) => {
            // what `int(value)` or `float(value)` takes: the value of the first overload of the
            // class's `__new__`, after `cls`
            let takes = number
                .to_class_literal(db, env)
                .member(db, env, "__new__")
                .place
                .ignore_possibly_undefined()
                .and_then(|new| match new {
                    Type::FunctionLiteral(function) => function
                        .signature(db)
                        .overloads
                        .first()
                        .and_then(|signature| signature.parameters().get(1))
                        .map(Parameter::annotated_type),
                    _ => None,
                })
                .unwrap_or_else(Type::unknown);
            UnionType::from_two_elements(db, env, field.set_type, takes)
        }
    }
}

/// how one of django's field classes prepares a lookup's value beyond what its `__set__` takes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LookupPreparation {
    /// `UUIDField.to_python` takes an `int` as `UUID(int=...)`
    Uuid,
    /// `BooleanField.to_python` takes a value equal to `True` or `False`, `1` and `0` among them,
    /// and the strings `"t"`, `"True"`, `"1"`, `"f"`, `"False"` and `"0"`
    Boolean,
    /// the `to_python` of `CharField` and `TextField`, and `FilePathField.get_prep_value`, make a
    /// string of any value with `str()`
    Str,
    /// `IntegerField.get_prep_value` and `FloatField.get_prep_value` make a number of the value
    /// with `int()` or `float()`, which take a `Decimal` and, for `int()`, a `UUID`
    Number(KnownClass),
}

impl LookupPreparation {
    fn of(db: &dyn Db, class: ClassType<'_>) -> Option<Self> {
        const FIELDS_MODULE: &str = "django.db.models.fields";
        let named = |name: &str| is_class_named(db, class, FIELDS_MODULE, name);
        if named("UUIDField") {
            Some(Self::Uuid)
        } else if named("BooleanField") {
            Some(Self::Boolean)
        } else if named("CharField") || named("TextField") || named("FilePathField") {
            Some(Self::Str)
        } else if named("IntegerField") {
            Some(Self::Number(KnownClass::Int))
        } else if named("FloatField") {
            Some(Self::Number(KnownClass::Float))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// lookup expressions
//
// basedpython writes django's `__` lookup DSL as ordinary expressions:
// `filter(author.name == "x")` for `filter(author__name="x")`. the names in such
// an expression are field paths rather than values, so what counts as one is
// decided here, once — the checker types the path from this answer and the
// transpiler lowers it from the same one, so the two can't disagree about which
// query a call describes
// ---------------------------------------------------------------------------

/// the `__` lookup suffix a comparison operator spells, empty for the implicit
/// `exact`
///
/// `!=` is deliberately absent: django spells it as `.exclude(a=1)` or `~Q(a=1)`,
/// both of which change the queryset method being called, and a lowering that
/// silently swapped `filter` for `exclude` would rewrite the query rather than
/// spell it
fn lookup_suffix(op: ast::CmpOp) -> Option<&'static str> {
    match op {
        ast::CmpOp::Eq => Some(""),
        ast::CmpOp::Gt => Some("gt"),
        ast::CmpOp::GtE => Some("gte"),
        ast::CmpOp::Lt => Some("lt"),
        ast::CmpOp::LtE => Some("lte"),
        ast::CmpOp::In => Some("in"),
        _ => None,
    }
}

/// whether `method` accepts a lookup written as a positional expression
///
/// only the methods whose stub declares `*args` do. the `*_or_create` family is
/// a lookup method too, but its first positional parameter is `defaults`, so an
/// expression there would bind to that rather than to the keywords it lowers to
fn accepts_lookup_expressions(method: &str) -> bool {
    matches!(method, "filter" | "exclude" | "get" | "aget")
}

/// one positional argument that spells a field lookup as an expression
pub(crate) struct LookupExpression<'a, 'db> {
    /// the whole argument — the comparison the keyword replaces
    pub(crate) argument: &'a ast::Expr,
    /// the field path's nodes, root first: a `Name`, then its `Attribute`s and
    /// `Subscript`s
    pub(crate) path: Vec<&'a ast::Expr>,
    /// the type the root name takes — a relation's target model instance, so
    /// the rest of the path is ordinary member access
    pub(crate) root_type: Type<'db>,
    /// the value the field is compared against
    pub(crate) value: &'a ast::Expr,
    /// the keyword this lowers to (`author__name`, `published__gt`)
    pub(crate) key: String,
}

/// the field path `expr` spells, as its nodes root first. `None` for anything
/// that is not a plain `a.b["c"]` of loads — a call, an optional-chain link, an
/// arithmetic operand
fn field_path(expr: &ast::Expr) -> Option<Vec<&ast::Expr>> {
    let mut path = Vec::new();
    let mut current = expr;
    loop {
        match current {
            ast::Expr::Name(name) if name.ctx.is_load() => {
                path.push(current);
                path.reverse();
                return Some(path);
            }
            ast::Expr::Attribute(attribute) if attribute.ctx.is_load() && !attribute.optional => {
                path.push(current);
                current = &attribute.value;
            }
            // `typeof X` wears a subscript's shape without being one
            ast::Expr::Subscript(subscript) if subscript.ctx.is_load() && !subscript.is_typeof => {
                path.push(current);
                current = &subscript.value;
            }
            _ => return None,
        }
    }
}

/// the `__` segment a subscript spells on a json field: an object key or an array
/// index. `None` for every subscript django's transforms cannot spell, and for a key
/// `takes_key` says django reads otherwise
///
/// django builds its json path by trying `int()` on each segment, so a segment
/// that reads as an integer is an *index* and anything else is a key. that leaves
/// the string `"0"` with no spelling of its own — `data__0` is the index — and a
/// negative index with none either, since `data__-1` is not a keyword name
fn subscript_segment<'a>(
    subscript: &'a ast::ExprSubscript,
    takes_key: &dyn Fn(&str) -> bool,
) -> Option<Cow<'a, str>> {
    match &*subscript.slice {
        ast::Expr::NumberLiteral(number) => {
            let ast::Number::Int(index) = &number.value else {
                return None;
            };
            Some(Cow::Owned(index.as_u64()?.to_string()))
        }
        ast::Expr::StringLiteral(literal) => {
            let key = literal.value.to_str();
            // the key rides in a keyword's name, so it has to be spellable as
            // one. this also settles the numeric keys: no identifier reads as an
            // integer, so `data["0"]` is refused while `data[0]` is the index
            if !ruff_python_stdlib::identifiers::is_identifier(key) {
                return None;
            }
            if !takes_key(key) {
                return None;
            }
            Some(Cow::Borrowed(key))
        }
        // a variable key can't be read here, and a slice is postgres' `ArrayField`
        // spelling, which reads as an index on a json field
        _ => None,
    }
}

/// the `__` key `segments` spell, or `None` when django would read the joined
/// text back as a different list than the one that went in
///
/// django splits a keyword on `__` and nothing escapes it, so a segment holding
/// `__` (a json key), one ending in `_` ahead of another (`data["a_"] > 1`) and a
/// dunder attribute all mean something other than the path they came from
fn assemble_key(segments: &[Cow<'_, str>]) -> Option<String> {
    let key = segments.join("__");
    key.split("__")
        .eq(segments.iter().map(Cow::as_ref))
        .then_some(key)
}

/// the field the plain-name segments `names` reach from `model`, traversing
/// relations. `None` unless every leading segment is a relation and the last is a
/// field the model declares
fn path_field<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    names: &[&str],
) -> Option<FieldRef<'db>> {
    let (&last, leading) = names.split_last()?;
    let mut model = model;
    for name in leading {
        model = match LookupField::resolve(db, env, model, name) {
            LookupField::Field(field) if field.is_relation => field.relation_model?,
            LookupField::Reverse { source, .. } => source,
            _ => return None,
        };
    }
    field_ref(db, env, model, last)
}

/// the type the leading name of a lookup path takes: the target model's instance
/// for a relation, so the segments after it are ordinary member accesses on the
/// model they traverse into; the field's own read type otherwise
fn lookup_root_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<Type<'db>> {
    // a many-to-many field's `_GT` is its *through* model, not its target
    if let Some(field) = model.fields(db, None, CodeGeneratorKind::Django).get(name)
        && is_many_to_many_instance(db, env, field.declared_ty)
    {
        return m2m_target_and_through(db, env, field.declared_ty).map(|(target, _)| target);
    }
    let field = match LookupField::resolve(db, env, model, name) {
        LookupField::Field(field) => field,
        // a reverse relation spans the rows of the model declaring it
        LookupField::Reverse { source, .. } => FieldRef::reverse(source),
        LookupField::Undetermined | LookupField::Unknown => return None,
    };
    if field.is_relation {
        // an unresolved relation target leaves nothing to traverse into
        let target = field.relation_model?;
        return Some(Type::instance(db, env, target.default_specialization(db)));
    }
    Some(field.value_type)
}

/// the positional arguments of a lookup-method call that spell a lookup as an
/// expression, in source order
///
/// every gate here is a refusal: an argument this declines to classify keeps the
/// meaning it has today, and the transpiler leaves it exactly as written. a lookup
/// checked against several models is one only where it is one against each, and
/// its leading name takes the type it takes in any of them
pub(crate) fn lookup_expressions<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    scope: ScopeId<'db>,
    models: &[StaticClassLiteral<'db>],
    arguments: &'a ast::Arguments,
) -> Vec<LookupExpression<'a, 'db>> {
    let mut classified: Vec<Option<LookupExpression<'a, 'db>>> = arguments
        .args
        .iter()
        .map(|argument| {
            let mut root_types = Vec::with_capacity(models.len());
            let mut lookup = None;
            for model in models {
                let classified = lookup_expression(db, env, file, scope, *model, argument)?;
                root_types.push(classified.root_type);
                lookup = Some(classified);
            }
            let mut lookup = lookup?;
            lookup.root_type = UnionType::from_elements(db, env, root_types);
            Some(lookup)
        })
        .collect();

    // a lookup lowers to a keyword argument, which python requires after every
    // positional one, so only the trailing run of classified arguments can be
    // lowered — one followed by an argument that stays positional keeps its own
    // meaning too
    let trailing_run = classified
        .iter()
        .rposition(Option::is_none)
        .map_or(0, |last| last + 1);
    classified.drain(..trailing_run);

    // a key written twice is a duplicate keyword argument, which is a syntax
    // error rather than a query; a key an explicit keyword already spells is the
    // same collision
    let mut seen: Vec<&str> = arguments
        .keywords
        .iter()
        .filter_map(|keyword| keyword.arg.as_ref())
        .map(ast::Identifier::as_str)
        .collect();
    let mut duplicated = Vec::new();
    for lookup in classified.iter().flatten() {
        if seen.contains(&lookup.key.as_str()) {
            duplicated.push(lookup.key.clone());
        }
        seen.push(&lookup.key);
    }

    classified
        .into_iter()
        .flatten()
        .filter(|lookup| !duplicated.contains(&lookup.key))
        .collect()
}

/// the models a call spells lookups against, when its callee is a queryset /
/// manager method that takes them as positional expressions
pub(crate) fn lookup_call_models<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
) -> Vec<StaticClassLiteral<'db>> {
    let Type::BoundMethod(bound_method) = callee else {
        return Vec::new();
    };
    match django_queryset_method(db, env, bound_method) {
        Some((name, QuerysetMethodKind::Lookup)) if accepts_lookup_expressions(name.as_str()) => {
            queryset_or_manager_lookup_models(db, env, bound_method.self_instance(db))
        }
        _ => Vec::new(),
    }
}

/// the keyword lookups of the `Q` objects the positional arguments of a call of the queryset
/// method `method` hold
///
/// `filter()`, `exclude()` and `get()` read each positional argument as a `Q`, whose keywords
/// resolve against the model as the call's own do: `filter(Q(title="x") | ~Q(pages__gt=1))`. each
/// argument is followed as [`collect_q_lookup_keywords`] follows an expression
fn q_lookup_keywords<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    method: &str,
    arguments: &'a ast::Arguments,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Vec<&'a ast::Keyword> {
    let mut found = Vec::new();
    if accepts_lookup_expressions(method) {
        for argument in &arguments.args {
            collect_q_lookup_keywords(db, env, argument, expression_type, &mut found);
        }
    }
    found
}

/// the keyword lookups of the `Q`s the expression `expr` holds, which django resolves against
/// the query the expression is given to as it resolves a lookup
///
/// a `Q` is followed through a call of django's `Q` itself, the `Q`s it is given positionally,
/// and the `&`, `|`, `^` and `~` that combine `Q`s into a `Q`. it is followed too through the
/// arguments of django's expressions that resolve them as expressions (see
/// [`expression_arguments`]), `Count("shelf", filter=Q(shelf__place="a"))`, the arithmetic that
/// combines expressions, and the keywords of a `When`, which it reads as a `Q`'s:
/// `When(place="a", then=1)`. a `Q` passed by name, or held anywhere else, is not followed
fn collect_q_lookup_keywords<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    expr: &'a ast::Expr,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    found: &mut Vec<&'a ast::Keyword>,
) {
    match expr {
        ast::Expr::Call(call) => {
            let Some(Type::ClassLiteral(ClassLiteral::Static(class))) = expression_type(&call.func)
            else {
                return;
            };
            if is_django_q(db, class) {
                for child in &call.arguments.args {
                    collect_q_lookup_keywords(db, env, child, expression_type, found);
                }
                found.extend(call.arguments.keywords.iter().filter(|keyword| {
                    keyword
                        .arg
                        .as_ref()
                        .is_some_and(|arg| !is_prohibited_filter_keyword(arg))
                }));
                return;
            }
            let Some(reads) = expression_arguments(db, class) else {
                return;
            };
            for child in &call.arguments.args {
                collect_q_lookup_keywords(db, env, child, expression_type, found);
            }
            // `When` refuses `_connector` and `_negated` with a `TypeError` before it reads any
            // lookup
            let lookups = reads.lookups
                && !call
                    .arguments
                    .keywords
                    .iter()
                    .filter_map(|keyword| keyword.arg.as_ref())
                    .any(is_prohibited_filter_keyword);
            for keyword in &call.arguments.keywords {
                let Some(name) = &keyword.arg else {
                    continue;
                };
                if reads.expressions.contains(&name.as_str()) {
                    collect_q_lookup_keywords(db, env, &keyword.value, expression_type, found);
                } else if lookups {
                    found.push(keyword);
                }
            }
        }
        ast::Expr::BinOp(ast::ExprBinOp {
            left,
            op: ast::Operator::BitAnd | ast::Operator::BitOr | ast::Operator::BitXor,
            right,
            ..
        }) if is_q_instance(db, env, expression_type(expr)) => {
            collect_q_lookup_keywords(db, env, left, expression_type, found);
            collect_q_lookup_keywords(db, env, right, expression_type, found);
        }
        // `Combinable._combine` makes a `CombinedExpression` of both sides, which resolves each
        ast::Expr::BinOp(ast::ExprBinOp { left, right, .. })
            if is_instance_of_django_class(
                db,
                env,
                expression_type(expr),
                EXPRESSIONS_MODULE,
                "CombinedExpression",
            ) =>
        {
            collect_q_lookup_keywords(db, env, left, expression_type, found);
            collect_q_lookup_keywords(db, env, right, expression_type, found);
        }
        ast::Expr::UnaryOp(ast::ExprUnaryOp {
            op: ast::UnaryOp::Invert,
            operand,
            ..
        }) if is_q_instance(db, env, expression_type(expr)) => {
            collect_q_lookup_keywords(db, env, operand, expression_type, found);
        }
        _ => {}
    }
}

/// the keywords `Q` and `When` refuse as lookups (`PROHIBITED_FILTER_KWARGS`), which `Q` takes
/// as its own
fn is_prohibited_filter_keyword(name: &ast::Identifier) -> bool {
    matches!(name.as_str(), "_connector" | "_negated")
}

const EXPRESSIONS_MODULE: &str = "django.db.models.expressions";
const AGGREGATES_MODULE: &str = "django.db.models.aggregates";

/// which arguments of a call of one of django's expression classes it resolves as expressions
/// against the query it is given to
struct ExpressionArguments {
    /// the keywords it resolves as expressions. every positional argument is one too
    expressions: &'static [&'static str],
    /// whether it reads its other keywords as the lookups of a `Q`, as `When` does
    lookups: bool,
}

/// which arguments a call of `class` resolves as expressions, where it is, or inherits from, one
/// of django's expression classes that resolve theirs: `Func` resolves each positional argument,
/// an `Aggregate` its `filter`, `default` and `order_by` too, `When` its `condition` and `then`,
/// and reads its other keywords as lookups, `Case` its `default`, `ExpressionWrapper` its
/// `expression` and `Window` its `expression`, `partition_by` and `order_by`
///
/// a class of django's own that overrides `__init__`, `Coalesce` or `Cast`, still hands its
/// positional arguments to `Func` as expressions. `None` where a class outside django overrides
/// `__init__` before the class that reads them, as it may read them in any way, and for `Value`,
/// `Subquery` and the other expressions that resolve none
fn expression_arguments(db: &dyn Db, class: StaticClassLiteral<'_>) -> Option<ExpressionArguments> {
    for ancestor in class.iter_mro(db, None).filter_map(ClassBase::into_class) {
        let named = |module: &str, name: &str| is_class_named(db, ancestor, module, name);
        let reads = |expressions: &'static [&'static str], lookups: bool| {
            Some(ExpressionArguments {
                expressions,
                lookups,
            })
        };
        if named(EXPRESSIONS_MODULE, "When") {
            return reads(&["condition", "then"], true);
        }
        if named(EXPRESSIONS_MODULE, "Case") {
            return reads(&["default"], false);
        }
        if named(AGGREGATES_MODULE, "Aggregate") {
            return reads(&["filter", "default", "order_by"], false);
        }
        if named(EXPRESSIONS_MODULE, "ExpressionWrapper") {
            return reads(&["expression"], false);
        }
        if named(EXPRESSIONS_MODULE, "Window") {
            return reads(&["expression", "partition_by", "order_by"], false);
        }
        if named(EXPRESSIONS_MODULE, "Func") {
            return reads(&[], false);
        }
        let literal = ancestor.class_literal(db).as_static()?;
        if body_has(db, literal.body_scope(db), "__init__")
            && !is_django_module(db, literal.file(db))
        {
            return None;
        }
    }
    None
}

/// whether `ty` is an instance of a class that is, or inherits from, django's class `name` of
/// the module `module`
fn is_instance_of_django_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Option<Type<'db>>,
    module: &str,
    name: &str,
) -> bool {
    ty.and_then(|ty| instance_static_class(db, env, ty))
        .is_some_and(|class| has_base_named(db, class, module, name))
}

/// whether `ty` is an instance of django's `Q` itself
fn is_q_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Option<Type<'db>>,
) -> bool {
    ty.and_then(|ty| instance_static_class(db, env, ty))
        .is_some_and(|class| is_django_q(db, class))
}

/// whether `class` is django's `Q` itself. a subclass of it may read its keywords otherwise
fn is_django_q(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    class.name(db) == "Q"
        && file_to_module(db, class.program_file(db).resolver_file(db))
            .is_some_and(|module| module.name(db) == QUERY_UTILS_MODULE)
}

/// the keyword a lookup expression lowers to, as source ranges — the whole
/// argument is replaced by `<key>=<value>`
pub(crate) struct LookupLowering {
    /// the argument to replace
    pub(crate) argument: TextRange,
    /// the keyword's name
    pub(crate) key: String,
    /// the value, re-emitted from source so lowerings inside it still apply
    pub(crate) value: TextRange,
}

/// how each lookup expression in `call` lowers, when `callee` is a lookup method
/// on a resolved model
///
/// a path that doesn't resolve against the model is left out: the checker
/// reports it, and lowering it would emit a keyword django itself rejects
pub(crate) fn lookup_call_lowering<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    scope: ScopeId<'db>,
    callee: Type<'db>,
    call: &ast::ExprCall,
) -> Vec<LookupLowering> {
    let models = lookup_call_models(db, env, callee);
    if models.is_empty() {
        return Vec::new();
    }
    lookup_expressions(db, env, file, scope, &models, &call.arguments)
        .into_iter()
        .filter(|lookup| {
            models.iter().all(|model| {
                matches!(
                    resolve_lookup(db, env, *model, &lookup.key, PathEnd::Unchecked),
                    FieldResolution::Resolved { .. }
                )
            })
        })
        .map(|lookup| LookupLowering {
            argument: lookup.argument.range(),
            key: lookup.key,
            value: lookup.value.range(),
        })
        .collect()
}

fn lookup_expression<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    scope: ScopeId<'db>,
    model: StaticClassLiteral<'db>,
    argument: &'a ast::Expr,
) -> Option<LookupExpression<'a, 'db>> {
    let ast::Expr::Compare(compare) = argument else {
        return None;
    };
    // a chained comparison names no single lookup
    let (left, op, value) = compare.as_single()?;
    let suffix = lookup_suffix(*op)?;
    let path = field_path(left)?;
    let root = path.first()?.as_name_expr()?;

    // anything that already claims the name wins, exactly as it does for an
    // implicit receiver: this is asked of a raw name by the transpiler too, so it
    // takes the wider of the two name-fallback gates
    if claimed_by_name_resolution(db, env, file, scope, root.id.as_str()) {
        return None;
    }
    let root_type = lookup_root_type(db, env, model, root.id.as_str())?;

    // the dotted part of the path names the field; the subscripts after it index
    // into it, so a dot *after* a subscript names nothing django can spell
    let mut names = vec![root.id.as_str()];
    let mut subscripts = Vec::new();
    for node in &path[1..] {
        match node {
            ast::Expr::Attribute(attribute) if subscripts.is_empty() => {
                names.push(attribute.attr.as_str());
            }
            ast::Expr::Subscript(subscript) => subscripts.push(subscript),
            _ => return None,
        }
    }

    let mut keys = Vec::new();
    if !subscripts.is_empty() {
        // only a json field carries the key and index transforms a subscript
        // spells. on anything else django rejects the keyword at runtime, so a
        // subscript there is left as written
        let field = path_field(db, env, model, &names)?;
        let class = instance_static_class(db, env, field.declared_type?)?;
        if !has_base_named(db, class, "django.db.models.fields.json", "JSONField") {
            return None;
        }
        // a key the field reads as one of its lookups or transforms has no `__` spelling
        let registered = lookups::ClassKey::of(db, class).and_then(|class| {
            lookups::json_registered_names(db, env.resolver_environment(db), class)
        });
        let takes_key = |key: &str| {
            registered
                .as_ref()
                .is_some_and(|registered| !registered.iter().any(|name| name == key))
        };
        for subscript in subscripts {
            keys.push(subscript_segment(subscript, &takes_key)?);
        }
    }

    let mut segments: Vec<Cow<'_, str>> = names.into_iter().map(Cow::Borrowed).collect();
    segments.extend(keys);
    if !suffix.is_empty() {
        segments.push(Cow::Borrowed(suffix));
    }
    let key = assemble_key(&segments)?;

    Some(LookupExpression {
        argument,
        path,
        root_type,
        value,
        key,
    })
}

/// resolve a `create()` keyword: the field's assignable type, or `Unknown`
/// when the key names no field / attname of the model
pub(in crate::types) fn resolve_create_kwarg<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    key: &str,
) -> FieldResolution<'db> {
    // create() keys are plain field names or attnames — no `__` traversal
    match field_ref(db, env, model, key) {
        Some(field) if field.is_relation => FieldResolution::Resolved { operand: None },
        Some(field) => FieldResolution::Resolved {
            operand: Some(LookupOperand::Value(field.set_type)),
        },
        None => FieldResolution::Unknown {
            model: model.name(db).as_str().into(),
            segment: key.into(),
        },
    }
}

/// what an `update()` keyword sets on a model
pub(in crate::types) enum UpdateTarget<'db> {
    /// a field, an attname, or a name that can't be told, resolved as a `create()` keyword is
    Field(FieldResolution<'db>),
    /// a many-to-many field or a reverse relation, which django refuses to update as not concrete
    NotConcrete { model: Box<str>, segment: Box<str> },
}

/// resolve an `update()` keyword against `model`
///
/// django reads the keyword with `Options.get_field`, which knows no `pk` and gives a to-one
/// relation for its attname, and refuses a field that isn't concrete
pub(in crate::types) fn resolve_update_kwarg<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    key: &str,
) -> UpdateTarget<'db> {
    let not_concrete = || UpdateTarget::NotConcrete {
        model: model.name(db).as_str().into(),
        segment: key.into(),
    };
    if key == "pk" {
        return UpdateTarget::Field(FieldResolution::Unknown {
            model: model.name(db).as_str().into(),
            segment: key.into(),
        });
    }
    match field_ref(db, env, model, key) {
        Some(field)
            if field
                .declared_type
                .is_some_and(|ty| is_many_to_many_instance(db, env, ty)) =>
        {
            not_concrete()
        }
        Some(field) => UpdateTarget::Field(resolve_create_kwarg(
            db,
            env,
            model,
            field.attname_of.as_deref().unwrap_or(key),
        )),
        None => match reverse_relation(db, env, model, key) {
            ReverseRelation::Known { .. } => not_concrete(),
            ReverseRelation::Undetermined => {
                UpdateTarget::Field(FieldResolution::Resolved { operand: None })
            }
            ReverseRelation::None => UpdateTarget::Field(FieldResolution::Unknown {
                model: model.name(db).as_str().into(),
                segment: key.into(),
            }),
        },
    }
}

/// a method of django's `Model` that takes a list of the model's field names
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum ModelFieldListMethod {
    /// `save(update_fields=...)`: names of concrete fields, as `update()` takes
    Save,
    /// `refresh_from_db(fields=...)`: names `only()` takes, or of prefetched relations
    RefreshFromDb,
}

impl ModelFieldListMethod {
    /// the method `function` is, where it is django's own `Model` method
    pub(in crate::types) fn of(db: &dyn Db, function: FunctionType<'_>) -> Option<Self> {
        let method = match function.name(db).as_str() {
            "save" | "asave" => Self::Save,
            "refresh_from_db" | "arefresh_from_db" => Self::RefreshFromDb,
            _ => return None,
        };
        file_to_module(db, function.program_file(db).resolver_file(db))
            .is_some_and(|module| module.name(db) == "django.db.models.base")
            .then_some(method)
    }

    /// the parameter the field names are given to, by name and position
    pub(in crate::types) fn parameter(self) -> (&'static str, Option<usize>) {
        match self {
            Self::Save => ("update_fields", None),
            Self::RefreshFromDb => ("fields", Some(1)),
        }
    }
}

/// the string literals of a list, tuple or set display of field names, each of which django
/// checks on its own
pub(in crate::types) fn literal_field_names(value: &ast::Expr) -> Vec<(&str, TextRange)> {
    let elements = match value {
        ast::Expr::Set(set) => &set.elts[..],
        _ => list_or_tuple_elements(value).unwrap_or_default(),
    };
    literal_strings(elements)
        .map(|literal| (literal.value.to_str(), literal.range))
        .collect()
}

/// why django refuses a name `refresh_from_db(fields=...)` is given
pub(in crate::types) enum RefreshFieldFailure {
    /// nothing of the model's is named so
    Unknown { model: Box<str> },
    /// a `__` path, which django refuses before reading any name
    Path,
}

/// what django's `Options.get_field` gives for a name
pub(in crate::types) enum GetField<'db> {
    /// a field, an instance of this type
    Field(Type<'db>),
    /// it raises `FieldDoesNotExist`
    Unknown,
    /// what it gives isn't read here
    Unread,
}

/// the model `receiver`, the receiver of a call of `get_field`, is the `_meta` of, where the method
/// is django's `Options.get_field`
pub(in crate::types) fn get_field_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let ClassType::Generic(options) = nominal_class(db, env, receiver)? else {
        return None;
    };
    if !first_declarer(db, ClassType::Generic(options), "get_field")
        .is_some_and(|declarer| is_class_named(db, declarer, "django.db.models.options", "Options"))
    {
        return None;
    }
    let [model] = options.specialization(db).types(db) else {
        return None;
    };
    instance_static_class(db, env, *model).filter(|model| is_model(db, *model))
}

/// what django's `Options.get_field` gives for `name` on the `_meta` of `model`
///
/// it reads a name as a lookup reads a segment of its path, but for `pk`, which the query
/// replaces and `get_field` doesn't know: a forward field by its name or its attname, and else a
/// relation another model declares to this one by its query name, which it gives as the
/// `rel_class` of the field declaring it
pub(in crate::types) fn get_field<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> GetField<'db> {
    if name == "pk" {
        return GetField::Unknown;
    }
    let field = |found| match found {
        LookupField::Field(FieldRef {
            declared_type: Some(declared),
            ..
        }) => GetField::Field(declared),
        _ => GetField::Unread,
    };
    match LookupField::resolve(db, env, model, name) {
        LookupField::Field(FieldRef {
            attname_of: Some(relation),
            ..
        }) => field(LookupField::resolve(db, env, model, &relation)),
        found @ LookupField::Field(_) => field(found),
        LookupField::Reverse {
            source,
            field: Some(field),
        } => source
            .fields(db, None, CodeGeneratorKind::Django)
            .get(&field)
            .and_then(|field| {
                field
                    .declared_ty
                    .member(db, env, "rel_class")
                    .place
                    .ignore_possibly_undefined()
            })
            .and_then(|rel_class| match rel_class {
                Type::SubclassOf(subclass_of) => Some(Type::instance(
                    db,
                    env,
                    subclass_of.subclass_of().into_class(db, env)?,
                )),
                Type::ClassLiteral(class) => {
                    Some(Type::instance(db, env, class.default_specialization(db)))
                }
                _ => None,
            })
            .map_or(GetField::Unread, GetField::Field),
        LookupField::Reverse { field: None, .. } | LookupField::Undetermined => GetField::Unread,
        LookupField::Unknown => GetField::Unknown,
    }
}

/// resolve a name `refresh_from_db(fields=...)` is given against `model`
///
/// django drops a name of a relation the instance has prefetched, refuses a `__` path, and hands
/// the rest to `only()`, which reads each with `Options.get_field`. a prefetched relation is an
/// attribute of the model, so only a name of no attribute and no field is certainly refused
pub(in crate::types) fn resolve_refresh_field<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<RefreshFieldFailure> {
    if name.contains("__") {
        return Some(RefreshFieldFailure::Path);
    }
    if !matches!(
        LookupField::resolve(db, env, model, name),
        LookupField::Unknown
    ) {
        return None;
    }
    let instance = Type::instance(db, env, model.default_specialization(db));
    matches!(instance.member(db, env, name).place, Place::Undefined).then(|| {
        RefreshFieldFailure::Unknown {
            model: model.name(db).as_str().into(),
        }
    })
}

/// why django refuses a `select_related()` or `prefetch_related()` path, where it certainly does
pub(in crate::types) enum RelationPathFailure {
    /// `segment` names nothing `model` has by that kind of name
    Unknown { model: Box<str>, segment: Box<str> },
    /// `segment` is a field of `model` that the method can't follow
    NotFollowable { model: Box<str>, segment: Box<str> },
}

/// resolve a `select_related()` path (`author__profile`) against `model`
///
/// django's compiler follows each segment from the forward fields of the model it has reached,
/// where it must be a foreign key or a one-to-one field, and from the one-to-one relations
/// declared to that model. anything else is a `FieldError` when the queryset runs: a name of no
/// field, a concrete field, an attname, `pk`, a many-to-many field. a reverse relation is
/// followed only when it is one-to-one, which isn't read here, so a path stops being checked at
/// one
pub(in crate::types) fn resolve_select_related<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    path: &str,
) -> Option<RelationPathFailure> {
    let mut model = model;
    for segment in path.split("__") {
        let field = match LookupField::resolve(db, env, model, segment) {
            LookupField::Field(field) => field,
            LookupField::Reverse { .. } | LookupField::Undetermined => return None,
            LookupField::Unknown => {
                return Some(RelationPathFailure::Unknown {
                    model: model.name(db).as_str().into(),
                    segment: segment.into(),
                });
            }
        };
        if field.is_relation {
            model = field.relation_model?;
            continue;
        }
        // a relation field other than a foreign key may be one django follows, as a
        // `ForeignObject` is, but a many-to-many field never is
        let declared = field
            .declared_type
            .and_then(|ty| instance_static_class(db, env, ty));
        if declared.is_some_and(|class| {
            has_base_named(db, class, "django.db.models.fields.related", "RelatedField")
                && !has_base(db, class, KnownClass::DjangoManyToManyField)
        }) {
            return None;
        }
        return Some(RelationPathFailure::NotFollowable {
            model: model.name(db).as_str().into(),
            segment: segment.into(),
        });
    }
    None
}

/// resolve a `prefetch_related()` lookup of a single attribute (`tags`) against `model`
///
/// django prefetches the last attribute of a lookup only through a descriptor of the model's
/// class, so an attribute the model doesn't have is an error once the queryset fetches a row.
/// a lookup of several attributes may pass through what an earlier lookup stored on the
/// instances, so only a single attribute is read
pub(in crate::types) fn resolve_prefetch_related<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    attribute: &str,
) -> Option<RelationPathFailure> {
    if attribute.contains("__") || field_ref(db, env, model, attribute).is_some() {
        return None;
    }
    let instance = Type::instance(db, env, model.default_specialization(db));
    matches!(instance.member(db, env, attribute).place, Place::Undefined).then(|| {
        RelationPathFailure::Unknown {
            model: model.name(db).as_str().into(),
            segment: attribute.into(),
        }
    })
}

/// read a `prefetch_related()` lookup (`tagging_set__tag`) against `model` attribute by
/// attribute, as `prefetch_related_objects` follows it: a field by the name the model declares
/// it under, and a relation another model declares by the name of the accessor django adds for
/// it. the walk stops at an attribute that leads to no model it can tell, an attname or `pk`
/// among them, which read as values
fn walk_prefetch<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    lookup: &str,
) -> Vec<WalkedSegment<'db>> {
    let mut walked = Vec::new();
    let mut model = model;
    for (index, segment) in lookup.split("__").enumerate() {
        let (names, next) = if field_ref(db, env, model, segment).is_some() {
            let (found, names) = LookupField::resolve_segment_named(db, env, model, segment);
            let next = match &found {
                LookupField::Field(field) if names == SegmentNames::Field(Name::new(segment)) => {
                    field
                        .followed_model(db, env)
                        .and_then(RelationTarget::model)
                }
                _ => None,
            };
            (names, next)
        } else {
            match reverse_relation_by_accessor(db, env, model, segment) {
                ReverseRelation::Known { source, field, .. } => {
                    (SegmentNames::Reverse { source, field }, Some(source))
                }
                ReverseRelation::Undetermined => (SegmentNames::Undetermined, None),
                ReverseRelation::None => {
                    let instance = Type::instance(db, env, model.default_specialization(db));
                    let names =
                        if matches!(instance.member(db, env, segment).place, Place::Undefined) {
                            SegmentNames::Unknown
                        } else {
                            SegmentNames::Attribute(Name::new(segment))
                        };
                    (names, None)
                }
            }
        };
        walked.push(WalkedSegment {
            index,
            model,
            names,
        });
        let Some(next) = next else {
            break;
        };
        model = next;
    }
    walked
}

/// a `prefetch_related()` argument whose lookup is a literal: a string, or a `Prefetch(...)` call
pub(in crate::types) struct PrefetchLookup<'a> {
    /// the attributes the lookup follows
    through: &'a ast::ExprStringLiteral,
    /// what django records the lookup as done under: the lookup itself, or for a single
    /// attribute stored elsewhere, its `to_attr`. `None` where that can't be read
    prefetch_to: Option<&'a str>,
}

/// the literal lookup a `prefetch_related()` argument names, `call_class` answering the class a
/// call calls. `None` for an argument that can't be read
pub(in crate::types) fn prefetch_lookup<'a, 'db>(
    db: &'db dyn Db,
    argument: &'a ast::Expr,
    call_class: impl Fn(&ast::ExprCall) -> Option<StaticClassLiteral<'db>>,
) -> Option<PrefetchLookup<'a>> {
    match argument {
        ast::Expr::StringLiteral(literal) => Some(PrefetchLookup {
            through: literal,
            prefetch_to: Some(literal.value.to_str()),
        }),
        ast::Expr::Call(call)
            if call_class(call).is_some_and(|class| {
                has_base_named(db, class, "django.db.models.query", "Prefetch")
                    && member_definer_is_djangos(db, class, "__init__")
            }) =>
        {
            let through = call
                .arguments
                .find_argument_value("lookup", 0)?
                .as_string_literal_expr()?;
            let lookup = through.value.to_str();
            let prefetch_to = match call.arguments.find_argument_value("to_attr", 2) {
                None | Some(ast::Expr::NoneLiteral(_)) => Some(lookup),
                Some(ast::Expr::StringLiteral(to_attr)) if !lookup.contains("__") => {
                    Some(to_attr.value.to_str())
                }
                // a lookup of several attributes is recorded under one of several, which no
                // single attribute is
                Some(ast::Expr::StringLiteral(_)) => Some(lookup),
                Some(_) => None,
            };
            Some(PrefetchLookup {
                through,
                prefetch_to,
            })
        }
        _ => None,
    }
}

/// whether a manager instance makes its querysets with `BaseManager.get_queryset`, which starts
/// each with no lookups to prefetch: the queryset class `_queryset_class` names, made by an
/// `__init__` of django's
///
/// a manager class of django's beyond `django.db.models.manager` may make them otherwise even
/// where its stub says nothing of it: a related manager hands back the queryset an earlier
/// prefetch stored on the instance, lookups and all. a manager class `from_queryset` or
/// `as_manager` makes binds `_queryset_class` and the queryset's methods, and inherits
/// `get_queryset` and `all`
///
/// with `through_all`, whether the queryset the manager's `all()` returns is: `BaseManager.all`
/// returns what `get_queryset()` does
pub(in crate::types) fn manager_queryset_is_plain<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    self_instance: Type<'db>,
    through_all: bool,
) -> bool {
    const MANAGER_MODULE: &str = "django.db.models.manager";
    let Some(class) = nominal_class(db, env, self_instance) else {
        return false;
    };
    let mut is_manager = false;
    let mut get_queryset = None;
    let mut all = None;
    let mut queryset_class = None;
    for base in class.iter_mro(db) {
        let base = match base {
            ClassBase::Class(base) => base,
            ClassBase::Generic | ClassBase::Protocol => continue,
            _ => return false,
        };
        is_manager |= base.is_known(db, KnownClass::DjangoManager);
        match base.class_literal(db) {
            ClassLiteral::Static(literal) => {
                let Some(module) = file_to_module(db, literal.program_file(db).resolver_file(db))
                else {
                    return false;
                };
                let module = module.name(db).as_str();
                let is_managers = module == MANAGER_MODULE;
                if !is_managers && module.starts_with("django.") {
                    return false;
                }
                let table = place_table(db, literal.body_scope(db));
                if get_queryset.is_none() && table.symbol_id("get_queryset").is_some() {
                    get_queryset = Some(is_managers);
                }
                if all.is_none() && table.symbol_id("all").is_some() {
                    all = Some(is_managers);
                }
                if queryset_class.is_none() && table.symbol_id("_queryset_class").is_some() {
                    queryset_class = Some(if is_managers {
                        None
                    } else {
                        match own_binding(db, env, literal, "_queryset_class") {
                            Ok(Some(bound)) => Some(bound),
                            _ => return false,
                        }
                    });
                }
            }
            ClassLiteral::Dynamic(dynamic) => {
                // the class `from_queryset` makes gives `BaseManager.get_queryset` and
                // `BaseManager.all` in its namespace, standing for the methods it inherits
                let made = made_by_from_queryset(db, env, dynamic);
                if !made && dynamic.has_dynamic_namespace(db) {
                    return false;
                }
                for (name, ty) in dynamic.members(db) {
                    match name.as_str() {
                        "get_queryset" if get_queryset.is_none() => {
                            get_queryset = Some(made);
                        }
                        "all" if all.is_none() => all = Some(made),
                        "_queryset_class" if queryset_class.is_none() => {
                            queryset_class = Some(Some(*ty));
                        }
                        _ => {}
                    }
                }
            }
            _ => return false,
        }
    }
    let queryset_is_djangos = match queryset_class {
        Some(Some(queryset)) => class_object(db, queryset)
            .and_then(|queryset| queryset.class_literal(db).as_static())
            .is_some_and(|queryset| member_definer_is_djangos(db, queryset, "__init__")),
        // django's managers make a `QuerySet`, which their stubs don't say
        Some(None) | None => true,
    };
    is_manager
        && get_queryset == Some(true)
        && (!through_all || all == Some(true))
        && queryset_is_djangos
}

// ---------------------------------------------------------------------------
// class-body field-name lists
//
// several django / drf constructs declare model field paths as a class-body
// list of strings rather than as call arguments. each is validated against a
// model the declaring class names, and each has its own spelling rules, which
// `field_strings` reads
// ---------------------------------------------------------------------------

/// the kind of `Meta.fields` / `Meta.exclude` declarer a class is
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum MetaFieldsDeclarer {
    /// a drf `ModelSerializer`. every entry must name something reachable on
    /// the model — a field, but equally a property, a method or a reverse
    /// accessor, since drf falls back to a read-only property field — or a
    /// field the serializer itself declares
    ModelSerializer,
    /// a django `ModelForm`, whose `Meta.fields` names the model's forward fields or a field
    /// the form declares
    ModelForm,
}

pub(in crate::types) fn meta_fields_declarer(
    db: &dyn Db,
    class: StaticClassLiteral<'_>,
) -> Option<MetaFieldsDeclarer> {
    if has_base_named(db, class, "rest_framework.serializers", "ModelSerializer") {
        Some(MetaFieldsDeclarer::ModelSerializer)
    } else if has_base_named(db, class, "django.forms.models", "ModelForm") {
        Some(MetaFieldsDeclarer::ModelForm)
    } else {
        None
    }
}

/// whether `name` is something a serializer's `Meta.fields` entry may legally name: an
/// attribute of the model (drf builds a read-only property field for a
/// non-field attribute, so a method or property is as valid as a field), or a
/// field the declaring serializer declares itself
///
/// the declared-field side is read out of the place tables rather than by
/// member lookup: the declaring class's body is the scope this runs from
fn is_meta_fields_entry_valid<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    declarer: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    let model_instance = Type::instance(db, env, model.default_specialization(db));
    if !matches!(model_instance.member(db, env, name).place, Place::Undefined) {
        return true;
    }
    declarer
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
        .any(|base| {
            place_table(db, base.body_scope(db))
                .symbol_id(name)
                .is_some()
        })
}

/// the model a nested `Meta` names, as `getattr(meta, "model")` reads it: from the first class
/// of its mro binding `model`, so a `Meta` deriving from another names the other's model unless
/// it binds its own. `None` when none binds it, or it doesn't resolve to a model
pub(in crate::types) fn meta_model<'db>(
    db: &'db dyn Db,
    meta: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    let env = &ProgramEnvironment::from_file(meta.program_file(db));
    for class in meta.iter_mro(db, None) {
        let class = match class {
            ClassBase::Class(class) => class.class_literal(db).as_static()?,
            ClassBase::Generic | ClassBase::Protocol => continue,
            _ => return None,
        };
        let Some(bound) = own_binding(db, env, class, "model").ok()? else {
            continue;
        };
        return bound
            .as_class_literal()
            .and_then(ClassLiteral::as_static)
            .filter(|candidate| is_model(db, *candidate));
    }
    None
}

/// a model `Meta` option whose field names django checks with `Model._check_local_fields`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum LocalFieldsOption {
    /// `Meta.indexes`: the `fields` and `include` of each `Index`
    Indexes,
    /// `Meta.unique_together`: a list of field-name groups, or a single group
    UniqueTogether,
    /// `Meta.constraints`: the `fields` and `include` of each `UniqueConstraint`
    Constraints,
}

impl LocalFieldsOption {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "indexes" => Some(Self::Indexes),
            "unique_together" => Some(Self::UniqueTogether),
            "constraints" => Some(Self::Constraints),
            _ => None,
        }
    }

    /// the literal field names the option's value `value` gives django to check. `call_class`
    /// answers the class an element of an index or constraint list calls
    ///
    /// each name is checked on its own, so an element this can't read hides nothing about the
    /// others
    fn entries<'a, 'db>(
        self,
        db: &'db dyn Db,
        value: &'a ast::Expr,
        call_class: impl Fn(&ast::ExprCall) -> Option<StaticClassLiteral<'db>>,
    ) -> Vec<&'a ast::ExprStringLiteral> {
        let Some(elements) = list_or_tuple_elements(value) else {
            return Vec::new();
        };
        match self {
            // django's `normalize_together` reads a list whose first element is not itself a
            // list or tuple as a single group
            Self::UniqueTogether => match elements.first() {
                Some(ast::Expr::StringLiteral(_)) => literal_strings(elements).collect(),
                Some(ast::Expr::List(_) | ast::Expr::Tuple(_)) => elements
                    .iter()
                    .filter_map(list_or_tuple_elements)
                    .flat_map(literal_strings)
                    .collect(),
                _ => Vec::new(),
            },
            Self::Indexes | Self::Constraints => {
                let (module, class_name) = match self {
                    Self::Indexes => ("django.db.models.indexes", "Index"),
                    _ => ("django.db.models.constraints", "UniqueConstraint"),
                };
                elements
                    .iter()
                    .filter_map(ast::Expr::as_call_expr)
                    .filter(|call| {
                        call_class(call).is_some_and(|class| {
                            has_base_named(db, class, module, class_name)
                                && member_definer_is_djangos(db, class, "__init__")
                        })
                    })
                    .flat_map(|call| {
                        call.arguments.keywords.iter().filter(|keyword| {
                            keyword
                                .arg
                                .as_ref()
                                .is_some_and(|arg| arg == "fields" || arg == "include")
                        })
                    })
                    .filter_map(|keyword| list_or_tuple_elements(&keyword.value))
                    .flat_map(literal_strings)
                    .collect()
            }
        }
    }
}

/// the elements of a list or tuple display
fn list_or_tuple_elements(value: &ast::Expr) -> Option<&[ast::Expr]> {
    match value {
        ast::Expr::List(list) => Some(&list.elts),
        ast::Expr::Tuple(tuple) => Some(&tuple.elts),
        _ => None,
    }
}

/// the entries of an admin's `fields`, or of the `fields` of the pairs of its `fieldsets`, that
/// django's admin checks read, as `_check_field_spec` reads them
#[derive(Default)]
struct CheckedFieldSpecs<'a> {
    /// the names, on their own or in a tuple of names
    names: Vec<&'a ast::ExprStringLiteral>,
    /// the lists of names, which `_check_field_spec` reads as one name and looks up with
    /// `Options.get_field`, which raises `TypeError` for it, as a list can't be a dictionary key
    lists: Vec<&'a ast::ExprList>,
}

impl<'a> CheckedFieldSpecs<'a> {
    /// read `entry` into the names or the lists, `None` where it isn't a name, a tuple of names
    /// or a list of names
    fn push(&mut self, entry: &'a ast::Expr) -> Option<()> {
        match entry {
            ast::Expr::StringLiteral(name) => self.names.push(name),
            ast::Expr::Tuple(group) => {
                for name in &group.elts {
                    self.names.push(name.as_string_literal_expr()?);
                }
            }
            ast::Expr::List(group) => {
                if !group.elts.iter().all(ast::Expr::is_string_literal_expr) {
                    return None;
                }
                self.lists.push(group);
            }
            _ => return None,
        }
        Some(())
    }

    /// the names the entries give once flattened, as `flatten` flattens them for the checks
    /// counting names given twice
    fn flattened(&self) -> impl Iterator<Item = &'a str> {
        self.names
            .iter()
            .map(|name| name.value.to_str())
            .chain(self.lists.iter().flat_map(|list| {
                list.elts
                    .iter()
                    .filter_map(|name| Some(name.as_string_literal_expr()?.value.to_str()))
            }))
    }
}

/// the entries `ModelAdminChecks._check_fields` reads in `value`, an admin's `fields`, as
/// `_check_field_spec` reads them. `None` where they can't be read, and where a name is given
/// twice, which it refuses on its own (`admin.E006`)
fn fields_checked_entries(value: &ast::Expr) -> Option<CheckedFieldSpecs<'_>> {
    let mut checked = CheckedFieldSpecs::default();
    for entry in list_or_tuple_elements(value)? {
        checked.push(entry)?;
    }
    let mut names = FxHashSet::default();
    let given_once = checked.flattened().all(|name| names.insert(name));
    given_once.then_some(checked)
}

/// the entries `ModelAdminChecks._check_fieldsets` reads in `value`, an admin's `fieldsets`, as
/// `_check_field_spec` reads the `fields` of each: those of a pair of a title and a dictionary
/// display holding `fields`, given no name twice there nor in a pair before it. a pair it refuses
/// on its own (`admin.E008` to `admin.E012`) is passed over. `None` where a pair or its `fields`
/// can't be read, as an entry `_check_field_spec` can't read fails every check, and a name before
/// it may be given again
fn fieldsets_checked_entries(value: &ast::Expr) -> Option<CheckedFieldSpecs<'_>> {
    // a value django certainly finds is not a list, a tuple or a dictionary
    let is_other_literal = |value: &ast::Expr| {
        matches!(
            value,
            ast::Expr::StringLiteral(_)
                | ast::Expr::BytesLiteral(_)
                | ast::Expr::NumberLiteral(_)
                | ast::Expr::BooleanLiteral(_)
                | ast::Expr::NoneLiteral(_)
                | ast::Expr::Set(_)
        )
    };
    let mut seen: Vec<&str> = Vec::new();
    let mut checked = CheckedFieldSpecs::default();
    for fieldset in list_or_tuple_elements(value)? {
        let pair = match fieldset {
            ast::Expr::List(_) | ast::Expr::Tuple(_) => list_or_tuple_elements(fieldset)?,
            ast::Expr::Dict(_) => continue,
            fieldset if is_other_literal(fieldset) => continue,
            _ => return None,
        };
        if pair.iter().any(ast::Expr::is_starred_expr) {
            return None;
        }
        let [_, options] = pair else {
            continue;
        };
        let options = match options {
            ast::Expr::Dict(dict) => dict,
            ast::Expr::List(_) | ast::Expr::Tuple(_) => continue,
            options if is_other_literal(options) => continue,
            _ => return None,
        };
        // a key that isn't a literal may be `"fields"`
        if !options
            .items
            .iter()
            .all(|item| item.key.as_ref().is_some_and(ast::Expr::is_literal_expr))
        {
            return None;
        }
        let Some(fields) = options.items.iter().rev().find_map(|item| {
            item.key
                .as_ref()?
                .as_string_literal_expr()
                .filter(|key| key.value.to_str() == "fields")
                .map(|_| &item.value)
        }) else {
            continue;
        };
        let entries = match fields {
            ast::Expr::List(_) | ast::Expr::Tuple(_) => list_or_tuple_elements(fields)?,
            ast::Expr::Dict(_) => continue,
            fields if is_other_literal(fields) => continue,
            _ => return None,
        };
        let mut specs = CheckedFieldSpecs::default();
        for entry in entries {
            specs.push(entry)?;
        }
        let names: Vec<&str> = specs.flattened().collect();
        seen.extend(&names);
        let given_twice = names
            .iter()
            .any(|name| seen.iter().filter(|seen| *seen == name).nth(1).is_some());
        if !given_twice {
            checked.names.extend(specs.names);
            checked.lists.extend(specs.lists);
        }
    }
    Some(checked)
}

/// the names `flatten_fieldsets` gives `ModelAdmin.get_form` from `value`, an admin's
/// `fieldsets`, for it to hand to `modelform_factory`: the names of the `fields` of every pair, a
/// list or tuple of names among them read as its names. `None` where `flatten_fieldsets` may raise before
/// the form is made, as it does for a pair that isn't two items or has no `fields`, or where a
/// pair, its `fields` or an entry of them can't be read
fn fieldsets_form_entries(value: &ast::Expr) -> Option<Vec<&ast::ExprStringLiteral>> {
    let mut names = Vec::new();
    for fieldset in list_or_tuple_elements(value)? {
        let [title, ast::Expr::Dict(options)] = list_or_tuple_elements(fieldset)? else {
            return None;
        };
        if title.is_starred_expr() {
            return None;
        }
        // a key that isn't a literal may be `"fields"`
        if !options
            .items
            .iter()
            .all(|item| item.key.as_ref().is_some_and(ast::Expr::is_literal_expr))
        {
            return None;
        }
        let fields = options.items.iter().rev().find_map(|item| {
            item.key
                .as_ref()?
                .as_string_literal_expr()
                .filter(|key| key.value.to_str() == "fields")
                .map(|_| &item.value)
        })?;
        for entry in list_or_tuple_elements(fields)? {
            match entry {
                ast::Expr::StringLiteral(name) => names.push(name),
                ast::Expr::List(_) | ast::Expr::Tuple(_) => {
                    for name in list_or_tuple_elements(entry)? {
                        names.push(name.as_string_literal_expr()?);
                    }
                }
                _ => return None,
            }
        }
    }
    Some(names)
}

/// the string literals among `elements`
fn literal_strings(elements: &[ast::Expr]) -> impl Iterator<Item = &ast::ExprStringLiteral> {
    elements
        .iter()
        .filter_map(ast::Expr::as_string_literal_expr)
}

/// whether the class `class` reads its attribute `name` from is one of django's own, so that the
/// attribute does what django's does
fn member_definer_is_djangos(db: &dyn Db, class: StaticClassLiteral<'_>, name: &str) -> bool {
    member_definer_module(db, class, name).is_some_and(|module| module.starts_with("django."))
}

/// the module of the class `class` reads its attribute `name` from
fn member_definer_module(db: &dyn Db, class: StaticClassLiteral<'_>, name: &str) -> Option<String> {
    let definer = class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
        .find(|base| {
            place_table(db, base.body_scope(db))
                .symbol_id(name)
                .is_some()
        })?;
    let module = file_to_module(db, definer.program_file(db).resolver_file(db))?;
    Some(module.name(db).as_str().to_string())
}

/// what a name in a model `Meta` option checked by `Model._check_local_fields` names
pub(in crate::types) enum LocalField {
    /// a field the model declares, or its attname
    Found,
    /// a many-to-many field, which django refuses there (`models.E013`)
    ManyToMany,
    /// no field of the model (`models.E012`): `pk`, a reverse relation and a `__` path among
    /// them, since django reads only forward field names and attnames
    Unknown,
}

pub(in crate::types) fn resolve_local_field<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> LocalField {
    // `pk` is the alias lookups read; a field can't be named so (`fields.E003`)
    if name == "pk" {
        return LocalField::Unknown;
    }
    match field_ref(db, env, model, name) {
        None => LocalField::Unknown,
        Some(field)
            if field
                .declared_type
                .is_some_and(|ty| is_many_to_many_instance(db, env, ty)) =>
        {
            LocalField::ManyToMany
        }
        Some(_) => LocalField::Found,
    }
}

/// a `ModelAdmin` option whose names django's admin checks resolve against the model the admin
/// is registered for
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum AdminOption {
    ListDisplay,
    ListFilter,
    SearchFields,
    ReadonlyFields,
    ListEditable,
    ListSelectRelated,
    Ordering,
    DateHierarchy,
    RawIdFields,
    AutocompleteFields,
    FilterHorizontal,
    FilterVertical,
    RadioFields,
    PrepopulatedFields,
    ListDisplayLinks,
    Fields,
    Fieldsets,
}

impl AdminOption {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "list_display" => Self::ListDisplay,
            "list_filter" => Self::ListFilter,
            "search_fields" => Self::SearchFields,
            "readonly_fields" => Self::ReadonlyFields,
            "list_editable" => Self::ListEditable,
            "list_select_related" => Self::ListSelectRelated,
            "ordering" => Self::Ordering,
            "date_hierarchy" => Self::DateHierarchy,
            "raw_id_fields" => Self::RawIdFields,
            "autocomplete_fields" => Self::AutocompleteFields,
            "filter_horizontal" => Self::FilterHorizontal,
            "filter_vertical" => Self::FilterVertical,
            "radio_fields" => Self::RadioFields,
            "prepopulated_fields" => Self::PrepopulatedFields,
            "list_display_links" => Self::ListDisplayLinks,
            "fields" => Self::Fields,
            "fieldsets" => Self::Fieldsets,
            _ => return None,
        })
    }

    /// the names `value` gives the option. an entry that isn't a string
    /// literal, such as a callable in `list_display` or a `(field, filter)` pair in `list_filter`,
    /// is left out: django checks each entry on its own
    fn entries(self, value: &ast::Expr) -> Vec<&ast::ExprStringLiteral> {
        match self {
            Self::DateHierarchy => literal_strings(std::slice::from_ref(value)).collect(),
            // `{"author": admin.VERTICAL}`: the keys are the fields
            Self::RadioFields => match value {
                ast::Expr::Dict(dict) => dict
                    .items
                    .iter()
                    .filter_map(|item| item.key.as_ref()?.as_string_literal_expr())
                    .collect(),
                _ => Vec::new(),
            },
            // `{"slug": ("title",)}`: the keys and the fields each is filled from
            Self::PrepopulatedFields => match value {
                ast::Expr::Dict(dict) => dict
                    .items
                    .iter()
                    .flat_map(|item| {
                        let key = item
                            .key
                            .as_ref()
                            .and_then(ast::Expr::as_string_literal_expr);
                        let sources = list_or_tuple_elements(&item.value)
                            .map(|elements| literal_strings(elements).collect::<Vec<_>>())
                            .unwrap_or_default();
                        key.into_iter().chain(sources)
                    })
                    .collect(),
                _ => Vec::new(),
            },
            // `ModelAdmin.get_form` flattens `fields`, whose entry may be a list or tuple of
            // names shown on one line
            Self::Fields => list_or_tuple_elements(value)
                .unwrap_or_default()
                .iter()
                .flat_map(|element| match list_or_tuple_elements(element) {
                    Some(group) => literal_strings(group).collect(),
                    None => literal_strings(std::slice::from_ref(element)).collect::<Vec<_>>(),
                })
                .collect(),
            // the names `get_form` reads hold every name the admin checks read
            Self::Fieldsets => fieldsets_form_entries(value)
                .or_else(|| fieldsets_checked_entries(value).map(|checked| checked.names))
                .unwrap_or_default(),
            _ => list_or_tuple_elements(value)
                .map(|elements| literal_strings(elements).collect())
                .unwrap_or_default(),
        }
    }

    /// why django's admin checks refuse `name`, an entry of this option of `admin`, on `model`,
    /// the model `admin` is registered for. `None` where they find it
    fn miss<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        admin: StaticClassLiteral<'db>,
        model: StaticClassLiteral<'db>,
        name: &str,
    ) -> Option<AdminMiss> {
        // `Options.get_field`, which reads forward fields, their attnames and reverse query names
        let get_field = |name: &str| {
            matches!(
                LookupField::resolve(db, env, model, name),
                LookupField::Unknown
            )
            .then(|| AdminMiss::Field {
                model: model.name(db).as_str().into(),
                segment: name.into(),
            })
        };
        // `get_fields_from_path`, which follows relations to a field
        let path = |name: &str| match resolve_lookup(db, env, model, name, PathEnd::Unchecked) {
            FieldResolution::Unknown { model, segment } => {
                Some(AdminMiss::Field { model, segment })
            }
            FieldResolution::Resolved { .. }
            | FieldResolution::UnsupportedLookup { .. }
            | FieldResolution::JoinNotPermitted { .. } => None,
        };
        let attribute = |name: &str| {
            instance_may_have_attribute(db, admin, name, "django.")
                || !matches!(
                    Type::instance(db, env, model.default_specialization(db))
                        .member(db, env, name)
                        .place,
                    Place::Undefined
                )
        };
        match self {
            // `admin.E108`: an attribute of the admin's or the model's, a field, or a path to one
            Self::ListDisplay => {
                (!attribute(name) && get_field(name).is_some() && path(name).is_some())
                    .then_some(AdminMiss::Attribute)
            }
            // `admin.E035`
            Self::ReadonlyFields => {
                (!attribute(name) && get_field(name).is_some()).then_some(AdminMiss::Attribute)
            }
            // `admin.E116` and `admin.E127`
            Self::ListFilter | Self::DateHierarchy => path(name),
            // no check reads these: the changelist's search filters on each, and raises a
            // `FieldError` for a path naming no field. a leading `^`, `=` or `@` picks the
            // lookup. an admin searching its own way may read them otherwise
            Self::SearchFields => {
                if !member_definer_is_djangos(db, admin, "get_search_results")
                    || !member_definer_is_djangos(db, admin, "get_search_fields")
                {
                    return None;
                }
                let name = name.strip_prefix(['^', '=', '@']).unwrap_or(name);
                if name.is_empty() { None } else { path(name) }
            }
            // no check reads these: the changelist hands them to `select_related()`, which raises
            // a `FieldError` for one it can't follow. `True` and `False` give no names
            Self::ListSelectRelated => {
                if !member_definer_is_djangos(db, admin, "get_list_select_related")
                    || !member_definer_is_djangos(db, admin, "get_changelist")
                {
                    return None;
                }
                match resolve_select_related(db, env, model, name)? {
                    RelationPathFailure::Unknown { model, segment } => {
                        Some(AdminMiss::Field { model, segment })
                    }
                    RelationPathFailure::NotFollowable { model, segment } => {
                        Some(AdminMiss::NotFollowable { model, segment })
                    }
                }
            }
            // `admin.E033`: `?` orders at random, and a `__` path and `pk` are left unchecked
            Self::Ordering => {
                if name == "?" || name.contains("__") {
                    return None;
                }
                let name = name.strip_prefix('-').unwrap_or(name);
                if name == "pk" { None } else { get_field(name) }
            }
            // `admin.E111`: an entry of `list_display`, which a `get_list_display` of the project's
            // may give otherwise
            Self::ListDisplayLinks => {
                if !member_definer_is_djangos(db, admin, "get_list_display") {
                    return None;
                }
                let displayed = match class_strings(db, admin, Name::new_static("list_display")) {
                    ClassStrings::Strings(entries) => entries.iter().any(|entry| **entry == *name),
                    // `ModelAdmin.list_display` is `("__str__",)`
                    ClassStrings::Djangos(declarer)
                        if &**declarer == "django.contrib.admin.options.ModelAdmin" =>
                    {
                        name == "__str__"
                    }
                    _ => true,
                };
                (!displayed).then_some(AdminMiss::NotDisplayed)
            }
            // read on their own, as django's admin checks refuse only a many-to-many field with a
            // through model of its own (`admin.E013`), and the change form's `get_form` hands them
            // to `modelform_factory`, which raises a `FieldError` for a name naming no field of
            // the form
            Self::Fields | Self::Fieldsets => None,
            // `admin.E121`, `E002`, `E037`, `E019`, `E022`, `E027` and `E030`
            Self::ListEditable
            | Self::RawIdFields
            | Self::AutocompleteFields
            | Self::FilterHorizontal
            | Self::FilterVertical
            | Self::RadioFields
            | Self::PrepopulatedFields => get_field(name),
        }
    }
}

/// why django's admin checks refuse an entry of a `ModelAdmin` option
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) enum AdminMiss {
    /// a segment of the entry's path names no field of `model`
    Field { model: Box<str>, segment: Box<str> },
    /// a segment of the entry's path is a field of `model` that `select_related()` can't follow
    NotFollowable { model: Box<str>, segment: Box<str> },
    /// the entry names no field, and no attribute of the model's or the admin's
    Attribute,
    /// the entry is not among those of the admin's `list_display`
    NotDisplayed,
    /// the entry is a many-to-many field of `model` with a through model of the project's own
    OwnThrough { model: Box<str>, name: Box<str> },
}

/// whether `name` is a many-to-many field of `model` given a through model of the project's own,
/// as `field.remote_field.through._meta.auto_created` is false for it: django makes a through
/// model, `auto_created`, only for a field given none
///
/// read only where the field class contributes the field as django's own does, as one of the
/// project's may make the through model itself, and where the through model is certainly a model
/// whose `Meta` leaves `auto_created` unset
pub(in crate::types) fn many_to_many_with_own_through<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    let fields = model.fields(db, None, CodeGeneratorKind::Django);
    let Some(field) = fields.get(name) else {
        return false;
    };
    let (Some(definition), Some(class)) = (
        field.first_declaration,
        instance_static_class(db, env, field.declared_ty),
    ) else {
        return false;
    };
    if !has_base(db, class, KnownClass::DjangoManyToManyField)
        || !member_definer_is_djangos(db, class, "contribute_to_class")
    {
        return false;
    }
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => Some(assignment.value(&module)),
        DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module),
        _ => None,
    };
    let Some(call) = value.and_then(ast::Expr::as_call_expr) else {
        return false;
    };
    let reading = ArgumentReading::Ordinary;
    let Some(through) = FieldConstructorArguments::bind(db, definition, call, reading)
        .get("through")
        .value_type(db, definition, reading)
    else {
        return false;
    };
    let through = match through.as_string_literal() {
        // the field is contributed to the model declaring it, or for one an abstract model
        // declares, to `model`, and a lazy reference is resolved against that model
        Some(reference) => {
            let declarer = model
                .iter_mro(db, None)
                .filter_map(ClassBase::into_class)
                .filter_map(|base| base.class_literal(db).as_static())
                .find(|base| base.body_scope(db) == definition.scope(db));
            let contributed_to = match declarer {
                Some(declarer) if declarer == model => model,
                Some(declarer) => match creation_class(db, declarer)
                    .and_then(|declarer| model_abstractness(db, declarer))
                {
                    Some(true) => model,
                    Some(false) => declarer,
                    None => return false,
                },
                None => return false,
            };
            lazy_reference_model(db, contributed_to, Name::new(reference.value(db)))
        }
        None => through.as_class_literal().and_then(ClassLiteral::as_static),
    };
    let Some(through) = through
        .filter(|through| is_model(db, *through))
        .and_then(|through| creation_class(db, through))
    else {
        return false;
    };
    meta_option(db, through, "auto_created") == MetaOption::Unset
}

/// whether `hasattr(instance, name)` may hold for an instance of `class`, read out of the place
/// tables since `class`'s body is the scope this runs from. a class of the project's that sets
/// attributes as the instance is made, or answers any attribute, may give it any name; one of the
/// framework's, whose module is under `framework`, sets none a project spells
fn instance_may_have_attribute<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    name: &str,
    framework: &str,
) -> bool {
    for base in class.iter_mro(db, None) {
        let class = match base {
            ClassBase::Class(class) => class.class_literal(db).as_static(),
            // `typing.Generic` and `Protocol` give an instance no attribute
            ClassBase::Generic | ClassBase::Protocol => continue,
            _ => None,
        };
        let Some(class) = class else {
            return true;
        };
        if class.is_known(db, KnownClass::Object) {
            continue;
        }
        let table = place_table(db, class.body_scope(db));
        if table.symbol_id(name).is_some() {
            return true;
        }
        let is_frameworks = file_to_module(db, class.program_file(db).resolver_file(db))
            .is_some_and(|module| module.name(db).as_str().starts_with(framework));
        if !is_frameworks
            && ["__init__", "__new__", "__getattr__", "__getattribute__"]
                .iter()
                .any(|hook| table.symbol_id(hook).is_some())
        {
            return true;
        }
    }
    false
}

/// what `getattr(class, name)` holds where it is a list or tuple display of strings, as a test
/// of whether a string is among them reads it: the strings, read along the mro from the first
/// class whose body binds the name. a function, a lambda or a class among them equals no string
/// and is left out
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(in crate::types) enum ClassStrings {
    Strings(Box<[Box<str>]>),
    /// the attribute is `None`
    None,
    /// a class of django's binds it first, whose value its stub doesn't say: the class, by its
    /// qualified name
    Djangos(Box<str>),
    /// no class binds it
    Unbound,
    /// what it holds can't be read whole
    Unreadable,
}

/// [`ClassStrings`] of `name` on `class`
#[allow(clippy::needless_pass_by_value)]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(in crate::types) fn class_strings<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    name: Name,
) -> ClassStrings {
    for base in class.iter_mro(db, None) {
        let base = match base {
            ClassBase::Class(base) => base,
            ClassBase::Generic | ClassBase::Protocol => continue,
            _ => return ClassStrings::Unreadable,
        };
        let Some(literal) = base.class_literal(db).as_static() else {
            return ClassStrings::Unreadable;
        };
        if literal.is_known(db, KnownClass::Object) {
            break;
        }
        let body_scope = literal.body_scope(db);
        let Some(symbol) = place_table(db, body_scope).symbol_id(&name) else {
            continue;
        };
        if let Some(module) = file_to_module(db, literal.program_file(db).resolver_file(db))
            && module.name(db).as_str().starts_with("django.")
        {
            return ClassStrings::Djangos(
                format!("{}.{}", module.name(db), literal.name(db)).into_boxed_str(),
            );
        }
        let mut bindings = use_def_map(db, body_scope).end_of_scope_symbol_bindings(symbol);
        let (Some(binding), None) = (bindings.next(), bindings.next()) else {
            return ClassStrings::Unreadable;
        };
        let DefinitionState::Defined(definition) = binding.binding else {
            return ClassStrings::Unreadable;
        };
        let module = parsed_module(db, definition.python_file(db)).load(db);
        let value = match definition.kind(db) {
            DefinitionKind::Assignment(assignment)
                if assignment.unpack().is_none()
                    && matches!(assignment.target(&module), ast::Expr::Name(_)) =>
            {
                assignment.value(&module)
            }
            DefinitionKind::AnnotatedAssignment(assignment) => match assignment.value(&module) {
                Some(value) => value,
                None => return ClassStrings::Unreadable,
            },
            _ => return ClassStrings::Unreadable,
        };
        let elements = match value {
            ast::Expr::NoneLiteral(_) => return ClassStrings::None,
            ast::Expr::List(list) => &list.elts,
            ast::Expr::Tuple(tuple) => &tuple.elts,
            _ => return ClassStrings::Unreadable,
        };
        let mut strings = Vec::new();
        for element in elements {
            match element {
                ast::Expr::StringLiteral(literal) => strings.push(literal.value.to_str().into()),
                ast::Expr::Lambda(_) => {}
                _ => match definition_expression_type(db, definition, element) {
                    Type::FunctionLiteral(_) | Type::BoundMethod(_) | Type::ClassLiteral(_) => {}
                    _ => return ClassStrings::Unreadable,
                },
            }
        }
        return ClassStrings::Strings(strings.into_boxed_slice());
    }
    ClassStrings::Unbound
}

/// `class` is a `ModelAdmin` whose registration runs django's own admin checks on it
pub(in crate::types) fn is_checked_model_admin(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    has_base_named(db, class, "django.contrib.admin.options", "ModelAdmin")
        && member_definer_is_djangos(db, class, "checks_class")
        && member_definer_is_djangos(db, class, "check")
}

/// the models `admin` is registered for by the module declaring it, as each registration there
/// that certainly runs names them: `@admin.register(Post)` on the class, or
/// `admin.site.register(Post, PostAdmin)`. a registration elsewhere isn't read, so an admin
/// registered only so is left unchecked
pub(in crate::types) fn admin_registered_models<'db>(
    db: &'db dyn Db,
    admin: StaticClassLiteral<'db>,
) -> Vec<StaticClassLiteral<'db>> {
    let program_file = admin.program_file(db);
    let file = program_file.file(db);
    let name_range = admin.focus_range(db);
    let importing = ImportingFile::File(file, program_file.resolver_environment(db));
    // the admin's app config registers its checks, and `admin.site` is the site that config
    // names, so whether its `register` adds to the registry the checks read is known once the
    // project's apps are. a project naming no settings module has django's own
    let (admin_installed, default_site_registers) =
        db.django_settings_file().map_or((true, true), |settings| {
            let setup = admin_setup(db, settings);
            (setup.installed, setup.default_site_registers)
        });
    if !admin_installed {
        return Vec::new();
    }
    let mut models = Vec::new();
    for (event, runs) in &file_facts(db, file).events {
        let Event::Registration(registration) = event else {
            continue;
        };
        let registers = match (&registration.method, registration.site) {
            (Method::Register, Site::Other) => true,
            (Method::Register, Site::Default) => default_site_registers,
            (Method::OfDefaultSite(method), Site::Default) => {
                method.as_str() == SITE_REGISTER_METHOD && default_site_registers
            }
            _ => false,
        };
        let names_admin = matches!(
            &registration.admin,
            AdminArgument::Class(named) if named.file == file && named.name_range == name_range
        );
        if !registers || !names_admin || *runs != Runs::Certainly {
            continue;
        }
        let Some(registered) = &registration.models else {
            continue;
        };
        models.extend(
            registered
                .iter()
                .filter_map(|model| model.definition(db, importing))
                .filter_map(|model| original_class_type(db, model)?.as_static())
                .filter(|model| is_model(db, *model)),
        );
    }
    models
}

/// the read type of a `field__path` for a `values()`/`values_list()` row: the
/// terminal field's `_GT` (a bare relation reads as the target pk). `None`
/// when the path can't be statically resolved (so refinement is skipped)
fn field_value_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    key: &str,
) -> Option<Type<'db>> {
    let segments: Vec<&str> = key.split("__").collect();
    let mut model = model;
    for (index, segment) in segments.iter().enumerate() {
        let field = field_ref(db, env, model, segment)?;
        let is_last = index + 1 == segments.len();
        if field.is_relation && !is_last {
            // traverse into the related model for the next segment
            model = field.relation_model?;
            continue;
        }
        // a concrete terminal, or a bare relation terminal (reads as pk)
        return is_last.then_some(field.value_type);
    }
    None
}

/// refine a `values_list(*fields, flat=, named=)` call's row type: the tuple of
/// the fields' read types, the single read type when `flat=True`, `None` to
/// keep the stub type (`named=True`, no fields, or any unresolved field)
pub(in crate::types) fn values_list_row_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    fields: &[&str],
    flat: bool,
    named: bool,
) -> Option<Type<'db>> {
    // the namedtuple class of a named row is made where the call is read
    // (`named_values_list_columns`), and `values_list()` with no fields selects
    // every field, which isn't refined here
    if named || fields.is_empty() {
        return None;
    }
    let values: Option<Vec<Type<'db>>> = fields
        .iter()
        .map(|field| field_value_type(db, env, model, field))
        .collect();
    let values = values?;
    if flat {
        // `flat=True` is only valid with a single field
        return (values.len() == 1).then(|| values[0]);
    }
    Some(Type::heterogeneous_tuple(db, env, values))
}

/// the columns of a row of `values_list(*fields, named=True)`, each the field's name and read
/// type: django's `NamedValuesListIterable` makes each row an instance of a `namedtuple` class
/// named `Row` whose fields are the queryset's `_fields`, the names as given. `None` to keep the
/// stub type, where a field doesn't resolve, or where `namedtuple` refuses the names, which
/// it does for a name that isn't an identifier (a keyword among them), starts with `_` or
/// repeats one before it
pub(in crate::types) fn named_values_list_columns<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    fields: &[&str],
) -> Option<Vec<(Name, Type<'db>)>> {
    if fields.is_empty() {
        return None;
    }
    let mut columns: Vec<(Name, Type<'db>)> = Vec::with_capacity(fields.len());
    for field in fields {
        if !is_identifier(field)
            || field.starts_with('_')
            || columns.iter().any(|(name, _)| name == field)
        {
            return None;
        }
        columns.push((Name::new(field), field_value_type(db, env, model, field)?));
    }
    Some(columns)
}

/// refine a `values(*fields)` call's row type to `dict[str, <union of the
/// fields' read types>]` (monotonically more precise than the stub's
/// `dict[str, Any]`). `None` to keep the stub type
pub(in crate::types) fn values_row_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    fields: &[&str],
) -> Option<Type<'db>> {
    if fields.is_empty() {
        return None;
    }
    let values: Option<Vec<Type<'db>>> = fields
        .iter()
        .map(|field| field_value_type(db, env, model, field))
        .collect();
    let value = UnionType::from_elements(db, env, values?);
    Some(KnownClass::Dict.to_specialized_instance(
        db,
        env,
        &[KnownClass::Str.to_instance(db, env), value],
    ))
}

/// rebuild a `QuerySet[Model, _Row]` return type with a refined `_Row`, the queryset of an
/// intersection that holds one beside the names its chain added
pub(in crate::types) fn with_queryset_row<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    queryset_ty: Type<'db>,
    row: Type<'db>,
) -> Option<Type<'db>> {
    if let Type::Intersection(intersection) = queryset_ty {
        let (own, _) = split_added_names(db, env, queryset_ty);
        if own == queryset_ty {
            return None;
        }
        let refined = with_queryset_row(db, env, own, row)?;
        let mut builder = IntersectionBuilder::new(db, env);
        for element in intersection.iter_positive(db) {
            builder.add_positive_in_place(if element == own { refined } else { element });
        }
        for element in intersection.iter_negative(db) {
            builder.add_negative_in_place(element);
        }
        return Some(builder.build());
    }
    let ClassType::Generic(alias) = nominal_class(db, env, queryset_ty)? else {
        return None;
    };
    let [model_arg, _] = alias.specialization(db).types(db) else {
        return None;
    };
    let model_arg = *model_arg;
    let class_type = alias
        .origin(db)
        .apply_specialization(db, |generic_context| {
            generic_context.specialize(db, Cow::Owned(vec![model_arg, row]))
        });
    Some(Type::instance(db, env, class_type))
}

// ---------------------------------------------------------------------------
// drf view / serializer specialization
//
// `djangorestframework-stubs` declares the drf bases generic over the model
// (`GenericAPIView[_MT_co]`, `ModelSerializer[_MT]`), but real drf code never
// writes that type argument: the class body names the model instead, in
// `queryset` or `Meta.model`, and drf's own machinery reads it from there. an
// unparameterized base leaves every one of those type parameters `Unknown`, so
// `get_queryset()` is a `QuerySet[Unknown, Unknown]` and `save()` is `Unknown`
// however plainly the body says otherwise. this substitutes the model the body
// names back into exactly those positions, which is what writing the type
// argument by hand already achieves today
// ---------------------------------------------------------------------------

/// whether `file` belongs to the `rest_framework` package
fn is_drf_module(db: &dyn Db, file: File) -> bool {
    file_to_module(db, crate::types::context::chosen_resolver_file(db, file)).is_some_and(
        |module| {
            let name = module.name(db).as_str();
            name == "rest_framework" || name.starts_with("rest_framework.")
        },
    )
}

/// the model a drf `ModelSerializer` serializes: the one its nested `Meta`
/// names. the `Meta` is the first on the mro, drf's own `ModelSerializer.Meta`
/// included — reaching that one means the serializer declares none of its own,
/// and it declares `model` as an annotation with no value, so it resolves to
/// nothing
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn drf_serializer_model<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    if !has_base_named(db, class, "rest_framework.serializers", "ModelSerializer") {
        return None;
    }
    let meta = class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
        .find_map(|base| {
            own_body_binding(
                db,
                &ProgramEnvironment::from_file(class.program_file(db)),
                base,
                "Meta",
            )
        })?
        .as_class_literal()
        .and_then(ClassLiteral::as_static)?;
    meta_model(db, meta)
}

/// the method a drf `SerializerMethodField` calls, which the serializer whose body binds the field
/// to `field` has no attribute of the name of
///
/// drf's `SerializerMethodField.bind` names the method `get_<field>`, unless `method_name=` names
/// another, and its `to_representation` reads that method off the serializer with `getattr`, which
/// raises `AttributeError` as the serializer serializes an instance. the field reads it as drf's
/// does where neither it nor the serializer overrides what drf reads it with: the serializer's
/// `to_representation` over the fields its metaclass collects
pub(in crate::types) fn missing_serializer_method<'db>(
    db: &'db dyn Db,
    serializer: StaticClassLiteral<'db>,
    field: &str,
    callee: Type<'db>,
    call: &ast::ExprCall,
    expression_type: impl Fn(&ast::Expr) -> Type<'db>,
) -> Option<MissingSerializerMethod> {
    let field_class = callee.as_class_literal()?.as_static()?;
    let is_drfs = |class, name| {
        member_definer_module(db, class, name).is_some_and(|module| {
            module == "rest_framework" || module.starts_with("rest_framework.")
        })
    };
    if !has_base_named(
        db,
        field_class,
        "rest_framework.fields",
        "SerializerMethodField",
    ) || !["__init__", "bind", "to_representation"]
        .into_iter()
        .all(|name| is_drfs(field_class, name))
        || !metaclass_has_base_named(
            db,
            serializer,
            "rest_framework.serializers",
            "SerializerMetaclass",
        )
        || ![
            "to_representation",
            "fields",
            "_readable_fields",
            "get_fields",
        ]
        .into_iter()
        .all(|name| is_drfs(serializer, name))
    {
        return None;
    }
    let ast::Arguments { args, keywords, .. } = &call.arguments;
    if args.iter().any(ast::Expr::is_starred_expr) || keywords.iter().any(|kw| kw.arg.is_none()) {
        return None;
    }
    let given = keywords
        .iter()
        .find(|keyword| keyword.arg.as_ref().is_some_and(|arg| arg == "method_name"))
        .map(|keyword| &keyword.value)
        .or(args.first());
    let (method, argument) = match given {
        None => (format!("get_{field}"), None),
        Some(given) => {
            let ty = expression_type(given);
            if let Some(name) = ty.as_string_literal() {
                (name.value(db).to_string(), Some(given.range()))
            } else if ty.is_none(db) {
                (format!("get_{field}"), None)
            } else {
                return None;
            }
        }
    };
    if instance_may_have_attribute(db, serializer, &method, "rest_framework.") {
        return None;
    }
    Some(MissingSerializerMethod {
        method: Name::new(method),
        argument,
    })
}

/// a method a drf `SerializerMethodField` calls that its serializer doesn't have
pub(in crate::types) struct MissingSerializerMethod {
    pub(in crate::types) method: Name,
    /// the `method_name=` argument that names it, where one does
    pub(in crate::types) argument: Option<TextRange>,
}

/// whether `class`'s metaclass takes the class-body binding of `name`, to a
/// `value_ty` value, out of the namespace before the class is created, so that
/// it never becomes an attribute of the class
///
/// - django's `ModelBase` pops a model's `Meta` and reads its options from it.
///   only an abstract model gets its `Meta` back as an attribute, so that the
///   models inheriting from it can inherit its options; one whose abstractness
///   can't be told may keep it. a class none of whose bases is an instance of
///   `ModelBase`, `Model` itself among them, is made by `type.__new__` before
///   anything is popped
/// - drf's `SerializerMetaclass` moves every `Field` instance into the class's
///   `_declared_fields`, so a binding is consumed where every value it may
///   hold is one
pub(in crate::types) fn metaclass_consumes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
    value_ty: Type<'db>,
) -> bool {
    // this is asked of every member of every class, so what the binding itself
    // says is asked first: most members are neither a `Meta` nor an instance
    if name == "Meta" && metaclass_has_base_named(db, class, "django.db.models.base", "ModelBase") {
        return is_registered_model(db, env, class) == Some(true);
    }
    // drf moves the binding only when its value is a `Field`, so one that may
    // hold anything else stays on the class on some path
    let values = match value_ty {
        Type::Union(union) => union.elements(db),
        _ => std::slice::from_ref(&value_ty),
    };
    if !values
        .iter()
        .all(|value| instance_static_class(db, env, *value).is_some())
    {
        return false;
    }
    metaclass_has_base_named(
        db,
        class,
        "rest_framework.serializers",
        "SerializerMetaclass",
    ) && values.iter().all(|value| {
        instance_static_class(db, env, *value)
            .is_some_and(|field| has_base_named(db, field, "rest_framework.fields", "Field"))
    })
}

/// the manager `name`, an attribute `owner` reads from a class body that binds it to `manager`,
/// a manager `ModelBase` hands to `contribute_to_class`, as of the model `model`, an instance
/// of `owner`
///
/// django's `ManagerDescriptor` gives back the copy of the manager in `owner._meta.managers`,
/// whose `model` is `owner`, a model inheriting the manager included, and `get_queryset()` makes
/// its querysets of that model. where the manager's class is generic over the model of the
/// `BaseManager[_T]` it derives from, that type parameter is specialized with `model`, unless
/// the manager was written with a model `model` isn't one of, and so is every other one still at
/// the default it takes of the model written, as the queryset type of django-stubs from 6.1.3
/// is. `None` where nothing changes
pub(in crate::types) fn manager_read_through_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    owner: Type<'db>,
    model: Type<'db>,
    name: &str,
    manager: Type<'db>,
) -> Option<Type<'db>> {
    let Type::NominalInstance(instance) = manager else {
        return None;
    };
    let manager_class = instance.class(db, env);
    let ClassType::Generic(alias) = manager_class else {
        return None;
    };
    if is_manager_class(db, manager_class) != Some(true) {
        return None;
    }
    let owner = match owner {
        Type::ClassLiteral(class) => ClassType::NonGeneric(class),
        Type::GenericAlias(alias) => ClassType::Generic(alias),
        Type::SubclassOf(subclass_of) => subclass_of.subclass_of().into_class(db, env)?,
        _ => return None,
    };
    let declarer = first_declarer(db, owner, name)?
        .class_literal(db)
        .as_static()?;
    if !model_base_contributes_manager(db, env, declarer, manager) {
        return None;
    }
    let class = alias.origin(db);
    let generic_context = class.generic_context(db)?;
    let Some(ClassType::Generic(base)) = class
        .identity_specialization(db)
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find(|base| is_class_named(db, *base, "django.db.models.manager", "BaseManager"))
    else {
        return None;
    };
    let Some(Type::TypeVar(parameter)) = base.specialization(db).types(db).first() else {
        return None;
    };
    let index = generic_context
        .variables(db)
        .position(|variable| variable == *parameter)?;
    let types = alias.specialization(db).types(db);
    let written = *types.get(index)?;
    // a construction no argument gave the model leaves it `Never`
    if written == model || !(written.is_never() || model.is_assignable_to(db, env, written)) {
        return None;
    }
    let defaults_of = |model: Type<'db>| {
        generic_context.specialize_partial(
            db,
            (0..types.len()).map(|position| (position == index).then_some(model)),
        )
    };
    let (written_defaults, model_defaults) = (defaults_of(written), defaults_of(model));
    let types: Vec<Type<'db>> = types
        .iter()
        .zip(
            written_defaults
                .types(db)
                .iter()
                .zip(model_defaults.types(db)),
        )
        .enumerate()
        .map(|(position, (ty, (written_default, model_default)))| {
            if position == index {
                model
            } else if ty == written_default {
                *model_default
            } else {
                *ty
            }
        })
        .collect();
    Some(Type::instance(
        db,
        env,
        ClassType::Generic(GenericAlias::new(
            db,
            class,
            generic_context.specialize(db, types),
        )),
    ))
}

/// whether the `__getattr__` the class object `ty` falls back to for `name` may answer it, where
/// that is the one django-stubs from 6.1 declare on `ModelBase`: `None` for any other
///
/// django's `ModelBase` has no `__getattr__`. the stubs declare one taking only `"objects"`, to
/// type the manager django adds to a model with none of its own, so it answers `objects` only
/// where django may have added it to the model or a model it inherits from, and no other name
pub(in crate::types) fn model_base_stub_getattr_answers<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    name: &str,
) -> Option<bool> {
    let class = match ty {
        Type::ClassLiteral(class) => class,
        Type::GenericAlias(alias) => alias.origin(db),
        Type::SubclassOf(subclass_of) => subclass_of
            .subclass_of()
            .into_class(db, env)?
            .class_literal(db),
        _ => return None,
    };
    let declarer = first_declarer(db, class_object(db, class.metaclass(db))?, "__getattr__")?;
    if !is_class_named(db, declarer, "django.db.models.base", "ModelBase") {
        return None;
    }
    if name != "objects" {
        return Some(false);
    }
    let Some(model) = class.as_static() else {
        return Some(true);
    };
    // the manager django gives a model is read through every model inheriting it
    let gives = std::iter::once(Some(model))
        .chain(mro_after(db, model))
        .map(|class| {
            let class = class?;
            if !is_model(db, class) || class.is_known(db, KnownClass::DjangoModel) {
                return Some(false);
            }
            adds_default_manager(db, known(db, env, class)?.twin)
        });
    Some(any_holds(gives) != Some(false))
}

/// whether django's `ModelBase` takes `class`'s class-body binding of a manager, to a `value_ty`
/// value, out of the namespace and hands it to the manager's `contribute_to_class`, which sets
/// the class attribute to a `ManagerDescriptor` giving the manager itself back on the class
///
/// the binding is then never the class's attribute, and no declaration a base makes of its name
/// governs it: django-stubs before 6.1 declare `objects: ClassVar[Manager[Self]]` on `Model`, for
/// the manager `ModelBase` gives a model that has none of its own
pub(in crate::types) fn model_base_contributes_manager<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    value_ty: Type<'db>,
) -> bool {
    metaclass_has_base_named(db, class, "django.db.models.base", "ModelBase")
        && model_base_makes(db, class) == Some(true)
        && is_manager(db, env, value_ty) == Some(true)
}

/// whether the declaration a stub makes of `name` in the body of `declaring`, an abstract model in
/// the mro of the model `class`, leaves `class`'s body binding of the name alone
///
/// django's `ModelBase` copies a field of an abstract parent to a model only where the model binds
/// no value of its name, so `username = None` in a user model removes the field. django-stubs from
/// 6.1 declare the fields of `AbstractUser` with no value, where the class the stub describes
/// binds a field to the name and declares nothing, so no declaration of django's governs what the
/// model binds. a declaration the runtime class makes, as a project's abstract model may, still does
pub(in crate::types) fn binding_replaces_stub_declared_field<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    declaring: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    model_base_makes(db, class) == Some(true)
        && leaves_value_unsaid(db, declaring.body_scope(db), name)
        && binds_undeclared_abstract_field(db, declaring, name)
}

/// whether the field the abstract model `declaring` binds to `name` stops being an attribute of
/// the model `class`, whose own body binds the name, so that `class`'s binding overrides nothing of
/// `declaring`'s
///
/// `ModelBase` copies the field only where the model binds no value of its name, as it does for
/// `title = None`, so `code = IntegerField()` replaces an abstract parent's `code = CharField()`.
/// what the parent declares of the name is still a contract its models keep, as is a field a
/// concrete parent of `class` has as its own, which django reaches through the link to the parent
/// rather than copying, and raises for a field of the same name the model declares
pub(in crate::types) fn binding_replaces_abstract_field<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    declaring: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    if model_base_makes(db, class) != Some(true) {
        return false;
    }
    let Some(model) = creation_class(db, class) else {
        return false;
    };
    if matches!(
        end_of_body_binding(db, &creation_env(db, model), model, name),
        EndOfBodyBinding::Unbound
    ) {
        return false;
    }
    binds_undeclared_abstract_field(db, declaring, name)
        && direct_model_bases(db, model).all(|parent| {
            abstractness_for(db, model, parent) == Some(true)
                || local_fields_for(db, model, parent).and_then(|fields| fields.has(db, name))
                    == Some(false)
        })
}

/// whether `declaring` is an abstract model whose class body certainly binds a field to `name` and
/// declares nothing of it. a stub that leaves the value unsaid says nothing of either, so they are
/// read from the class it describes
fn binds_undeclared_abstract_field<'db>(
    db: &'db dyn Db,
    declaring: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    if !is_model(db, declaring)
        || creation_class(db, declaring).and_then(|declaring| model_abstractness(db, declaring))
            != Some(true)
    {
        return false;
    }
    let runtime = if declaring.program_file(db).file(db).is_stub(db) {
        if !leaves_value_unsaid(db, declaring.body_scope(db), name) {
            return false;
        }
        let Some(runtime) = runtime_class_body(db, declaring.definition(db)) else {
            return false;
        };
        runtime
    } else {
        declaring.body_scope(db)
    };
    let Some(symbol) = place_table(db, runtime).symbol_id(name) else {
        return false;
    };
    let use_def = use_def_map(db, runtime);
    let env = ProgramEnvironment::from_scope(runtime);
    if !place_from_declarations(db, &env, use_def.end_of_scope_symbol_declarations(symbol))
        .ignore_conflicting_declarations()
        .is_undefined()
    {
        return false;
    }
    match place_from_bindings(db, &env, use_def.end_of_scope_symbol_bindings(symbol)).place {
        Place::Defined(bound) => {
            bound.is_definitely_defined() && is_field_instance(db, &env, bound.ty)
        }
        Place::Undefined => false,
    }
}

/// [`model_base_contributes_manager`] for a binding in the class body `scope`
pub(in crate::types) fn class_body_contributes_manager<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    value_ty: Type<'db>,
) -> bool {
    nearest_enclosing_class(db, semantic_index(db, scope.program_file(db)), scope).is_some_and(
        |class| {
            model_base_contributes_manager(
                db,
                &ProgramEnvironment::from_scope(scope),
                class,
                value_ty,
            )
        },
    )
}

/// [`metaclass_consumes`] of what `class`'s body binds `name` to. a name the
/// body only declares is never in the namespace the metaclass is given
pub(in crate::types) fn metaclass_consumes_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    let body_scope = class.body_scope(db);
    let Some(symbol) = place_table(db, body_scope).symbol_id(name) else {
        return false;
    };
    let bindings = use_def_map(db, body_scope).end_of_scope_symbol_bindings(symbol);
    match place_from_bindings(db, env, bindings).place {
        Place::Undefined => false,
        Place::Defined(bound) => metaclass_consumes(db, env, class, name, bound.ty),
    }
}

/// whether `class`'s metaclass may or may not take its class-body binding of
/// `name` out of the namespace: the `Meta` of a model whose abstractness can't be
/// told, which it keeps only if it is abstract
pub(in crate::types) fn metaclass_may_consume_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    name == "Meta"
        && metaclass_has_base_named(db, class, "django.db.models.base", "ModelBase")
        && model_base_makes(db, class) != Some(false)
        && is_registered_model(db, env, class).is_none()
}

/// whether the reading of `env` can't tell what becomes of `class`'s body
/// binding of `name`: the `Meta` django's `ModelBase` pops from a model whose
/// creation that reading can't tell has completed, which only an abstract model
/// gets back
pub(in crate::types) fn hides_popped_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    name == "Meta"
        && metaclass_has_base_named(db, class, "django.db.models.base", "ModelBase")
        && model_base_makes(db, class) != Some(false)
        && known(db, env, class).is_none()
}

/// `class`'s metaclass has a base declared as `name` in the module `module`
fn metaclass_has_base_named(
    db: &dyn Db,
    class: StaticClassLiteral<'_>,
    module: &str,
    name: &str,
) -> bool {
    class
        .metaclass(db)
        .as_class_literal()
        .and_then(ClassLiteral::as_static)
        .is_some_and(|metaclass| has_base_named(db, metaclass, module, name))
}

/// the serializer class a drf view's own `serializer_class` names. `None` when
/// there is none, or it doesn't resolve to a serializer
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn drf_view_serializer<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    if !is_drf_generic_view(db, class) {
        return None;
    }
    let env = &ProgramEnvironment::from_file(class.program_file(db));
    own_body_binding(db, env, class, "serializer_class")?
        .as_class_literal()
        .and_then(ClassLiteral::as_static)
        .filter(|candidate| {
            has_base_named(
                db,
                *candidate,
                "rest_framework.serializers",
                "BaseSerializer",
            )
        })
}

/// whether a class outside drf in `class`'s mro declares `name` itself — a
/// project's own override of a method drf's own machinery dispatches through
fn declares_outside_drf<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>, name: &str) -> bool {
    class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|candidate| candidate.class_literal(db).as_static())
        .filter(|candidate| !is_drf_module(db, candidate.file(db)))
        .any(|candidate| {
            place_table(db, candidate.body_scope(db))
                .symbol_id(name)
                .is_some()
        })
}

/// substitute `model`'s instance type for the `Unknown` an unparameterized drf
/// base left in `declared_return`: either the type parameter itself (`_MT`) or
/// a generic alias every argument of which is one (`QuerySet[_MT_co, _Row]`,
/// whose `_Row` defaults to `_MT_co`)
///
/// requiring *every* argument to be dynamic is what keeps this monotonic: it
/// fires only where today's answer carries no information at all
fn substitute_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    declared_return: Type<'db>,
    model: StaticClassLiteral<'db>,
) -> Option<Type<'db>> {
    let model_instance = Type::instance(db, env, model.default_specialization(db));
    if declared_return.is_dynamic() {
        return Some(model_instance);
    }
    let ClassType::Generic(alias) = nominal_class(db, env, declared_return)? else {
        return None;
    };
    let arity = alias.specialization(db).types(db).len();
    if !alias
        .specialization(db)
        .types(db)
        .iter()
        .all(Type::is_dynamic)
    {
        return None;
    }
    let class_type = alias
        .origin(db)
        .apply_specialization(db, |generic_context| {
            generic_context.specialize(db, Cow::Owned(vec![model_instance; arity]))
        });
    Some(Type::instance(db, env, class_type))
}

/// the more precise return type a drf method has once the receiver's class
/// body is read, or `None` to keep the stub's own
///
/// `many_argument` reports a call that may be routing through drf's
/// `ListSerializer` — `many=` names it, and a `**kwargs` splat may hide it.
/// the result is then a list serializer rather than the serializer class
pub(in crate::types) fn drf_method_return_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    method: FunctionType<'db>,
    self_instance: Type<'db>,
    declared_return: Type<'db>,
    many_argument: bool,
) -> Option<Type<'db>> {
    // only drf's own declarations: a project's override of `get_queryset` is
    // its own function returning whatever its own body returns, and drf reads
    // nothing from the class body to produce it
    if !is_drf_module(db, method.file(db)) {
        return None;
    }
    let class = instance_static_class(db, env, self_instance)?;
    let name = method.name(db).as_str();
    let refined = match name {
        "get_queryset" | "get_object" => {
            substitute_model(db, env, declared_return, drf_view_model(db, class)?)?
        }
        "get_serializer" | "get_serializer_class" => {
            // `get_serializer` builds its result by calling
            // `get_serializer_class()`, so an override of that is free to
            // ignore `serializer_class` entirely
            if many_argument || declares_outside_drf(db, class, "get_serializer_class") {
                return None;
            }
            let serializer = Type::instance(
                db,
                env,
                drf_view_serializer(db, class)?.default_specialization(db),
            );
            if name == "get_serializer" {
                serializer
            } else {
                serializer.to_meta_type(db, env)
            }
        }
        "save" | "create" | "update" => {
            substitute_model(db, env, declared_return, drf_serializer_model(db, class)?)?
        }
        _ => return None,
    };
    // never contradict a view or serializer that *did* write its type argument
    refined
        .is_assignable_to(db, env, declared_return)
        .then_some(refined)
}

/// the drf methods [`drf_method_return_type`] can refine, for the call site to
/// reject the overwhelming majority of calls before asking
pub(in crate::types) fn is_drf_specialized_method(name: &str) -> bool {
    matches!(
        name,
        "get_queryset"
            | "get_object"
            | "get_serializer"
            | "get_serializer_class"
            | "save"
            | "create"
            | "update"
    )
}

/// the methods django marks `alters_data = True`
///
/// django's template variable resolution refuses to call one of these and
/// renders `string_if_invalid` instead, so a template that names one silently
/// renders nothing. the same mark is django's record of the methods called for
/// what they change rather than for what they answer, so a statement that
/// discards the result of one is not reported as an unused result
///
/// the mark is written on the function object (`save.alters_data = True`,
/// `django/db/models/base.py`), which is a form no stub can express and
/// `django-stubs` declares nowhere — grepping the package for `alters_data`
/// finds nothing. so unlike the rest of this module, which re-derives what it
/// needs from what the stubs declare, these names are django's own, read off
/// django's source. [`refuses_template_call`] is what keeps them from matching
/// anything but django's own methods.
///
/// django's underscore-prefixed marks (`_insert`, `_update`, `_raw_delete`,
/// `_clear`) are left out: a template cannot write a name beginning with `_`.
/// sorted, for [`slice::binary_search`]
const ALTERS_DATA_METHODS: &[&str] = &[
    "aadd",
    "abulk_create",
    "abulk_update",
    "aclear",
    "acreate",
    "acreate_superuser",
    "acreate_user",
    "add",
    "adelete",
    "aget_or_create",
    "aremove",
    "asave",
    "aset",
    "aupdate",
    "aupdate_or_create",
    "bulk_create",
    "bulk_update",
    "clear",
    "create",
    "create_superuser",
    "create_user",
    "delete",
    "get_or_create",
    "open",
    "remove",
    "save",
    "save_base",
    "set",
    "update",
    "update_or_create",
];

/// whether django's template variable resolution refuses to call `name` on
/// `receiver`
///
/// three things have to hold, and each rules out a different way the name could
/// belong to something other than django:
///
/// - `receiver` is one of django's classes whose methods carry the mark: one
///   deriving `AltersData`, the base django gives exactly those, or a manager or
///   queryset. the managers derive it at runtime too, but `django-stubs`
///   declares `BaseManager` without it, so they are recognized the way the rest
///   of this module recognizes them. a plain class of the project's own with a
///   `save` method is neither
/// - one of django's own classes in the mro declares `name`. a model may add a
///   method django has no equivalent of, and django does not mark that one — the
///   propagation in `AltersData.__init_subclass__` only copies a mark a base
///   already has. an *override* of django's method is still reported, which is
///   what that propagation does at runtime
/// - the member is a method rather than a value. a model is free to call a field
///   `update`, and django renders a field
pub(in crate::types) fn refuses_template_call<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
    name: &str,
    member: Type<'db>,
) -> bool {
    if ALTERS_DATA_METHODS.binary_search(&name).is_err() {
        return false;
    }
    if !matches!(member, Type::FunctionLiteral(_) | Type::BoundMethod(_)) {
        return false;
    }
    let Some(class) = instance_static_class(db, env, receiver) else {
        return false;
    };

    let marks_its_methods = has_base_named(db, class, "django.db.models.utils", "AltersData")
        || has_base(db, class, KnownClass::DjangoManager)
        || has_base(db, class, KnownClass::DjangoQuerySet);

    marks_its_methods && declared_by_django(db, class, name)
}

/// whether `callee` is a method django marks `alters_data = True`, bound to one
/// of django's classes that carries the mark, as [`refuses_template_call`]
/// decides it
///
/// `Item.objects.create(name="x")` on a line of its own makes the row it was
/// called for, and `queryset.update(price=2)` or `queryset.delete()` change the
/// rows, whatever is done with the count they answer
pub(in crate::types) fn alters_data_call<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callee: Type<'db>,
) -> bool {
    let Type::BoundMethod(bound) = callee else {
        return false;
    };
    let Some(function) = bound.function(db) else {
        return false;
    };
    refuses_template_call(db, env, bound.self_instance(db), function.name(db), callee)
}

/// whether a class of django's own in `class`'s mro declares `name` itself
fn declared_by_django<'db>(db: &'db dyn Db, class: StaticClassLiteral<'db>, name: &str) -> bool {
    class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|candidate| candidate.class_literal(db).as_static())
        .filter(|candidate| {
            file_to_module(db, candidate.program_file(db).resolver_file(db))
                .is_some_and(|module| module.name(db).as_str().starts_with("django."))
        })
        .any(|candidate| {
            all_end_of_scope_members(db, candidate.body_scope(db))
                .any(|member| member.member.name == name)
        })
}

/// how a relation field relates its model to the one it points at
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum StructureRelationKind {
    ForeignKey,
    OneToOne,
    ManyToMany,
}

/// what a relation field's `to` argument names, as django resolves it
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum StructureRelationTarget<'db> {
    /// a model class
    Model(StaticClassLiteral<'db>),
    /// a string django resolves once every model is registered: `"self"`, `"Model"`
    /// or `"app_label.Model"`
    Lazy(Box<str>),
    /// a setting of `django.conf.settings`, which names the model as a string does
    Setting(Name),
    /// something else, or an argument that can't be read
    Unknown,
}

/// a relation as a structure view shows it
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct StructureRelation<'db> {
    pub(crate) kind: StructureRelationKind,
    pub(crate) target: StructureRelationTarget<'db>,
    /// the reverse accessor django adds to the target. `None` for a hidden
    /// relation, one whose name can't be read, and every relation of a model
    /// that may be abstract, which django adds none for
    pub(crate) accessor: Option<NamePattern>,
}

/// a field django gives a model as its own, as a structure view shows it
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct StructureField<'db> {
    /// the attribute the field is assigned to
    pub(crate) name: Name,
    /// the assignment, in the model's body or in the abstract model's it is
    /// copied from
    pub(crate) declaration: Definition<'db>,
    /// the field's class
    pub(crate) field_class: StaticClassLiteral<'db>,
    /// the abstract model whose body declares the field, when that is not the
    /// model's own
    pub(crate) inherited_from: Option<StaticClassLiteral<'db>>,
    pub(crate) relation: Option<StructureRelation<'db>>,
}

/// a string option of a model's `Meta`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum StructureMetaString {
    Unset,
    Literal(Box<str>),
    /// set, to something other than a string the checker knows
    Unreadable,
}

/// a model as a structure view shows it: what django makes of the class
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct ModelStructure<'db> {
    /// `None` when whether django makes it abstract can't be told
    pub(crate) abstract_model: Option<bool>,
    /// `None` when whether it is a proxy can't be told
    pub(crate) proxy: Option<bool>,
    pub(crate) app_label: StructureMetaString,
    /// its `Meta.swappable`: the setting naming the model that may stand in for it
    pub(crate) swappable: StructureMetaString,
    /// the fields django certainly gives it as its own, in the order its body
    /// and those of the abstract models it copies from declare them. a field
    /// django may or may not give it is left out
    pub(crate) fields: Box<[StructureField<'db>]>,
}

/// the models class statements of the module `file` make as python runs it,
/// each as the creation readings read it: those in a function body are made
/// only if it is called, and are left out
pub(crate) fn module_model_classes<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> impl Iterator<Item = StaticClassLiteral<'db>> + 'db {
    let program = file.program(db);
    let creation = if program.creation(db).is_some() {
        program
    } else {
        program.with_creation(db, Some(CreationReading::Lazy))
    };
    module_models(db, ProgramFile::new(db, file.file(db), creation))
        .iter()
        .filter(|model| model.statement.is_some())
        .map(|model| model.model)
}

/// what reading the field `name` off an instance of `model` gives, read as `model`'s reading
/// reads the field: the ordinary reading gives a relation that names its model by a string,
/// `ForeignKey("Author", ...)`, the model it names, as django resolves it once every model is
/// registered, and a many-to-many field the manager of the rows it relates. `None` where the read
/// gives nothing known, and where it gives the field itself: django puts a descriptor in every
/// field's place, so a field class with no `__get__` says nothing of the read
pub(crate) fn field_instance_type<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    name: &Name,
) -> Option<Type<'db>> {
    let env = ProgramEnvironment::from_program(model.program_file(db).program(db));
    let field = model
        .fields(db, None, CodeGeneratorKind::Django)
        .get(name)?;
    Type::instance(db, &env, model.default_specialization(db))
        .member(db, &env, name)
        .place
        .ignore_possibly_undefined()
        .filter(|ty| !ty.is_dynamic() && *ty != field.declared_ty)
}

/// `class` as the creation readings read it, where django's additions to a
/// model are worked out
pub(crate) fn creation_twin<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    creation_class(db, class)
}

/// the class `class`'s statement makes as `program` reads it
pub(crate) fn class_as_read_by<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    program: Program<'db>,
) -> Option<StaticClassLiteral<'db>> {
    class_in_program(db, class, program)
}

/// `model`, a class of the creation readings, as a structure view shows it
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn model_structure<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
) -> ModelStructure<'db> {
    let _reading = ReadingGuard::enter(db, model.program_file(db).program(db));
    let env = &creation_env(db, model);
    let abstract_model = model_abstractness(db, model);
    let meta_string = |name: &str| match meta_option(db, model, name) {
        MetaOption::Unset => StructureMetaString::Unset,
        MetaOption::Set(value) => value
            .as_string_literal()
            .map_or(StructureMetaString::Unreadable, |literal| {
                StructureMetaString::Literal(literal.value(db).into())
            }),
        MetaOption::Unreadable => StructureMetaString::Unreadable,
    };
    let app_label = meta_string("app_label");
    let swappable = meta_string("swappable");
    let relations = if abstract_model == Some(false) {
        model_relations(db, model)
    } else {
        &[][..]
    };
    let body = model.body_scope(db);
    let mut fields: Vec<StructureField<'db>> = local_field_entries(db, model)
        .filter(|(_, field, certain)| *certain && matches!(field.kind, FieldKind::Django { .. }))
        .filter_map(|(name, field, _)| {
            let declaration = field.first_declaration?;
            let field_class = instance_static_class(db, env, field.declared_ty)?;
            let inherited_from = if declaration.scope(db) == body {
                None
            } else {
                Some(
                    model
                        .iter_mro(db, None)
                        .filter_map(ClassBase::into_class)
                        .filter_map(|base| base.class_literal(db).as_static())
                        .find(|base| base.body_scope(db) == declaration.scope(db))?,
                )
            };
            let kind = if is_many_to_many_instance(db, env, field.declared_ty) {
                Some(StructureRelationKind::ManyToMany)
            } else if is_one_to_one(db, env, field) {
                Some(StructureRelationKind::OneToOne)
            } else if is_relation_field_instance(db, env, field.declared_ty) {
                Some(StructureRelationKind::ForeignKey)
            } else {
                None
            };
            let relation = kind.map(|kind| StructureRelation {
                kind,
                target: structure_relation_target(db, env, model, declaration),
                accessor: relations
                    .iter()
                    .find(|relation| relation.field.as_ref() == Some(name))
                    .and_then(|relation| relation.accessor_name.clone()),
            });
            Some(StructureField {
                name: name.clone(),
                declaration,
                field_class,
                inherited_from,
                relation,
            })
        })
        .collect();
    // django orders a model's fields by when each was constructed, and those it copies from an
    // abstract base were constructed as the base's statement ran, before the model's own
    fields.sort_by_key(|field| field.inherited_from.is_none());
    ModelStructure {
        abstract_model,
        proxy: is_proxy_model(db, model),
        app_label,
        swappable,
        fields: fields.into_boxed_slice(),
    }
}

/// what `getattr(class, name)` gives as the class bodies along its mro bind it,
/// read as [`end_of_body_binding`] reads a body. `Err` where that can't be told:
/// a base that is no class the checker knows, or a body that may or may not bind
/// the name
pub(crate) fn class_attribute<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    name: &str,
) -> Result<Option<Type<'db>>, ()> {
    let env = &ProgramEnvironment::from_scope(class.body_scope(db));
    for base in class.iter_mro(db, None) {
        let base = match base {
            ClassBase::Class(base) => base.class_literal(db).as_static().ok_or(())?,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            _ => return Err(()),
        };
        match end_of_body_binding(db, env, base, name) {
            EndOfBodyBinding::Unbound => {}
            EndOfBodyBinding::Bound(ty) => return Ok(Some(ty)),
            EndOfBodyBinding::PossiblyUnbound => return Err(()),
        }
    }
    Ok(None)
}

/// the first class along `class`'s mro that is one of `bases`, by qualified name, as its index in
/// `bases`, where no class before it binds any of `members` in its body, so that `class` takes
/// every one of them from that base. `None` where it is none of them, a class before it binds or
/// may bind one, or the mro can't be read
pub(crate) fn inherited_unchanged<'db>(
    db: &'db dyn Db,
    class: StaticClassLiteral<'db>,
    bases: &[&str],
    members: &[&str],
) -> Option<usize> {
    let env = &ProgramEnvironment::from_scope(class.body_scope(db));
    for base in class.iter_mro(db, None) {
        let base = match base {
            ClassBase::Class(base) => base.class_literal(db).as_static()?,
            ClassBase::Protocol | ClassBase::Generic | ClassBase::TypedDict(_) => continue,
            _ => return None,
        };
        if let Some(name) = qualified_name(db, base.definition(db))
            && let Some(found) = bases.iter().position(|known| *known == name)
        {
            return Some(found);
        }
        if members.iter().any(|member| {
            !matches!(
                end_of_body_binding(db, env, base, member),
                EndOfBodyBinding::Unbound
            )
        }) {
            return None;
        }
    }
    None
}

/// what the `to` argument of the relation field `definition` assigns names, read
/// as django reads it for `model`
fn structure_relation_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    definition: Definition<'db>,
) -> StructureRelationTarget<'db> {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment) => Some(assignment.value(&module)),
        DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module),
        _ => None,
    };
    let Some(call) = value.and_then(ast::Expr::as_call_expr) else {
        return StructureRelationTarget::Unknown;
    };
    let reading = ArgumentReading::of_model(db, model);
    let to = FieldConstructorArguments::bind(db, definition, call, reading).get("to");
    // `settings.AUTH_USER_MODEL`: a setting, whose value the settings module gives
    if let BoundArgument::Given(ast::Expr::Attribute(attribute)) = to {
        let holder = reading.expression_type(db, definition, &attribute.value);
        if crate::django_settings::is_settings_instance(
            db,
            &reading.environment(db, definition),
            holder,
        ) {
            return StructureRelationTarget::Setting(attribute.attr.id.clone());
        }
    }
    let Some(to) = to.value_type(db, definition, reading) else {
        return StructureRelationTarget::Unknown;
    };
    if let Some(literal) = to.as_string_literal() {
        return StructureRelationTarget::Lazy(literal.value(db).into());
    }
    model_target_instance(db, env, to)
        .and_then(|target| as_model(db, env, target))
        .map_or(
            StructureRelationTarget::Unknown,
            StructureRelationTarget::Model,
        )
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use ruff_python_ast as ast;
    use ruff_python_parser::{Mode, ParseOptions, parse};

    use super::{ALTERS_DATA_METHODS, assemble_key, field_path, lookup_suffix, subscript_segment};

    #[test]
    fn the_marked_methods_are_sorted() {
        // `refuses_template_call` binary-searches them
        assert!(ALTERS_DATA_METHODS.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn only_the_operators_django_spells_map_to_a_suffix() {
        for (op, expected) in [
            (ast::CmpOp::Eq, Some("")),
            (ast::CmpOp::Gt, Some("gt")),
            (ast::CmpOp::GtE, Some("gte")),
            (ast::CmpOp::Lt, Some("lt")),
            (ast::CmpOp::LtE, Some("lte")),
            (ast::CmpOp::In, Some("in")),
            (ast::CmpOp::NotEq, None),
            (ast::CmpOp::NotIn, None),
            (ast::CmpOp::Is, None),
            (ast::CmpOp::IsNot, None),
        ] {
            assert_eq!(lookup_suffix(op), expected, "for {op:?}");
        }
    }

    fn expression_of(source: &str) -> ast::Expr {
        let options = ParseOptions::from(Mode::Expression).with_basedpython(true);
        let parsed = parse(source, options).expect("valid expression");
        parsed
            .into_syntax()
            .as_expression()
            .expect("expression mode parses to an expression")
            .body
            .as_ref()
            .clone()
    }

    fn path_of(source: &str) -> Option<Vec<String>> {
        field_path(&expression_of(source)).map(|path| {
            path.iter()
                .map(|node| match node {
                    ast::Expr::Name(name) => name.id.to_string(),
                    ast::Expr::Attribute(attribute) => attribute.attr.to_string(),
                    ast::Expr::Subscript(subscript) => subscript_segment(subscript, &|_| true)
                        .map_or_else(|| "[?]".to_owned(), |segment| format!("[{segment}]")),
                    _ => unreachable!("a field path is names, attributes and subscripts"),
                })
                .collect()
        })
    }

    #[test]
    fn a_field_path_is_a_dotted_name_with_subscripts() {
        assert_eq!(path_of("author"), Some(vec!["author".to_owned()]));
        assert_eq!(
            path_of("author.name"),
            Some(vec!["author".to_owned(), "name".to_owned()])
        );
        assert_eq!(
            path_of("data[\"k\"]"),
            Some(vec!["data".to_owned(), "[k]".to_owned()])
        );
        assert_eq!(
            path_of("author.data[\"k\"][0]"),
            Some(vec![
                "author".to_owned(),
                "data".to_owned(),
                "[k]".to_owned(),
                "[0]".to_owned(),
            ])
        );
        // anything else is not a path django could spell with `__`
        for source in ["f()", "a.b()", "a[0]()", "a().b", "(a + b).c", "typeof a"] {
            assert_eq!(path_of(source), None, "for `{source}`");
        }
    }

    fn segment_of(source: &str) -> Option<String> {
        let expression = expression_of(source);
        let subscript = expression
            .as_subscript_expr()
            .expect("the source is a subscript");
        // the field reads these names as its lookups
        let takes_key = |key: &str| !["gt", "exact", "contains"].contains(&key);
        subscript_segment(subscript, &takes_key).map(Cow::into_owned)
    }

    #[test]
    fn a_subscript_segment_is_a_literal_key_or_a_non_negative_index() {
        assert_eq!(segment_of("d[\"key\"]").as_deref(), Some("key"));
        assert_eq!(segment_of("d[\"_key\"]").as_deref(), Some("_key"));
        assert_eq!(segment_of("d[0]").as_deref(), Some("0"));
        assert_eq!(segment_of("d[12]").as_deref(), Some("12"));

        for source in [
            // a key django reads back as an index
            "d[\"0\"]",
            "d[\"1_2\"]",
            // a key that is not spellable as part of a keyword's name
            "d[\"a b\"]",
            "d[\"a.b\"]",
            "d[\"a-b\"]",
            "d[\"\"]",
            // `data__-1` is not a keyword name, so a negative index has no form
            "d[-1]",
            // django reads a lookup name as the lookup, not as the key
            "d[\"gt\"]",
            "d[\"exact\"]",
            "d[\"contains\"]",
            // nothing statically readable
            "d[k]",
            "d[1:2]",
            "d[1.5]",
            "d[True]",
            "d[f(1)]",
            "d[\"a\" + \"b\"]",
        ] {
            assert_eq!(segment_of(source), None, "for `{source}`");
        }
    }

    fn key_of(segments: &[&str]) -> Option<String> {
        let segments: Vec<Cow<'_, str>> = segments.iter().copied().map(Cow::Borrowed).collect();
        assemble_key(&segments)
    }

    #[test]
    fn a_key_that_does_not_split_back_into_its_segments_is_refused() {
        assert_eq!(key_of(&["title"]).as_deref(), Some("title"));
        assert_eq!(key_of(&["author", "name"]).as_deref(), Some("author__name"));
        assert_eq!(
            key_of(&["data", "key", "gt"]).as_deref(),
            Some("data__key__gt")
        );
        assert_eq!(key_of(&["data", "_key"]).as_deref(), Some("data___key"));

        // `data__a___gt` reads back as the key `a` and the lookup `_gt`
        assert_eq!(key_of(&["data", "a_", "gt"]), None);
        // a segment holding the separator is two segments to django
        assert_eq!(key_of(&["data", "a__b"]), None);
        assert_eq!(key_of(&["published", "__class__"]), None);
    }
}
