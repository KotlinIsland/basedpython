use std::collections::HashMap;
use std::fmt::Write;
use std::sync::LazyLock;

use crate::FxIndexSet;
use crate::dunder_all::dunder_all_names;
use std::ops::ControlFlow;
use ty_python_core::generated_dunder_all::generated_dunder_all;

use crate::lint::LintId;
use crate::place::{
    ConsideredDefinitions, ModuleGlobals, Place, RequiresExplicitReExport,
    implicit_builtins_symbol_scope, imported_symbol, place_by_id, place_from_bindings,
};
use crate::place_load::{
    ImplicitPlaceLoad, PlaceLoadMode, PlaceLoadResolutionProcedure, PlaceLoadResolutionStep,
    PlaceLoadSourceKind,
};
use crate::reachability::is_range_reachable;
use crate::semantic_model::SubscriptedGeneric;
use crate::types::EnumLiteralType;
use crate::types::abstract_methods::type_as_abstract_method;
use crate::types::call::bind::CheckTypesMode;
use crate::types::call::{Binding, Bindings, CallArguments, CallError, MatchedArgument};
use crate::types::class::{
    DynamicClassAnchor, DynamicEnumAnchor, DynamicNamedTupleAnchor, InstanceDictionary,
    expanded_class_base_entries,
};
use crate::types::constraints::ConstraintSetBuilder;
use crate::types::context_sensitive::for_each_candidate;
use crate::types::dedicated::django;
use crate::types::dedicated::playwright::PlaywrightObject;
use crate::types::display::{
    displays_as_bounded_paramspec, displays_pack_after_prefix, reads_as_negation,
};
use crate::types::enums::enum_metadata;
use crate::types::exceptions::CallSolution;
use crate::types::extensions::{
    ExtensionsWithImport, VisibleExtensions, extension_can_apply, resolve_extension_member,
    resolve_visible_extension_members,
};
use crate::types::function::FunctionDecorators;
use crate::types::generics::{GenericContext, bind_typevar, enclosing_generic_contexts};
use crate::types::implicit_names::{ImplicitNamePosition, implicit_name};
use crate::types::infer::{
    infer_definition_types, nearest_enclosing_function, original_class_type,
};
use crate::types::list_members::all_end_of_scope_members;
use crate::types::literal::LiteralValueTypeKind;
use crate::types::overrides::{OverriddenDeclaration, OverrideStep, overridden_declarations};
use crate::types::receivers;
use crate::types::repeated_underscore::{
    RepeatedUnderscoreRead, UnderscoreLowering, UnderscoreRefusal, repeated_underscore_read,
};
use crate::types::signatures::{
    ConcatenateTail, Parameter, ParameterKind, ParametersKind, ReturnCallableTypeVarScope,
    Signature, is_placeholder_default,
};
use crate::types::tuple::TupleType;
use crate::types::type_arguments::next_positional_parameter;
use crate::types::{
    BoundTypeVarInstance, CallDunderError, ClassBase, ClassLiteral, ClassType, FunctionType,
    KnownClass, KnownFunction, KnownInstanceType, KnownUnion, PropertyAccessorRole,
    SpecialFormType, StaticClassLiteral, SubclassOfType, Type, TypeContext,
    TypeVarBoundOrConstraints, TypeVarKind, TypeVarVariance, binding_type,
};
use crate::{Db, HasDefinition, HasType, ProgramEnvironment, SemanticModel};
use itertools::{Either, Itertools};
use ruff_db::files::{File, FileRange};
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::helpers::{MemberVisibility, TOP_PARAMETERS_FORM};
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr};
use ruff_python_ast::{self as ast, AnyNodeRef, name::Name};
use ruff_python_stdlib::identifiers::is_mangled_private;
use ruff_python_trivia::NameMatcher;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashSet;
use ty_module_resolver::{
    ImportingFile, Module, ModuleName, ResolverFile, resolve_module_confident,
};
use ty_python_core::definition::{Definition, DefinitionKind, ParameterDefinitionNodeKind};
use ty_python_core::place::PlaceExpr;
use ty_python_core::scope::{FileScopeId, NodeWithScopeKind, NodeWithScopeRef, ScopeId};
use ty_python_core::symbol::ScopedSymbolId;
use ty_python_core::{ProgramFile, attribute_scopes, semantic_index, use_def_map};

mod django_fields;

pub use django_fields::{
    DjangoFieldCandidate, DjangoFieldStringAt, DjangoFieldTarget, django_field_string_at,
    django_field_string_completions_at,
};

mod ahead;
mod data_flow;
mod django_setting_paths;
mod django_structure;
mod unreachable_code;
#[path = "ide_support/unused_bindings.rs"]
mod unused_binding_support;

pub use crate::stub_mapping::map_stub_definition;
pub use crate::types::dedicated::django::FIELD_SPELLED_MEMBERS as DJANGO_FIELD_SPELLED_MEMBERS;
pub use crate::types::dedicated::django::{
    FieldOptions as DjangoFieldOptions, WrittenOption as DjangoWrittenOption,
    field_options as django_field_options,
};
use crate::types::definition_resolution::{
    self, find_symbol_in_scope, resolve_definition, user_visible_definitions,
};
pub use crate::types::definition_resolution::{ImportAliasResolution, ResolvedDefinition};
pub use crate::types::overrides::is_constructor_like_method;
pub use ahead::{Ending, EndingKind};
pub use data_flow::{ConditionVerdict, DataFlow, ValueVerdict, data_flow};
pub use django_setting_paths::{
    DjangoSettingPathAt, DjangoSettingPathCompletions, django_setting_path_at,
    django_setting_path_completions_at,
};
pub use django_structure::{
    ClassAttributeValue, DjangoAccessorName, DjangoMetaString, DjangoModelField,
    DjangoModelStructure, DjangoRelation, DjangoRelationKind, DjangoRelationTarget,
    class_attribute_function, class_attribute_value, django_model_structure,
    module_global_definition,
};
pub(crate) use django_structure::{
    class_creation_hands_over, class_inherits_unchanged, django_module_models,
    instance_class_definition, may_be_anything, module_global_classes, module_global_is_unbound,
    runtime_truthiness,
};
pub use unreachable_code::{UnreachableKind, UnreachableRange, unreachable_ranges};
pub use unused_binding_support::{UnusedBinding, unused_bindings};

pub use crate::types::state_invalidations::WriteSite;

static CLASS_MATCHER: LazyLock<NameMatcher<'static>> =
    LazyLock::new(|| NameMatcher::keyword("class"));

/// the type parameters a bare name written in `scope` names, each with that name
pub(crate) fn type_params_named_in<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    scope: FileScopeId,
) -> Vec<(BoundTypeVarInstance<'db>, Name)> {
    let index = semantic_index(db, file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    // a type parameter scope holds the signature of what declares the parameters: its own
    // scope is inside it rather than around it, and it binds the type variables the signature
    // names
    let owner = match index.scope(scope).node() {
        NodeWithScopeKind::FunctionTypeParameters(function) => Some((
            NodeWithScopeRef::Function(function.node(&module)),
            index.expect_single_definition(db, function),
        )),
        NodeWithScopeKind::ClassTypeParameters(class) => Some((
            NodeWithScopeRef::Class(class.node(&module)),
            index.expect_single_definition(db, class),
        )),
        NodeWithScopeKind::TypeAliasTypeParameters(alias) => Some((
            NodeWithScopeRef::TypeAlias(alias.node(&module)),
            index.expect_single_definition(db, alias),
        )),
        _ => None,
    };
    match owner {
        Some((owner, definition)) => {
            type_params_named_from(db, file, index.node_scope(owner), scope, Some(definition))
        }
        None => type_params_named_from(db, file, scope, scope, None),
    }
}

/// the type parameters of `scope` and the scopes around it that a bare name written in
/// `written` resolves to, as an annotation that binds type variables to `binding_context`
/// resolves it, each with that name
pub(crate) fn type_params_named_from<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    scope: FileScopeId,
    written: FileScopeId,
    binding_context: Option<Definition<'db>>,
) -> Vec<(BoundTypeVarInstance<'db>, Name)> {
    let index = semantic_index(db, file);
    enclosing_generic_contexts(db, index, scope)
        .flat_map(|context| context.variables(db))
        .filter_map(|param| {
            let name = param.name(db).clone();
            let Some(Type::KnownInstance(KnownInstanceType::TypeVar(typevar))) =
                deferred_name_load(db, file, written, name.clone())
            else {
                return None;
            };
            bind_typevar(db, index, written, binding_context, typevar)
                .is_some_and(|bound| bound.is_same_occurrence(db, param))
                .then_some((param, name))
        })
        .collect()
}

/// what `name` holds when an annotation in `scope` that is evaluated lazily reads it, or `None`
/// when it is not definitely bound to one value
///
/// the annotation is one the source does not hold, so `name` is read as a string annotation's is:
/// the semantic index has no place for it in the scopes it is not written in
fn deferred_name_load<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    scope: FileScopeId,
    name: Name,
) -> Option<Type<'db>> {
    let env = ProgramEnvironment::from_file(file);
    let index = semantic_index(db, file);
    let place_expr = PlaceExpr::from_name(name);
    let mut resolution = PlaceLoadResolutionProcedure::new(
        db,
        index,
        scope.to_scope_id(db, file),
        &place_expr,
        PlaceLoadMode::StringAnnotation,
    );
    while let Some(PlaceLoadResolutionStep::Source(source)) = resolution.next() {
        let place = match source.kind {
            PlaceLoadSourceKind::Bindings(bindings) => {
                place_from_bindings(db, &env, bindings).place
            }
            PlaceLoadSourceKind::DefinitionsFromOwningScope { scope, id } => {
                place_by_id(
                    db,
                    scope,
                    id,
                    RequiresExplicitReExport::No,
                    ConsideredDefinitions::AllReachable,
                )
                .place
            }
            PlaceLoadSourceKind::Implicit(implicit) => {
                implicit.place(db, &env, scope.to_scope_id(db, file)).place
            }
            // only a program carrying a debugger's assumptions observes a place
            PlaceLoadSourceKind::Observed(_) => return None,
        };
        if place.is_definitely_bound() {
            return place.ignore_possibly_undefined();
        }
        // bound on some paths only: the name means this on some of them and something else on
        // the others
        if place.ignore_possibly_undefined().is_some() {
            return None;
        }
    }
    None
}

/// Get the primary definition kind for a name expression within a specific file.
/// Returns the first definition kind that is reachable for this name in its scope.
/// This is useful for IDE features like semantic tokens.
pub fn definition_for_name<'db>(
    model: &SemanticModel<'db>,
    name: &ast::ExprName,
    alias_resolution: ImportAliasResolution,
) -> Option<Definition<'db>> {
    let definitions = definitions_for_name(model, name.id.as_str(), name.into(), alias_resolution);

    // Find the first valid definition and return its kind
    for declaration in definitions {
        if let Some(def) = declaration.definition() {
            return Some(def);
        }
    }

    None
}

/// Returns definitions for IDE navigation, expanding numeric annotations to their accepted classes.
pub fn definitions_for_name<'db>(
    model: &SemanticModel<'db>,
    name_str: &str,
    node: AnyNodeRef<'_>,
    alias_resolution: ImportAliasResolution,
) -> Vec<ResolvedDefinition<'db>> {
    // Error recovery can preserve a name's spelling without a binding or a use.
    // Looking it up by spelling could resolve to an unrelated definition.
    if matches!(node, AnyNodeRef::ExprName(name) if name.is_invalid()) {
        return vec![];
    }

    // Get the scope for this name expression
    let Some(scope) = model.scope(node) else {
        return vec![];
    };
    definitions_for_name_in_scope(model, scope, name_str, node, alias_resolution)
}

/// basedpython: what `name_str` means read in the body of `class`, through any import of it: what
/// a default expression of one of its methods reads
pub fn definitions_for_name_in_class_body<'db>(
    model: &SemanticModel<'db>,
    class: &ast::StmtClassDef,
    name_str: &str,
) -> Vec<ResolvedDefinition<'db>> {
    let Some(scope) = semantic_index(model.db(), model.program_file())
        .try_node_scope(NodeWithScopeRef::Class(class))
    else {
        return vec![];
    };
    definitions_for_name_in_scope(
        model,
        scope,
        name_str,
        class.into(),
        ImportAliasResolution::ResolveAliases,
    )
}

/// what `name_str`, read in `scope` at `node`, means
fn definitions_for_name_in_scope<'db>(
    model: &SemanticModel<'db>,
    scope: FileScopeId,
    name_str: &str,
    node: AnyNodeRef<'_>,
    alias_resolution: ImportAliasResolution,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    let env = model.program_environment();

    // basedpython: inside a trailing lambda block whose callback declares a
    // receiver, the receiver outranks every binding outside the block, so it is
    // asked first — walking the scopes would otherwise land on the binding the
    // checker did *not* resolve the name to
    if let Some(receiver) = block_receiver_definitions(model, node, scope, name_str) {
        return receiver;
    }

    let scope = scope.to_scope_id(db, model.program_file());
    let definitions =
        definition_resolution::scoped_definitions_for_name(db, scope, name_str, alias_resolution);
    if !definitions.is_empty() {
        return definitions;
    }

    // If we didn't find any definitions in scopes, fallback to builtins
    let Some(builtins_scope) = implicit_builtins_symbol_scope(db, &env, name_str) else {
        // basedpython: a name with no import behind it is not always a builtin —
        // `Character` is `basedpython_extensions.Character` — so the implicit-name table is
        // asked before giving up
        return implicit_name_definitions(db, &env, model, node, name_str);
    };
    // Special cases for `float` and `complex` in type annotation positions.
    // We don't know whether we're in a type annotation position, so we'll just ask `Name`'s type,
    // which resolves to `int | float` or `int | float | complex` if `float` or `complex` is used in
    // a type annotation position and `float` or `complex` otherwise.
    //
    // https://typing.python.org/en/latest/spec/special-types.html#special-cases-for-float-and-complex
    //
    // Only numeric builtins need expression inference to distinguish annotations from runtime values.
    if matches!(name_str, "float" | "complex")
        && let Some(expr) = node.expr_name()
        && let Some(ty) = expr.inferred_type(model)
        && let Some(union) = ty.as_union()
        && matches!(
            (name_str, union.known(db)),
            ("float", Some(KnownUnion::Float)) | ("complex", Some(KnownUnion::Complex))
        )
    {
        return union
            .elements(db)
            .iter()
            // Use `rev` so that `complex` and `float` come first.
            // This is required for hover to pick up the docstring of `complex` and `float`
            // instead of `int` (hover only shows the docstring of the first definition).
            .rev()
            .filter_map(|ty| ty.as_nominal_instance())
            .filter_map(|instance| {
                let definition = instance.class_literal(db, &env).definition(db)?;
                Some(ResolvedDefinition::Definition(definition))
            })
            .collect();
    }

    let builtin_definitions =
        definition_resolution::definitions_for_builtin(db, builtins_scope, name_str);
    if !builtin_definitions.is_empty() {
        return builtin_definitions;
    }

    implicit_name_definitions(db, &env, model, node, name_str)
}

/// basedpython: what a bare name in a trailing lambda block that resolves
/// through the block's receiver navigates to.
///
/// `Some` for every name the receiver claims — including the ones it claims with
/// nothing to navigate to, so that the scope walk cannot answer with a binding
/// the checker did not resolve the name to. `self` is the receiver itself, which
/// no `def` or assignment in the source declares; an `extension` member is a
/// gap shared with the attribute form
fn block_receiver_definitions<'db>(
    model: &SemanticModel<'db>,
    node: AnyNodeRef<'_>,
    file_scope: FileScopeId,
    name_str: &str,
) -> Option<Vec<ResolvedDefinition<'db>>> {
    let db = model.db();
    let file = model.file();
    if !file.source_type(db).is_basedpython() {
        return None;
    }
    let resolved = receivers::implicit_receiver_name(
        db,
        &model.program_environment(),
        file,
        file_scope.to_scope_id(db, db.program_file(file)),
        name_str,
        node.expr_name(),
    )?;
    Some(match resolved {
        receivers::ImplicitReceiverName::Member(_) => {
            let receiver = receivers::block_receiver_type(
                db,
                file_scope.to_scope_id(db, db.program_file(file)),
            )?;
            definitions_for_member(model, receiver, name_str)
        }
        receivers::ImplicitReceiverName::Receiver(_)
        | receivers::ImplicitReceiverName::ExtensionMember { .. } => Vec::new(),
    })
}

/// basedpython: the definitions of the member a name with no import behind it
/// means.
///
/// `Mapping` is `typing.Mapping` and `Character` is `basedpython_extensions.Character`
/// without the file importing anything, so the member a click on one should land
/// on is in another module's scope entirely, not this file's.
fn implicit_name_definitions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: &SemanticModel<'db>,
    node: AnyNodeRef<'_>,
    name_str: &str,
) -> Vec<ResolvedDefinition<'db>> {
    if !model.file().source_type(db).is_basedpython() {
        return vec![];
    }
    // a keyword is not a reference to the member it means, so `dynamic` leads
    // nowhere even though it resolves to `typing.Any`
    let Some(implicit) = implicit_name(name_str).filter(|implicit| !implicit.is_keyword) else {
        return vec![];
    };

    // Some of these names only mean the member in one kind of position: a
    // value-position `Character` is an ordinary identifier, and a type-position
    // `ignorable_return_value` is one too. Either resolves to nothing, and a
    // click on one should lead nowhere. Rather than re-deriving the position
    // here, ask whether the name resolved at all — a name that didn't is
    // `Unknown`, which is never one of these members.
    let Some(expr) = node.expr_name() else {
        return vec![];
    };
    if implicit.position != ImplicitNamePosition::Anywhere
        && expr.inferred_type(model).is_none_or(|ty| ty.is_unknown())
    {
        return vec![];
    }

    let Some(scope) = implicit.resolving_module_scope(db, env) else {
        return vec![];
    };
    find_symbol_in_scope(db, scope, implicit.member)
        .into_iter()
        .flat_map(|def| {
            resolve_definition(
                db,
                env,
                def,
                Some(implicit.member),
                ImportAliasResolution::ResolveAliases,
            )
        })
        .collect()
}

/// Returns definitions for an attribute expression, inferring its receiver through the IDE model.
pub fn definitions_for_attribute<'db>(
    model: &SemanticModel<'db>,
    attribute: &ast::ExprAttribute,
) -> Vec<ResolvedDefinition<'db>> {
    // Determine the type of the LHS
    let Some(lhs_ty) = model.attribute_receiver_type(attribute) else {
        return vec![];
    };
    let resolved = definitions_for_member(model, lhs_ty, attribute.attr.as_str());
    if !resolved.is_empty() {
        return resolved;
    }
    definitions_for_fallback_attribute(model, attribute, lhs_ty)
}

/// basedpython: the declaration of the field django adds the member `attribute` reads off a model,
/// or an instance of one, for, where nothing declares the member itself: `author` for
/// `book.author_id`, the relation another model declares for a reverse accessor (see
/// `django::synthesized_member_declaration`)
///
/// the field is declared under another name, so this is where the member comes from rather than a
/// declaration of it, which renaming the member would rename too
pub fn definitions_for_django_synthesized_member<'db>(
    model: &SemanticModel<'db>,
    attribute: &ast::ExprAttribute,
) -> Option<Definition<'db>> {
    let db = model.db();
    let env = model.program_environment();
    let class = django_receiver_class(model, &attribute.value)?;
    django::synthesized_member_declaration(db, &env, class, attribute.attr.as_str())
}

/// basedpython: the declaration of the field whose name django spells the member `attribute`
/// reads off a model, or an instance of one, from, with the range of the field's name in the
/// member's: `author` for `book.author_id`, `color` for `shelf.get_color_display`. a rename of the
/// field respells it there
pub fn definitions_for_django_field_spelled_member<'db>(
    model: &SemanticModel<'db>,
    attribute: &ast::ExprAttribute,
) -> Option<(Definition<'db>, TextRange)> {
    let db = model.db();
    let env = model.program_environment();
    let class = django_receiver_class(model, &attribute.value)?;
    let (declaration, spelled) =
        django::field_spelled_member_declaration(db, &env, class, attribute.attr.as_str())?;
    let start = attribute.attr.start() + TextSize::try_from(spelled.start).ok()?;
    let end = attribute.attr.start() + TextSize::try_from(spelled.end).ok()?;
    Some((declaration, TextRange::new(start, end)))
}

/// basedpython: the declaration of the to-one relation whose attname `keyword` names in `call`, a
/// call of a model class: `author` for `Book(author_id=1)`
pub fn definitions_for_django_constructor_attname<'db>(
    model: &SemanticModel<'db>,
    call: &ast::ExprCall,
    keyword: &ast::Keyword,
) -> Option<Definition<'db>> {
    let db = model.db();
    let env = model.program_environment();
    let Type::ClassLiteral(ClassLiteral::Static(class)) = call.func.inferred_type(model)? else {
        return None;
    };
    django::attname_declaration(db, &env, class, keyword.arg.as_ref()?.as_str())
}

/// the class `receiver` is, or is an instance of
fn django_receiver_class<'db>(
    model: &SemanticModel<'db>,
    receiver: &ast::Expr,
) -> Option<StaticClassLiteral<'db>> {
    let db = model.db();
    let env = model.program_environment();
    match receiver.inferred_type(model)? {
        Type::ClassLiteral(ClassLiteral::Static(class)) => Some(class),
        receiver => receiver
            .erase_restriction(db)
            .nominal_class(db, &env)?
            .class_literal(db)
            .as_static(),
    }
}

/// basedpython: the declarations of an attribute that no *declared* member
/// answers for, inferring the receiver's scope through the IDE model — see
/// [`definition_resolution::fallback_attribute_definitions`], which is the order
/// inference itself takes
fn definitions_for_fallback_attribute<'db>(
    model: &SemanticModel<'db>,
    attribute: &ast::ExprAttribute,
    lhs_ty: Type<'db>,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    let Some(scope) = model.scope(ast::AnyNodeRef::from(attribute)) else {
        return Vec::new();
    };
    let access = definition_resolution::AttributeRead {
        file: model.file(),
        scope: scope.to_scope_id(db, model.program_file()),
        receiver: lhs_ty,
        receiver_expr: Some(&attribute.value),
    };
    definition_resolution::fallback_attribute_definitions(
        db,
        &model.program_environment(),
        &access,
        attribute.attr.as_str(),
    )
}

/// Returns all resolved definitions for the member `name_str` of `lhs_ty`, the
/// part of [`definitions_for_attribute`] that does not need the access to be
/// spelled as one. basedpython reads a member off a trailing lambda block's
/// receiver from a bare name, which has no attribute expression to ask about
fn definitions_for_member<'db>(
    model: &SemanticModel<'db>,
    lhs_ty: Type<'db>,
    name_str: &str,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    let mut resolved = definition_resolution::definitions_for_attribute(
        db,
        &model.program_environment(),
        lhs_ty,
        name_str,
    );

    // basedpython: a property accessor block is one declaration in the source
    // and several `def`s in the tree, and each of them carries the *same* name
    // range — the one the author wrote. Two entries pointing at one place are
    // never a choice worth offering, so an editor should not open a
    // disambiguation list to make it. Python's own getter/setter pair sit at
    // two different `def`s and are left as the two targets they are
    let mut seen = FxHashSet::default();
    resolved.retain(|definition| seen.insert(definition.focus_range(db)));
    resolved
}

/// basedpython: the fork's callers pass a [`SemanticModel`] rather than a db and environment.
fn definitions_for_attribute_in_class_hierarchy<'db>(
    class_literal: &ClassLiteral<'db>,
    model: &SemanticModel<'db>,
    attribute_name: &str,
) -> Vec<ResolvedDefinition<'db>> {
    definition_resolution::definitions_for_attribute_in_class_hierarchy(
        model.db(),
        &model.program_environment(),
        class_literal,
        attribute_name,
    )
}

/// basedpython: the declaration of the enum member a bare name resolves to
/// through context-sensitive resolution — the `Red` of `c: Color = Red`.
///
/// Nothing in the enclosing scope binds that name; it is reached through the
/// expected type, so an ordinary scope walk finds nothing to point at. Empty for
/// every name that resolves the ordinary way.
pub(crate) fn definitions_for_context_sensitive_name<'db>(
    model: &SemanticModel<'db>,
    name: &ast::ExprName,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    let env = model.program_environment();
    let Some(scope) = model.scope(ast::AnyNodeRef::from(name)) else {
        return Vec::new();
    };
    let Some(enum_class) = crate::types::context_sensitive::enum_class_for_unbound_name(
        db,
        &env,
        model.file(),
        scope.to_scope_id(db, model.program_file()),
        name.id.as_str(),
        || name.inferred_type(model),
    ) else {
        return Vec::new();
    };
    definitions_for_attribute_in_class_hierarchy(&enum_class, model, name.id.as_str())
}

/// basedpython: the declaration of the enum member a bare `case Red:` names.
///
/// The pattern looks like a capture and is one whenever the subject's type does
/// not declare the name, so the answer comes from the same resolution the
/// checker used rather than from the pattern's own binding
pub fn definitions_for_case_name<'db>(
    model: &SemanticModel<'db>,
    identifier: &ast::Identifier,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    let env = model.program_environment();
    let index = ty_python_core::semantic_index(db, model.program_file());
    let Some(case_name) = index.case_name(ty_python_core::node_key::NodeKey::from_node(identifier))
    else {
        return Vec::new();
    };
    let Some(member) = crate::types::context_sensitive::resolve_case_name(db, &env, case_name)
    else {
        return Vec::new();
    };
    definitions_for_attribute_in_class_hierarchy(&member.enum_class(), model, identifier.as_str())
}

/// basedpython: the declarations of the model field the leading name of a django
/// lookup expression names — `author` in `Book.objects.filter(author.name == "x")`
///
/// that name is a field path rather than a value, so nothing in the enclosing
/// scope binds it and the ordinary resolution has nothing to answer with. every
/// segment after it is a member access on the model the path traverses into, and
/// resolves the ordinary way already
///
/// empty unless `name` is the range of the leading name of an argument the lookup
/// classifier accepted: an argument it refuses keeps whatever it meant without
/// the DSL, and a field the model declares nowhere — `pk`, an `<fk>_id` attname —
/// has no declaration to navigate to
pub fn definitions_for_django_lookup_root<'db>(
    model: &SemanticModel<'db>,
    call: &ast::ExprCall,
    name: TextRange,
) -> Vec<ResolvedDefinition<'db>> {
    let env = &model.program_environment();
    let db = model.db();
    let file = model.file();
    if !file.source_type(db).is_basedpython() {
        return Vec::new();
    }
    let Some(callee) = call.func.inferred_type(model) else {
        return Vec::new();
    };
    let queried = django::lookup_call_models(db, env, callee);
    if queried.is_empty() {
        return Vec::new();
    }
    let Some(scope) = model.scope(AnyNodeRef::from(call)) else {
        return Vec::new();
    };
    let lookups = django::lookup_expressions(
        db,
        env,
        file,
        scope.to_scope_id(db, db.program_file(file)),
        &queried,
        &call.arguments,
    );
    let Some(root) = lookups
        .iter()
        .filter_map(|lookup| lookup.path.first()?.as_name_expr())
        .find(|root| root.range() == name)
    else {
        return Vec::new();
    };
    // the models a constrained type variable stands for may share the base declaring the field
    let mut definitions = Vec::new();
    for class in queried {
        for definition in definitions_for_attribute_in_class_hierarchy(
            &ClassLiteral::Static(class),
            model,
            root.id.as_str(),
        ) {
            if !definitions.contains(&definition) {
                definitions.push(definition);
            }
        }
    }
    definitions
}

/// A prepared implementation search.
///
/// Preparing the finder resolves the class roots and the implementations selected for those roots.
/// Candidate subclasses can then be scanned one file at a time.
pub struct ImplementationsFinder<'a> {
    /// Definitions selected directly for the goto target's roots:
    /// - Root class definitions for a class-family search
    /// - Definitions found through each root's MRO for a member-family search.
    initial_definitions: Vec<ResolvedDefinition<'a>>,

    /// Classes whose known subclasses should be scanned for additional implementations.
    roots: FxHashSet<ClassLiteral<'a>>,

    /// Whether scanning should return subclass definitions or same-named members on subclasses.
    kind: ImplementationsFinderKind<'a>,
}

enum ImplementationsFinderKind<'a> {
    ClassFamily,
    MemberFamily {
        name: &'a str,
        name_matcher: Box<NameMatcher<'a>>,
        accessor_role: Option<PropertyAccessorRole>,
    },
}

impl<'a> ImplementationsFinder<'a> {
    /// Creates a class-family finder from resolved class roots.
    fn for_class_roots(db: &'a dyn Db, roots: Vec<ClassLiteral<'a>>) -> Self {
        let mut initial_definitions = Vec::new();
        for root in &roots {
            if let Some(definition) = root.definition(db) {
                let resolved = ResolvedDefinition::Definition(definition);
                if !initial_definitions.contains(&resolved) {
                    initial_definitions.push(resolved);
                }
            }
        }

        Self {
            initial_definitions,
            roots: roots.into_iter().collect(),
            kind: ImplementationsFinderKind::ClassFamily,
        }
    }

    /// Creates a member-family finder for roots that resolve the member through their MRO.
    fn for_member_roots(
        db: &'a dyn Db,
        roots: Vec<ClassLiteral<'a>>,
        member_name: &'a str,
        accessor_role: Option<PropertyAccessorRole>,
    ) -> Option<Self> {
        let mut initial_definitions = Vec::new();
        let mut family_roots = FxHashSet::default();

        for root in roots {
            // Avoid scanning every known subclass when the member doesn't resolve on this root.
            let Some(root_definitions) =
                mro_member_definitions(db, root, member_name, accessor_role)
            else {
                continue;
            };

            for definition in root_definitions {
                if !initial_definitions.contains(&definition) {
                    initial_definitions.push(definition);
                }
            }

            family_roots.insert(root);
        }

        if family_roots.is_empty() {
            return None;
        }

        Some(Self {
            initial_definitions,
            roots: family_roots,
            kind: ImplementationsFinderKind::MemberFamily {
                name: member_name,
                name_matcher: Box::new(NameMatcher::new(member_name)),
                accessor_role,
            },
        })
    }

    /// Returns implementations contributed by classes defined in `file`.
    ///
    /// Returns `None` without loading an AST if the source text rules out implementations.
    /// Otherwise, returns the definitions, which may be empty.
    pub fn implementations_for_file<'scan>(
        &'scan self,
        db: &'scan dyn Db,
        file: ProgramFile<'scan>,
    ) -> Option<Vec<ResolvedDefinition<'scan>>> {
        let source = source_text(db, file.file(db));

        // Member implementations must mention the member name.
        if let ImplementationsFinderKind::MemberFamily { name_matcher, .. } = &self.kind
            && !name_matcher.may_match(&source)
        {
            return None;
        }

        // Both class and member searches look for implementations in class definitions.
        if !CLASS_MATCHER.may_match(&source) {
            return None;
        }

        let roots = &self.roots;
        Some(match &self.kind {
            ImplementationsFinderKind::ClassFamily => {
                class_implementations_for_file(db, file, roots)
            }
            ImplementationsFinderKind::MemberFamily {
                name,
                accessor_role,
                ..
            } => member_implementations_for_file(db, file, roots, name, *accessor_role),
        })
    }

    /// Returns the definitions selected directly for the finder's roots.
    pub fn into_initial_definitions(self) -> Vec<ResolvedDefinition<'a>> {
        self.initial_definitions
    }

    /// Creates an `ImplementationsFinder` for an attribute expression `x.y`.
    ///
    /// ```py
    /// def f(animal: Animal):
    ///     animal.sound
    ///            ^^^^^
    /// ```
    ///
    /// For a receiver of type `Animal`, this includes the member definition selected through
    /// `Animal`'s MRO plus same-named definitions on known subclasses such as `Dog` or `Cat`. For a
    /// receiver of type `Dog`, the root is `Dog`: inherited behavior resolves through `Dog`'s MRO,
    /// and sibling classes such as `Cat` are not included.
    ///
    /// Both `def`-style methods and attribute definitions are returned, whether the attribute is
    /// declared in the class body (`sound: str = ...`, `sound = ...`, or a bare `sound: str`) or
    /// assigned to `self` in a method body (`self.sound = ...`).
    pub fn for_attribute(
        model: &SemanticModel<'a>,
        attribute: &'a ast::ExprAttribute,
    ) -> Option<Self> {
        let db = model.db();
        let lhs_ty = model.attribute_receiver_type(attribute)?;
        let env = model.program_environment();
        let mut roots = Vec::new();
        let mut seen = FxHashSet::default();
        collect_implementation_root_classes(db, &env, lhs_ty, &mut seen, &mut roots);

        let accessor_role = match attribute.ctx {
            ast::ExprContext::Load => Some(PropertyAccessorRole::Getter),
            ast::ExprContext::Store => Some(PropertyAccessorRole::Setter),
            ast::ExprContext::Del => Some(PropertyAccessorRole::Deleter),
            ast::ExprContext::Invalid => None,
        };

        ImplementationsFinder::for_member_roots(db, roots, attribute.attr.as_str(), accessor_role)
    }

    /// Creates an `ImplementationsFinder` for a method declaration.
    ///
    /// ```py
    /// class Animal:
    ///     def speak(self): ...
    ///         ^^^^^
    ///
    /// class Dog(Animal):
    ///     def speak(self): ...
    /// ```
    ///
    /// The containing class is used as the root. The method's implementation, if present, is returned
    /// along with same-named methods defined on known transitive subclasses. This does not walk to
    /// parent classes: on `Dog.speak`, the root is `Dog`, so `Animal.speak` is not included.
    pub fn for_method(
        model: &SemanticModel<'a>,
        function: &'a ast::StmtFunctionDef,
    ) -> Option<Self> {
        let db = model.db();
        let env = model.program_environment();
        let function_definition = function.definition(model);
        if !is_reachable_implementation_definition(db, function_definition) {
            return None;
        }

        let containing_scope = function_definition.scope(db);
        let accessor_role = function
            .inferred_type(model)
            .and_then(Type::as_property_instance)
            .and_then(|property| property.accessor_role(db, function_definition));
        let class_node = containing_scope.node(db).as_class()?;
        let class_definition = semantic_index(db, containing_scope.program_file(db))
            .expect_single_definition(db, class_node);
        let class_ty = binding_type(db, class_definition);
        let root = extract_class_literal(db, &env, class_ty)?;

        ImplementationsFinder::for_member_roots(
            db,
            vec![root],
            function.name.as_str(),
            accessor_role,
        )
    }

    /// Creates an `ImplementationsFinder` for a class declaration.
    ///
    /// ```py
    /// class Animal:
    ///       ^^^^^^
    ///     pass
    ///
    /// class Dog(Animal): ...
    /// class Cat(Animal): ...
    /// ```
    ///
    /// The clicked class is the root and is returned first, followed by its known transitive
    /// subclasses such as `Dog` and `Cat`. This walks down the hierarchy only: clicking a subclass
    /// returns that class and its own subclasses, not its parents.
    pub fn for_class(model: &SemanticModel<'a>, class: &ast::StmtClassDef) -> Option<Self> {
        let db = model.db();
        let env = model.program_environment();
        let class_definition = class.definition(model);
        if !is_reachable_implementation_definition(db, class_definition) {
            return None;
        }
        let root = extract_class_literal(db, &env, binding_type(db, class_definition))?;

        Some(ImplementationsFinder::for_class_roots(db, vec![root]))
    }

    /// Creates an `ImplementationsFinder` for classes referred to by `resolved`, covering class
    /// references such as a base class, an annotation, or a constructor call.
    ///
    /// ```py
    /// class Animal: ...
    ///
    /// class Dog(Animal): ...
    ///           ^^^^^^
    /// ```
    ///
    /// The referenced class is the root and is returned first, followed by its known transitive
    /// subclasses, just like clicking the class declaration.
    ///
    /// The resolved definitions' binding types are used rather than the reference's inferred value
    /// type, because a class used as an annotation (`x: Animal`) infers as an instance of that class,
    /// which is indistinguishable from an actual instance variable. The resolved definition's type is
    /// a class object precisely when the reference refers to a class.
    ///
    /// Returns `None` when no binding refers to a class object or any binding refers to a non-class
    /// object (for example an instance variable or method), so callers can fall back to member
    /// handling.
    pub fn for_class_reference(
        db: &'a dyn Db,
        env: &ProgramEnvironment<'a>,
        resolved_definitions: &[ResolvedDefinition<'a>],
    ) -> Option<Self> {
        let mut roots = Vec::new();
        let mut seen = FxHashSet::default();

        for def in resolved_definitions {
            let ResolvedDefinition::Definition(definition) = def else {
                return None;
            };

            if !is_reachable_implementation_definition(db, *definition) {
                continue;
            }

            // Declaration-only definitions such as a bare `sound: str` annotation have no binding
            // type and cannot refer to a class object.
            if !def.category(db).is_binding() {
                continue;
            }

            // Only references that resolve to a class object (a base class, annotation, `Animal()`, or
            // a name bound to a class) are class implementation requests; instances resolve to their
            // own definitions, whose type is the instance rather than the class object.
            let ty = binding_type(db, *definition);

            let root = match ty {
                Type::ClassLiteral(_) | Type::SubclassOf(_) | Type::GenericAlias(_) => {
                    extract_class_literal(db, env, ty)
                }
                _ => None,
            };

            let root = root?;

            if seen.insert(root) {
                roots.push(root);
            }
        }

        if roots.is_empty() {
            return None;
        }

        Some(ImplementationsFinder::for_class_roots(db, roots))
    }
}

/// Finds subclasses of `roots` defined in `file`.
fn class_implementations_for_file<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    roots: &FxHashSet<ClassLiteral<'db>>,
) -> Vec<ResolvedDefinition<'db>> {
    let mut definitions = Vec::new();

    for &candidate in reachable_class_literals_in_file(db, file) {
        if roots.contains(&candidate) || !class_mro_intersects(db, candidate, roots) {
            continue;
        }
        if let Some(definition) = candidate.definition(db) {
            let resolved = ResolvedDefinition::Definition(definition);
            if !definitions.contains(&resolved) {
                definitions.push(resolved);
            }
        }
    }

    definitions
}

/// Returns the descriptor object type for an attribute expression `x.y`, without invoking the
/// descriptor protocol. This corresponds to `inspect.getattr_static(x, "y")` at the type level.
pub fn static_member_type_for_attribute<'db>(
    model: &SemanticModel<'db>,
    attribute: &ast::ExprAttribute,
) -> Option<Type<'db>> {
    let db = model.db();
    let lhs_ty = model.attribute_receiver_type(attribute)?;
    lhs_ty
        .static_member(db, &model.program_environment(), attribute.attr.as_str())
        .ignore_possibly_undefined()
}

/// Finds member implementations contributed by subclasses of `roots` defined in `file`.
fn member_implementations_for_file<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    roots: &FxHashSet<ClassLiteral<'db>>,
    member_name: &str,
    accessor_role: Option<PropertyAccessorRole>,
) -> Vec<ResolvedDefinition<'db>> {
    let mut definitions = Vec::new();

    for &candidate in reachable_class_literals_in_file(db, file) {
        // The implementations selected for the roots were collected during finder preparation.
        if roots.contains(&candidate) {
            continue;
        }

        if !class_mro_intersects(db, candidate, roots) {
            continue;
        }

        for definition in
            own_member_definitions(db, candidate, member_name, accessor_role).unwrap_or_default()
        {
            if !definitions.contains(&definition) {
                definitions.push(definition);
            }
        }
    }

    definitions
}

/// Returns whether any class in `class`'s MRO is one of `roots`.
fn class_mro_intersects<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
    roots: &FxHashSet<ClassLiteral<'db>>,
) -> bool {
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .any(|ancestor| roots.contains(&ancestor.class_literal(db)))
}

/// Finds the member definitions selected by normal Python MRO lookup for `class`.
///
/// This intentionally stops at the first class in the MRO that defines `member_name`; inherited
/// members should navigate to the definition that actually provides the behavior for the receiver.
/// The returned vector can be empty when the selected member has no implementation definition,
/// such as an overload-only method.
fn mro_member_definitions<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
    member_name: &str,
    accessor_role: Option<PropertyAccessorRole>,
) -> Option<Vec<ResolvedDefinition<'db>>> {
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find_map(|class| {
            own_member_definitions(db, class.class_literal(db), member_name, accessor_role)
        })
}

/// Returns member definitions for `member_name` that are declared directly in `class`.
///
/// ```py
/// class Animal:
///     def speak(self): ...
///
/// class Dog(Animal):
///     pass
///
/// class Cat(Animal):
///     def speak(self): ...
/// ```
///
/// For member `speak`, this returns nothing for `Dog` because it only inherits the member, but it
/// returns `Cat.speak` for `Cat` because it is defined directly in `Cat`.
///
/// A class-body definition (method or attribute) takes priority and determines this class's
/// contribution when present, mirroring the goto-definition lookup in
/// [`definition_resolution::definitions_for_attribute`]. Otherwise, instance attributes assigned in the
/// class's own method bodies (`self.member = ...`) are used.
///
/// Subclasses that only inherit the member do not add a new implementation target. The inherited
/// definition is already represented by the ancestor that defines it; this only finds subclasses
/// that define a new method body or attribute.
///
/// Returns `None` if `class` has no reachable user-visible definitions for `member_name`. Returns
/// `Some` with an empty vector if the class defines the symbol but none of its reachable definitions
/// produce a navigable implementation matching `accessor_role`.
fn own_member_definitions<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
    member_name: &str,
    accessor_role: Option<PropertyAccessorRole>,
) -> Option<Vec<ResolvedDefinition<'db>>> {
    let class = class.as_static()?;
    let class_scope = class.body_scope(db);

    let class_place_table = ty_python_core::place_table(db, class_scope);
    if let Some(place_id) = class_place_table.symbol_id(member_name) {
        let use_def = use_def_map(db, class_scope);
        let definitions = reachable_implementation_definitions(
            db,
            use_def
                .reachable_symbol_declarations(place_id)
                .filter_map(|declaration| declaration.declaration.definition())
                .chain(
                    use_def
                        .reachable_symbol_bindings(place_id)
                        .filter_map(|binding| binding.binding.definition()),
                ),
        );
        if !definitions.is_empty() {
            return Some(
                definitions
                    .into_iter()
                    .filter(|definition| {
                        property_accessor_role_matches(db, *definition, accessor_role)
                    })
                    .filter_map(|definition| member_implementation_definition(db, definition))
                    .collect(),
            );
        }
    }

    let file = class_scope.program_file(db);
    let index = semantic_index(db, file);
    let mut instance_definitions = Vec::new();
    for function_scope_id in attribute_scopes(db, class_scope) {
        let Some(place_id) = index
            .place_table(function_scope_id)
            .member_id_by_instance_attribute_name(member_name)
        else {
            continue;
        };
        let use_def = index.use_def_map(db, function_scope_id);
        instance_definitions.extend(
            use_def
                .reachable_member_declarations(place_id)
                .filter_map(|declaration| declaration.declaration.definition())
                .chain(
                    use_def
                        .reachable_member_bindings(place_id)
                        .filter_map(|binding| binding.binding.definition()),
                ),
        );
    }

    let instance_definitions = reachable_implementation_definitions(db, instance_definitions);
    if instance_definitions.is_empty() {
        return None;
    }
    Some(
        instance_definitions
            .into_iter()
            .filter_map(|definition| member_implementation_definition(db, definition))
            .collect(),
    )
}

/// Returns whether `definition` is either not a property accessor or has the requested role.
fn property_accessor_role_matches<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    requested_role: Option<PropertyAccessorRole>,
) -> bool {
    if !matches!(definition.kind(db), DefinitionKind::Function(_)) {
        return true;
    }

    requested_role.is_none_or(|requested_role| {
        binding_type(db, definition)
            .as_property_instance()
            .and_then(|property| property.accessor_role(db, definition))
            .is_none_or(|definition_role| definition_role == requested_role)
    })
}

/// Normalize a member definition to the implementation target that should be navigated to.
fn member_implementation_definition<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<ResolvedDefinition<'db>> {
    match definition.kind(db) {
        // `def` statements collapse overload declarations to their concrete implementation below.
        DefinitionKind::Function(_) => {}
        // Attribute definitions (`sound: str = ...`, `sound = ...`, a bare `sound: str`
        // declaration, or `self.sound = ...`) are implementation targets as-is.
        DefinitionKind::Assignment(_) | DefinitionKind::AnnotatedAssignment(_) => {
            return Some(ResolvedDefinition::Definition(definition));
        }
        // Other kinds (imports, comprehension targets, ...) can stop MRO lookup, but should not
        // themselves become implementation targets.
        _ => return None,
    }

    // Use the inferred function type to collapse overload declarations to their concrete
    // implementation. If inference cannot produce a function literal, keep the original `def` as a
    // conservative fallback.
    //
    // this is the function the `def` defines, before any decorator. the name's binding type is
    // what the decorators return, which for
    //
    // ```py
    // def logged(func):
    //     def wrapper(*args, **kwargs): ...
    //     return wrapper
    //
    // class Circle(Shape):
    //     @logged
    //     def area(self) -> float: ...
    // ```
    //
    // is `wrapper`, a function defined somewhere else entirely
    let Some(function) = infer_definition_types(db, definition).function_type(definition) else {
        return Some(ResolvedDefinition::Definition(definition));
    };

    let (_, implementation) = function.overloads_and_implementation(db);
    if implementation.is_some() {
        return Some(ResolvedDefinition::Definition(function.last_definition(db)));
    }

    // Stub overload declarations can still map to a real source implementation later.
    if definition.file(db).is_stub(db) {
        return Some(ResolvedDefinition::Definition(definition));
    }

    // Non-stub overload-only groups have no runtime implementation to navigate to.
    None
}

/// Normalizes a receiver type into the class roots used for implementation lookup.
fn collect_implementation_root_classes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    seen: &mut FxHashSet<ClassLiteral<'db>>,
    roots: &mut Vec<ClassLiteral<'db>>,
) {
    match ty.resolve_type_alias(db) {
        Type::Union(union) => {
            // `pet: Dog | Cat` can dispatch through either `Dog` or `Cat`.
            for element in union.elements(db) {
                collect_implementation_root_classes(db, env, *element, seen, roots);
            }
        }
        Type::Intersection(intersection) => {
            // Finite intersections can stand for alternatives like `Dog` or `Cat`.
            if let Some(alternatives) = intersection.finite_alternatives(db, env) {
                for alternative in alternatives {
                    collect_implementation_root_classes(db, env, alternative, seen, roots);
                }
            }
        }
        Type::TypeVar(typevar) => match typevar.typevar(db).bound_or_constraints(db, env) {
            // `T: Animal` can dispatch through the `Animal` bound.
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                collect_implementation_root_classes(db, env, bound, seen, roots);
            }
            // `T: (Dog, Cat)` can dispatch through either constraint.
            Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                collect_implementation_root_classes(
                    db,
                    env,
                    constraints.as_type(db, env),
                    seen,
                    roots,
                );
            }
            None => {}
        },
        Type::SubclassOf(subclass_of) if subclass_of.is_type_var() => {
            // Both `type[T]` and the implicit `cls` parameter of a classmethod are represented as
            // `SubclassOf(TypeVar)`. Normalize them through the existing TypeVar handling above.
            collect_implementation_root_classes(
                db,
                env,
                subclass_of.to_instance(db, env),
                seen,
                roots,
            );
        }
        ty => {
            // `dog: Dog` maps directly to the `Dog` class root.
            let root = match ty {
                Type::ClassLiteral(_) | Type::GenericAlias(_) | Type::SubclassOf(_) => {
                    extract_class_literal(db, env, ty)
                }
                Type::NominalInstance(_)
                | Type::ProtocolInstance(_)
                | Type::KnownInstance(_)
                | Type::LiteralValue(_)
                | Type::TypedDict(_)
                | Type::NewTypeInstance(_) => extract_class_literal(db, env, ty)
                    .or_else(|| extract_class_literal(db, env, ty.to_meta_type(db, env))),
                _ => None,
            };

            if let Some(root) = root
                && seen.insert(root)
            {
                roots.push(root);
            }
        }
    }
}

fn reachable_implementation_definitions<'db>(
    db: &'db dyn Db,
    definitions: impl IntoIterator<Item = Definition<'db>>,
) -> FxIndexSet<Definition<'db>> {
    definitions
        .into_iter()
        .filter(|definition| definition.kind(db).is_user_visible())
        .filter(|definition| is_reachable_implementation_definition(db, *definition))
        .collect()
}

fn is_reachable_implementation_definition<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> bool {
    let file = definition.program_file(db);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    is_range_reachable(
        db,
        semantic_index(db, file),
        definition.file_scope(db),
        definition.full_range(db, &parsed).range(),
    )
}

pub struct TypedDictKeyHover<'db> {
    pub owner: String,
    pub key: String,
    pub declared_ty: Type<'db>,
    pub docstring: Option<String>,
}

pub fn typed_dict_key_definition<'db>(
    model: &SemanticModel<'db>,
    subscript: &ast::ExprSubscript,
    key: &str,
) -> Option<ResolvedDefinition<'db>> {
    let value_ty = subscript.value.inferred_type(model)?;
    let typed_dict = value_ty.as_typed_dict()?;
    let field = typed_dict.items(model.db()).get(key)?;
    let definition = field.first_declaration()?;
    Some(ResolvedDefinition::Definition(definition))
}

pub fn typed_dict_key_hover<'db>(
    model: &SemanticModel<'db>,
    subscript: &ast::ExprSubscript,
) -> Option<TypedDictKeyHover<'db>> {
    let db = model.db();
    let key = subscript
        .slice
        .as_string_literal_expr()
        .map(|literal| literal.value.to_str())?;
    let value_ty = subscript.value.inferred_type(model)?;
    let typed_dict = value_ty.as_typed_dict()?;
    let owner = value_ty
        .display(db, &model.program_environment())
        .to_string();
    let field = typed_dict.items(model.db()).get(key)?;
    let docstring = field
        .first_declaration()
        .and_then(|declaration| declaration.docstring(model.db()));

    Some(TypedDictKeyHover {
        owner,
        key: key.to_string(),
        declared_ty: field.declared_ty,
        docstring,
    })
}

/// Returns definitions for a keyword argument in a call expression.
/// This resolves the keyword argument to the corresponding parameter(s) in the callable's signature(s).
pub fn definitions_for_keyword_argument<'db>(
    model: &SemanticModel<'db>,
    keyword: &ast::Keyword,
    call_expr: &ast::ExprCall,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    let Some(func_type) = call_expr.func.inferred_type(model) else {
        return Vec::new();
    };

    let Some(keyword_name) = keyword.arg.as_ref() else {
        return Vec::new();
    };
    let keyword_name_str = keyword_name.as_str();

    let mut resolved_definitions = Vec::new();
    let env = &model.program_environment();

    if let Some(callables) = func_type.try_upcast_to_callable(db, env) {
        // For each signature, find the parameter with the matching name
        for signature in callables.signatures(db) {
            if let Some((_param_index, param)) =
                signature.parameters().keyword_by_name(keyword_name_str)
                && let Some(definition) = param.definition()
            {
                resolved_definitions.push(ResolvedDefinition::Definition(definition));
            }
        }
    }

    resolved_definitions
}

/// basedpython: the type parameter a keyword field of a subscript binds to, `Foo` in
/// `A[Foo=int]`. `named` is the field, an element of `subscript`'s slice. `None` when the subscript
/// specializes no generic, when the name binds no type parameter, and in a `.py` file, which has no
/// keyword fields
pub fn type_argument_keyword_parameter<'db>(
    model: &SemanticModel<'db>,
    subscript: &ast::ExprSubscript,
    named: &ast::ExprNamed,
) -> Option<BoundTypeVarInstance<'db>> {
    let db = model.db();
    if !model.file().source_type(db).is_basedpython() {
        return None;
    }
    let type_arguments = model.subscript_type_arguments(subscript)?;
    let index = type_arguments.arguments.iter().position(
        |argument| matches!(argument, ast::Expr::Named(field) if std::ptr::eq(field, named)),
    )?;
    let parameter = type_arguments
        .binding
        .argument_parameters
        .get(index)
        .copied()
        .flatten()?;
    // the fields of a keyword-variadic pack are its own, rather than names of type parameters
    let typevar = type_arguments.context.variables(db).nth(parameter)?;
    (!typevar.is_keyword_variadic(db)).then_some(typevar)
}

/// basedpython: the declaration of the type parameter a keyword field of a subscript binds to,
/// see [`type_argument_keyword_parameter`]
pub fn definitions_for_type_argument_keyword<'db>(
    model: &SemanticModel<'db>,
    subscript: &ast::ExprSubscript,
    named: &ast::ExprNamed,
) -> Vec<ResolvedDefinition<'db>> {
    type_argument_keyword_parameter(model, subscript, named)
        .and_then(|typevar| typevar.typevar(model.db()).definition(model.db()))
        .map(ResolvedDefinition::Definition)
        .into_iter()
        .collect()
}

/// basedpython: the type parameter list of the generic a subscript specializes, as signature help
/// shows it, `A[Foo: int, /, Bar = str]`
#[derive(Debug, Clone)]
pub struct SubscriptSignatureDetails<'db> {
    /// the generic's name followed by its type parameter list
    pub label: String,
    /// the type parameters, in declaration order. a parameter's `ty` is the type parameter itself
    pub parameters: Vec<CallSignatureParameter<'db>>,
    /// the declaration of the generic, which documents it
    pub definition: Option<Definition<'db>>,
    /// the index of the type parameter each type argument binds to, in source order
    pub argument_to_parameter_mapping: Vec<Option<usize>>,
    /// the type parameter a positional type argument written after the last one would bind to
    pub next_positional_parameter: Option<usize>,
}

/// basedpython: the type parameter list `subscript` binds its type arguments to, with the
/// parameter each binds to. `None` when `subscript` specializes no generic
pub fn subscript_signature_details<'db>(
    model: &SemanticModel<'db>,
    subscript: &ast::ExprSubscript,
) -> Option<SubscriptSignatureDetails<'db>> {
    let db = model.db();
    let env = model.program_environment();
    let type_arguments = model.subscript_type_arguments(subscript)?;
    let (name, definition) = match type_arguments.generic {
        SubscriptedGeneric::Class(class) => (class.name(db).as_str(), class.definition(db)),
        SubscriptedGeneric::TypeAlias(alias) => (alias.name(db), Some(alias.definition(db))),
        SubscriptedGeneric::Function(function) => {
            (function.name(db).as_str(), Some(function.definition(db)))
        }
        SubscriptedGeneric::Method(method) => {
            let function = method.function(db)?;
            (function.name(db).as_str(), Some(function.definition(db)))
        }
    };

    let context = type_arguments.context;
    let mut label = format!("{name}[");
    let mut parameters = Vec::new();
    for (index, typevar) in context.variables(db).enumerate() {
        let given = context.type_param_kind(db, index);
        if index > 0 {
            label.push_str(", ");
        }
        // the `*` opens the keyword-only parameters, and the `/` closes the positional-only ones
        if given == ast::TypeParamKind::KeywordOnly
            && (index == 0 || context.type_param_kind(db, index - 1) != given)
        {
            label.push_str("*, ");
        }
        let parameter_label = type_parameter_label(db, &env, typevar);
        label.push_str(&parameter_label);
        if given == ast::TypeParamKind::PositionalOnly
            && context.type_param_kind(db, index + 1) != given
        {
            label.push_str(", /");
        }
        parameters.push(CallSignatureParameter {
            definition: typevar.typevar(db).definition(db),
            label: parameter_label,
            name: typevar.name(db).to_string(),
            ty: Type::TypeVar(typevar),
            is_positional_only: given == ast::TypeParamKind::PositionalOnly,
            is_variadic: typevar.is_typevartuple(db),
            is_keyword_variadic: typevar.is_keyword_variadic(db),
        });
    }
    label.push(']');

    let next_positional_parameter =
        next_positional_parameter(&type_arguments.parameters, type_arguments.arguments);

    Some(SubscriptSignatureDetails {
        label,
        parameters,
        definition,
        argument_to_parameter_mapping: type_arguments.binding.argument_parameters,
        next_positional_parameter,
    })
}

/// basedpython: a type parameter as its declaration writes it: `*` or `**` for a pack, its bound,
/// bound range or constraints, and its default
fn type_parameter_label<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    typevar: BoundTypeVarInstance<'db>,
) -> String {
    let instance = typevar.typevar(db);
    if displays_as_bounded_paramspec(db, instance) {
        let mut label = format!("{}: {TOP_PARAMETERS_FORM}", typevar.name(db));
        if let Some(default) = typevar.default_type(db) {
            // writing to a `String` cannot fail
            let _ = write!(label, " = {}", default.display(db, env));
        }
        return label;
    }
    let stars = if typevar.is_typevartuple(db) {
        "*"
    } else if typevar.is_paramspec(db) || typevar.is_keyword_variadic(db) {
        "**"
    } else {
        ""
    };
    let mut label = format!("{stars}{}", typevar.name(db));
    // writing to a `String` cannot fail
    let _ = match instance.bound_or_constraints(db, env) {
        Some(TypeVarBoundOrConstraints::UpperBound(upper)) => match instance.lower_bound(db) {
            Some(lower) => write!(
                label,
                ": {}..{}",
                lower.display(db, env),
                upper.display(db, env)
            ),
            None => write!(label, ": {}", upper.display(db, env)),
        },
        Some(TypeVarBoundOrConstraints::Constraints(constraints)) => write!(
            label,
            ": ({})",
            constraints
                .elements(db)
                .iter()
                .map(|constraint| constraint.display(db, env))
                .format(", ")
        ),
        None => match instance.pack_bound(db, env) {
            // a bound written starred bounds the pack as a whole, `*Ts: *(int, str)`, and one
            // written plain each of its members, `*Ts: int`
            Some(bound) if instance.has_whole_pack_bound(db) => {
                write!(label, ": {stars}{}", bound.display(db, env))
            }
            Some(bound) => write!(label, ": {}", bound.display(db, env)),
            None => Ok(()),
        },
    };
    if let Some(default) = typevar.default_type(db) {
        // a `*Ts` defaults to the members of a tuple, `*Ts = *(int, str)`
        let unpack = if typevar.is_typevartuple(db) { "*" } else { "" };
        let _ = write!(label, " = {unpack}{}", default.display(db, env));
    }
    label
}

/// Find the definitions for a symbol imported via `from x import y as z` statement.
/// This function handles the case where the cursor is on the original symbol name `y`.
/// Returns the same definitions as would be found for the alias `z`.
/// The `alias_resolution` parameter controls whether symbols imported with local import
/// aliases (like "x" in "from a import b as x") are resolved to their targets or kept
/// as aliases.
pub fn definitions_for_imported_symbol<'db>(
    model: &SemanticModel<'db>,
    import_node: &ast::StmtImportFrom,
    symbol_name: &str,
    alias_resolution: ImportAliasResolution,
) -> Vec<ResolvedDefinition<'db>> {
    let mut visited = FxHashSet::default();
    let env = model.program_environment();
    definition_resolution::resolve_from_import_definitions(
        model.db(),
        &env,
        ImportingFile::File(model.file(), env.resolver_environment(model.db())),
        import_node,
        symbol_name,
        &mut visited,
        alias_resolution,
    )
}

/// Return the definitions of a function declaration, newest first. Walking back
/// through preceding overloads lets reference searches stop at a known prefix.
pub fn function_definitions_rev<'db>(
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
) -> impl Iterator<Item = Definition<'db>> + 'db {
    let db = model.db();
    if let Some(function_type) = function
        .inferred_type(model)
        .and_then(Type::as_function_literal)
    {
        Either::Left(function_type.literal(db).declarations_rev(db))
    } else {
        Either::Right(std::iter::once(function.definition(model)))
    }
}

/// Details about a callable signature for IDE support.
#[derive(Debug, Clone)]
pub struct CallSignatureDetails<'db> {
    /// The signature itself
    pub signature: Signature<'db>,

    /// The display label for this signature (e.g., "(param1: str, param2: int) -> str")
    pub label: String,

    /// The displayed parameters for this signature, in left-to-right order.
    pub parameters: Vec<CallSignatureParameter<'db>>,

    /// The definition where this callable was originally defined (useful for
    /// extracting docstrings).
    pub definition: Option<Definition<'db>>,

    /// Mapping from argument indices to parameter indices. This helps
    /// determine which parameter corresponds to which argument position.
    pub argument_to_parameter_mapping: Vec<MatchedArgument<'db>>,

    /// Mapping from argument indices to displayed parameter indices. This accounts for
    /// displayed signatures that synthesize parameters, like bare `ParamSpec` signatures.
    pub argument_to_displayed_parameter_mapping: Vec<Option<usize>>,

    /// The type arguments inferred for the callee's own generic context, as the
    /// type parameter each fills paired with the type it was solved to, in
    /// declaration order. Empty when the callee is not generic.
    pub type_arguments: Vec<(Name, Type<'db>)>,
}

/// A single displayed parameter in a callable signature for IDE support.
#[derive(Debug, Clone)]
pub struct CallSignatureParameter<'db> {
    /// The parameter's source definition, such as the field that supplies a constructor parameter.
    pub definition: Option<Definition<'db>>,

    /// The rendered label of the parameter as shown in the signature.
    pub label: String,

    /// The rendered name of the parameter, used for downstream IDE features.
    pub name: String,

    /// Annotated type of the parameter after applying any inferred specialization.
    pub ty: Type<'db>,

    /// True if the parameter is positional-only.
    pub is_positional_only: bool,

    /// True if the parameter can absorb arbitrarily many positional arguments.
    pub is_variadic: bool,

    /// True if the parameter can absorb arbitrarily many keyword arguments.
    pub is_keyword_variadic: bool,
}

impl<'db> CallSignatureDetails<'db> {
    fn from_binding(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        binding: &Binding<'db>,
    ) -> Self {
        let argument_to_parameter_mapping = binding.argument_matches().to_vec();
        let specialization = binding.merged_specialization(db, env);
        let signature = binding.signature.clone();
        let display_details = signature.display(db, env).to_string_parts();
        let (parameters, parameter_to_displayed_parameter_mapping) =
            displayed_parameters_for_signature(db, &signature, &display_details, specialization);
        let argument_to_displayed_parameter_mapping = argument_to_parameter_mapping
            .iter()
            .map(|mapping| {
                mapping.parameters.iter().find_map(|parameter| {
                    parameter_to_displayed_parameter_mapping
                        .get(parameter.index)
                        .copied()
                        .flatten()
                })
            })
            .collect();

        // only the callee's *own* type parameters are spellable at the call
        // site; a method's specialization also carries its class's typevars,
        // which the receiver already fixed, and basedpython's `some` holes were
        // never written as parameters at all
        let type_arguments = specialization
            .filter(|_| signature.generic_context.is_some())
            .map(|specialization| {
                specialization
                    .generic_context(db)
                    .variables(db)
                    .zip(specialization.types(db).iter().copied())
                    .filter(|(variable, _)| !variable.typevar(db).is_some_hole(db))
                    .map(|(variable, ty)| (variable.name(db).clone(), ty))
                    .collect()
            })
            .unwrap_or_default();

        CallSignatureDetails {
            definition: signature.definition(),
            signature,
            label: display_details.label,
            parameters,
            argument_to_parameter_mapping,
            argument_to_displayed_parameter_mapping,
            type_arguments,
        }
    }
}

/// Build the parameter list shown for a rendered signature.
///
/// Returns both the displayed parameters and a mapping from each parameter in
/// `signature` to its displayed parameter index, if any. This accounts for
/// rendered signatures that synthesize or omit parameters, such as bare
/// `ParamSpec` signatures, and applies any inferred specialization to the
/// displayed parameter types.
fn displayed_parameters_for_signature<'db>(
    db: &'db dyn Db,
    signature: &Signature<'db>,
    display_details: &crate::types::display::SignatureDisplayDetails,
    specialization: Option<crate::types::generics::Specialization<'db>>,
) -> (Vec<CallSignatureParameter<'db>>, Vec<Option<usize>>) {
    // Apply any inferred specialization to displayed parameter types so
    // call-site substitutions are reflected in the rendered signature. For
    // example, if `_KT` was inferred as `str`, display `str` instead of `_KT`.
    let apply_specialization =
        |ty: Type<'db>| specialization.map_or(ty, |spec| ty.apply_specialization(db, spec));
    let parameters = signature.parameters();

    match parameters.kind() {
        ParametersKind::Standard
        | ParametersKind::Gradual
        | ParametersKind::Concatenate(_)
        | ParametersKind::ParamSpecWithSuffix(_) => {
            let mut displayed_parameters = Vec::new();
            let mut parameter_to_displayed_parameter_mapping = vec![None; parameters.len()];

            // basedpython: a pack after a prefix can be displayed as one `**P`, and any pack with
            // keyword-only parameters added after it is, so its `*args` and `**kwargs` both map
            // to that one displayed parameter. the added parameters are displayed between the
            // two, where they are in the list
            let pack_tail = match parameters.kind() {
                ParametersKind::Concatenate(ConcatenateTail::ParamSpec(typevar))
                    if displays_pack_after_prefix(db, typevar) =>
                {
                    parameters
                        .as_paramspec_with_prefix()
                        .map(|(prefix, _)| (prefix.len(), typevar))
                }
                ParametersKind::ParamSpecWithSuffix(typevar) => parameters
                    .as_paramspec_with_suffix()
                    .map(|(prefix, _, _)| (prefix.len(), typevar)),
                _ => None,
            };
            let mut displayed_pack = None;

            for (parameter_index, parameter) in parameters.iter().enumerate() {
                if let Some((prefix_len, typevar)) = pack_tail
                    && (parameter_index == prefix_len
                        || (parameter_index > prefix_len
                            && (parameter.is_variadic() || parameter.is_keyword_variadic())))
                {
                    if parameter_index == prefix_len
                        && let Some(range) = display_details.parameter_ranges.get(prefix_len)
                        && let Some(name) = display_details.parameter_names.get(prefix_len)
                        && let Some(label) = display_details.label.get(range.to_std_range())
                    {
                        displayed_pack = Some(displayed_parameters.len());
                        displayed_parameters.push(CallSignatureParameter {
                            definition: None,
                            label: label.to_string(),
                            name: name.clone(),
                            ty: Type::TypeVar(typevar),
                            is_positional_only: false,
                            is_variadic: true,
                            is_keyword_variadic: true,
                        });
                    }
                    parameter_to_displayed_parameter_mapping[parameter_index] = displayed_pack;
                    continue;
                }
                let Some(range) = display_details
                    .parameter_ranges
                    .get(parameter_index)
                    .copied()
                else {
                    continue;
                };
                let Some(name) = display_details
                    .parameter_names
                    .get(parameter_index)
                    .cloned()
                else {
                    continue;
                };
                let Some(label) = display_details
                    .label
                    .get(range.to_std_range())
                    .map(ToString::to_string)
                else {
                    continue;
                };

                parameter_to_displayed_parameter_mapping[parameter_index] =
                    Some(displayed_parameters.len());
                displayed_parameters.push(CallSignatureParameter {
                    definition: parameter.definition(),
                    label,
                    name,
                    ty: apply_specialization(parameter.annotated_type()),
                    is_positional_only: parameter.is_positional_only(),
                    is_variadic: parameter.is_variadic(),
                    is_keyword_variadic: parameter.is_keyword_variadic(),
                });
            }

            (
                displayed_parameters,
                parameter_to_displayed_parameter_mapping,
            )
        }
        ParametersKind::ParamSpec(typevar) => {
            let parameter_name = format!("**{}", typevar.name(db));
            let label = display_details
                .parameter_ranges
                .first()
                .and_then(|range| {
                    display_details
                        .label
                        .get(range.to_std_range())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| parameter_name.clone());
            let name = display_details
                .parameter_names
                .first()
                .cloned()
                .unwrap_or(parameter_name);

            (
                vec![CallSignatureParameter {
                    definition: None,
                    label,
                    name,
                    ty: Type::TypeVar(typevar),
                    is_positional_only: false,
                    is_variadic: true,
                    is_keyword_variadic: true,
                }],
                vec![Some(0); parameters.len()],
            )
        }
        ParametersKind::Top => (Vec::new(), vec![None; parameters.len()]),
    }
}

/// whether `ty` is called with no arguments at all: it is callable, and none of the ways it can be
/// called has a parameter left once a bound method's receiver is bound
///
/// `Cart().total` with `def total(self) -> int` is, so a completion that writes the call can put
/// the caret after `()` rather than inside it. a function with only optional parameters is not:
/// what goes between the parentheses is still up to the caller
pub fn takes_no_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    ty.try_upcast_to_callable(db, env).is_some_and(|callables| {
        callables.into_iter().all(|callable| {
            callable
                .signatures(db)
                .iter()
                .all(|signature| signature.parameters().len() == 0)
        })
    })
}

fn call_signature_type<'db>(model: &SemanticModel<'db>, call: &ast::ExprCall) -> Option<Type<'db>> {
    let db = model.db();
    let env = &model.program_environment();
    // a call is a link of the optional chain its callee is one of (`a?.m` in `a?.m(1)`), and calls
    // the callee that is present
    let callables = model
        .chain_receiver_type(&call.func)?
        .try_upcast_to_callable(db, env)?;
    Some(callables.to_type(db, env))
}

/// Definitions of the signatures used by signature help, in the same order.
pub fn definitions_for_callable<'db>(
    model: &SemanticModel<'db>,
    call: &ast::ExprCall,
) -> Vec<ResolvedDefinition<'db>> {
    let db = model.db();
    let Some(ty) = call_signature_type(model, call) else {
        return Vec::new();
    };
    // Use the simplified union, as signature help does. Matching arguments specializes
    // signatures but retains every overload, even those that don't match the call.
    let types = match ty {
        Type::Union(union) => union.elements(db),
        _ => std::slice::from_ref(&ty),
    };
    types
        .iter()
        .filter_map(|ty| ty.as_callable())
        .flat_map(|callable| callable.signatures(db))
        .filter_map(Signature::definition)
        .map(ResolvedDefinition::Definition)
        .collect()
}

/// Extract signature details from a function call expression.
/// This function analyzes the callable being invoked and returns zero or more
/// `CallSignatureDetails` objects, each representing one possible signature
/// (in case of overloads or union types).
pub fn call_signature_details<'db>(
    model: &SemanticModel<'db>,
    call_expr: &ast::ExprCall,
) -> Vec<CallSignatureDetails<'db>> {
    let db = model.db();
    let env = &model.program_environment();
    if let Some(callable_type) = call_signature_type(model, call_expr) {
        // Use from_arguments_typed so that check_types can infer TypeVar
        // specializations from the actual argument types at this call site.
        let call_arguments =
            CallArguments::from_arguments_typed(model.file(), &call_expr.arguments, |expression| {
                expression.inferred_type(model)
            });
        let mut bindings =
            callable_type
                .bindings(db, env)
                .match_parameters(db, env, &call_arguments);

        // Run type checking to resolve TypeVar bindings from argument types.
        // For example, calling `dict[str, int].get("a")` resolves the `_KT`
        // TypeVar to `str`. Even calls with type errors provide signature details.
        let constraints = ConstraintSetBuilder::new();
        bindings.check_types_impl(
            db,
            env,
            &constraints,
            &call_arguments,
            TypeContext::default(),
            &[],
            CheckTypesMode::SignatureDetails,
        );

        // Extract signature details from all callable bindings
        bindings
            .iter_flat()
            .flatten()
            .map(|binding| CallSignatureDetails::from_binding(db, env, binding))
            .collect()
    } else {
        // Type is not callable, return empty signatures
        vec![]
    }
}

/// Resolve overloads for a callable type using call arguments,
/// returning the single matching signature if exactly one matches.
fn resolve_single_overload<'db>(
    model: &SemanticModel<'db>,
    callable_type: Type<'db>,
    call_expr: &ast::ExprCall,
) -> Option<Signature<'db>> {
    let db = model.db();
    let env = &model.program_environment();
    let bindings = callable_type.bindings(db, env);

    let args =
        CallArguments::from_arguments_typed(model.file(), &call_expr.arguments, |expression| {
            expression.inferred_type(model)
        });

    let constraints = ConstraintSetBuilder::new();
    let mut resolved: Vec<_> = bindings
        .match_parameters(db, env, &args)
        .check_types(db, env, &constraints, &args, TypeContext::default(), &[])
        .iter()
        .flat_map(Bindings::iter_flat)
        .flat_map(|binding| {
            binding
                .matching_overloads()
                .map(|(_, overload)| overload.signature.clone())
        })
        .collect();

    if resolved.len() != 1 {
        return None;
    }

    resolved.pop()
}

/// Whether a call argument is interpreted as a value expression or a type expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallArgumentForm {
    Unknown,
    Value,
    Type,
}

/// Fully binds and type-checks a call expression against the given callee type.
///
/// Preserve the bindings even for invalid calls so IDE features can use the best available match.
fn full_type_bindings_for_call<'db>(
    model: &SemanticModel<'db>,
    func_type: Type<'db>,
    call_expr: &ast::ExprCall,
) -> Bindings<'db> {
    let db = model.db();
    let env = &model.program_environment();
    let call_arguments =
        CallArguments::from_arguments_typed(model.file(), &call_expr.arguments, |expression| {
            expression.inferred_type(model)
        });
    let constraints = ConstraintSetBuilder::new();

    func_type
        .bindings(db, env)
        .match_parameters(db, env, &call_arguments)
        .check_types(
            db,
            env,
            &constraints,
            &call_arguments,
            TypeContext::default(),
            &[],
        )
        .unwrap_or_else(|CallError(_, bindings)| *bindings)
}

// These are the callables whose arguments were historically classified as type expressions.
// TODO: Generalize this once call binding records the interpretation selected for each argument.
// Inspecting only the declared annotation is insufficient because `type[T]` values may remain
// values, while aliases, unions, intersections, and specialized generics require more context.
// `TypeForm(...)` also bypasses callable bindings and needs separate handling.
fn known_type_form_parameter_index(db: &dyn Db, callable_type: Type<'_>) -> Option<usize> {
    match callable_type {
        Type::FunctionLiteral(function) => match function.known(db) {
            Some(KnownFunction::Cast) => Some(0),
            Some(KnownFunction::AssertType) => Some(1),
            _ => None,
        },
        Type::ClassLiteral(class)
            if matches!(
                class.known(db),
                Some(KnownClass::TypeAliasType | KnownClass::ExtensionsTypeAliasType)
            ) =>
        {
            Some(1)
        }
        _ => None,
    }
}

/// Returns the form for a single argument from a binding.
fn argument_form_from_binding<'db>(
    db: &'db dyn Db,
    callable_binding: &crate::types::call::CallableBinding<'db>,
    binding: &Binding<'db>,
    argument_index: usize,
) -> CallArgumentForm {
    if let Some(argument_match) = binding.argument_matches().get(argument_index)
        && argument_match.matched
        && let [parameter] = argument_match.parameters.as_slice()
    {
        return if known_type_form_parameter_index(db, callable_binding.callable_type)
            == Some(parameter.index)
        {
            CallArgumentForm::Type
        } else {
            CallArgumentForm::Value
        };
    }

    CallArgumentForm::Unknown
}

/// the type of a tuple or a list of targets a value is unpacked into: `kind, _, size` in
/// `kind, _, size = spec.partition(":")` is `tuple[str, str, str]`, the tuple of what each of
/// its targets is bound to. a starred target, bound to a list of what it takes, stands for any
/// number of elements of that list's element type, so `first, *rest` over a `list[int]` is
/// `tuple[int, *tuple[int, ...]]`
///
/// ty records no type for such a target, since it is not evaluated: the value is, and each target
/// is bound to a part of it. `None` for anything else, and for a target part of which has no
/// type
pub fn unpacking_target_type<'db>(
    model: &SemanticModel<'db>,
    target: ast::ExprRef<'_>,
) -> Option<Type<'db>> {
    let (ast::ExprRef::Tuple(ast::ExprTuple {
        elts: elements,
        ctx: ast::ExprContext::Store,
        ..
    })
    | ast::ExprRef::List(ast::ExprList {
        elts: elements,
        ctx: ast::ExprContext::Store,
        ..
    })) = target
    else {
        return None;
    };
    let db = model.db();
    let env = model.program_environment();
    let mut prefix = Vec::new();
    let mut variable = None;
    let mut suffix = Vec::new();
    for element in elements {
        if let ast::Expr::Starred(starred) = element {
            // a second starred target is a syntax error, and binds nothing
            if variable.is_some() {
                return None;
            }
            let list = starred.value.inferred_type(model)?;
            variable = Some(list.iterate(db, &env).homogeneous_element_type(db, &env));
            continue;
        }
        let element = ast::ExprRef::from(element);
        let ty = unpacking_target_type(model, element).or_else(|| element.inferred_type(model))?;
        if variable.is_some() {
            suffix.push(ty);
        } else {
            prefix.push(ty);
        }
    }
    Some(match variable {
        Some(variable) => Type::tuple(TupleType::mixed(db, &env, prefix, variable, suffix)),
        None => Type::heterogeneous_tuple(db, &env, prefix),
    })
}

/// whether `call` calls python's `isinstance`, by whatever name it is reached
pub fn calls_isinstance(model: &SemanticModel<'_>, call: &ast::ExprCall) -> bool {
    matches!(
        call.func.inferred_type(model),
        Some(Type::FunctionLiteral(function))
            if function.is_known(model.db(), KnownFunction::IsInstance)
    )
}

/// Returns the form of each call-site argument in source order.
///
/// `CallArgumentForm::Unknown` indicates that an argument is unmatched or its form cannot be
/// determined unambiguously, for example because a variadic argument maps to multiple parameters.
pub fn call_argument_forms(
    model: &SemanticModel<'_>,
    call_expr: &ast::ExprCall,
) -> Vec<CallArgumentForm> {
    let Some(func_type) = call_expr.func.inferred_type(model) else {
        return Vec::new();
    };

    let argument_count = call_expr.arguments.len();
    let db = model.db();

    // Ordinary callables have only value-form arguments for IDE purposes, so skip full binding.
    if !func_type
        .bindings(db, &model.program_environment())
        .iter_flat()
        .any(|binding| known_type_form_parameter_index(db, binding.callable_type).is_some())
    {
        return vec![CallArgumentForm::Value; argument_count];
    }

    let bindings = full_type_bindings_for_call(model, func_type, call_expr);

    let mut argument_forms = vec![CallArgumentForm::Unknown; argument_count];

    let mut candidate_bindings: Vec<_> = bindings
        .iter_flat()
        .flat_map(|callable_binding| {
            callable_binding
                .into_iter()
                .map(move |binding| (callable_binding, binding))
        })
        .collect();

    // If any bindings are successful, limit analysis to those bindings.
    if candidate_bindings
        .iter()
        .any(|(_, binding)| binding.errors().is_empty())
    {
        candidate_bindings.retain(|(_, binding)| binding.errors().is_empty());
    }

    let Some((first_binding, remaining_bindings)) = candidate_bindings.split_first() else {
        return argument_forms;
    };

    // If all candidate bindings agree on the argument form, use the agreed-upon form; otherwise,
    // fall back to `CallArgumentForm::Unknown`.
    for (arg_index, resolved_argument_form) in argument_forms.iter_mut().enumerate() {
        let argument_form =
            argument_form_from_binding(db, first_binding.0, first_binding.1, arg_index);
        if argument_form == CallArgumentForm::Unknown {
            continue;
        }
        if remaining_bindings
            .iter()
            .all(|(callable_binding, binding)| {
                argument_form_from_binding(db, callable_binding, binding, arg_index)
                    == argument_form
            })
        {
            *resolved_argument_form = argument_form;
        }
    }

    argument_forms
}

/// Given a call expression that has overloads, and whose overload is resolved to a
/// single option by its arguments, return the type of the Signature.
///
/// This is only used for simplifying complex call types, so if we ever detect that
/// the given callable type *is* simple, or that our answer *won't* be simple, we
/// bail at out and return None, so that the original type can be used.
///
/// We do this because `Type::Signature` intentionally loses a lot of context, and
/// so it has a "worse" display than say `Type::FunctionLiteral` or `Type::BoundMethod`,
/// which this analysis would naturally wipe away. The contexts this function
/// succeeds in are those where we would print a complicated/ugly type anyway.
pub fn call_type_simplified_by_overloads(
    model: &SemanticModel,
    call_expr: &ast::ExprCall,
) -> Option<String> {
    let db = model.db();
    let func_type = call_expr.func.inferred_type(model)?;

    let env = &model.program_environment();
    let callable_type = func_type.try_upcast_to_callable(db, env)?.to_type(db, env);

    // If the callable is trivial this analysis is useless, bail out
    if let Some(binding) = callable_type.bindings(db, env).single_element()
        && binding.overloads().len() < 2
    {
        return None;
    }

    let signature = resolve_single_overload(model, callable_type, call_expr)?;
    Some(signature.display(db, env).multiline().to_string())
}

/// Returns the definitions of the binary operation along with its callable type.
pub fn definitions_for_bin_op<'db>(
    model: &SemanticModel<'db>,
    binary_op: &ast::ExprBinOp,
) -> Option<(Vec<ResolvedDefinition<'db>>, Type<'db>)> {
    let db = model.db();
    let left_ty = binary_op.left.inferred_type(model)?;
    let right_ty = binary_op.right.inferred_type(model)?;
    let env = &model.program_environment();
    let Ok(bindings) = Type::try_call_bin_op(db, env, left_ty, binary_op.op, right_ty) else {
        // basedpython: an applicable extension may supply the dunder
        let operator = crate::types::extensions::binary_extension_operator(
            model.db(),
            env,
            model.file(),
            left_ty,
            binary_op.op,
            right_ty,
        )?;
        let argument = if operator.reflected {
            left_ty
        } else {
            right_ty
        };
        return Some(extension_operator_definitions(
            model,
            operator,
            &CallArguments::positional([argument]),
        ));
    };

    let callable_type = promote_for_self(db, env, bindings.callable_type());

    let definitions: Vec<_> = bindings
        .iter_flat()
        .flatten()
        .filter_map(|binding| {
            Some(ResolvedDefinition::Definition(
                binding.signature.definition?,
            ))
        })
        .collect();

    Some((definitions, callable_type))
}

/// Returns the definitions for an unary operator along with their callable types.
pub fn definitions_for_unary_op<'db>(
    model: &SemanticModel<'db>,
    unary_op: &ast::ExprUnaryOp,
) -> Option<(Vec<ResolvedDefinition<'db>>, Type<'db>)> {
    let db = model.db();
    let operand_ty = unary_op.operand.inferred_type(model)?;

    let unary_dunder_method = match unary_op.op {
        ast::UnaryOp::Invert => "__invert__",
        ast::UnaryOp::UAdd => "__pos__",
        ast::UnaryOp::USub => "__neg__",
        ast::UnaryOp::Not => "__bool__",
        // basedpython postfix operators dispatch to no runtime dunder
        ast::UnaryOp::Optional
        | ast::UnaryOp::Propagate
        | ast::UnaryOp::Force
        | ast::UnaryOp::ChainedForce => return None,
    };

    let env = &model.program_environment();
    let bindings = match operand_ty.try_call_dunder(
        db,
        env,
        unary_dunder_method,
        CallArguments::none(),
        TypeContext::default(),
    ) {
        Ok(bindings) => bindings,
        Err(CallDunderError::MethodNotAvailable) if unary_op.op == ast::UnaryOp::Not => {
            // The runtime falls back to `__len__` for `not` if `__bool__` is not defined.
            match operand_ty.try_call_dunder(
                db,
                env,
                "__len__",
                CallArguments::none(),
                TypeContext::default(),
            ) {
                Ok(bindings) => bindings,
                Err(CallDunderError::MethodNotAvailable) => return None,
                Err(
                    CallDunderError::PossiblyUnbound { bindings, .. }
                    | CallDunderError::CallError(_, bindings, _),
                ) => *bindings,
            }
        }
        Err(CallDunderError::MethodNotAvailable) => {
            // basedpython: an applicable extension may supply the dunder
            let operator = crate::types::extensions::unary_extension_operator(
                model.db(),
                env,
                model.file(),
                unary_op.op,
                operand_ty,
            )?;
            return Some(extension_operator_definitions(
                model,
                operator,
                &CallArguments::none(),
            ));
        }
        Err(
            CallDunderError::PossiblyUnbound { bindings, .. }
            | CallDunderError::CallError(_, bindings, _),
        ) => *bindings,
    };

    let callable_type = promote_for_self(db, env, bindings.callable_type());

    let definitions = bindings
        .iter_flat()
        .flatten()
        .filter_map(|binding| {
            Some(ResolvedDefinition::Definition(
                binding.signature.definition?,
            ))
        })
        .collect();

    Some((definitions, callable_type))
}

/// basedpython: the definitions and callable type of an operator whose dunder
/// an `extension` supplies. An operator never goes through attribute lookup, so
/// the ordinary dunder call above finds nothing for one — without this, goto
/// definition and hover are silent on an operator the checker accepts.
fn extension_operator_definitions<'db>(
    model: &SemanticModel<'db>,
    operator: crate::types::extensions::ExtensionOperator<'db>,
    arguments: &CallArguments<'_, 'db>,
) -> (Vec<ResolvedDefinition<'db>>, Type<'db>) {
    let env = &model.program_environment();
    let db = model.db();
    // a call that does not check still names the member the operator resolved
    // to, which is what the IDE is being asked for
    let bindings = match operator.resolution.ty.try_call(db, env, arguments) {
        Ok(bindings) => bindings,
        Err(error) => error.into_bindings(),
    };
    let callable_type = promote_for_self(db, env, bindings.callable_type());
    let definitions = bindings
        .iter_flat()
        .flatten()
        .filter_map(|binding| {
            Some(ResolvedDefinition::Definition(
                binding.signature.definition?,
            ))
        })
        .collect();
    (definitions, callable_type)
}

/// Promotes types in `self` positions.
///
/// This is so that we show e.g. `int.__add__` instead of `Literal[4].__add__`.
fn promote_for_self<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Type<'db> {
    match ty {
        Type::BoundMethod(method) => Type::BoundMethod(method.map_self_type(db, |self_ty| {
            self_ty
                .literal_fallback_instance(db, env)
                .unwrap_or(self_ty)
        })),
        Type::Union(elements) => elements.map(db, env, |ty| match ty {
            Type::BoundMethod(method) => Type::BoundMethod(method.map_self_type(db, |self_ty| {
                self_ty
                    .literal_fallback_instance(db, env)
                    .unwrap_or(self_ty)
            })),
            _ => *ty,
        }),
        ty => ty,
    }
}

/// Find the active signature index from `CallSignatureDetails`.
pub fn find_active_signature_from_details(
    signature_details: &[CallSignatureDetails],
) -> Option<usize> {
    select_signature(signature_details.iter().enumerate(), |(_, details)| {
        &details.argument_to_parameter_mapping
    })
    .map(|(index, _)| index)
}

/// Prefer the first signature that matches every argument. Otherwise, prefer the
/// last signature among those that match the most arguments.
fn select_signature<'db, T>(
    candidates: impl Iterator<Item = T>,
    arguments: impl Fn(&T) -> &[MatchedArgument<'db>],
) -> Option<T> {
    let mut best = None;
    let mut best_count = 0;
    for candidate in candidates {
        let arguments = arguments(&candidate);
        let matched = arguments.iter().filter(|arg| arg.matched).count();
        if matched == arguments.len() {
            return Some(candidate);
        }
        if matched >= best_count {
            best = Some(candidate);
            best_count = matched;
        }
    }
    best
}

/// Select the binding before formatting any signatures. If type checking ruled
/// out every overload, fall back to arity matching across all overloads.
fn active_call_binding<'a, 'db>(bindings: &'a Bindings<'db>) -> Option<&'a Binding<'db>> {
    let matching = bindings
        .iter_flat()
        .flat_map(|binding| binding.matching_overloads().map(|(_, overload)| overload));
    select_signature(matching, |binding| binding.argument_matches()).or_else(|| {
        select_signature(bindings.iter_flat().flatten(), |binding| {
            binding.argument_matches()
        })
    })
}

/// Resolve a call expression to its matching overload's signature details,
/// using full type checking (not just arity matching) for overload resolution.
///
/// Falls back to arity-based matching if type-based resolution fails.
pub fn resolved_call_signature<'db>(
    model: &SemanticModel<'db>,
    call_expr: &ast::ExprCall,
) -> Option<CallSignatureDetails<'db>> {
    let callable = call_signature_type(model, call_expr)?;
    let bindings = full_type_bindings_for_call(model, callable, call_expr);
    let binding = active_call_binding(&bindings)?;
    Some(CallSignatureDetails::from_binding(
        model.db(),
        &model.program_environment(),
        binding,
    ))
}

/// Return the definition of the signature selected for this call.
pub fn resolved_call_definition<'db>(
    model: &SemanticModel<'db>,
    call: &ast::ExprCall,
) -> Option<Definition<'db>> {
    let callable = call_signature_type(model, call)?;
    // With one signature, even an invalid call falls back to that signature.
    // Its definition is independent of any specialization at the call site.
    if let Type::Callable(ty) = callable
        && let [signature] = ty.signatures(model.db()).overloads.as_slice()
    {
        return signature.definition();
    }
    let bindings = full_type_bindings_for_call(model, callable, call);
    active_call_binding(&bindings)?.signature.definition()
}

#[derive(Default)]
pub struct InlayHintCallArgumentDetails<'db> {
    /// The position of the arguments mapped to the parameter each is passed to.
    pub argument_names: HashMap<usize, CallArgumentParameter>,

    /// The type arguments inferred for the callee's own generic context, as the
    /// type parameter each fills paired with the type it was solved to, in
    /// declaration order. Empty when the callee is not generic.
    pub type_arguments: Vec<(Name, Type<'db>)>,

    /// basedpython: the type arguments of each specialization the call chooses from, where it
    /// was solved once for each alternative of a union argument. Empty for any other call.
    pub distributed_type_arguments: Vec<Vec<(Name, Type<'db>)>>,
}

/// the parameter a positional argument is passed to, which it could be passed to by name
#[derive(Debug, Clone)]
pub struct CallArgumentParameter {
    /// the parameter's name
    pub name: String,
    /// where the signature names the parameter
    pub name_range: Option<FileRange>,
    /// the parameter as its signature writes it — its name, annotation and default — when the
    /// signature is written somewhere
    pub declaration: Option<String>,
}

/// the source of the parameter `definition` defines: its name, annotation and default
fn parameter_declaration(db: &dyn Db, definition: Definition<'_>) -> Option<String> {
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let range = match definition.kind(db) {
        DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(parameter, _)) => {
            parameter.node(&module).range()
        }
        DefinitionKind::Parameter(_) => definition.full_range(db, &module).range(),
        _ => return None,
    };
    let source = source_text(db, definition.file(db));
    let declaration = source.get(range.to_std_range())?.trim();
    // a parameter the lowering synthesizes, as an `init(...)`'s `self`, has no source of its own
    (!declaration.is_empty()).then(|| declaration.to_string())
}

pub fn inlay_hint_call_argument_details<'db>(
    db: &'db dyn Db,
    model: &SemanticModel<'db>,
    call_expr: &ast::ExprCall,
) -> Option<InlayHintCallArgumentDetails<'db>> {
    let resolved = resolved_call_signature(model, call_expr)?;

    let parameters = resolved.signature.parameters();

    let mut argument_names = HashMap::new();

    for arg_index in 0..call_expr.arguments.args.len() {
        let Some(arg_mapping) = resolved.argument_to_parameter_mapping.get(arg_index) else {
            continue;
        };

        if !arg_mapping.matched {
            continue;
        }

        // Skip if this argument maps to multiple parameters (e.g., unpacked tuple filling
        // multiple slots). Showing a single parameter name would be misleading.
        if arg_mapping.parameters.len() > 1 {
            continue;
        }

        let Some(parameter) = arg_mapping.parameters.first() else {
            continue;
        };

        let Some(param) = parameters.get(parameter.index) else {
            continue;
        };

        // Only add hints for parameters that can be specified by name
        if !param.is_positional_only() && !param.is_variadic() && !param.is_keyword_variadic() {
            let Some(name) = param.name() else {
                continue;
            };
            let name_range = param.definition().map(|definition| {
                let module = parsed_module(db, definition.python_file(db)).load(db);
                definition.focus_range(db, &module)
            });
            argument_names.insert(
                arg_index,
                CallArgumentParameter {
                    name: name.to_string(),
                    name_range,
                    declaration: param
                        .definition()
                        .and_then(|definition| parameter_declaration(db, definition)),
                },
            );
        }
    }

    // the instance a class call makes carries what the call solved the class's own type
    // parameters to, which the constructor's signature alone may not give: the django support
    // specializes a field class its stubs leave to their mypy plugin
    let mut type_arguments = resolved.type_arguments;
    if let Some(Type::ClassLiteral(called)) = call_expr.func.inferred_type(model)
        && let Some(Type::NominalInstance(instance)) = call_expr.inferred_type(model)
        && let (made, Some(specialization)) = instance
            .class(db, &model.program_environment())
            .class_literal_and_specialization(db)
        && made == called
    {
        let solved = specialization
            .generic_context(db)
            .variables(db)
            .zip(specialization.types(db).iter().copied());
        for (variable, ty) in solved {
            if let Some((_, argument)) = type_arguments
                .iter_mut()
                .find(|(name, _)| name == variable.name(db))
            {
                *argument = ty;
            }
        }
    }

    let distributed_type_arguments = distributed_type_arguments(db, model, call_expr, |name| {
        type_arguments.iter().any(|(own, _)| own == name)
    });

    Some(InlayHintCallArgumentDetails {
        argument_names,
        type_arguments,
        distributed_type_arguments,
    })
}

fn distributed_type_arguments<'db>(
    db: &'db dyn Db,
    model: &SemanticModel<'db>,
    call: &ast::ExprCall,
    is_own_parameter: impl Fn(&Name) -> bool,
) -> Vec<Vec<(Name, Type<'db>)>> {
    let Some(CallSolution::Distributed(solution)) = model.call_solution(call) else {
        return Vec::new();
    };
    solution
        .rows(db)
        .iter()
        .filter_map(|row| {
            let specialization = row.specialization.or_else(|| {
                let (_, specialization) = row
                    .return_type
                    .as_nominal_instance()?
                    .class(db, &model.program_environment())
                    .class_literal_and_specialization(db);
                specialization
            })?;
            Some(
                specialization
                    .generic_context(db)
                    .variables(db)
                    .zip(specialization.types(db).iter().copied())
                    .map(|(variable, ty)| (variable.name(db).clone(), ty))
                    .filter(|(name, _)| is_own_parameter(name))
                    .collect(),
            )
        })
        .unique()
        .collect()
}

/// Information about a class in the type hierarchy.
#[derive(Debug, Clone)]
pub struct TypeHierarchyClass<'db> {
    /// The name of the class.
    pub name: Name,
    /// The file containing the class definition.
    pub file: ResolverFile<'db>,
    /// The range covering the full class definition header.
    pub full_range: TextRange,
    /// The range of the class name (for selection/focus).
    pub selection_range: TextRange,
}

/// Return a type hierarchy item for the class type given.
///
/// When the type given doesn't correspond to a class literal, then this always
/// returns `None`.
///
/// This is meant to be used to "prepare" for a subtype or supertype request.
/// That is, this effectively validates whether the given type can be used in
/// subsequent requests for supertypes or subtypes.
pub fn type_hierarchy_prepare<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<TypeHierarchyClass<'db>> {
    let class_literal = extract_class_literal(db, env, ty)?;
    Some(class_literal_to_hierarchy_info(db, class_literal))
}

/// Get the direct base classes for the class type given.
///
/// When the type given doesn't correspond to a class literal, then this always
/// returns an empty sequence.
///
/// This includes `object` when the given class has no direct base classes.
pub fn type_hierarchy_supertypes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Vec<TypeHierarchyClass<'db>> {
    let Some(class_literal) = extract_class_literal(db, env, ty) else {
        return vec![];
    };
    if class_literal.is_known(db, KnownClass::Object) {
        return vec![];
    }

    let mut supertypes: Vec<TypeHierarchyClass<'db>> = class_literal
        .explicit_bases(db)
        .into_iter()
        .filter_map(|base| extract_class_literal(db, env, base))
        .map(|class_literal| class_literal_to_hierarchy_info(db, class_literal))
        .collect();
    // Every class implicitly inherits from `object` when no explicit
    // bases are declared.
    if supertypes.is_empty() {
        supertypes.push(class_literal_to_hierarchy_info(
            db,
            ClassLiteral::object(db, env),
        ));
    }
    supertypes
}

/// the classes the class `ty` names inherits from, in its method resolution order: its bases
/// and theirs as python looks a member up through them, `object` last. the class itself is not
/// among them, and neither is a base that is no class, such as one of `Unknown` type
///
/// when the type given doesn't correspond to a class literal, then this always
/// returns an empty sequence
pub fn type_hierarchy_mro<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Vec<TypeHierarchyClass<'db>> {
    extract_class_literal(db, env, ty).map_or_else(Vec::new, |class| class_mro(db, class))
}

/// [`type_hierarchy_mro`] of the class a `class` statement makes, as it is written rather than
/// as its decorators return it
pub fn class_definition_mro<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Vec<TypeHierarchyClass<'db>> {
    original_class_type(db, definition).map_or_else(Vec::new, |class| class_mro(db, class))
}

/// a class and the classes it inherits from, in its method resolution order
#[derive(Debug, Clone)]
pub struct ClassLineage<'db> {
    /// the class itself first, `object` last
    pub classes: Vec<TypeHierarchyClass<'db>>,
    /// whether every base is a class
    ///
    /// a base of a dynamic type, as one that could not be resolved is, has members nothing
    /// can list, so what the class inherits is then only partly known
    pub complete: bool,
}

/// the lineage of the class `ty` is, `None` where it is no class
///
/// written for the web frameworks, which read a class attribute where the framework reads it
/// from: the class of a django view, with every class that could override what django does
/// with the attribute
pub fn class_lineage<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<ClassLineage<'db>> {
    let class = match ty {
        Type::ClassLiteral(class) => class,
        Type::GenericAlias(alias) => alias.origin(db),
        _ => return None,
    };

    let mut lineage = ClassLineage {
        classes: Vec::new(),
        complete: true,
    };
    for base in class.default_specialization(db).iter_mro(db) {
        match base {
            ClassBase::Class(class) => lineage
                .classes
                .push(class_literal_to_hierarchy_info(db, class.class_literal(db))),
            // neither is a class of its own at run time where a stub writes it as a base
            ClassBase::Generic | ClassBase::Protocol | ClassBase::TypedDict(_) => {}
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                lineage.complete = false;
            }
        }
    }

    Some(lineage)
}

/// whether `expr` is certainly neither a `tuple` nor a `list`: a function, a method, a class,
/// another callable, or an instance of a class that inherits from neither
///
/// written for django's `path()`, which takes what it is given for a view unless it is a tuple
/// or a list, and then for the url configuration an `include()` returns
pub fn is_never_tuple_or_list(model: &SemanticModel<'_>, expr: &ast::Expr) -> bool {
    fn check<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
        match ty {
            Type::FunctionLiteral(_)
            | Type::BoundMethod(_)
            | Type::KnownBoundMethod(_)
            | Type::Callable(_)
            | Type::ClassLiteral(_)
            | Type::GenericAlias(_) => true,
            Type::Union(union) => union
                .elements(db)
                .iter()
                .all(|element| check(db, env, *element)),
            Type::NominalInstance(instance) => {
                instance.class(db, env).iter_mro(db).all(|base| match base {
                    ClassBase::Class(class) => {
                        !class.is_known(db, KnownClass::Tuple)
                            && !class.is_known(db, KnownClass::List)
                    }
                    ClassBase::Generic | ClassBase::Protocol | ClassBase::TypedDict(_) => true,
                    ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => false,
                })
            }
            _ => false,
        }
    }

    expr.inferred_type(model)
        .is_some_and(|ty| check(model.db(), &model.program_environment(), ty))
}

/// what is known of the module `expr` evaluates to
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleRead {
    /// the module of this file
    Module(File),
    /// it may be a module, and which one is not known: a value of an unknown type, or a
    /// `types.ModuleType`, as `importlib.import_module()` returns
    Unknown,
    /// it is no module
    Never,
}

/// whether `expr` evaluates to a module, and to which one
///
/// written for django's url configurations, whose `urlpatterns` another module may reach
/// through the module itself: `urls.urlpatterns.append(…)`
pub fn module_read(model: &SemanticModel<'_>, expr: &ast::Expr) -> ModuleRead {
    fn check<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> ModuleRead {
        match ty {
            Type::ModuleLiteral(module) => module
                .module(db)
                .file(db)
                .map_or(ModuleRead::Unknown, ModuleRead::Module),
            Type::FunctionLiteral(_)
            | Type::BoundMethod(_)
            | Type::KnownBoundMethod(_)
            | Type::Callable(_)
            | Type::ClassLiteral(_)
            | Type::GenericAlias(_)
            | Type::SubclassOf(_) => ModuleRead::Never,
            Type::Union(union) => {
                let mut read = ModuleRead::Never;
                for element in union.elements(db) {
                    read = match (read, check(db, env, *element)) {
                        (read, ModuleRead::Never) => read,
                        (ModuleRead::Never, found) => found,
                        (ModuleRead::Module(one), ModuleRead::Module(other)) if one == other => {
                            read
                        }
                        _ => return ModuleRead::Unknown,
                    };
                }
                read
            }
            Type::TypeVar(typevar) => match typevar.typevar(db).upper_bound(db, env) {
                Some(bound) => check(db, env, bound),
                None => ModuleRead::Unknown,
            },
            // an instance of a class is a module where the class inherits from the one
            // modules are instances of. `object` is what anything is an instance of
            Type::NominalInstance(instance) => {
                let class = instance.class(db, env);
                let is_module = class.is_known(db, KnownClass::Object)
                    || class.iter_mro(db).any(|base| match base {
                        ClassBase::Class(class) => class.is_known(db, KnownClass::ModuleType),
                        ClassBase::Generic | ClassBase::Protocol | ClassBase::TypedDict(_) => false,
                        ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => true,
                    });
                if is_module {
                    ModuleRead::Unknown
                } else {
                    ModuleRead::Never
                }
            }
            _ => ModuleRead::Unknown,
        }
    }

    expr.inferred_type(model).map_or(ModuleRead::Unknown, |ty| {
        check(model.db(), &model.program_environment(), ty)
    })
}

fn class_mro<'db>(db: &'db dyn Db, class: ClassLiteral<'db>) -> Vec<TypeHierarchyClass<'db>> {
    class
        .default_specialization(db)
        .iter_mro(db)
        .skip(1)
        .filter_map(ClassBase::into_class)
        .map(|class| class_literal_to_hierarchy_info(db, class.class_literal(db)))
        .collect()
}

/// Get the direct subtypes of the class given in `modules`.
///
/// When the type given doesn't correspond to a class literal, then this always
/// returns an empty sequence.
pub fn type_hierarchy_subtypes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    modules: &[Module<'db>],
) -> Vec<TypeHierarchyClass<'db>> {
    let Some(target_class) = extract_class_literal(db, env, ty) else {
        return vec![];
    };
    direct_subtypes(db, env, target_class, modules)
}

/// Finds classes that directly inherit from `target_class`.
///
/// ```py
/// class Animal: ...
/// class Dog(Animal): ...
/// class LoudDog(Dog): ...
/// ```
///
/// For `Animal`, this returns `Dog`, but not `LoudDog`.
fn direct_subtypes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    target_class: ClassLiteral<'db>,
    modules: &[Module<'db>],
) -> Vec<TypeHierarchyClass<'db>> {
    let target_name = target_class.name(db);
    let target_is_object = target_class.is_known(db, KnownClass::Object);
    let target_matcher = NameMatcher::new(target_name.as_str());
    let mut subtypes = vec![];

    for &module in modules {
        let Some(file) = module.file(db) else {
            continue;
        };

        // Note that this will always consider namespace
        // packages to be "not firsty party." This isn't
        // necessarily correct, and we can probably improve
        // on this in response to user feedback.
        let is_non_first_party = module.search_path(db).is_none_or(|sp| !sp.is_first_party());
        let name = module.name(db);
        // Filter out non-first-party modules that are conventionally
        // regarded as private or tests.
        if is_non_first_party && (name.is_private() || name.is_test_module()) {
            continue;
        }

        let source = source_text(db, file);
        if !CLASS_MATCHER.may_match(&source) {
            continue;
        }

        // Keep the cheap name-based prefilter for non-first-party modules, which includes the
        // vendored stdlib. First-party modules may inherit through local import aliases, e.g.
        // `from a import Base as B; class Child(B): ...`, so they need semantic analysis even
        // when they do not mention the target class's original name.
        if is_non_first_party && !target_is_object && !target_matcher.may_match(&source) {
            continue;
        }

        let program_file = ProgramFile::new(db, file, env.program(db));
        let file_env = ProgramEnvironment::from_file(program_file);

        // Subtype searches can scan many modules, so release closed files' ASTs as we go. Keep the
        // guard through class search and range collection, which can also load this file's AST.
        let _ast_guard =
            parsed_module(db, program_file.python_file(db)).load_then_clear_on_drop(db);
        for &class_ty in reachable_class_literals_in_file(db, program_file) {
            let bases = class_ty.explicit_bases(db);
            let is_subtype = if target_is_object
                && bases.is_empty()
                && !class_ty.is_known(db, KnownClass::Object)
            {
                true
            } else {
                bases.iter().any(|base| {
                    extract_class_literal(db, &file_env, *base)
                        .is_some_and(|base_literal| base_literal == target_class)
                })
            };
            if is_subtype {
                subtypes.push(class_literal_to_hierarchy_info(db, class_ty));
            }
        }
    }
    subtypes
}

/// the classes `class` names as its bases, as class literals, for a refactoring that asks what
/// a class inherits from above itself. empty for a type that is no class
pub fn class_bases<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> Vec<Type<'db>> {
    let Some(class_literal) = extract_class_literal(db, env, class) else {
        return Vec::new();
    };
    class_literal
        .explicit_bases(db)
        .iter()
        .filter_map(|base| extract_class_literal(db, env, *base))
        .map(Type::from)
        .collect()
}

/// the names of the members an instance of `class` has, its own and inherited, attributes its
/// methods assign included. empty for a type that is no class
pub fn instance_member_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> rustc_hash::FxHashSet<Name> {
    let Some(class_literal) = extract_class_literal(db, env, class) else {
        return rustc_hash::FxHashSet::default();
    };
    let instance = Type::instance(db, env, class_literal.default_specialization(db));
    crate::types::list_members::all_members(db, env, instance)
        .into_iter()
        .chain(crate::types::list_members::all_members(db, env, class))
        .map(|member| member.name)
        .collect()
}

/// whether every value of `receiver` is one of `classes`, or below one of them: an instance of
/// one of them or of a subclass, or one of them or a subclass itself. a member read off such a
/// receiver is looked up from one of those classes down, never from above them
///
/// a gradual receiver may hold any value, so only a subtype of a class's instances, under any
/// specialization of it, is within that class
pub fn is_within_classes<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
    classes: &[Type<'db>],
) -> bool {
    if let Type::Union(union) = receiver {
        return union
            .elements(db)
            .iter()
            .all(|element| is_within_classes(db, env, *element, classes));
    }
    classes
        .iter()
        .filter_map(|class| extract_class_literal(db, env, *class))
        .any(|class| {
            let class = class.top_materialization(db);
            receiver.is_subtype_of(db, env, Type::instance(db, env, class))
                || receiver.is_subtype_of(db, env, SubclassOfType::from(db, env, class))
        })
}

/// basedpython: whether the name `name`, read in `model`'s file, may read one of the attributes
/// python gives the module object itself, `__name__`, `__file__` or `__doc__`, which each module
/// has its own value of. it does where the read finds nothing sure to be bound before it reaches
/// the module's implicit globals
pub fn reads_module_implicit_global(model: &SemanticModel<'_>, name: &ast::ExprName) -> bool {
    let db = model.db();
    load_may_reach(model, name, |implicit| match implicit {
        ImplicitPlaceLoad::ModuleImplicitGlobal { file, name } => {
            Some(is_module_implicit_global(db, *file, name))
        }
        _ => None,
    })
}

/// basedpython: whether the name `name`, read in `model`'s file, may read the `__class__` cell
/// python gives a method, the class the method is written in. it does where the read finds
/// nothing sure to be bound before it reaches the cell
pub fn reads_class_cell(model: &SemanticModel<'_>, name: &ast::ExprName) -> bool {
    load_may_reach(model, name, |implicit| {
        matches!(implicit, ImplicitPlaceLoad::DunderClass(_)).then_some(true)
    })
}

/// whether the load of `name` in `model`'s file may reach an implicit source `decides` answers
/// for, and its answer there: the load goes on past a source while nothing it has passed is sure
/// to be bound
fn load_may_reach<'db>(
    model: &SemanticModel<'db>,
    name: &ast::ExprName,
    decides: impl Fn(&ImplicitPlaceLoad<'db>) -> Option<bool>,
) -> bool {
    let db = model.db();
    let file = model.program_file();
    let env = ProgramEnvironment::from_file(file);
    let index = semantic_index(db, file);
    let Some(scope) = index.try_expression_scope_id(&ast::ExprRef::Name(name)) else {
        return false;
    };
    let scope = scope.to_scope_id(db, file);
    let place_expr = PlaceExpr::from_expr_name(name);
    let mut resolution = PlaceLoadResolutionProcedure::new(
        db,
        index,
        scope,
        &place_expr,
        PlaceLoadMode::AtExpression(name.into()),
    );
    while let Some(PlaceLoadResolutionStep::Source(source)) = resolution.next() {
        let place = match source.kind {
            PlaceLoadSourceKind::Bindings(bindings) => {
                place_from_bindings(db, &env, bindings).place
            }
            PlaceLoadSourceKind::DefinitionsFromOwningScope { scope, id } => {
                place_by_id(
                    db,
                    scope,
                    id,
                    RequiresExplicitReExport::No,
                    ConsideredDefinitions::AllReachable,
                )
                .place
            }
            PlaceLoadSourceKind::Implicit(implicit) => {
                if let Some(answer) = decides(&implicit) {
                    return answer;
                }
                implicit.place(db, &env, scope).place
            }
            // only a program carrying a debugger's assumptions observes a place
            PlaceLoadSourceKind::Observed(_) => return false,
        };
        if place.is_definitely_bound() {
            return false;
        }
    }
    false
}

/// basedpython: whether `name` is one of the attributes python gives every module object, which
/// the module reads as a global where it binds no `name` of its own: `__name__`, `__file__`,
/// `__doc__`
pub fn is_module_implicit_global(db: &dyn Db, file: ProgramFile<'_>, name: &str) -> bool {
    !crate::place::module_type_implicit_global_symbol(db, file, name)
        .place
        .is_undefined()
}

/// basedpython: whether `class` is an enum class, a subclass of `enum.Enum` or a class whose
/// metaclass is `enum.EnumType`, which python makes a subclass of something other than what the
/// class itself is
pub fn is_enum_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> bool {
    match class {
        Type::ClassLiteral(ClassLiteral::Static(class)) => {
            crate::types::enums::is_enum_class_by_inheritance(db, env, class)
        }
        _ => false,
    }
}

/// Enumerates the reachable class definitions in `file`.
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
fn reachable_class_literals_in_file<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Box<[ClassLiteral<'db>]> {
    let env = ProgramEnvironment::from_file(file);
    let index = semantic_index(db, file);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let mut classes = Vec::new();

    for scope_id in index.scope_ids() {
        let scope = scope_id.node(db);
        let Some(class_node) = scope.as_class() else {
            continue;
        };

        // Map AST class node to its definition in the semantic index.
        let definition = index.expect_single_definition(db, class_node);
        if !matches!(definition.kind(db), DefinitionKind::Class(_)) {
            continue;
        }

        // Drop classes in dead code — e.g. a class under if sys.version_info < (3, 9): on a newer Python.
        let file_scope_id = scope_id.file_scope_id(db);
        if !is_range_reachable(db, index, file_scope_id, class_node.node(&parsed).range()) {
            continue;
        }

        // Convert the definition's type into a ClassLiteral, dropping anything that doesn't produce a usable class object.
        if let Some(class) = extract_class_literal(db, &env, binding_type(db, definition)) {
            classes.push(class);
        }
    }

    classes.into_boxed_slice()
}

/// Extract a `ClassLiteral` from a `Type`, handling various type forms.
fn extract_class_literal<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<ClassLiteral<'db>> {
    match ty {
        Type::ClassLiteral(class_literal) => Some(class_literal),
        Type::SubclassOf(subclass_of) => {
            let inner = subclass_of.subclass_of();
            match inner {
                crate::types::SubclassOfInner::Class(class_type) => {
                    Some(class_type.class_literal(db))
                }
                crate::types::SubclassOfInner::Dynamic(_)
                | crate::types::SubclassOfInner::Protocol(_)
                | crate::types::SubclassOfInner::TypeVar(_) => None,
            }
        }
        Type::GenericAlias(generic_alias) => Some(generic_alias.origin(db)),
        Type::NominalInstance(instance) => Some(instance.class(db, env).class_literal(db)),
        Type::Union(union) => union
            .elements(db)
            .iter()
            .find_map(|elem| extract_class_literal(db, env, *elem)),

        _ => None,
    }
}

/// Convert a `ClassLiteral` to `TypeHierarchyClass` info.
///
/// For the most part, this is about extracting the right
/// text ranges.
fn class_literal_to_hierarchy_info<'db>(
    db: &'db dyn Db,
    class_literal: ClassLiteral<'db>,
) -> TypeHierarchyClass<'db> {
    let name = class_literal.name(db).clone();
    let file = class_literal.program_file(db).resolver_file(db);

    let (full_range, selection_range) = match class_literal {
        ClassLiteral::Static(static_class) => {
            let parsed = parsed_module(db, static_class.python_file(db)).load(db);
            let header_range = static_class.header_range(db);
            let body_scope = static_class.body_scope(db);

            let selection_range = body_scope
                .node(db)
                .as_class()
                .map(|c| c.node(&parsed))
                .map(|class_def| class_def.name.range())
                .unwrap_or(header_range);
            (header_range, selection_range)
        }
        // For the dynamic cases, we special case a variable definition
        // like this:
        //
        //     Dynamic = type("Dynamic", (object,), {})
        //
        // In this case, the range for the element we return will correspond to
        // the left hand side of the variable assignment. This works better as
        // an "anchor" point because it avoids ambiguity with asking for the
        // type hierarchy of `type` itself.
        //
        // If there is not a variable definition, then we fall back to the
        // class definition's "header" range, which will be the `type` (or
        // `namedtuple`) call. Subsequent type hierarchy requests will then
        // (likely incorrectly) return the type hierarchy for `type` itself.
        ClassLiteral::Dynamic(dynamic_class) => {
            if let DynamicClassAnchor::Definition(definition) = dynamic_class.anchor(db) {
                let parsed = parsed_module(db, definition.python_file(db)).load(db);
                let kind = definition.kind(db);
                (kind.full_range(&parsed), kind.target_range(&parsed))
            } else {
                let header_range = dynamic_class.header_range(db);
                (header_range, header_range)
            }
        }
        ClassLiteral::DynamicNamedTuple(namedtuple) => {
            if let DynamicNamedTupleAnchor::CollectionsDefinition { definition, .. }
            | DynamicNamedTupleAnchor::TypingDefinition(definition) = namedtuple.anchor(db)
            {
                let parsed = parsed_module(db, definition.python_file(db)).load(db);
                let kind = definition.kind(db);
                (kind.full_range(&parsed), kind.target_range(&parsed))
            } else {
                let header_range = namedtuple.header_range(db);
                (header_range, header_range)
            }
        }
        ClassLiteral::DynamicTypedDict(typeddict) => {
            let header_range = typeddict.header_range(db);
            (header_range, header_range)
        }
        ClassLiteral::DynamicEnum(dynamic_enum) => {
            if let DynamicEnumAnchor::Definition { definition, .. } = dynamic_enum.anchor(db) {
                let parsed = parsed_module(db, definition.python_file(db)).load(db);
                let kind = definition.kind(db);
                (kind.full_range(&parsed), kind.target_range(&parsed))
            } else {
                let header_range = dynamic_enum.header_range(db);
                (header_range, header_range)
            }
        }
    };

    TypeHierarchyClass {
        name,
        file,
        full_range,
        selection_range,
    }
}

pub fn constructor_signature(model: &SemanticModel, call_expr: &ast::ExprCall) -> Option<String> {
    let function_ty = call_expr.func.inferred_type(model)?;
    let db = model.db();
    let class_name = function_ty.as_class_literal()?.name(db);
    let env = &model.program_environment();
    let display_sig = |signature: &Signature| {
        let params = signature
            .display(db, env)
            .multiline()
            .disallow_name()
            .hide_return_type()
            .to_string();

        format!("class {class_name}{params}")
    };
    let callable_type = function_ty
        .try_upcast_to_callable(db, env)?
        .to_type(db, env);
    let bindings = callable_type.bindings(db, env);

    if let Some(binding) = bindings.single_element()
        && binding.overloads().len() == 1
    {
        return binding
            .overloads()
            .first()
            .map(|overload| display_sig(&overload.signature));
    }

    if let Some(signature) = resolve_single_overload(model, callable_type, call_expr) {
        return Some(display_sig(&signature));
    }

    let all_sigs: Vec<String> = bindings
        .iter_flat()
        .flatten()
        .map(|binding| display_sig(&binding.signature))
        .collect();

    if all_sigs.is_empty() {
        None
    } else {
        Some(all_sigs.join("\n"))
    }
}

/// basedpython: the exceptions a call to `function` can raise, when it has no
/// `raises` clause of its own and can raise something.
///
/// The IDE surfaces this as an inlay hint, so a declared clause returns `None`:
/// the source already says what it is.
/// Whether ty folded `expr` down to one literal value.
///
/// The checker folds an operation over literals to the literal it produces exactly when it has
/// carried that operation out: `60 * 60 * 24` folds to `Literal[86400]`, while `1 / 0` is only
/// `float`, `1 % 0` only `int` and `1 + "a"` is `Unknown`. So a folded type is a proof that
/// evaluating the expression yields a value rather than raising — which is what a caller moving
/// a literal expression somewhere it will always be evaluated needs to know.
pub fn folds_to_a_literal(model: &SemanticModel<'_>, expr: &ast::Expr) -> bool {
    let Some(ty) = expr.inferred_type(model) else {
        return false;
    };
    matches!(
        ty.as_literal_value_kind(),
        Some(
            LiteralValueTypeKind::String(_)
                | LiteralValueTypeKind::Bytes(_)
                | LiteralValueTypeKind::Int(_)
                | LiteralValueTypeKind::Bool(_)
                | LiteralValueTypeKind::Float(_)
                | LiteralValueTypeKind::Complex(_)
        )
    )
}

/// the string `expr` evaluates to, where ty knows it exactly: a string literal, or a name or an
/// expression whose type is one
pub fn string_literal_value(model: &SemanticModel<'_>, expr: &ast::Expr) -> Option<String> {
    match expr.inferred_type(model)?.as_literal_value_kind()? {
        LiteralValueTypeKind::String(literal) => Some(literal.value(model.db()).to_string()),
        _ => None,
    }
}

/// which of the objects a playwright locator is written with `expression` evaluates to, if any
pub fn playwright_object(
    model: &SemanticModel<'_>,
    expression: ast::ExprRef<'_>,
) -> Option<PlaywrightObject> {
    let ty = expression.inferred_type(model)?;
    crate::types::dedicated::playwright::playwright_object(
        model.db(),
        &model.program_environment(),
        ty,
    )
}

/// whether the `member` of what `expression` evaluates to is playwright's own, and not one a
/// subclass overrides it with
pub fn is_playwrights_member(
    model: &SemanticModel<'_>,
    expression: ast::ExprRef<'_>,
    member: &str,
) -> bool {
    expression.inferred_type(model).is_some_and(|ty| {
        crate::types::dedicated::playwright::is_playwrights_member(
            model.db(),
            &model.program_environment(),
            ty,
            member,
        )
    })
}

/// a value ty knows exactly
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstantValue {
    String(String),
    Int(i64),
    Bool(bool),
}

impl ConstantValue {
    pub fn into_string(self) -> Option<String> {
        match self {
            Self::String(value) => Some(value),
            Self::Int(_) | Self::Bool(_) => None,
        }
    }

    pub fn into_int(self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(value),
            Self::String(_) | Self::Bool(_) => None,
        }
    }

    pub fn into_bool(self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(value),
            Self::String(_) | Self::Int(_) => None,
        }
    }
}

/// the string, integer or `bool` `expr` evaluates to, where ty knows it exactly
pub fn constant_value(model: &SemanticModel<'_>, expr: &ast::Expr) -> Option<ConstantValue> {
    match expr.inferred_type(model)?.as_literal_value_kind()? {
        LiteralValueTypeKind::String(literal) => {
            Some(ConstantValue::String(literal.value(model.db()).to_string()))
        }
        LiteralValueTypeKind::Int(literal) => Some(ConstantValue::Int(literal.as_i64())),
        LiteralValueTypeKind::Bool(value) => Some(ConstantValue::Bool(value)),
        _ => None,
    }
}

/// a regular expression, and the flags python and javascript share
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledPattern {
    pub source: String,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
}

/// the pattern `call` compiles, where it is a call of `re.compile` whose pattern is a string ty
/// knows and whose flags all mean the same to javascript
pub fn compiled_pattern(
    model: &SemanticModel<'_>,
    call: &ast::ExprCall,
) -> Option<CompiledPattern> {
    let db = model.db();
    let Type::FunctionLiteral(function) = call.func.inferred_type(model)? else {
        return None;
    };
    if function.name(db) != "compile"
        || ty_module_resolver::file_to_module(db, function.program_file(db).resolver_file(db))
            .and_then(|module| module.known(db))
            != Some(ty_module_resolver::KnownModule::Re)
    {
        return None;
    }
    let source = string_literal_value(model, call.arguments.find_argument_value("pattern", 0)?)?;
    let flags = call.arguments.find_argument_value("flags", 1);
    let names = crate::types::regex::flag_names(db, flags, &mut |operand| {
        operand.inferred_type(model).unwrap_or(Type::unknown())
    })?;
    let mut pattern = CompiledPattern {
        source,
        ignore_case: false,
        multiline: false,
        dot_all: false,
    };
    for name in names {
        match name {
            "I" | "IGNORECASE" => pattern.ignore_case = true,
            "M" | "MULTILINE" => pattern.multiline = true,
            "S" | "DOTALL" => pattern.dot_all = true,
            "U" | "UNICODE" => {}
            _ => return None,
        }
    }
    Some(pattern)
}

/// one of the builtin types whose operators are python's own: none of them runs code of the
/// program's
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinScalar {
    Bool,
    Int,
    Float,
    Complex,
    Str,
    Bytes,
}

/// the builtin scalar types `expr` evaluates to, one for each kind a union of them holds, or
/// `None` when it can evaluate to anything else
///
/// a literal is of its own type exactly, and so is an instance of `final int`, or of a class no
/// class can subclass, as `bool`. a plain `int` may be an instance of a subclass, whose operators
/// are the program's own, so it is not one. an operator python applies to values of exactly
/// builtin scalar types is python's own, and makes a value of exactly the builtin type it is
/// declared to give, as `a + b` of two `final int`s is exactly an `int`, and `not x` is always
/// exactly a `bool`
pub fn builtin_scalar_kinds(
    model: &SemanticModel<'_>,
    expr: &ast::Expr,
) -> Option<Vec<BuiltinScalar>> {
    /// the scalar an instance of exactly `instance`'s class is
    fn scalar(
        db: &dyn Db,
        instance: crate::types::NominalInstanceType<'_>,
    ) -> Option<BuiltinScalar> {
        match instance.known_class(db)? {
            KnownClass::Bool => Some(BuiltinScalar::Bool),
            KnownClass::Int => Some(BuiltinScalar::Int),
            KnownClass::Float => Some(BuiltinScalar::Float),
            KnownClass::Complex => Some(BuiltinScalar::Complex),
            KnownClass::Str => Some(BuiltinScalar::Str),
            KnownClass::Bytes => Some(BuiltinScalar::Bytes),
            _ => None,
        }
    }

    /// whether `expr` is an operation python carries out itself on values of exactly builtin
    /// scalar types, whose value is then exactly of the builtin type the operation declares
    fn is_builtin_operation(model: &SemanticModel<'_>, expr: &ast::Expr) -> bool {
        let exact = |operand: &ast::Expr| builtin_scalar_kinds(model, operand).is_some();
        match expr {
            ast::Expr::BinOp(bin_op) => exact(&bin_op.left) && exact(&bin_op.right),
            ast::Expr::UnaryOp(unary) => unary.op == ast::UnaryOp::Not || exact(&unary.operand),
            ast::Expr::Compare(compare) => compare.operands.iter().all(exact),
            ast::Expr::BoolOp(bool_op) => bool_op.values.iter().all(exact),
            ast::Expr::If(if_expr) => exact(&if_expr.body) && exact(&if_expr.orelse),
            ast::Expr::Named(named) => exact(&named.value),
            _ => false,
        }
    }

    /// `exact` says whether an instance of a builtin scalar class is known to be of exactly that
    /// class, rather than of one that may be a subclass
    fn collect(
        db: &dyn Db,
        env: &ProgramEnvironment<'_>,
        ty: Type<'_>,
        exact: bool,
        kinds: &mut Vec<BuiltinScalar>,
    ) -> bool {
        let kind = match ty.resolve_type_alias(db) {
            Type::Union(union) => {
                return union
                    .elements(db)
                    .iter()
                    .all(|element| collect(db, env, *element, exact, kinds));
            }
            Type::NominalInstance(instance)
                if exact || instance.class(db, env).class_literal(db).is_final(db) =>
            {
                scalar(db, instance)
            }
            Type::Restricted(restricted)
                if restricted.modifier(db) == ast::helpers::TypeModifier::Final =>
            {
                match restricted.type_argument(db) {
                    Type::NominalInstance(instance) => scalar(db, instance),
                    _ => None,
                }
            }
            Type::NominalInstance(_) => None,
            ty => match ty.as_literal_value_kind() {
                Some(LiteralValueTypeKind::Bool(_)) => Some(BuiltinScalar::Bool),
                Some(LiteralValueTypeKind::Int(_) | LiteralValueTypeKind::IntRange(_)) => {
                    Some(BuiltinScalar::Int)
                }
                Some(LiteralValueTypeKind::Float(_)) => Some(BuiltinScalar::Float),
                Some(LiteralValueTypeKind::Complex(_)) => Some(BuiltinScalar::Complex),
                Some(
                    LiteralValueTypeKind::String(_)
                    | LiteralValueTypeKind::LiteralString
                    | LiteralValueTypeKind::Template(_),
                ) => Some(BuiltinScalar::Str),
                Some(LiteralValueTypeKind::Bytes(_)) => Some(BuiltinScalar::Bytes),
                Some(LiteralValueTypeKind::Enum(_)) | None => None,
            },
        };
        let Some(kind) = kind else {
            return false;
        };
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
        true
    }

    let ty = expr.inferred_type(model)?;
    let env = model.program_environment();
    let exact = is_builtin_operation(model, expr);
    let mut kinds = Vec::new();
    (collect(model.db(), &env, ty, exact, &mut kinds) && !kinds.is_empty()).then_some(kinds)
}

/// whether `parameter` of the function `definition` defines is the regular expression of one of
/// python's `re` functions — the `pattern` of `re.compile`, `re.match`, `re.sub` and the others
/// that compile one — so that a string handed to it is written in python's regular expression
/// syntax
pub fn is_re_pattern_parameter<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    parameter: &str,
) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return false;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    parameter == "pattern"
        && crate::types::regex::RegexCall::from_name(function.node(&module).name.as_str()).is_some()
        && ty_module_resolver::file_to_module(db, definition.program_file(db).resolver_file(db))
            .and_then(|module| module.known(db))
            == Some(ty_module_resolver::KnownModule::Re)
}

/// whether `invalid-regex` checks the pattern `call` hands one of python's `re` functions, which
/// it does where the rule is on for the file and not suppressed for the pattern, the pattern's
/// text is a literal the checker reads, and the call's flags say whether it is verbose: it then
/// compiles the pattern as `re` would, and reports what `re` would refuse
///
/// an editor that injects its own regular expression support into the pattern can leave the
/// errors to `by` there, and report its own anywhere else
pub fn invalid_regex_checks_pattern(model: &SemanticModel<'_>, call: &ast::ExprCall) -> bool {
    let db = model.db();
    if !db
        .rule_selection(model.file())
        .is_enabled(LintId::of(&crate::types::diagnostic::INVALID_REGEX))
    {
        return false;
    }
    let Some(Type::FunctionLiteral(function)) = call.func.inferred_type(model) else {
        return false;
    };
    if crate::types::regex::RegexCall::from_name(function.name(db).as_str()).is_none()
        || ty_module_resolver::file_to_module(db, function.program_file(db).resolver_file(db))
            .and_then(|module| module.known(db))
            != Some(ty_module_resolver::KnownModule::Re)
    {
        return false;
    }
    let Some(pattern) = call.arguments.find_argument_value("pattern", 0) else {
        return false;
    };
    // a suppression anywhere in the pattern hides what the rule reports there
    if crate::suppression::suppressions(db, model.python_file())
        .find_suppression(
            pattern.range(),
            LintId::of(&crate::types::diagnostic::INVALID_REGEX),
        )
        .is_some()
    {
        return false;
    }
    let Some(pattern_ty) = pattern.inferred_type(model) else {
        return false;
    };
    let env = model.program_environment();
    if crate::types::regex::pattern_source(db, &env, pattern_ty).is_none() {
        return false;
    }
    let flags = function
        .signature(db)
        .overloads
        .iter()
        .find_map(|signature| signature.parameters().keyword_by_name("flags"))
        .and_then(|(index, _)| call.arguments.find_argument_value("flags", index));
    crate::types::regex::verbose_flag(db, flags, &mut |operand| {
        operand.inferred_type(model).unwrap_or(Type::unknown())
    })
    .is_some()
}

/// whether `expr` evaluates to a module, so that reading an attribute of it looks the name up
/// in the module's namespace and runs nothing
pub fn is_module_value(model: &SemanticModel<'_>, expr: &ast::Expr) -> bool {
    matches!(expr.inferred_type(model), Some(Type::ModuleLiteral(_)))
}

/// the file of the module `expr` evaluates to: `blog.urls` after `import blog.urls`
pub fn module_value_file(model: &SemanticModel<'_>, expr: &ast::Expr) -> Option<File> {
    match expr.inferred_type(model)? {
        Type::ModuleLiteral(module) => module.module(model.db()).file(model.db()),
        _ => None,
    }
}

/// The function `definition` defines as written, beneath any decorator, which is where a
/// `raises` clause would go.
fn undecorated_function<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<FunctionType<'db>> {
    let inference = infer_definition_types(db, definition);
    match inference
        .undecorated_type()
        .unwrap_or_else(|| inference.binding_type(definition))
    {
        Type::FunctionLiteral(function) => Some(function),
        _ => None,
    }
}

/// The exception set inferred for the function `definition` defines, when it has no
/// `raises` clause and can raise something. It is the function as written that is
/// asked, beneath any decorator, since that is where the clause would go.
pub fn inferred_raises<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
) -> Option<Type<'db>> {
    let literal = undecorated_function(db, definition)?.literal(db);
    let overloads = || literal.iter_overloads_and_implementation(db);

    // the source already says what a declared function raises
    if overloads()
        .any(|overload| crate::types::exceptions::declared_exceptions(db, overload).is_some())
    {
        return None;
    }

    // resolving the set follows every call into its callee, so a body that
    // cannot raise anything is answered from its own effects alone. that keeps
    // the common case — a hint on a function that does not raise — off the call
    // graph entirely
    if overloads()
        .all(|overload| crate::types::exceptions::body_exception_effects(db, overload).is_empty())
    {
        return None;
    }

    let raised = crate::types::exceptions::as_written(
        db,
        env,
        crate::types::exceptions::function_raised_exceptions(db, env, literal),
    );
    (!raised.is_never()).then_some(raised)
}

/// basedpython-ui: one observable a function reads while composing, as the
/// IDE shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateRead {
    /// the place as it is written: the root name and the attribute path read
    /// from it (`count`, `self.model.count`)
    pub name: String,
    /// where the root name is declared
    pub declaration: FileRange,
}

/// basedpython-ui: the observables a function or a `derived` computation
/// reads while composing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InferredStateReads {
    /// the reads, in declaration order of their roots
    pub reads: Vec<StateRead>,
    /// whether a callee could not be followed, so the set may be missing
    /// something — shown as `…`
    pub opaque: bool,
}

impl InferredStateReads {
    fn from_reads(db: &dyn Db, reads: &crate::types::state_reads::StateReads<'_>) -> Self {
        Self {
            reads: reads
                .places
                .iter()
                .map(|place| StateRead {
                    name: place.display_name(),
                    declaration: place.declaration(db),
                })
                .collect(),
            opaque: reads.opaque,
        }
    }
}

/// basedpython-ui: the observables a call to `function` reads while
/// composing, when it reads any.
///
/// A set with nothing in it but the opaque marker is shown for a composable
/// alone: that its dependencies cannot be seen is worth saying of a
/// composition, while a plain `def` that reaches a `dynamic` value — every
/// `main` that starts an app does — would only be told what it already knows.
///
/// Resolving the set follows every call into its callee, so a body whose own
/// effects are empty is answered without touching the call graph — which keeps
/// the common case, a `def` that composes nothing, cheap.
pub fn inferred_state_reads<'db>(
    db: &'db dyn Db,
    function: Type<'db>,
) -> Option<InferredStateReads> {
    let Type::FunctionLiteral(function) = function else {
        return None;
    };
    let literal = function.literal(db);
    if literal
        .iter_overloads_and_implementation(db)
        .all(|overload| crate::types::state_reads::body_state_read_effects(db, overload).is_empty())
    {
        return None;
    }

    let reads = crate::types::state_reads::function_state_reads(db, literal);
    let shown = !reads.places.is_empty()
        || (reads.opaque && crate::types::dedicated::basedpython_ui::is_composable(db, function));
    shown.then(|| InferredStateReads::from_reads(db, &reads))
}

/// basedpython-ui: what the computation of a `derived(lambda: ...)` or
/// `remember(lambda: ...)` call depends on — the observables the lambda's body
/// reads, its callees followed. `None` for any other call, for a computation
/// that is not written as a lambda, and when nothing is read.
pub fn inferred_derived_dependencies(
    model: &SemanticModel<'_>,
    call: &ast::ExprCall,
) -> Option<InferredStateReads> {
    let db = model.db();
    let callee = call.func.inferred_type(model)?;
    if !matches!(
        callee
            .as_function_literal()
            .and_then(|function| function.known(db)),
        Some(KnownFunction::BasedpythonUiDerived | KnownFunction::BasedpythonUiRemember)
    ) {
        return None;
    }
    let ast::Expr::Lambda(lambda) = call.arguments.find_argument_value("compute", 0)? else {
        return None;
    };

    let program_file = model.program_file();
    let index = semantic_index(db, program_file);
    let module = parsed_module(db, program_file.python_file(db)).load(db);
    let reads =
        crate::types::state_reads::lambda_state_reads(db, program_file, index, &module, lambda);
    (!reads.is_empty()).then(|| InferredStateReads::from_reads(db, &reads))
}

/// basedpython-ui: the composition scopes a state write invalidates, as the
/// IDE shows them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InferredInvalidations {
    /// the scopes, in declaration order with the write's own file first, each
    /// named as the runtime's trace names it — the composable's name, `root`,
    /// the name a `derived` is bound to — and navigable to its declaration
    pub scopes: Vec<StateRead>,
    /// whether a reader may have been missed — a caller or a reader of a
    /// module-level slot in another file, a callee that cannot be followed —
    /// shown as `…`
    pub opaque: bool,
    /// where the last write of the site is spelled, for placing the hint on
    /// its line
    pub anchor: TextRange,
}

/// basedpython-ui: the composition scopes the observable writes of `site`
/// invalidate — the composables, root blocks and `derived` computations whose
/// composition depends on what is written. `None` when the site writes no
/// observable, and for a write made while composing, which is a diagnostic
/// rather than something to trace.
///
/// An empty set is an answer: a write nobody observes is worth seeing.
pub fn inferred_invalidations(
    model: &SemanticModel<'_>,
    site: WriteSite<'_>,
) -> Option<InferredInvalidations> {
    let db = model.db();
    let invalidations =
        crate::types::state_invalidations::site_invalidations(db, model.program_file(), site)?;
    Some(InferredInvalidations {
        scopes: invalidations
            .scopes
            .iter()
            .map(|scope| StateRead {
                name: scope.name.to_string(),
                declaration: FileRange::new(scope.file(db), scope.declaration),
            })
            .collect(),
        opaque: invalidations.opaque,
        anchor: invalidations.anchor,
    })
}

/// basedpython-ui: whether a composable parameter of type `ty` is *stable* —
/// deeply immutable, or a read-only view of immutable elements — so that two
/// equal arguments let the runtime skip the composable. `None` when nothing is
/// known of the type, which says nothing about the parameter.
pub fn parameter_stability<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<bool> {
    if ty.is_unknown() {
        return None;
    }
    Some(crate::types::immutability::is_stable_parameter_type(
        db, env, ty,
    ))
}

/// basedpython-ui: whether `function` is decorated with the framework's
/// `@composable`.
pub fn is_composable_function<'db>(db: &'db dyn Db, function: Type<'db>) -> bool {
    function.as_function_literal().is_some_and(|function| {
        crate::types::dedicated::basedpython_ui::is_composable(db, function)
    })
}

/// basedpython: the variance ty infers for the type parameter named `name` of
/// the generic `owner`, in its surface spelling (`out` / `in` / `in out`).
///
/// Returns `None` when `owner` is not a generic class or type alias, has no such
/// type parameter, or the inferred variance is bivariant — basedpython has no
/// spelling for that, so there is nothing to hint.
pub fn inferred_type_param_variance<'db>(
    db: &'db dyn Db,
    owner: Type<'db>,
    name: &str,
) -> Option<ast::Variance> {
    let bound_typevar = generic_context_of(db, owner)?
        .variables(db)
        .find(|variable| variable.name(db) == name)?;

    match bound_typevar.variance(db) {
        TypeVarVariance::Covariant => Some(ast::Variance::Covariant),
        TypeVarVariance::Contravariant => Some(ast::Variance::Contravariant),
        TypeVarVariance::Invariant => Some(ast::Variance::Invariant),
        TypeVarVariance::Bivariant => None,
    }
}

/// The `.value` the enum `class` gives its member `name` when the declaration
/// does not write one — python's `auto()`, and a based enum's `case` variant,
/// both of which leave the value to the enum machinery.
///
/// The result is only as precise as ty's model of the enum: a member whose value
/// ty cannot pin down comes back as the widened type (`int`), so a caller that
/// wants to show the value must ask for a literal one.
///
/// Returns `None` when `class` is not an enum, or `name` is not a member of it
/// whose value the enum generates.
pub fn implicit_enum_member_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
    name: &str,
) -> Option<Type<'db>> {
    let Type::ClassLiteral(class) = class else {
        return None;
    };

    let metadata = enum_metadata(db, class)?;
    let name = Name::new(name);
    if !metadata.auto_members.contains(&name) {
        return None;
    }

    metadata.value_type(db, env, &name)
}

/// basedpython: the superclass whose member the method `function` overrides,
/// when it is a method that is not already marked `override`
///
/// the first superclass the override checks' walk up the MRO,
/// `overridden_declarations`, finds, which is the one `missing-override-decorator`
/// names, so the hint appears exactly where writing `override` would silence
/// that lint
pub fn inferred_override<'db>(
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
) -> Option<InferredOverride<'db>> {
    let db = model.db();
    let env = model.program_environment();
    let definition = function.definition(model);
    let Type::FunctionLiteral(function_type) = binding_type(db, definition) else {
        return None;
    };
    if function_type.has_known_decorator(db, FunctionDecorators::OVERRIDE)
        || is_constructor_like_method(&function.name)
    {
        return None;
    }

    let class = declaring_class(db, definition)?;
    overridden_declarations(db, &env, class, &function.name.id)
        .into_iter()
        .find_map(|step| match step {
            OverrideStep::Overrides(OverriddenDeclaration { superclass, .. }) => {
                Some(InferredOverride {
                    superclass: Type::from(superclass),
                    superclass_name: superclass.name(db).clone(),
                })
            }
            OverrideStep::Dynamic | OverrideStep::TypedDict => None,
        })
}

/// basedpython: the superclass member a method overrides without saying so, see
/// [`inferred_override`]
#[derive(Debug, Clone)]
pub struct InferredOverride<'db> {
    /// the superclass that declares the member
    pub superclass: Type<'db>,
    /// what the superclass is called, as its `class` statement names it
    pub superclass_name: Name,
}

/// basedpython: the member a method overrides, named the way a reader looks it up —
/// `Animal.speak` — after the first superclass the override checks' walk up the MRO finds, as
/// [`inferred_override`] does. `None` when `function` is not a method, or overrides nothing
fn overridden_member_name(
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
) -> Option<String> {
    let db = model.db();
    let env = model.program_environment();
    let class = declaring_class(db, function.definition(model))?;
    overridden_declarations(db, &env, class, &function.name.id)
        .into_iter()
        .find_map(|step| match step {
            OverrideStep::Overrides(OverriddenDeclaration { superclass, .. }) => {
                Some(format!("{}.{}", superclass.name(db), function.name.id))
            }
            OverrideStep::Dynamic | OverrideStep::TypedDict => None,
        })
}

/// basedpython: where an unannotated parameter's type comes from, when it comes from something
/// other than its own source, see [`inherited_parameter_source`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParameterTypeSource {
    /// the overloads the `def` implements, of the function named
    Overloads(Name),
    /// the method it overrides, named as `Class.method`
    Method(String),
}

/// basedpython: where the type [`inherited_parameter_annotation`] answers for `parameter` comes
/// from, in the order the signature takes it: the overloads a `def` implements first, then the
/// method it overrides. `None` when it comes from neither — what a decorator accepts
pub fn inherited_parameter_source(
    model: &SemanticModel<'_>,
    parameter: &ast::Parameter,
) -> Option<ParameterTypeSource> {
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    let definition = index.try_definition(db, parameter)?;
    let function = nearest_enclosing_function(db, index, definition.scope(db))?;
    let (overloads, implementation) = function.overloads_and_implementation(db);
    if !overloads.is_empty() && implementation.is_some() {
        return Some(ParameterTypeSource::Overloads(function.name(db).clone()));
    }
    let module = parsed_module(
        db,
        crate::types::context::chosen_python_file(db, model.file()),
    )
    .load(db);
    let function_node = definition.scope(db).node(db).as_function()?.node(&module);
    overridden_member_name(model, function_node).map(ParameterTypeSource::Method)
}

/// basedpython: the method the default [`inherited_parameter_default`] answers for a parameter of
/// `function` comes from, named as `Class.method`
pub fn inherited_default_source(
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
) -> Option<String> {
    overridden_member_name(model, function)
}

/// basedpython: each place in the body of the function `function` that an exception escapes
/// from, with what escapes there — a `raise`, an `assert`, or a call whose exceptions are not all
/// caught around it — in source order: the parts the set [`inferred_raises`] answers is the union
/// of. empty where it answers nothing
pub fn inferred_raise_sites<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Vec<(TextRange, Type<'db>)> {
    let Some(function) = undecorated_function(db, definition) else {
        return Vec::new();
    };
    let env = ProgramEnvironment::from_file(function.literal(db).last_definition.program_file(db));
    let mut sites: Vec<_> = function
        .literal(db)
        .iter_overloads_and_implementation(db)
        .flat_map(|overload| crate::types::exceptions::inferred_exception_sites(db, overload))
        .map(|(range, raised)| {
            (
                range,
                crate::types::exceptions::as_written(db, &env, raised),
            )
        })
        .collect();
    sites.sort_by_key(|(range, _)| range.start());
    sites
}

/// basedpython: a binding or declaration a class body makes of one of the
/// class's members: a `def`, a nested class, an import, or any other name the
/// body binds or declares
#[derive(Debug, Clone)]
pub struct ClassMemberDefinition<'db> {
    definition: Definition<'db>,
    /// the member's name
    pub name: Name,
    /// the name of the class whose body makes the definition
    pub class_name: Name,
    /// where the definition names the member
    pub name_range: TextRange,
}

/// basedpython: every binding and declaration the class bodies of `file` make of
/// their members, as the semantic index records them, in source order
///
/// these are the members the override checks walk: a binding or declaration in
/// code that is never reached makes no member
pub fn class_member_definitions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Vec<ClassMemberDefinition<'db>> {
    let index = semantic_index(db, file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let mut members = Vec::new();
    for scope in index.scope_ids() {
        let Some(class_node) = scope.node(db).as_class() else {
            continue;
        };
        let class_name = &class_node.node(&module).name.id;
        let file_scope = scope.file_scope_id(db);
        let table = index.place_table(file_scope);
        let mut seen = FxHashSet::default();
        for (symbol, declarations, bindings) in
            index.use_def_map(db, file_scope).all_reachable_symbols()
        {
            let name = table.symbol(symbol).name();
            let definitions = declarations
                .filter_map(|declaration| declaration.declaration.definition())
                .chain(bindings.filter_map(|binding| binding.binding.definition()));
            for definition in definitions {
                if !definition.kind(db).is_user_visible() || !seen.insert(definition) {
                    continue;
                }
                members.push(ClassMemberDefinition {
                    definition,
                    name: name.clone(),
                    class_name: class_name.clone(),
                    name_range: definition.focus_range(db, &module).range(),
                });
            }
        }
    }
    members.sort_by_key(|member| member.name_range.start());
    members
}

/// basedpython: the superclass members a class member definition overrides
/// directly, and whether the member is itself abstract
#[derive(Debug, Clone, Default)]
pub struct MemberOverrides<'db> {
    /// whether the member is itself abstract, in the sense of
    /// [`OverriddenMember::is_abstract`]: an abstract member that overrides an
    /// abstract one still leaves it to be implemented
    pub is_abstract: bool,
    /// what it overrides directly, in MRO order
    pub overridden: Vec<OverriddenMember<'db>>,
}

/// basedpython: a superclass member that a class member overrides
#[derive(Debug, Clone)]
pub struct OverriddenMember<'db> {
    /// the superclass that declares the member
    pub superclass: ClassLiteral<'db>,
    /// the superclass's name
    pub superclass_name: Name,
    /// where the superclass's body writes it. for a property, the accessors that
    /// play the overriding `def`'s part when any does: a setter's is the setter.
    /// empty when the superclass synthesizes the member, or declares it only as
    /// an instance attribute in one of its methods
    pub definitions: Vec<ResolvedDefinition<'db>>,
    /// whether the superclass synthesizes the member rather than writing it in
    /// its body, as a dataclass does its `__init__`
    pub synthesized: bool,
    /// whether the member is abstract where the superclass declares it, an
    /// `@abstractmethod` or a protocol method with no implementation, so that a
    /// member overriding it implements it rather than replacing an
    /// implementation: what `abstract-instantiation` counts as abstract
    pub is_abstract: bool,
}

/// basedpython: the superclass members that the class member `member` overrides
/// directly, in MRO order
///
/// what counts as an override is the override checks' own walk up the MRO,
/// `overridden_declarations`, from the class as the checks see it:
/// undecorated, and specialized to its own type parameters. "directly" is what
/// that walk finds less what is reached through what it found first: a member
/// overriding `B.f`, where `B.f` overrides `A.f`, overrides `B.f`, as `A.f` is
/// `B.f`'s to override. a class with several bases that each declare the member
/// overrides each of them
///
/// empty for a member that overrides nothing, including a `private` one, which
/// python mangles into a name of its own
pub fn overridden_members<'db>(
    db: &'db dyn Db,
    member: &ClassMemberDefinition<'db>,
) -> MemberOverrides<'db> {
    let ClassMemberDefinition {
        definition, name, ..
    } = member;
    let env = ProgramEnvironment::from_scope(definition.scope(db));
    let Some(class) = declaring_class(db, *definition) else {
        return MemberOverrides::default();
    };

    // a getter overrides a getter and a setter a setter
    let accessor_role = if matches!(definition.kind(db), DefinitionKind::Function(_))
        && let Some(property) = binding_type(db, *definition).as_property_instance()
    {
        property.accessor_role(db, *definition)
    } else {
        None
    };

    let mut overridden: Vec<OverriddenMember<'db>> = Vec::new();
    let mut found: Vec<ClassType<'db>> = Vec::new();
    for step in overridden_declarations(db, &env, class, name) {
        let OverrideStep::Overrides(OverriddenDeclaration {
            superclass,
            symbol,
            synthesized,
            ..
        }) = step
        else {
            continue;
        };
        // reached through a member already found, which overrides it in turn
        if found
            .iter()
            .any(|nearer| nearer.is_subclass_of(db, &env, superclass))
        {
            continue;
        }
        found.push(superclass);
        let is_abstract = is_abstract_in(db, &env, superclass, name);
        let definitions = symbol
            .map(|(scope, symbol)| {
                let written = written_member_definitions(db, scope, symbol, accessor_role);
                if written.is_empty() {
                    // a setter overriding a property whose superclass has only a
                    // getter overrides that property all the same
                    written_member_definitions(db, scope, symbol, None)
                } else {
                    written
                }
            })
            .unwrap_or_default();
        let superclass = superclass.class_literal(db);
        overridden.push(OverriddenMember {
            superclass,
            superclass_name: superclass.name(db).clone(),
            definitions,
            synthesized,
            is_abstract,
        });
    }
    MemberOverrides {
        is_abstract: is_abstract_in(db, &env, class, name),
        overridden,
    }
}

/// where a superclass's body, `scope`, writes its member `symbol`: each `def`,
/// nested class, import or name the body binds or declares it with, a `def`
/// with overloads as its implementation. for a property, only the accessors
/// that play `accessor_role`'s part
fn written_member_definitions<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    symbol: ScopedSymbolId,
    accessor_role: Option<PropertyAccessorRole>,
) -> Vec<ResolvedDefinition<'db>> {
    let use_def = use_def_map(db, scope);
    reachable_implementation_definitions(
        db,
        use_def
            .reachable_symbol_declarations(symbol)
            .filter_map(|declaration| declaration.declaration.definition())
            .chain(
                use_def
                    .reachable_symbol_bindings(symbol)
                    .filter_map(|binding| binding.binding.definition()),
            ),
    )
    .into_iter()
    .filter(|definition| property_accessor_role_matches(db, *definition, accessor_role))
    .filter_map(|definition| match definition.kind(db) {
        DefinitionKind::Function(_) => member_implementation_definition(db, definition),
        _ => Some(ResolvedDefinition::Definition(definition)),
    })
    .collect()
}

/// the class whose body makes `definition`, as the override checks see it:
/// undecorated, and specialized to its own type parameters. `None` when
/// `definition` is not made in a class body
fn declaring_class<'db>(db: &'db dyn Db, definition: Definition<'db>) -> Option<ClassType<'db>> {
    let scope = definition.scope(db);
    let class_node = scope.node(db).as_class()?;
    let class = semantic_index(db, scope.program_file(db)).try_definition(db, class_node)?;
    Some(original_class_type(db, class)?.identity_specialization(db))
}

/// whether `class`'s own member `name`, as its body leaves it bound, is abstract
fn is_abstract_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    name: &Name,
) -> bool {
    class
        .own_class_member(db, env, None, name)
        .ignore_possibly_undefined()
        .is_some_and(|ty| type_as_abstract_method(db, ty, class).is_some())
}

/// The enum members `target` admits under their bare name, each as its name
/// and type.
///
/// basedpython resolves a bare `Red` against the type expected at the
/// position, so a completion list there should offer what that resolution
/// would accept. Every enum reachable through the expected type contributes
/// its members — a union of enums contributes all of them.
pub fn context_sensitive_members<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    target: Type<'db>,
) -> Vec<(Name, Type<'db>)> {
    let mut members = Vec::new();
    let mut seen = FxHashSet::default();
    let _ = for_each_candidate(db, env, target, &mut |candidate| {
        for base in candidate.iter_mro(db).filter_map(ClassBase::into_class) {
            let Some(enum_class) = base.class_literal(db).into_enum_class(db) else {
                continue;
            };
            for name in enum_class.member_names(db) {
                if seen.insert(name.clone()) {
                    members.push((
                        name.clone(),
                        Type::enum_literal(EnumLiteralType::new(db, enum_class, name.clone())),
                    ));
                }
            }
        }
        ControlFlow::Continue(())
    });
    members
}

/// The extension members that apply to `receiver`, each as its name and the
/// type it has once bound to that receiver.
///
/// `resolve_extension_member` answers for one name at a time, which is what
/// type inference needs; a completion list needs the whole set, so this walks
/// every applicable extension's body and asks about each name it declares.
pub fn extension_members<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    receiver: Type<'db>,
) -> Vec<(Name, Type<'db>)> {
    let visible = VisibleExtensions::In(ProgramFile::new(db, file, env.program(db)));
    let extensions = visible.extensions(db).iter().copied();
    extension_member_names(db, env, visible, extensions, receiver, |_| true)
        .into_iter()
        .filter_map(|name| {
            let resolution = resolve_extension_member(db, env, file, receiver, &name)?;
            Some((name, resolution.ty))
        })
        .collect()
}

/// The extension members the receiver of `node` would have if the file imported `module`,
/// and doesn't have now, each as its name and the type it has once bound to the receiver.
///
/// Only the names `wanted` accepts are considered. Each member is one the module itself
/// makes the difference to: it declares the member, or the conformance the receiver reaches
/// the member through. What the import could not make the attribute mean is left out:
///
/// - a name the receiver already has, since an extension never shadows a declared member
/// - a name two extensions would then supply, which is an error to read
/// - a member that isn't public, which is not for another module to use
///
/// So is every member of a module whose import would rebind a name of the file's.
pub fn extension_members_gained_by_import<'db>(
    model: &SemanticModel<'db>,
    node: &ast::ExprAttribute,
    module: Module<'db>,
    wanted: impl Fn(&str) -> bool,
) -> Vec<(Name, Type<'db>)> {
    let db = model.db();
    let env = &model.program_environment();
    let program_file = model.program_file();
    let file = model.file();
    let Some(module_file) = module.file(db) else {
        return Vec::new();
    };
    let (Some(receiver), Some(scope)) = (
        model.attribute_receiver_type(node),
        model.scope(node.into()),
    ) else {
        return Vec::new();
    };
    let Some(with_import) = ExtensionsWithImport::new(db, program_file, module.name(db)) else {
        return Vec::new();
    };
    let visible = VisibleExtensions::WithImport(&with_import);
    let supplying = with_import.supplying(db, module_file);
    let names = extension_member_names(db, env, visible, supplying, receiver, wanted);
    if names.is_empty() || import_would_rebind(db, program_file, module.name(db)) {
        return Vec::new();
    }
    let scope = scope.to_scope_id(db, program_file);
    names
        .into_iter()
        .filter_map(|name| {
            let resolutions = resolve_visible_extension_members(db, env, visible, receiver, &name);
            let [resolution] = resolutions.as_slice() else {
                return None;
            };
            let gained = resolution
                .relied_on()
                .any(|extension| extension.file(db) == module_file)
                && resolution
                    .extension
                    .member_visibilities(db)
                    .get(&name)
                    .is_none_or(|visibility| *visibility == MemberVisibility::Public)
                && receiver.member(db, env, &name).place.is_undefined()
                && resolve_extension_member(db, env, file, receiver, &name).is_none()
                && receivers::resolve_receiver_attribute_in_scope(
                    db, env, file, scope, receiver, &name,
                )
                .is_none();
            gained.then_some((name, resolution.ty))
        })
        .collect()
}

/// Whether an `import` of `module` at the top of `file` would take over a name that already means
/// something else there: one the file binds, or a builtin. `import a.b` binds `a`, so another
/// import of a module in `a` is no conflict.
fn import_would_rebind<'db>(db: &'db dyn Db, file: ProgramFile<'db>, module: &ModuleName) -> bool {
    let bound = module.first_component();
    match crate::place::global_symbol(db, file, bound)
        .place
        .ignore_possibly_undefined()
    {
        None => {
            !crate::place::implicit_builtins_symbol(db, &ProgramEnvironment::from_file(file), bound)
                .place
                .is_undefined()
        }
        Some(Type::ModuleLiteral(existing)) => existing.module(db).name(db).as_str() != bound,
        Some(_) => true,
    }
}

/// The names those of `extensions` that can apply to `receiver` declare, among those
/// `wanted` accepts, each once.
fn extension_member_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    visible: VisibleExtensions<'_, 'db>,
    extensions: impl Iterator<Item = StaticClassLiteral<'db>>,
    receiver: Type<'db>,
    wanted: impl Fn(&str) -> bool,
) -> Vec<Name> {
    let mut names = Vec::new();
    let mut seen = FxHashSet::default();
    // whether an extension can supply anything for this receiver does not depend
    // on the member name, so it is asked once per extension rather than once per
    // name. Without it a file's extensions cost each other: every name any of
    // them declares re-walked all of them, which is quadratic in the number of
    // `extension` blocks in the file and paid even by blocks extending some
    // unrelated type
    let receiver_class = receiver
        .erase_restriction(db)
        .nominal_class(db, env)
        .or_else(|| receiver.to_class_type(db));
    for extension in extensions {
        if let Some(receiver_class) = receiver_class
            && !extension_can_apply(db, env, visible, extension, receiver_class)
        {
            continue;
        }
        for member in all_end_of_scope_members(db, extension.body_scope(db)) {
            let name = member.member.name;
            if wanted(&name) && seen.insert(name.clone()) {
                names.push(name);
            }
        }
    }
    names
}

/// A superclass member a class does not define, and could override.
pub struct OverridableMember<'db> {
    /// The member's name.
    pub name: Name,
    /// The `def` header the override would be written with, without its `def`
    /// keyword or trailing colon.
    pub signature: String,
    /// The class the member is inherited from.
    pub superclass: Name,
    /// The member's type, for the completion's own display.
    pub ty: Type<'db>,
}

/// The superclass members `class` inherits without defining, each with the
/// header an override of it would be written with.
///
/// basedpython writes an override with the `override` modifier, and an IDE
/// that offers the members can write the whole signature down — the one thing
/// about an override that is not worth typing out. `object`'s members are left
/// out: everything inherits them, and almost nothing means to override them.
pub fn overridable_members<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
) -> Vec<OverridableMember<'db>> {
    let Type::ClassLiteral(class) = class else {
        return Vec::new();
    };
    let mut seen: FxHashSet<Name> = FxHashSet::default();
    let mut members = Vec::new();

    // the mro opens with the class itself, whose names seed `seen`: a name it
    // already binds is not one it is about to add, and after that the first
    // superclass to declare a name is the one an override would be against
    for (depth, superclass) in class
        .default_specialization(db)
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .enumerate()
    {
        let Some((literal, _)) = superclass.static_class_literal_and_specialization(db) else {
            continue;
        };
        let inherited = depth > 0;
        // everything inherits `object`'s members and almost nothing means to
        // override them
        if inherited && literal.is_known(db, KnownClass::Object) {
            continue;
        }
        let superclass_name = literal.name(db).clone();
        for member in all_end_of_scope_members(db, literal.body_scope(db)) {
            let name = member.member.name;
            if !seen.insert(name.clone())
                || !inherited
                || is_constructor_like_method(&name)
                || is_mangled_private(&name)
            {
                continue;
            }
            let Place::Defined(defined) = superclass
                .own_class_member(db, env, None, &name)
                .inner
                .place
            else {
                continue;
            };
            let Type::FunctionLiteral(function) = defined.ty else {
                continue;
            };
            let Some(signature) = function
                .signature(db)
                .overloads
                .iter()
                .next()
                .map(|overload| {
                    overload
                        .display_with(
                            db,
                            env,
                            crate::types::DisplaySettings::default().disallow_signature_name(),
                        )
                        .to_string()
                })
            else {
                continue;
            };
            members.push(OverridableMember {
                name,
                signature,
                superclass: superclass_name.clone(),
                ty: defined.ty,
            });
        }
    }
    members
}

/// whether `class` or a class in its MRO, `object` included, binds `name`: a member an instance
/// of it has without the class declaring one
///
/// what an editor asks before offering to declare a special method the class does not have yet,
/// such as `__exit__`: one the class already has, through a superclass, is an override instead
pub fn class_binds_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: Type<'db>,
    name: &str,
) -> bool {
    let Type::ClassLiteral(class) = class else {
        return false;
    };
    let name = Name::new(name);
    class
        .default_specialization(db)
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .any(|class| {
            !class
                .own_class_member(db, env, None, &name)
                .inner
                .place
                .is_undefined()
        })
}

/// basedpython: the module `name` is taken from when, written bare in a type expression of
/// `file`, it means what defines `ty`: a name the language makes available in a `.by` file
/// without an import, as it does `typing`'s `Iterator`, so that writing `ty` there needs no import
/// unless the file binds `name` to something else
pub fn implicit_type_name_module<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    name: &str,
    ty: Type<'db>,
) -> Option<&'static str> {
    if !file.file(db).source_type(db).is_basedpython() {
        return None;
    }
    let implicit = implicit_name(name)?;
    if !implicit.position.admits(true) {
        return None;
    }
    let Place::Defined(member) = implicit.resolve(db, env).place else {
        return None;
    };
    let definition = member.ty.definition(db, env)?;
    if Some(definition) != ty.definition(db, env) {
        return None;
    }
    implicit
        .resolving_module(db, env)
        .map(ty_module_resolver::KnownModule::as_str)
}

/// the public module that the distribution installing `module`, a private module, exports what
/// defines `ty` from under `name`, which is where a program imports it from: `pytest` exports
/// `_pytest.fixtures.FixtureRequest` as `FixtureRequest`
///
/// the candidates are the public top-level modules the same distribution installs, as its
/// `RECORD` lists them, of which the first by name whose `name` resolves to that definition.
/// `None` for a module that is not private or that no distribution installs, and when none of
/// them exports it
pub fn public_reexporting_module<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    module: Module<'db>,
    name: &str,
    ty: Type<'db>,
) -> Option<Module<'db>> {
    if !module.name(db).is_private() {
        return None;
    }
    let resolver_environment = env.resolver_environment(db);
    let index = ty_module_resolver::distribution_index(db, resolver_environment);
    let owners = index.owners_of(db, module);
    if owners.is_empty() {
        return None;
    }
    let definition = ty.definition(db, env)?;
    index
        .top_levels_installed_by(owners)
        .into_iter()
        .filter_map(ModuleName::new)
        .filter(|public| !public.is_private())
        .filter_map(|public| resolve_module_confident(db, resolver_environment, &public))
        .find(|public| {
            let Some(file) = public.file(db) else {
                return false;
            };
            let globals = ModuleGlobals::File(ProgramFile::new(db, file, env.program(db)));
            let Place::Defined(member) = imported_symbol(db, env, globals, name, None).place else {
                return false;
            };
            member.ty.definition(db, env).as_ref() == Some(&definition)
        })
}

/// basedpython: how a method is reached, which is how a declaration of it says so: `class def`
/// for a classmethod, `static def` for a staticmethod
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InheritedMethodKind {
    Instance,
    Class,
    Static,
}

/// basedpython: what the method `definition`, a `def` written in a class body, is passed as its
/// first parameter: from its decorators as the checker resolves them, under whatever name they
/// are bound to, and from the methods python makes static or class methods by their name alone,
/// `__new__`, `__init_subclass__` and `__class_getitem__`. `None` for a definition that is not a
/// `def`
pub fn method_kind_of<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<InheritedMethodKind> {
    let function = infer_definition_types(db, definition).function_type(definition)?;
    Some(if function.is_staticmethod(db) {
        InheritedMethodKind::Static
    } else if function.is_classmethod(db) {
        InheritedMethodKind::Class
    } else {
        InheritedMethodKind::Instance
    })
}

/// basedpython: whether `ty` is the builtin class `super`, or the bound super object
/// basedpython's `super` keyword evaluates to
pub fn is_super(db: &dyn Db, ty: Type<'_>) -> bool {
    match ty {
        Type::ClassLiteral(class) => class.known(db) == Some(KnownClass::Super),
        Type::BoundSuper(_) => true,
        _ => false,
    }
}

/// basedpython: a method a class inherits and does not define itself, with everything a
/// declaration overriding it has to say
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about the method"
)]
pub struct InheritedMethod<'db> {
    /// the method's name
    pub name: Name,
    /// the name of the superclass the class inherits it from: the first in its MRO to bind
    /// the name
    pub superclass_name: Name,
    /// the module that declares the superclass, when a module name reaches it
    pub superclass_module: Option<ModuleName>,
    /// an instance of the superclass, specialized the way the class specializes it: what a
    /// static method, which has no `super` to call it through, names it by
    pub superclass_instance: Type<'db>,
    /// whether it is abstract where the class inherits it from, and so left for the class to
    /// implement: what `abstract-instantiation` counts as abstract
    pub is_abstract: bool,
    pub kind: InheritedMethodKind,
    /// whether it is an `async def` whose call returns a coroutine, which an override awaits.
    /// an async generator is not one: an override returns the generator its call returns
    pub is_async: bool,
    /// whether it is `protected`, which an override has to say again: a plain declaration over
    /// an inherited `protected` member is `invalid-override-visibility`
    pub is_protected: bool,
    /// its signature as the class inherits it, specialized the way the class specializes the
    /// superclass. one per overload for an overloaded method, otherwise one
    pub signatures: Vec<InheritedSignature<'db>>,
    /// whether it is overloaded, so that [`Self::signatures`] are its overloads
    pub is_overloaded: bool,
}

/// basedpython: one signature of an [`InheritedMethod`], in the parts a declaration writes
#[derive(Debug, Clone)]
pub struct InheritedSignature<'db> {
    /// the type parameters the signature declares itself, in order. empty when it declares
    /// none, and when it declares one a header cannot write with a name alone: a `ParamSpec` or a
    /// variadic pack, whose annotations then go unwritten too
    pub type_params: Vec<InheritedTypeParam<'db>>,
    pub parameters: Vec<InheritedParameter<'db>>,
    /// what it returns. `None` when nothing is worth writing: it returns `None`, which a
    /// basedpython `def` that leaves out its return annotation already says, or nothing is known
    pub returns: Option<Type<'db>>,
    /// whether it is known to return `None`, so that a call to it has nothing to pass on
    pub returns_none: bool,
}

/// basedpython: a type parameter an [`InheritedSignature`] declares
#[derive(Debug, Clone)]
pub struct InheritedTypeParam<'db> {
    /// the type parameter itself, which the signature's types name
    pub typevar: BoundTypeVarInstance<'db>,
    pub name: Name,
    /// the upper bound it is declared with, if any
    pub bound: Option<Type<'db>>,
    /// the constraints it is declared with, if any
    pub constraints: Vec<Type<'db>>,
}

/// basedpython: which of python's parameter kinds an [`InheritedParameter`] is
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InheritedParameterKind {
    PositionalOnly,
    PositionalOrKeyword,
    Variadic,
    KeywordOnly,
    KeywordVariadic,
}

/// basedpython: a parameter of an [`InheritedSignature`]
#[derive(Debug, Clone)]
pub struct InheritedParameter<'db> {
    pub kind: InheritedParameterKind,
    pub name: Name,
    /// the type it is annotated with. `None` for the receiver, whose type is implicit, and for a
    /// parameter whose annotation is nothing a declaration could write: none at all, the
    /// anonymous type parameter an unannotated basedpython parameter opens, or a starred pack
    pub annotation: Option<Type<'db>>,
    /// the default it is declared with, if any
    pub default: Option<InheritedDefault<'db>>,
}

/// basedpython: the default of an [`InheritedParameter`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InheritedDefault<'db> {
    /// a value, written the way a signature writes it: `1`, `"a"`, `None`. an override that
    /// leaves it out inherits it
    Value(String),
    /// an expression rather than a value: `[]`, `make()`. basedpython re-evaluates it on every
    /// call, so there is no value to inherit and an override has to write it out
    Expression(InheritedExpression<'db>),
    /// a default that cannot be written: one with no source, a stub's `...` placeholder, or an
    /// expression reading a name that means nothing where it is written
    Unwritable,
}

/// basedpython: a default expression an override writes out, which it has to write so that each
/// name it reads means what it means where the overridden method is declared
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InheritedExpression<'db> {
    /// as its source writes it
    pub text: String,
    /// the names it reads from the scope it is evaluated in, in source order. a name a lambda or
    /// a comprehension in it binds is its own, and is not one of them
    pub names: Vec<InheritedExpressionName<'db>>,
}

/// basedpython: a name an [`InheritedExpression`] reads
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InheritedExpressionName<'db> {
    /// where it is in [`InheritedExpression::text`]
    pub range: TextRange,
    pub name: Name,
    /// what it means where the expression is written, through any import of it
    pub definitions: Vec<ResolvedDefinition<'db>>,
}

/// basedpython: the methods `class` inherits without defining them, each with what a declaration
/// overriding it has to say, in MRO order of the superclass each is inherited from
///
/// these are the members an editor offers to override or implement. a method is left out when
/// it cannot be overridden: a `final` one, and a `private` one, which python mangles into a name
/// of its own. so are the constructors and the methods they call (`__init__`, `__new__`,
/// `__post_init__`, `__init_subclass__`), which basedpython declares with `init` and which the
/// override checks do not hold to what they override. members other than methods are not
/// offered: an attribute or a property is declared with syntax of its own. unlike
/// [`overridable_members`], `object`'s methods are offered: `__eq__`, `__hash__` and `__repr__`
/// are overridden all the time
///
/// a method is abstract when the nearest declaration of it in the MRO is abstract, which is when
/// `abstract-instantiation` says the class leaves it unimplemented
pub fn inherited_methods<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassLiteral<'db>,
) -> Vec<InheritedMethod<'db>> {
    let class_type = class.identity_specialization(db);
    let unimplemented = class_type.abstract_methods(db);
    let mut seen: FxHashSet<Name> = FxHashSet::default();
    let mut methods = Vec::new();

    // the MRO opens with the class itself, whose names seed `seen`: a name it binds is not one
    // it inherits, and after that the first superclass to bind a name is the one it is inherited
    // from
    for (depth, superclass) in class_type
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .enumerate()
    {
        let Some((literal, _)) = superclass.static_class_literal_and_specialization(db) else {
            continue;
        };
        for member in all_end_of_scope_members(db, literal.body_scope(db)) {
            let name = member.member.name;
            if !seen.insert(name.clone())
                || depth == 0
                || is_constructor_like_method(&name)
                || is_mangled_private(&name)
            {
                continue;
            }
            let Place::Defined(defined) = superclass
                .own_class_member(db, env, None, &name)
                .inner
                .place
            else {
                continue;
            };
            let Type::FunctionLiteral(function) = defined.ty else {
                continue;
            };
            if function.has_known_decorator(db, FunctionDecorators::FINAL)
                || function.has_known_decorator(db, FunctionDecorators::PRIVATE)
            {
                continue;
            }
            let kind = if function.is_staticmethod(db) {
                InheritedMethodKind::Static
            } else if function.is_classmethod(db) {
                InheritedMethodKind::Class
            } else {
                InheritedMethodKind::Instance
            };
            let (overloads, _) = function.overloads_and_implementation(db);
            let signature = function.signature(db);
            // an `async def` that yields is an async generator, whose call returns the generator
            // rather than a coroutine
            let is_async = function.literal(db).last_definition.header(db).is_async
                && signature.overloads.iter().all(|signature| {
                    signature
                        .return_ty
                        .known_specialization(db, env, KnownClass::CoroutineType)
                        .is_some()
                });
            methods.push(InheritedMethod {
                is_abstract: unimplemented.contains_key(&name),
                superclass_name: literal.name(db).clone(),
                superclass_module: ty_module_resolver::file_to_module(
                    db,
                    literal.program_file(db).resolver_file(db),
                )
                .map(|module| module.name(db).clone()),
                superclass_instance: Type::instance(db, env, superclass),
                kind,
                is_async,
                is_protected: function.has_known_decorator(db, FunctionDecorators::PROTECTED),
                is_overloaded: !overloads.is_empty() && signature.overloads.len() > 1,
                signatures: signature
                    .overloads
                    .iter()
                    .map(|signature| inherited_signature(db, env, signature, is_async))
                    .collect(),
                name,
            });
        }
    }
    methods
}

/// `signature` in the parts a declaration writes. an `async def`'s signature returns the coroutine
/// a call makes, and its declaration writes what the coroutine returns
fn inherited_signature<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    signature: &Signature<'db>,
    is_async: bool,
) -> InheritedSignature<'db> {
    let mut type_params = Vec::new();
    for variable in signature
        .generic_context
        .iter()
        .flat_map(|context| context.variables(db))
    {
        let typevar = variable.typevar(db);
        match variable.kind(db) {
            // the receiver's `Self` is implicit, and an unannotated parameter's anonymous
            // type parameter is never written
            TypeVarKind::TypingSelf { .. }
            | TypeVarKind::Pep613Alias
            | TypeVarKind::InferredParameter
            | TypeVarKind::Hole { .. } => {}
            TypeVarKind::LegacyTypeVar | TypeVarKind::Pep695TypeVar => {
                let (bound, constraints) = match typevar.bound_or_constraints(db, env) {
                    Some(TypeVarBoundOrConstraints::UpperBound(bound)) => (Some(bound), Vec::new()),
                    Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                        (None, constraints.elements(db).to_vec())
                    }
                    None => (None, Vec::new()),
                };
                type_params.push(InheritedTypeParam {
                    typevar: variable,
                    name: typevar.name(db).clone(),
                    bound,
                    constraints,
                });
            }
            // a `ParamSpec` or a variadic pack: a header cannot declare one by its name alone,
            // and an annotation naming one is then left out rather than written wrong
            _ => {
                type_params.clear();
                break;
            }
        }
    }

    let parameters = signature
        .parameters()
        .iter()
        .filter_map(|parameter| {
            let (kind, default) = match parameter.kind() {
                ParameterKind::PositionalOnly { .. } => {
                    (InheritedParameterKind::PositionalOnly, true)
                }
                ParameterKind::PositionalOrKeyword { .. } => {
                    (InheritedParameterKind::PositionalOrKeyword, true)
                }
                ParameterKind::Variadic { .. } => (InheritedParameterKind::Variadic, false),
                ParameterKind::KeywordOnly { .. } => (InheritedParameterKind::KeywordOnly, true),
                ParameterKind::KeywordVariadic { .. } => {
                    (InheritedParameterKind::KeywordVariadic, false)
                }
            };
            // a list that repeats `_` is written with the `_`s its author wrote
            let name = if parameter.is_repeated_underscore() {
                Name::new_static("_")
            } else {
                parameter.name()?.clone()
            };
            let annotated = parameter.annotated_type();
            let annotation = (parameter.should_annotation_be_displayed()
                && !parameter.has_starred_annotation()
                && !annotated.is_unknown()
                && !annotated.is_inferred_parameter_hole(db))
            .then_some(annotated);
            let default = default
                .then(|| parameter.default_type(db))
                .flatten()
                .map(|default| inherited_default(db, env, parameter, default));
            Some(InheritedParameter {
                kind,
                name,
                annotation,
                default,
            })
        })
        .collect();

    let returns = if is_async
        && let Some(coroutine) =
            signature
                .return_ty
                .known_specialization(db, env, KnownClass::CoroutineType)
        && let [_, _, returned] = coroutine.types(db)
    {
        *returned
    } else {
        signature.return_ty
    };
    InheritedSignature {
        type_params,
        parameters,
        returns: (!returns.is_none(db) && !returns.is_unknown()).then_some(returns),
        returns_none: returns.is_none(db),
    }
}

/// how `parameter`, whose default is of type `default`, says its default
fn inherited_default<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    parameter: &Parameter<'db>,
    default: Type<'db>,
) -> InheritedDefault<'db> {
    let Some(definition) = parameter.definition() else {
        return default
            .display_default_value(db, env)
            .map_or(InheritedDefault::Unwritable, InheritedDefault::Value);
    };
    // a stub's `...` stands in for a value it does not say
    if is_placeholder_default(db, definition) {
        return InheritedDefault::Unwritable;
    }
    if let Some(value) = default.display_default_value(db, env) {
        return InheritedDefault::Value(value);
    }
    inherited_expression(db, definition)
        .map_or(InheritedDefault::Unwritable, InheritedDefault::Expression)
}

/// the default expression of the parameter `definition` declares, with what each name it reads
/// means where it is written; `None` when it has none, or reads a name that means nothing there
fn inherited_expression<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<InheritedExpression<'db>> {
    let DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(node, _)) =
        definition.kind(db)
    else {
        return None;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let expression = node.node(&module).default()?;
    let program_file = definition.program_file(db);
    let model = SemanticModel::new(db, program_file);
    // a name bound in a scope that is not this one or one around it is bound by a lambda or a
    // comprehension in the expression
    let evaluated_in = model.scope(expression.into())?;
    let index = semantic_index(db, program_file);
    let around: FxHashSet<FileScopeId> = index
        .ancestor_scopes(evaluated_in)
        .map(|(scope, _)| scope)
        .collect();

    let mut names = Vec::new();
    let mut found = Vec::new();
    collect_loaded_names(expression, &mut found);
    for name in found {
        let definitions = definitions_for_name(
            &model,
            name.id.as_str(),
            name.into(),
            ImportAliasResolution::ResolveAliases,
        );
        if definitions.is_empty() {
            return None;
        }
        let is_own = definitions.iter().all(|resolved| {
            matches!(
                resolved,
                ResolvedDefinition::Definition(bound)
                    if bound.program_file(db) == program_file
                        && !around.contains(&bound.file_scope(db))
            )
        });
        if is_own {
            continue;
        }
        names.push(InheritedExpressionName {
            range: name.range() - expression.start(),
            name: name.id.clone(),
            definitions,
        });
    }
    Some(InheritedExpression {
        text: source_text(db, definition.file(db))[expression.range()].to_string(),
        names,
    })
}

/// the names `expression` reads, in source order
fn collect_loaded_names<'a>(expression: &'a ast::Expr, names: &mut Vec<&'a ast::ExprName>) {
    struct Names<'a, 'n> {
        names: &'n mut Vec<&'a ast::ExprName>,
    }
    impl<'a> SourceOrderVisitor<'a> for Names<'a, '_> {
        fn visit_expr(&mut self, expression: &'a ast::Expr) {
            if let ast::Expr::Name(name) = expression
                && name.ctx.is_load()
            {
                self.names.push(name);
            }
            walk_expr(self, expression);
        }
    }
    Names { names }.visit_expr(expression);
}

/// basedpython: the parameters a trailing lambda block binds implicitly, each as
/// its name and the type the callee gives it.
///
/// A callback that declares an implicit receiver (`int.() -> str`) runs
/// *against* a value, so the block binds that receiver, spelled `self`. The
/// argument the callback is passed is bound as `it` — the only binding of an
/// ordinary callback, and the one after the receiver of a receiver callback,
/// which is left out when there is none.
pub fn trailing_lambda_implicit_parameters<'db>(
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
) -> Vec<(&'static str, Option<Type<'db>>)> {
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    let Some(callee) = crate::types::trailing_lambda::block_callee(db, index, function) else {
        return Vec::new();
    };
    // the block has an `it` parameter whatever its callback does, because the lambda the
    // lowering writes always declares one. hinting it is only worth doing when the call
    // fills it — a callback invoked as `fn()` leaves it at its `None` default, and naming
    // it would point the reader at a value that never arrives
    let binds_it = !function.parameters.args.is_empty()
        && crate::types::trailing_lambda::trailing_lambda_passes_it(db, callee) != Some(false);
    let it = binds_it
        .then(|| crate::types::trailing_lambda::trailing_lambda_it_type(db, callee))
        .flatten();

    let Some(receiver) = crate::types::trailing_lambda::trailing_lambda_receiver_type(db, callee)
    else {
        return if binds_it {
            vec![("it", it)]
        } else {
            Vec::new()
        };
    };
    let mut parameters = vec![("self", Some(receiver))];
    parameters.extend(it.map(|it| ("it", Some(it))));
    parameters
}

/// basedpython: the type an unannotated parameter takes from somewhere other than its own
/// source — the method it overrides, or the overloads it implements.
///
/// A parameter nothing else typed opens an anonymous type parameter, which says no more about
/// the value than the missing annotation did, so it is not offered. Neither is the receiver,
/// whose implicit `Self` is never written down.
pub fn inherited_parameter_annotation<'db>(
    model: &SemanticModel<'db>,
    parameter: &ast::Parameter,
) -> Option<Type<'db>> {
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    let definition = index.try_definition(db, parameter)?;
    let function = nearest_enclosing_function(db, index, definition.scope(db))?;

    let signature = function.last_definition_raw_signature(db, ReturnCallableTypeVarScope::Public);
    let matched = declared_parameter(model, definition, signature, parameter)?;

    // an annotation the source wrote is displayed by the source; an implicit receiver and an
    // anonymous hole are the two types a signature holds that were never written anywhere
    if !matched.should_annotation_be_displayed() {
        return None;
    }

    let ty = matched.annotated_type();
    (!ty.is_unknown() && !ty.is_inferred_parameter_hole(db)).then_some(ty)
}

/// the type pytest gives `parameter`, an unannotated parameter of a test or a fixture
pub struct PytestParameterType<'db> {
    pub ty: Type<'db>,
    /// whether a `parametrize` mark passes the parameter its values, rather than a fixture
    pub parametrized: bool,
}

/// the type pytest gives `parameter`, an unannotated parameter of a test or a fixture that pytest
/// fills from the fixture of its name, or of a test whose `parametrize` marks pass it directly,
/// which the checker gives the parameter in the body where no override or default gives it
/// another. `None` where pytest fills it from neither, and where the type is not known or is a
/// gradual one
pub fn pytest_fixture_parameter_type<'db>(
    model: &SemanticModel<'db>,
    parameter: &ast::Parameter,
) -> Option<PytestParameterType<'db>> {
    if parameter.annotation.is_some() {
        return None;
    }
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    let definition = index.try_definition(db, parameter)?;
    let function = nearest_enclosing_function(db, index, definition.scope(db))?;
    let env = model.program_environment();
    let ty = crate::types::dedicated::pytest::injected_parameter_type(
        db,
        &env,
        function,
        parameter.name.as_str(),
    )?;
    Some(PytestParameterType {
        ty,
        parametrized: crate::types::dedicated::pytest::is_parametrized_parameter(
            db,
            function,
            &parameter.name.id,
        ),
    })
}

/// basedpython: `ty`, a type the stub of `function`'s module writes for it, as the runtime
/// `function` reads it: the stub's classes as this module's and its type variables as the
/// function's own. `None` where it names something only the stub has
pub fn stub_type_in_runtime_function<'db>(
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
    ty: Type<'db>,
) -> Option<Type<'db>> {
    let db = model.db();
    let definition = semantic_index(db, model.program_file()).try_definition(db, function)?;
    crate::types::stub_implementation::stub_type_for_function(db, definition, ty)
}

/// basedpython: whether the value of `expr` is a `bool`, as far as its type says. a value of a
/// type nothing is known of may be one
pub fn is_bool_value(model: &SemanticModel<'_>, expr: &ast::Expr) -> bool {
    let db = model.db();
    let env = model.program_environment();
    expr.inferred_type(model)
        .is_some_and(|ty| ty.is_assignable_to(db, &env, KnownClass::Bool.to_instance(db, &env)))
}

/// basedpython: whether the annotation `annotation` says exactly `bool`, however it spells it. a
/// `bool | None` or a `Literal[True]` holds values a negation wouldn't keep
pub fn annotates_bool(model: &SemanticModel<'_>, annotation: &ast::Expr) -> bool {
    let db = model.db();
    let env = model.program_environment();
    annotation
        .inferred_type(model)
        .is_some_and(|ty| ty == KnownClass::Bool.to_instance(db, &env))
}

/// basedpython: whether the `__all__` `file` binds itself lists `name`, however it builds the
/// list. the `__all__` a basedpython module is given instead lists each name under whatever
/// name the module binds it, so it lists no name a rename could leave behind
pub fn dunder_all_lists(db: &dyn Db, file: ProgramFile<'_>, name: &str) -> bool {
    generated_dunder_all(db, file).is_none()
        && dunder_all_names(db, file).is_some_and(|names| names.contains(name))
}

/// basedpython: the class a value bound by `definition` is named after, when there is one worth
/// naming it after: `HttpRequest` for an `HttpRequest`, and for a `list[User]` the `User` its
/// elements are, with `true` to say the value holds many of them
///
/// a builtin class names what kind of value something is rather than what it is for — a `str` is
/// any text — so a value of one, or a collection of them, is named after nothing. the same goes for
/// a class of `types`, which names what the interpreter made: `NoneType`, `ModuleType`
pub fn naming_class(db: &dyn Db, definition: Definition<'_>) -> Option<(String, bool)> {
    let env = ProgramEnvironment::from_scope(definition.scope(db));
    // a `final` binding still holds an instance of the class, however much more is said about it
    let ty = match binding_type(db, definition) {
        Type::Restricted(restricted) => restricted.value_type(db),
        ty => ty,
    };
    let class = ty.nominal_class(db, &env)?;
    let is_builtin = |class: ClassType<'_>| {
        matches!(
            ty_module_resolver::file_to_module(
                db,
                class.class_literal(db).program_file(db).resolver_file(db),
            )
            .and_then(|module| module.known(db)),
            Some(
                ty_module_resolver::KnownModule::Builtins | ty_module_resolver::KnownModule::Types
            )
        )
    };
    if !is_builtin(class) {
        return Some((class.name(db).to_string(), false));
    }
    // a collection of one class's instances is named after them, in the plural
    if !matches!(
        class.known(db),
        Some(KnownClass::List | KnownClass::Set | KnownClass::FrozenSet | KnownClass::Tuple)
    ) {
        return None;
    }
    let element = class
        .into_generic_alias()?
        .specialization(db)
        .types(db)
        .first()?
        .nominal_class(db, &env)?;
    (!is_builtin(element)).then(|| (element.name(db).to_string(), true))
}

/// basedpython: one argument of a base's subscript as a class header writes it
#[derive(Debug, Clone)]
pub enum BaseTypeArgument<'db> {
    /// the argument of an ordinary type parameter, `int` in `A[int]`
    Type(Type<'db>),
    /// the argument of a `*Ts` that is no fixed number of types, written unpacked:
    /// `A[*tuple[int, ...]]`
    Unpacked(Type<'db>),
}

/// basedpython: the type arguments each generic base `class_def` writes without them is inherited
/// at, solved from the members the class body overrides — `class B(A): x = 1` inherits `A[int]`
///
/// each entry is the base expression's range and the arguments as the subscript writes them, in
/// the order the base declares its type parameters. a `*Ts` that is a fixed number of types is
/// written as those types, one argument each. a base written with its arguments, or whose
/// arguments the body does not solve, has no entry
pub fn inferred_base_type_arguments<'db>(
    model: &SemanticModel<'db>,
    class_def: &ast::StmtClassDef,
) -> Vec<(TextRange, Vec<BaseTypeArgument<'db>>)> {
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    let definition = index.expect_single_definition(db, class_def);
    let Some(ClassLiteral::Static(class)) = original_class_type(db, definition) else {
        return Vec::new();
    };
    let inherited = class.explicit_bases(db);
    expanded_class_base_entries(db, class.known(db), class_def, definition)
        .into_iter()
        .zip(inherited)
        .filter_map(|(entry, inherited)| {
            if !class.solves_base_arguments(db, entry.ty()) {
                return None;
            }
            let Type::GenericAlias(alias) = inherited else {
                return None;
            };
            let specialization = alias.specialization(db);
            let mut arguments = Vec::new();
            for (typevar, argument) in specialization
                .generic_context(db)
                .variables(db)
                .zip(specialization.types(db))
            {
                if !typevar.is_typevartuple(db) {
                    arguments.push(BaseTypeArgument::Type(*argument));
                    continue;
                }
                match argument
                    .exact_tuple_instance_spec(db)
                    .as_deref()
                    .and_then(|spec| spec.as_fixed_length().cloned())
                {
                    Some(fixed) => arguments.extend(
                        fixed
                            .all_elements()
                            .iter()
                            .map(|element| BaseTypeArgument::Type(*element)),
                    ),
                    None => arguments.push(BaseTypeArgument::Unpacked(*argument)),
                }
            }
            Some((entry.source_node().range(), arguments))
        })
        .collect()
}

/// basedpython: the bound an unannotated parameter of a `def` takes from what its body does with
/// it — the `some` hole an inferred signature opens for it
///
/// `None` when the parameter's type comes from anywhere else (an annotation, the method it
/// overrides, an implicit receiver), and when its body asked nothing of it, since a hole with a
/// gradual bound says nothing a reader could use
pub fn inferred_parameter_bound<'db>(
    model: &SemanticModel<'db>,
    parameter: &ast::Parameter,
) -> Option<Type<'db>> {
    inferred_parameter_hole(model, parameter)?
        .typevar(model.db())
        .upper_bound(model.db(), &model.program_environment())
        .filter(|bound| !bound.is_dynamic())
}

/// basedpython: the `some` holes an inferred signature opens for the unannotated parameters of
/// `function`, each with the name of its parameter, which is how a type mentioning one is
/// written: `def twice(value) -> list[value]`
pub fn inferred_parameter_holes<'db>(
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
) -> Vec<(BoundTypeVarInstance<'db>, Name)> {
    function
        .parameters
        .iter()
        .filter_map(|parameter| {
            let parameter = parameter.as_parameter();
            let hole = inferred_parameter_hole(model, parameter)?;
            Some((hole, parameter.name.id.clone()))
        })
        .collect()
}

/// basedpython: whether `ty` is a `some` hole an inferred signature opened, which no annotation
/// can name: the parameter it is named after writes no `some`
pub fn is_inferred_parameter_hole<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    ty.is_inferred_parameter_hole(db)
}

/// the `some` hole an inferred signature opens for the unannotated `parameter`, or `None` when
/// its type comes from anywhere else
fn inferred_parameter_hole<'db>(
    model: &SemanticModel<'db>,
    parameter: &ast::Parameter,
) -> Option<BoundTypeVarInstance<'db>> {
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    let definition = index.try_definition(db, parameter)?;
    let function = nearest_enclosing_function(db, index, definition.scope(db))?;

    let signature = function.last_definition_raw_signature(db, ReturnCallableTypeVarScope::Public);
    let Type::TypeVar(hole) =
        declared_parameter(model, definition, signature, parameter)?.annotated_type()
    else {
        return None;
    };
    Type::TypeVar(hole)
        .is_inferred_parameter_hole(db)
        .then_some(hole)
}

/// basedpython: the default a parameter takes from the method its `def` overrides, written the
/// way a signature writes it.
///
/// A method's defaults are part of what it declares, so a parameter an override re-declares
/// without one keeps the base's. `None` when the parameter writes a default of its own, when
/// nothing it overrides declares one, or when what the base declares is an expression rather than
/// a value — see `Type::display_default_value`.
pub fn inherited_parameter_default(
    model: &SemanticModel<'_>,
    parameter: &ast::ParameterWithDefault,
) -> Option<String> {
    if parameter.default.is_some() {
        return None;
    }
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    let definition = index.try_definition(db, &parameter.parameter)?;
    let function = nearest_enclosing_function(db, index, definition.scope(db))?;

    let signature = function.last_definition_raw_signature(db, ReturnCallableTypeVarScope::Public);
    declared_parameter(model, definition, signature, &parameter.parameter)?
        .default_type(db)?
        .display_default_value(db, &model.program_environment())
}

/// the parameter of `signature`, the signature of the function whose parameter `definition`
/// defines, that `parameter` declares
///
/// it is found by where it stands in the function's own list rather than by its name, which
/// the signature need not share: a parameter list that repeats `_` names its parameters as the
/// lowering writes them
fn declared_parameter<'s, 'db>(
    model: &SemanticModel<'db>,
    definition: Definition<'db>,
    signature: &'s Signature<'db>,
    parameter: &ast::Parameter,
) -> Option<&'s Parameter<'db>> {
    let db = model.db();
    let module = parsed_module(
        db,
        crate::types::context::chosen_python_file(db, model.file()),
    )
    .load(db);
    let function = definition.scope(db).node(db).as_function()?.node(&module);
    let position = function
        .parameters
        .iter()
        .position(|candidate| candidate.as_parameter().range == parameter.range)?;
    signature
        .parameters()
        .iter()
        .find(|candidate| candidate.source_parameter_index() == Some(position))
}

/// basedpython: the argument a call to the builtin `isinstance` or `issubclass` reads as
/// classes, when `call` is one — whatever the name the callee is reached by. see
/// [`classinfo_spelling`](crate::types::classinfo_spelling)
pub fn classinfo_argument<'a>(
    model: &SemanticModel<'_>,
    call: &'a ast::ExprCall,
) -> Option<&'a ast::Expr> {
    let Type::FunctionLiteral(function) = call.func.inferred_type(model)? else {
        return None;
    };
    function
        .known(model.db())
        .and_then(KnownFunction::into_classinfo_constraint_function)?;
    crate::types::classinfo_spelling::classinfo_argument(call)
}

/// basedpython: how the lowering writes `function`'s parameters when they repeat `_` — the
/// answer ty's signature of the definition is built from. `None` when they do not
pub fn repeated_underscore_lowering(
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
) -> Option<Result<UnderscoreLowering, UnderscoreRefusal>> {
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    let definition = index.try_definition(db, function)?;
    infer_definition_types(db, definition)
        .function_type(definition)?
        .literal(db)
        .last_definition
        .repeated_underscores(db)
        .clone()
}

/// basedpython: whether the body of `function` refers to the `_` its parameters bind — reads
/// or deletes it, or holds a scope that reads it from the function or declares it `nonlocal`
pub fn refers_to_own_underscore(
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
) -> bool {
    let db = model.db();
    let index = semantic_index(db, db.program_file(model.file()));
    index
        .try_node_scope(NodeWithScopeRef::Function(function))
        .is_some_and(|scope| {
            crate::types::repeated_underscore::refers_to_own_underscore(index, scope)
        })
}

/// basedpython: whether `name` is a read of `_` that may read one of a parameter list's
/// repeated `_`s — the read ty reports, and the transpiler refuses
pub fn repeated_underscore_read_of(
    model: &SemanticModel<'_>,
    name: &ast::ExprName,
) -> Option<RepeatedUnderscoreRead> {
    repeated_underscore_read(
        model.db(),
        &model.program_environment(),
        model.program_file(),
        name,
    )
}

/// whether `ty` is one ty settled on, rather than a stand-in for one it could not read
///
/// `Unknown` is what nothing supplied, and a type mentioning the marker a cycle leaves behind
/// (`def f(): return f()`) is one the cycle never settled. neither says anything a reader could
/// write down
fn is_settled<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    !ty.is_unknown() && !ty.mentions_divergence(db, env)
}

/// basedpython: the type recovered for a property whose declaration names none
///
/// a property construct (`let a` plus a `get` / `set` / `field` suite) is lowered to a getter
/// whose return type is the property's type — the one its initialiser declares, or what the
/// getter's body returns when it has none — so what the reader would have written after the name
/// is what that getter returns. `None` when ty could not read a return type from it at all
pub fn inferred_property_type<'db>(
    model: &SemanticModel<'db>,
    getter: &ast::StmtFunctionDef,
) -> Option<Type<'db>> {
    inferred_return_type(model, getter)
}

/// The return type ty settled on for `function`, as it would be written after its `->`.
///
/// This is the undecorated function's return type, so a decorator that changes what the name is
/// bound to does not change it, and it includes `None`.
/// `None` when ty could not read a return type from it at all.
pub fn inferred_return_type<'db>(
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
) -> Option<Type<'db>> {
    let db = model.db();
    let index = semantic_index(db, model.program_file());
    // a decorated function's *binding* type is whatever its decorators return — a property
    // getter's is the descriptor — while the undecorated function carries the signature the
    // source wrote
    let definition = index.try_definition(db, function)?;
    let function = infer_definition_types(db, definition).function_type(definition)?;

    let return_ty = function
        .last_definition_raw_signature(db, ReturnCallableTypeVarScope::Public)
        .return_ty;

    is_settled(db, &model.program_environment(), return_ty).then_some(return_ty)
}

/// the place a predicate recovered from a body narrows, and what it narrows it to: `a.a` and
/// `int` for `def f(a): return a.a is int`
///
/// such a function returns a `bool`, or a `TypeIs[int]` when the place is the parameter a
/// `TypeIs` narrows, and neither says which place it is
pub struct InferredReturnPredicate<'db> {
    /// the narrowed place as it is written, `a` or `a.a`
    pub place: String,
    pub narrowed: Type<'db>,
    /// whether `narrowed` is written `not T`, which needs parentheses after the `is`
    pub narrowed_reads_as_negation: bool,
    /// whether the place is the parameter a written `TypeIs[narrowed]` narrows: the first
    /// argument a call passes, after the receiver of a method
    pub is_type_is_parameter: bool,
}

/// the one place `function`'s body is recovered to test both ways, or `None` when there is no
/// such place
pub fn inferred_return_predicate<'db>(
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
) -> Option<InferredReturnPredicate<'db>> {
    let db = model.db();
    let index = semantic_index(db, model.program_file());
    let definition = index.try_definition(db, function)?;
    let function = infer_definition_types(db, definition).function_type(definition)?;
    let signature = function.last_definition_raw_signature(db, ReturnCallableTypeVarScope::Public);
    let env = model.program_environment();
    let [guard] = &*signature.narrowing_guards else {
        return None;
    };
    let narrowed = guard.kind.symmetric_narrowing(db, &env)?;
    if !is_settled(db, &env, narrowed) {
        return None;
    }
    Some(InferredReturnPredicate {
        place: guard.place(),
        narrowed,
        narrowed_reads_as_negation: reads_as_negation(db, narrowed),
        // a recovered predicate is only typed as a `TypeIs` when it is about the parameter one
        // narrows
        is_type_is_parameter: matches!(signature.return_ty, Type::TypeIs(_)),
    })
}

/// basedpython: why `class` cannot become a `data class` by writing the keyword, or `None`
/// when it can.
///
/// A class that is already dataclass-like gets nothing from the keyword, and an enum, a
/// protocol, a `TypedDict` or a named tuple is a kind of class the dataclass machinery does not
/// apply to. The class is read before any decorator, since the keyword applies to that class.
pub fn data_class_conversion_obstacle(
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
) -> Option<&'static str> {
    let db = model.db();
    let index = semantic_index(db, model.program_file());
    let definition = index.try_definition(db, class)?;
    let literal = crate::types::infer::original_class_type(db, definition)?;
    let Some(static_class) = literal.as_static() else {
        return Some("the class is not one ty can read statically");
    };
    if crate::types::enums::is_enum_class(db, Type::ClassLiteral(literal)) {
        return Some("an enum is not a data class");
    }
    if static_class.is_dataclass_like(db) {
        return Some("the class is already a data class");
    }
    if static_class.is_protocol(db) {
        return Some("a protocol is not a data class");
    }
    if static_class.is_typed_dict(db) {
        return Some("a `TypedDict` is not a data class");
    }
    if static_class.has_named_tuple_class_in_mro(db) {
        return Some("a named tuple is not a data class");
    }
    None
}

/// why an instance of `class` cannot be given a new attribute by assigning it in a method, or
/// `None` when it can
///
/// an enum's members, a named tuple's fields and a `TypedDict`'s keys are fixed, a protocol has
/// no instances of its own, a frozen data class refuses every assignment, and an instance has a
/// `__dict__` to hold an attribute no slot lists only when some class in its MRO gives it one: a
/// class without `__slots__`, or one whose `__slots__` lists `__dict__`
pub fn new_attribute_obstacle(
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
) -> Option<&'static str> {
    let db = model.db();
    let index = semantic_index(db, model.program_file());
    let Some(literal) = index
        .try_definition(db, class)
        .and_then(|definition| crate::types::infer::original_class_type(db, definition))
    else {
        return Some("the class is not one ty can read");
    };
    let Some(static_class) = literal.as_static() else {
        return Some("the class is not one ty can read statically");
    };
    if crate::types::enums::is_enum_class(db, Type::ClassLiteral(literal)) {
        return Some("an enum's members are fixed");
    }
    if static_class.is_protocol(db) {
        return Some("a protocol has no instances of its own");
    }
    if static_class.is_typed_dict(db) {
        return Some("a `TypedDict` is a dict, whose keys are not attributes");
    }
    if static_class.has_named_tuple_class_in_mro(db) {
        return Some("a named tuple's fields are fixed");
    }
    if static_class.is_frozen_dataclass(db) == Some(true) {
        return Some("a frozen data class refuses every assignment to an attribute");
    }
    match static_class.instance_dictionary(db) {
        InstanceDictionary::Present => None,
        InstanceDictionary::Absent => {
            Some("the class has `__slots__`, which leaves no room for another attribute")
        }
        InstanceDictionary::Unknown => {
            Some("ty cannot tell whether an instance has a `__dict__` to hold another attribute")
        }
    }
}

/// whether an instance of `class` has a member called `name`, its own or inherited, declared
/// in the class body or assigned in a method
pub fn class_instance_has_member(
    model: &SemanticModel<'_>,
    class: &ast::StmtClassDef,
    name: &str,
) -> bool {
    let db = model.db();
    let env = model.program_environment();
    let index = semantic_index(db, model.program_file());
    let Some(literal) = index
        .try_definition(db, class)
        .and_then(|definition| crate::types::infer::original_class_type(db, definition))
    else {
        return true;
    };
    let instance = Type::instance(db, &env, literal.default_specialization(db));
    !instance.member(db, &env, name).place.is_undefined()
}

/// The type worth showing for a parameter the source leaves unannotated.
///
/// A receiver's `Self` type says nothing the enclosing class does not already,
/// and an unsolved parameter says nothing at all, so both answer `None`. Unlike
/// [`HasType::inferred_type`] this also never panics, which matters for the
/// zero-width parameters basedpython's parser synthesizes.
pub fn hintable_parameter_type<'db>(
    model: &SemanticModel<'db>,
    parameter: &ast::Parameter,
) -> Option<Type<'db>> {
    let db = model.db();
    let definition =
        semantic_index(db, db.program_file(model.file())).try_definition(db, parameter)?;

    match binding_type(db, definition) {
        Type::TypeVar(bound_typevar) if bound_typevar.typevar(db).is_self(db) => None,
        ty if ty.is_unknown() => None,
        ty => Some(ty),
    }
}

/// Whether `ty` is `dataclasses.field`, the descriptor factory only the dataclass machinery
/// reads.
pub fn is_dataclass_field_function<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    matches!(
        ty.as_function_literal()
            .and_then(|function| function.known(db)),
        Some(KnownFunction::Field)
    )
}

/// basedpython: whether `ty` is `typing.override`, the decorator that marks a method as
/// overriding one of a superclass
pub fn is_override_function<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    matches!(
        ty.as_function_literal()
            .and_then(|function| function.known(db)),
        Some(KnownFunction::Override)
    )
}

/// Whether `ty` is the `reveal_type` function.
pub fn is_reveal_type_function<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    matches!(
        ty.as_function_literal()
            .and_then(|function| function.known(db)),
        Some(KnownFunction::RevealType)
    )
}

/// The type parameters `ty` declares, when it is something whose parameters have
/// spellable names — a generic class literal or a generic type alias.
fn generic_context_of<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<GenericContext<'db>> {
    match ty {
        Type::ClassLiteral(class) => class.generic_context(db),
        // an alias is `Type::TypeAlias` where it names a type and a
        // `KnownInstance` where it names the alias object itself
        Type::TypeAlias(alias) => alias.generic_context(db),
        ty => ty.as_type_alias()?.generic_context(db),
    }
}

/// The names of the type parameters `ty` declares, in declaration order.
///
/// Only generic class literals and generic type aliases have spellable type
/// parameter names; everything else returns `None`. So does one with a type
/// parameter that takes any number of arguments, whose arguments are not one
/// to a parameter.
pub fn type_parameter_names<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<Vec<Name>> {
    generic_context_of(db, ty)?
        .variables(db)
        .map(|variable| {
            (!variable.is_typevartuple(db) && !variable.is_keyword_variadic(db))
                .then(|| variable.name(db).clone())
        })
        .collect()
}

/// The type a `for` loop over a value of type `ty` binds, or `None` when `ty`
/// isn't iterable at all.
///
/// Written for django templates, whose `{% for %}` has no python expression an
/// IDE could ask the inference engine about: the loop lives in a template file,
/// so the element type has to be derived from the iterable's type directly.
pub fn iterable_element_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<Type<'db>> {
    Some(
        ty.try_iterate(db, env)
            .ok()?
            .homogeneous_element_type(db, env),
    )
}

/// Whether `ty` can be awaited.
///
/// Written for basedpython's postfix `await`, which an IDE offers among an
/// object's members: `x.await` is only worth suggesting on something an
/// `await` would accept.
pub fn is_awaitable<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    ty.try_await(db, env).is_ok()
}

/// the type a `return` in `function`'s body is checked against: what the function declares it
/// returns, the return type of the generator a generator function returns, and not the coroutine
/// an `async def`'s call returns. `None` for a function that declares no return type, and for a
/// basedpython `-> asserts x`, which declares a guard rather than a type
pub fn expected_return_type<'db>(
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
) -> Option<Type<'db>> {
    if function.returns.is_none() || function.is_asserts_return {
        return None;
    }
    let db = model.db();
    let env = model.program_environment();
    let index = semantic_index(db, model.program_file());
    let definition = function.definition(model);
    let function_type = infer_definition_types(db, definition).function_type(definition)?;
    let return_ty = crate::types::function::same_module_uncached_raw_signature(
        db,
        function_type,
        ReturnCallableTypeVarScope::Lexical,
    )
    .return_ty;
    let body = index.try_node_scope(NodeWithScopeRef::Function(function))?;
    Some(if body.is_generator_function(index) {
        return_ty
            .generator_return_type(db, &env)
            .unwrap_or(return_ty)
    } else {
        return_ty
    })
}

/// the type an annotated assignment declares its target, `Shape` in `x: Shape = make()`, whatever
/// value it is given. `None` where the annotation declares no type of a value, as the target of
/// `items[0]: int` has none
pub fn declared_assignment_type<'db>(
    model: &SemanticModel<'db>,
    assignment: &ast::StmtAnnAssign,
) -> Option<Type<'db>> {
    let db = model.db();
    let index = semantic_index(db, model.program_file());
    let definition = index.try_definition(db, assignment)?;
    match infer_definition_types(db, definition).inferred_declaration(definition) {
        crate::types::infer::InferredDeclaration::Declared(declared) => declared.inner_type(),
        crate::types::infer::InferredDeclaration::Rejected => None,
    }
}

/// whether `ty` is assignable to `expected` for a reason its type says: not because either is,
/// or holds, `Any` or `Unknown`, which every type is assignable to and from, nor because `ty` is
/// `Never`, which is assignable to every type and is never a value
///
/// that is assignability whatever the gradual parts stand for: the widest type `ty` can stand for
/// is assignable to the narrowest `expected` can, so `list[Any]` is not known to be a `list[int]`
pub fn is_known_assignable_to<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    expected: Type<'db>,
) -> bool {
    !ty.is_never()
        && ty.top_materialization(db, env).is_assignable_to(
            db,
            env,
            expected.bottom_materialization(db, env),
        )
}

/// whether calling `callable`, with whatever arguments it takes, gives a value
/// [`is_known_assignable_to`] `expected`: an instance of a class, or what a function declares it
/// returns. `false` for what cannot be called
pub fn call_result_assignable_to<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    callable: Type<'db>,
    expected: Type<'db>,
) -> bool {
    let Some(callables) = callable.try_upcast_to_callable(db, env) else {
        return false;
    };
    (&callables).into_iter().any(|callable| {
        callable
            .signatures(db)
            .overloads
            .iter()
            .any(|signature| is_known_assignable_to(db, env, signature.return_ty, expected))
    })
}

/// a use a value can be put to, as a postfix template written after it puts it to one
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueUse {
    /// looping over it
    Iterate,
    /// measuring it with `len`
    Measure,
    /// entering it with `with`
    Enter,
    /// testing it for being `None`, which is only worth doing when it may be
    TestForNone,
}

/// whether a value of type `ty` can be put to `use_`. a type ty cannot read, `Unknown` among
/// them, can be put to any
pub fn value_supports<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    use_: ValueUse,
) -> bool {
    match use_ {
        ValueUse::Iterate => ty.try_iterate(db, env).is_ok(),
        ValueUse::Measure => ty
            .try_call_dunder(
                db,
                env,
                "__len__",
                CallArguments::none(),
                TypeContext::default(),
            )
            .is_ok(),
        ValueUse::Enter => ty
            .try_enter_with_mode(db, env, ty_python_core::EvaluationMode::Sync)
            .is_ok(),
        ValueUse::TestForNone => Type::none(db, env).is_assignable_to(db, env, ty),
    }
}

/// What calling `ty` with no arguments gives, or `None` when it can't be called
/// that way.
///
/// Written for django templates, whose variable resolution calls whatever a
/// lookup lands on: `{{ author.get_full_name }}` renders the name rather than
/// the method, and `{% for book in author.book_set.all %}` iterates the queryset
/// rather than the manager's method. Attribute access alone stops at the method
/// and every one of those traversals dead-ends.
pub fn no_argument_call_return_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<Type<'db>> {
    ty.try_call(db, env, &CallArguments::none())
        .ok()
        .map(|bindings| bindings.return_type(db, env))
}

/// How a callable takes one of its parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallableParameterKind {
    /// `def f(x, /)`
    PositionalOnly,
    /// `def f(x)`
    PositionalOrKeyword,
    /// `def f(*args)`
    Variadic,
    /// `def f(*, x)`
    KeywordOnly,
    /// `def f(**kwargs)`
    KeywordVariadic,
}

/// One parameter of a callable, read the way a caller reasoning about a call
/// site written elsewhere has to read it.
#[derive(Debug, Clone)]
pub struct CallableParameter<'db> {
    pub name: Option<Name>,
    pub kind: CallableParameterKind,
    /// The type the parameter is declared with, or `None` where nothing declares
    /// one — an unannotated parameter accepts whatever it is given.
    pub declared_type: Option<Type<'db>>,
    /// Whether a call may leave the parameter out.
    pub has_default: bool,
}

/// The parameters `ty` takes, for a callable that takes one fixed list of them.
///
/// Returns `None` for everything else: a type that is not callable at all, an
/// overloaded one, a union of callables, and one whose parameters are gradual
/// (`Callable[..., T]`, which is what an undecipherable decorator leaves behind).
/// None of those has a single parameter list to answer with, and a caller
/// checking a call site written in another language has to be able to tell "this
/// callable does not take that" from "there is no saying what this takes".
///
/// Written for the web frameworks, whose routes name the arguments a request
/// hands the view. The signature this returns is the one the framework will call,
/// decorators applied — a decorator the type checker can see through keeps the
/// view's own parameters, and one it cannot leaves parameters this refuses to
/// answer for.
pub fn callable_parameters<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<Vec<CallableParameter<'db>>> {
    let callable = ty
        .try_upcast_to_callable(db, env)
        .and_then(|callables| callables.exactly_one())?;
    let signatures = callable.signatures(db);
    let [signature] = signatures.overloads.as_slice() else {
        return None;
    };

    let parameters = signature.parameters();
    if !matches!(parameters.kind(), ParametersKind::Standard) {
        return None;
    }

    Some(
        parameters
            .iter()
            .map(|parameter| CallableParameter {
                name: parameter.name().cloned(),
                kind: match parameter.kind() {
                    ParameterKind::PositionalOnly { .. } => CallableParameterKind::PositionalOnly,
                    ParameterKind::PositionalOrKeyword { .. } => {
                        CallableParameterKind::PositionalOrKeyword
                    }
                    ParameterKind::Variadic { .. } => CallableParameterKind::Variadic,
                    ParameterKind::KeywordOnly { .. } => CallableParameterKind::KeywordOnly,
                    ParameterKind::KeywordVariadic { .. } => CallableParameterKind::KeywordVariadic,
                },
                // an annotation the type checker inferred rather than read is no
                // declaration: the parameter was written bare, and a bare
                // parameter accepts whatever the caller passes
                declared_type: (parameter.should_annotation_be_displayed()
                    && !parameter.annotated_type().is_unknown())
                .then(|| parameter.annotated_type()),
                has_default: parameter.has_default(),
            })
            .collect(),
    )
}

/// The instance type of the class `name` of the module `module`, where the
/// environment has it.
///
/// Written for the web frameworks, which say what a route hands a view by naming
/// the class — django's `<uuid:key>` is a `uuid.UUID` — rather than by writing a
/// type expression anywhere the type checker would evaluate one.
pub fn instance_of_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    module: &str,
    name: &str,
) -> Option<Type<'db>> {
    let module =
        resolve_module_confident(db, env.resolver_environment(db), &ModuleName::new(module)?)?;

    imported_symbol(db, env, ModuleGlobals::of(db, env, module), name, None)
        .place
        .ignore_possibly_undefined()?
        .to_instance_approximation(db, env)
}

/// Whether `ty` is a function django would try to call and could not.
///
/// Written for django templates, which render `string_if_invalid` — the empty
/// string by default — for a lookup landing on a method that needs an argument.
/// Only a function or a method is answered for: anything else that fails to call
/// is something django's `callable()` test would not have called in the first
/// place.
pub fn callable_needs_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    matches!(ty, Type::FunctionLiteral(_) | Type::BoundMethod(_))
        && no_argument_call_return_type(db, env, ty).is_none()
}

/// What django's template variable resolution does with the member a lookup
/// found.
///
/// Django calls whatever a lookup lands on, but two attributes it reads off the
/// member itself say otherwise, and `Variable._resolve_lookup` reads them in the
/// order these variants are written in:
///
/// ```python
/// if callable(current):
///     if getattr(current, "do_not_call_in_templates", False):
///         pass
///     elif getattr(current, "alters_data", False):
///         current = context.template.engine.string_if_invalid
///     else:
///         current = current()
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateLookup {
    /// Django calls it, so the lookup contributes what the call returns.
    Calls,
    /// `do_not_call_in_templates`: django uses the member itself, uncalled.
    /// Django's `Choices` classes carry it, as do the managers behind a
    /// relation, so that `{{ author.book_set }}` names the manager rather than
    /// whatever calling it would give.
    UsesUncalled,
    /// `alters_data`: django refuses, and renders `string_if_invalid` — the
    /// empty string by default.
    Refuses,
}

/// What django's template variable resolution does with `name` on `receiver`.
///
/// `member` is the type of `name` on `receiver` before django has done anything
/// with it — [`TemplateLookup::Calls`] is the only answer under which the lookup
/// contributes a return type rather than the member itself.
pub fn template_lookup<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    receiver: Type<'db>,
    name: &str,
    member: Type<'db>,
) -> TemplateLookup {
    let declares_do_not_call = member
        .member(db, env, "do_not_call_in_templates")
        .place
        .ignore_possibly_undefined()
        .is_some_and(|flag| flag.bool(db, env).is_always_true());

    if declares_do_not_call {
        TemplateLookup::UsesUncalled
    } else if django::refuses_template_call(db, env, receiver, name, member) {
        TemplateLookup::Refuses
    } else {
        TemplateLookup::Calls
    }
}

/// The names `ty`'s own class declares, as opposed to the ones it inherits.
///
/// Written for django templates, where a model's own fields have to be told
/// apart from the several dozen members `models.Model` brings with it. The
/// fields are what the template was written against; sorting them in among the
/// framework's machinery is nearly the same as not offering them.
pub fn own_class_member_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> FxIndexSet<Name> {
    let Type::NominalInstance(instance) = ty else {
        return FxIndexSet::default();
    };
    let Some((class, _)) = instance
        .class(db, env)
        .static_class_literal_and_specialization(db)
    else {
        return FxIndexSet::default();
    };

    all_end_of_scope_members(db, class.body_scope(db))
        .map(|member| member.member.name)
        .collect()
}

/// The extra arms the typing spec's numeric promotion adds to a type expression
/// that already evaluated to `ty`, rendered as they would be spelled.
///
/// `float` means `int | float` and `complex` means `int | float | complex` in a
/// `.py` file. basedpython opts out, so a `.by` file promotes nothing.
///
/// `siblings` is what the operands written beside this one in the same union
/// already denote. An arm one of them spells is not added by the promotion —
/// `float | int` is a union of exactly two arms however it is read — so showing
/// it would ask the reader to write `int` a second time.
///
/// The rendering opens on the `|` rather than on the space before it: the caller
/// shows this after the operand it promotes, and the space that separates the
/// two belongs to whatever draws it there.
pub fn numeric_promotion<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
    siblings: &[Type<'db>],
) -> Option<String> {
    if file.source_type(db).is_basedpython() {
        return None;
    }

    // a type expression stores what it evaluated to, so the promotion is only
    // visible as the union it produced
    let arms: &[(&'static str, KnownClass)] = if ty == KnownUnion::Float.to_type(db, env) {
        &[("int", KnownClass::Int)]
    } else if ty == KnownUnion::Complex.to_type(db, env) {
        &[("float", KnownClass::Float), ("int", KnownClass::Int)]
    } else {
        return None;
    };

    let mut rendered = String::new();
    for (spelling, arm) in arms {
        let arm = arm.to_instance(db, env);
        if siblings
            .iter()
            .any(|sibling| arm.is_subtype_of(db, env, *sibling))
        {
            continue;
        }
        if rendered.is_empty() {
            rendered.push_str("| ");
        } else {
            rendered.push_str(" | ");
        }
        rendered.push_str(spelling);
    }

    (!rendered.is_empty()).then_some(rendered)
}

/// Whether `ty` is the `Union` special form, which spells the same union `|` does.
pub fn is_union_special_form(ty: Type) -> bool {
    matches!(ty, Type::SpecialForm(SpecialFormType::Union))
}

/// basedpython: the `sealed` classes a class statement is a direct subclass of, as the transpiler
/// needs them to add it to their `__sealed_members__` tuples
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SealedListing {
    /// the sealed classes the statement's own scope binds, each by the range of its name
    pub in_scope: Vec<TextRange>,
    /// whether the statement also subclasses a sealed class bound anywhere else, which it may not
    /// be able to spell a reference to
    pub elsewhere: bool,
}

impl SealedListing {
    pub fn is_empty(&self) -> bool {
        self.in_scope.is_empty() && !self.elsewhere
    }
}

/// basedpython: the `sealed` classes `class_def` is a direct subclass of
pub fn sealed_classes_listing(
    model: &SemanticModel<'_>,
    class_def: &ast::StmtClassDef,
) -> SealedListing {
    let db = model.db();
    let file = db.program_file(model.file());
    let index = semantic_index(db, file);
    let mut listing = SealedListing::default();
    let Some(ClassLiteral::Static(class)) =
        original_class_type(db, index.expect_single_definition(db, class_def))
    else {
        return listing;
    };
    let module = parsed_module(db, file.python_file(db)).load(db);
    for base in class.explicit_bases(db) {
        if let Some(base) = base.to_class_type(db)
            && let ClassLiteral::Static(base) = base.class_literal(db)
            && base.is_sealed(db)
            && base != class
        {
            let definition = base.definition(db);
            if definition.program_file(db) == file
                && definition.file_scope(db) == class.definition(db).file_scope(db)
            {
                let name = definition.focus_range(db, &module).range();
                if !listing.in_scope.contains(&name) {
                    listing.in_scope.push(name);
                }
            } else {
                listing.elsewhere = true;
            }
        }
    }
    listing
}

#[cfg(test)]
mod tests {
    use super::{
        CallArgumentForm, ImportAliasResolution, call_argument_forms, definitions_for_name,
    };
    use crate::SemanticModel;
    use crate::db::tests::TestDbBuilder;
    use anyhow::Context;
    use ruff_db::files::system_path_to_file;
    use ruff_db::parsed::parsed_module;
    use ruff_db::testing::assert_function_query_was_not_run_by_name;
    use ruff_python_ast as ast;
    use ruff_text_size::Ranged;
    use ty_python_core::ProgramFile;

    /// what `describe` says of the types of the expression statements in `source`'s last `def`
    /// and of those at the end of the module
    fn describe_statement_types(
        source: &str,
        describe: impl for<'db> Fn(
            &'db crate::db::tests::TestDb,
            &crate::ProgramEnvironment<'db>,
            &[crate::types::Type<'db>],
            &[crate::types::Type<'db>],
        ) -> Vec<String>,
    ) -> anyhow::Result<Vec<String>> {
        let db = TestDbBuilder::new()
            .with_file("/src/foo.py", source)
            .build()?;
        let file = system_path_to_file(&db, "/src/foo.py")?;
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let model = SemanticModel::new(&db, file);
        let types = |suite: &[ast::Stmt]| {
            suite
                .iter()
                .filter_map(ast::Stmt::as_expr_stmt)
                .filter_map(|statement| crate::HasType::inferred_type(&*statement.value, &model))
                .collect::<Vec<_>>()
        };
        let function = parsed
            .suite()
            .iter()
            .rev()
            .find_map(ast::Stmt::as_function_def_stmt)
            .context("expected a function")?;
        let env = crate::ProgramEnvironment::from_file(file);
        Ok(describe(
            &db,
            &env,
            &types(&function.body),
            &types(parsed.suite()),
        ))
    }

    #[test]
    fn a_receiver_is_within_classes_only_when_every_value_is() -> anyhow::Result<()> {
        let receivers = describe_statement_types(
            r#"
from typing import Any

class Shape: ...
class Circle(Shape): ...
class Box[T](Shape): ...

def f(
    circle: Circle,
    box: Box[int],
    circle_class: type[Circle],
    shape: Shape,
    gradual: Circle | Any,
    gradual_class: type[Circle] | type[Any],
    unknown,
):
    circle
    box
    circle_class
    shape
    gradual
    gradual_class
    unknown

Circle
Box
"#,
            |db, env, receivers, classes| {
                receivers
                    .iter()
                    .map(|receiver| {
                        format!(
                            "{}: {}",
                            receiver.display(db, env),
                            super::is_within_classes(db, env, *receiver, classes)
                        )
                    })
                    .collect()
            },
        )?;
        assert_eq!(
            receivers,
            [
                "Circle: true",
                "Box[int]: true",
                "type[Circle]: true",
                "Shape: false",
                "Circle | Any: false",
                "type[Circle | Any]: false",
                "unknown@f: false",
            ]
        );
        Ok(())
    }

    /// what [`super::new_attribute_obstacle`] says of each class in `source`, by name
    fn new_attribute_obstacles(source: &str) -> anyhow::Result<Vec<String>> {
        let db = TestDbBuilder::new()
            .with_file("/src/foo.py", source)
            .build()?;
        let file = system_path_to_file(&db, "/src/foo.py")?;
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let model = SemanticModel::new(&db, file);
        Ok(parsed
            .suite()
            .iter()
            .filter_map(ast::Stmt::as_class_def_stmt)
            .map(|class| {
                format!(
                    "{}: {}",
                    class.name,
                    super::new_attribute_obstacle(&model, class).unwrap_or("none")
                )
            })
            .collect())
    }

    #[test]
    fn a_class_without_slots_throughout_its_bases_takes_a_new_attribute() -> anyhow::Result<()> {
        let obstacles = new_attribute_obstacles(
            r#"
from typing import Any

class Slotted:
    __slots__ = ("a",)

class Plain:
    pass

class Unslotted(Slotted):
    pass

class SlottedOverPlain(Plain):
    __slots__ = ("b",)

class SlottedOverSlotted(Slotted):
    __slots__ = ("b",)

class WithDictionary(Slotted):
    __slots__ = ("b", "__dict__")

class SlottedOverInt(int):
    __slots__ = ()

class SlottedOverException(Exception):
    __slots__ = ()

def slots() -> tuple[str, ...]: ...

class DynamicSlots:
    __slots__ = slots()

class SlottedOverAny(Any):
    __slots__ = ()
"#,
        )?;
        assert_eq!(
            obstacles,
            [
                "Slotted: the class has `__slots__`, which leaves no room for another attribute",
                "Plain: none",
                "Unslotted: none",
                "SlottedOverPlain: none",
                "SlottedOverSlotted: the class has `__slots__`, which leaves no room for another attribute",
                "WithDictionary: none",
                "SlottedOverInt: the class has `__slots__`, which leaves no room for another attribute",
                "SlottedOverException: none",
                "DynamicSlots: ty cannot tell whether an instance has a `__dict__` to hold another attribute",
                "SlottedOverAny: ty cannot tell whether an instance has a `__dict__` to hold another attribute",
            ]
        );
        Ok(())
    }

    #[test]
    fn only_a_value_of_exactly_a_builtin_scalar_type_has_a_scalar_kind() -> anyhow::Result<()> {
        let source = r#"
class Number(int): ...

def f(declared: int, text: str, flag: bool, subclass: Number, either: int | str):
    1
    "a"
    flag
    declared
    text
    subclass
    either
    int("1")
    declared + 1
    final_int: final int = declared
    final_int + 1
    final_int / 2
    not declared
    declared < 1
    final_int < 1
"#;
        let db = TestDbBuilder::new()
            .with_file("/src/foo.by", source)
            .build()?;
        let file = system_path_to_file(&db, "/src/foo.by")?;
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let model = SemanticModel::new(&db, file);
        let function = parsed
            .suite()
            .iter()
            .find_map(ast::Stmt::as_function_def_stmt)
            .context("expected a function")?;
        let kinds: Vec<String> = function
            .body
            .iter()
            .filter_map(ast::Stmt::as_expr_stmt)
            .map(|statement| {
                format!(
                    "{}: {:?}",
                    &source[statement.value.range()],
                    super::builtin_scalar_kinds(&model, &statement.value)
                )
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "1: Some([Int])",
                "\"a\": Some([Str])",
                "flag: Some([Bool])",
                "declared: None",
                "text: None",
                "subclass: None",
                "either: None",
                "int(\"1\"): Some([Int])",
                "declared + 1: None",
                "final_int + 1: Some([Int])",
                "final_int / 2: Some([Float])",
                "not declared: Some([Bool])",
                "declared < 1: Some([Bool])",
                "final_int < 1: Some([Bool])",
            ]
        );
        Ok(())
    }

    #[test]
    fn a_type_is_known_assignable_only_when_no_gradual_part_admits_it() -> anyhow::Result<()> {
        // each pair of expression statements is a type and the type it is to be assigned to
        let pairs = describe_statement_types(
            r#"
from typing import Any, Callable, Never

def f(
    ints: list[int],
    anys: list[Any],
    number: int,
    either: int | Any,
    boolean: bool,
    callback: Callable[[Any], int],
    int_callback: Callable[[int], int],
    gradual: Any,
    never: Never,
):
    ints
    ints
    anys
    ints
    ints
    anys
    boolean
    number
    number
    either
    either
    number
    int_callback
    callback
    callback
    int_callback
    gradual
    number
    number
    gradual
    never
    number
"#,
            |db, env, types, _| {
                types
                    .chunks(2)
                    .map(|pair| match pair {
                        [ty, expected] => format!(
                            "{} to {}: {}",
                            ty.display(db, env),
                            expected.display(db, env),
                            super::is_known_assignable_to(db, env, *ty, *expected)
                        ),
                        _ => "an odd statement out".to_string(),
                    })
                    .collect()
            },
        )?;
        assert_eq!(
            pairs,
            [
                "list[int] to list[int]: true",
                "list[Any] to list[int]: false",
                "list[int] to list[Any]: false",
                "bool to int: true",
                "int to int | Any: true",
                "int | Any to int: false",
                "(int, /) -> int to (Any, /) -> int: false",
                "(Any, /) -> int to (int, /) -> int: false",
                "Any to int: false",
                "int to Any: false",
                "Never to int: false",
            ]
        );
        Ok(())
    }

    #[test]
    fn invalid_regex_leaves_a_pattern_whose_report_is_suppressed_unchecked() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file(
                "/src/foo.py",
                r#"
import re

re.compile("a(")
re.compile("a(")  # ty: ignore[invalid-regex]
re.compile("a(")  # ty: ignore
re.compile("a(")  # ty: ignore[invalid-argument-type]
re.compile(
    "a("  # ty: ignore[invalid-regex]
)
"#,
            )
            .build()?;
        let file = system_path_to_file(&db, "/src/foo.py")?;
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let model = SemanticModel::new(&db, file);
        let checked: Vec<bool> = parsed
            .suite()
            .iter()
            .filter_map(ast::Stmt::as_expr_stmt)
            .filter_map(|statement| statement.value.as_call_expr())
            .map(|call| super::invalid_regex_checks_pattern(&model, call))
            .collect();
        assert_eq!(checked, [true, false, false, true, false]);
        Ok(())
    }

    #[test]
    fn builtin_definition_lookup_does_not_infer_scope() -> anyhow::Result<()> {
        let mut db = TestDbBuilder::new()
            .with_file("/src/foo.py", "isinstance")
            .build()?;
        let file = system_path_to_file(&db, "/src/foo.py")?;
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let expression = &parsed
            .suite()
            .first()
            .and_then(ast::Stmt::as_expr_stmt)
            .context("expected an expression statement")?
            .value;
        let model = SemanticModel::new(&db, file);

        let definitions = definitions_for_name(
            &model,
            "isinstance",
            expression.as_ref().into(),
            ImportAliasResolution::ResolveAliases,
        );
        assert_eq!(definitions.len(), 1);

        let events = db.take_salsa_events();
        assert_function_query_was_not_run_by_name(&db, "infer_scope_types_impl", None, &events);
        Ok(())
    }

    #[test]
    fn keyword_call_argument_forms_follow_source_order() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file(
                "/src/foo.py",
                r#"
from typing import cast

cast(val="", typ=int)
"#,
            )
            .build()?;

        let file = system_path_to_file(&db, "/src/foo.py").unwrap();
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let call = parsed
            .suite()
            .last()
            .unwrap()
            .as_expr_stmt()
            .unwrap()
            .value
            .as_call_expr()
            .unwrap();
        let model = SemanticModel::new(&db, file);

        assert_eq!(
            call_argument_forms(&model, call),
            [CallArgumentForm::Value, CallArgumentForm::Type]
        );

        Ok(())
    }

    #[test]
    fn overloaded_call_argument_forms_follow_source_order() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file(
                "/src/foo.py",
                r#"
from typing import overload

@overload
def f(x: int, y: str) -> None: ...
@overload
def f(x: str) -> None: ...
def f(*args, **kwargs): ...

f(y="", x=1)
"#,
            )
            .build()?;

        let file = system_path_to_file(&db, "/src/foo.py").unwrap();
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let call = parsed
            .suite()
            .last()
            .unwrap()
            .as_expr_stmt()
            .unwrap()
            .value
            .as_call_expr()
            .unwrap();
        let model = SemanticModel::new(&db, file);

        assert_eq!(
            call_argument_forms(&model, call),
            [CallArgumentForm::Value, CallArgumentForm::Value]
        );

        Ok(())
    }

    #[test]
    fn conditional_special_forms_preserve_type_form_information() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file(
                "/src/foo.py",
                r#"
from typing_extensions import assert_type, cast

flag = bool(input())
f = cast if flag else assert_type
f(val="", typ=int)
"#,
            )
            .build()?;

        let file = system_path_to_file(&db, "/src/foo.py").unwrap();
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let call = parsed
            .suite()
            .last()
            .unwrap()
            .as_expr_stmt()
            .unwrap()
            .value
            .as_call_expr()
            .unwrap();
        let model = SemanticModel::new(&db, file);

        assert_eq!(
            call_argument_forms(&model, call),
            [CallArgumentForm::Value, CallArgumentForm::Type]
        );

        Ok(())
    }

    #[test]
    fn conditional_special_forms_use_successful_binding_for_positional_arguments()
    -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file(
                "/src/foo.py",
                r#"
from typing_extensions import assert_type, cast

flag = bool(input())
f = cast if flag else assert_type
f("", int)
"#,
            )
            .build()?;

        let file = system_path_to_file(&db, "/src/foo.py").unwrap();
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let call = parsed
            .suite()
            .last()
            .unwrap()
            .as_expr_stmt()
            .unwrap()
            .value
            .as_call_expr()
            .unwrap();
        let model = SemanticModel::new(&db, file);

        assert_eq!(
            call_argument_forms(&model, call),
            [CallArgumentForm::Value, CallArgumentForm::Type]
        );

        Ok(())
    }

    #[test]
    fn successful_call_argument_forms_ignore_failed_bindings() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file(
                "/src/foo.py",
                r#"
from typing import cast

flag = bool(input())
def g(x):
    return x

x = ""
f = cast if flag else g
f(int, x)
"#,
            )
            .build()?;

        let file = system_path_to_file(&db, "/src/foo.py").unwrap();
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let call = parsed
            .suite()
            .last()
            .unwrap()
            .as_expr_stmt()
            .unwrap()
            .value
            .as_call_expr()
            .unwrap();
        let model = SemanticModel::new(&db, file);

        assert_eq!(
            call_argument_forms(&model, call),
            [CallArgumentForm::Type, CallArgumentForm::Value]
        );

        Ok(())
    }

    #[test]
    fn call_argument_forms_preserve_known_type_form_parameters() -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file(
                "/src/foo.py",
                r#"
from typing import cast
from typing_extensions import TypeAliasType, TypeForm

def f(x: type[int], y: int) -> None:
    pass

def g(form: TypeForm[int], value: int) -> None:
    pass

cast(int, 1)
f(int, 1)
g(int, 1)
TypeAliasType("Alias", int)
"#,
            )
            .build()?;

        let file = system_path_to_file(&db, "/src/foo.py").unwrap();
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let calls: Vec<_> = parsed
            .suite()
            .iter()
            .filter_map(|stmt| stmt.as_expr_stmt()?.value.as_call_expr())
            .collect();
        let model = SemanticModel::new(&db, file);

        assert_eq!(calls.len(), 4);
        assert_eq!(
            call_argument_forms(&model, calls[0]),
            [CallArgumentForm::Type, CallArgumentForm::Value]
        );
        assert_eq!(
            call_argument_forms(&model, calls[1]),
            [CallArgumentForm::Value, CallArgumentForm::Value]
        );
        assert_eq!(
            call_argument_forms(&model, calls[2]),
            [CallArgumentForm::Value, CallArgumentForm::Value]
        );
        assert_eq!(
            call_argument_forms(&model, calls[3]),
            [CallArgumentForm::Value, CallArgumentForm::Type]
        );

        Ok(())
    }

    #[test]
    fn variadic_call_argument_forms_are_unknown_when_matched_to_multiple_parameters()
    -> anyhow::Result<()> {
        let db = TestDbBuilder::new()
            .with_file(
                "/src/foo.py",
                r#"
from typing import cast

args: tuple[str, type[int]] = ("", int)
cast(*args)
"#,
            )
            .build()?;

        let file = system_path_to_file(&db, "/src/foo.py").unwrap();
        let file = ProgramFile::new(&db, file, db.program_environment().program(&db));
        let parsed = parsed_module(&db, file.python_file(&db)).load(&db);
        let call = parsed
            .suite()
            .last()
            .unwrap()
            .as_expr_stmt()
            .unwrap()
            .value
            .as_call_expr()
            .unwrap();
        let model = SemanticModel::new(&db, file);

        assert_eq!(
            call_argument_forms(&model, call),
            [CallArgumentForm::Unknown]
        );

        Ok(())
    }
}

/// basedpython: a `def` as its source writes it and as its decorators leave it
#[derive(Debug, Clone, Copy)]
pub struct DecoratedFunction<'db> {
    /// the function the `def` makes, before any decorator applies to it
    pub undecorated: Type<'db>,
    /// what the decorators bind the name to, which is the function itself when there are none
    pub decorated: Type<'db>,
    definition: Definition<'db>,
}

impl<'db> DecoratedFunction<'db> {
    /// whether the decorators bind the name to a property
    pub fn is_property(&self) -> bool {
        matches!(self.decorated, Type::PropertyInstance(_))
    }

    /// what the decorators bind the name to when it is not the function the `def` writes but
    /// something a decorator returned in its place, a wrapper, a `_lru_cache_wrapper[...]` or an
    /// `int`. `None` when the decorators leave the name bound to the `def`'s own function, as
    /// `@staticmethod`, `@final` and a decorator that returns its argument do
    pub fn replacement(&self, db: &'db dyn Db) -> Option<Type<'db>> {
        match self.decorated {
            Type::FunctionLiteral(function)
                if function.contains_definition(db, self.definition) =>
            {
                None
            }
            decorated => Some(decorated),
        }
    }
}

/// basedpython: what the `def` `definition` makes, before and after its decorators. `None` for
/// a definition that is not a `def`
pub fn decorated_function<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<DecoratedFunction<'db>> {
    let function = infer_definition_types(db, definition).function_type(definition)?;
    Some(DecoratedFunction {
        undecorated: Type::FunctionLiteral(function),
        decorated: binding_type(db, definition),
        definition,
    })
}
