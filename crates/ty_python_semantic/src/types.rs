use compact_str::{CompactString, ToCompactString};
use itertools::{Either, Itertools};
use ruff_diagnostics::{Edit, Fix};
use rustc_hash::{FxHashMap, FxHashSet};

use smallvec::SmallVec;
use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::iter;
use std::rc::Rc;

use bitflags::bitflags;
use call::{CallDunderError, CallError, CallErrorKind, OperatorResult};
use context::InferContext;
pub use context::ProgramEnvironment;
use ruff_db::diagnostic::{Annotation, Diagnostic, Span, UnifiedFile};
use ruff_db::parsed::parsed_module;
use ruff_python_ast as ast;
use ruff_python_ast::NodeIndex;
use ruff_python_ast::helpers::{MemberVisibility, TypeModifier};
use ruff_python_ast::name::Name;
use ruff_python_ast::str::TripleQuotes;
use ruff_python_literal::escape::UnicodeEscape;
use ruff_text_size::Ranged;
use smallvec::smallvec_inline;
use ty_module_resolver::{KnownModule, Module, ModuleName, file_to_module, resolve_module};

pub use self::annotation_target::is_valid_annotation_target;
pub use self::anon_named_tuple::{AnonNamedTupleClass, AnonNamedTupleId};
use self::callable::CallableTypeKind;
pub(crate) use self::callable::UpcastPolicy;
use self::class::ClassInstanceFlags;
use self::cycle_marker::CycleMarker;
pub use self::cyclic::CycleDetector;
pub(crate) use self::cyclic::TypeTransformer;
use self::cyclic::{ActiveRecursionDetector, HasIdentity, TypeIdentity};
pub use self::dedicated::pytest::{
    AutouseFixture, CollectedTest, CollectedTestClass, FixtureBinding, FixtureCompletion,
    FixtureExposure, FixtureNameSource, FixtureRenameConflict, FixtureStringCompletions,
    LiteralFixtureRequest, NearestPytestConfiguration, PYTEST_CONFIG_FILE_NAMES, ParameterRequest,
    ParameterSlot, ParametrizeMark, ParametrizedName, PytestCollectionError, PytestMarker,
    PytestTest, TestCase, autouse_fixtures_of_tests, collected_pytest_tests,
    collected_unittest_tests, fixture_bindings_for_parameter, fixture_exposures_for_definition,
    fixture_parameter_completions, fixture_rename_conflict, fixture_rename_conflict_in_file,
    fixture_string_completions, indirect_fixture_requests, is_autouse_fixture,
    is_collected_by_pytest, is_pytest_mark_generator, literal_fixture_request_type,
    literal_fixture_requests, literal_fixture_string_at, nearest_pytest_configuration,
    parameter_request, parametrize_mark, pytest_collection_errors, pytest_global_plugin_files,
    pytest_markers, pytest_registered_plugin_files, pytest_run_may_collect, pytest_test_cases,
    pytest_tests_in_file, unread_fixture_request_conflict,
};
pub(crate) use self::diagnostic::TypeCheckDiagnostics;
pub(crate) use self::diagnostic::register_lints;
pub use self::diagnostic::{
    IMPORT_NOT_FOUND, MISPLACED_DEPENDENCY, MISSING_RUNTIME_MEMBER, UNDECLARED_DEPENDENCY,
    UNDEFINED_REVEAL, UNRESOLVED_REFERENCE, UNUSED_RETURN_VALUE,
};
pub(crate) use self::infer::{
    ArgumentContextOrigin, InferredDeclaration, TruthinessAnalyzer, TypeContext,
    TypeExpressionFlags, infer_deferred_types, infer_definition_types, infer_expression_type,
    infer_expression_types, infer_expression_types_in, infer_predicate_truthiness,
    infer_same_file_expression_type_in, infer_scope_types, is_discarded_dict_key_assignment,
    original_class_type,
};
pub use self::infer::{ScopeInference, infer_complete_scope_types};
use self::infer::{
    function_known_decorator_flags, infer_function_default_types, infer_legacy_type_alias,
    legacy_type_alias_parameters,
};
pub(crate) use self::iteration::{
    extract_fixed_length_iterable_element_types, report_iteration_over_character,
};
pub use self::known_instance::KnownInstanceType;
pub(crate) use self::match_pattern::{
    ClassPatternPositionalResult, ClassPatternPositionalSource, class_pattern_coverage_target,
    class_pattern_positional_result, class_pattern_positional_sources, definite_match_pattern_type,
    definite_match_pattern_type_for_subject, exact_sequence_pattern_type, mapping_pattern_type,
    pattern_binding_fallthrough_type, same_enum_or_pattern_type, sequence_pattern_type_builder,
    singleton_pattern_type, starred_sequence_pattern_type, typed_dict_matches_class_pattern,
};
pub(crate) use self::operator_domain::{OperandGuard, UntestableOperand, operand_guard};
pub use self::optional_chain::OptionalWrapperAccess;
pub(crate) use self::optional_chain::optional_chain_present;
pub(crate) use self::relation_error::{ErrorContext, ErrorContextTree, ParameterDescription};
use self::set_theoretic::IntersectionElements;
use self::set_theoretic::KnownUnion;
use self::set_theoretic::RecursivelyDefined;
pub(crate) use self::set_theoretic::builder::{
    IntersectionBuilder, UnionAccumulator, UnionBuilder,
};
pub use self::set_theoretic::{IntersectionType, UnionType};
pub(crate) use self::signatures::Signature;
pub use self::signatures::{ParameterDefault, ParameterKind};
pub(crate) use self::subclass_of::{SubclassOfInner, SubclassOfType};
pub(crate) use self::type_expansion::expand_type;
pub use self::visibility::NameResolution;
pub(crate) use crate::diagnostic::add_inferred_python_version_hint_to_diagnostic;
use crate::django_settings;
use crate::place::{
    DefinedPlace, Definedness, ModuleGlobals, Place, PlaceAndQualifiers, Provenance, TypeOrigin,
    builtins_module_scope, imported_symbol, known_module_symbol, place_from_bindings,
};
use crate::semantic_model::NameKind;
use crate::suppression::{check_suppressions, suppressions};
use crate::types::bound_super::BoundSuperType;
use crate::types::call::bind::ConstructorCallableKind;
use crate::types::call::{
    Binding, Bindings, CallArguments, CallableBinding, are_specializations_of_one,
};
pub(crate) use crate::types::callable::{CallableType, CallableTypes};
pub(crate) use crate::types::class_base::ClassBase;
use crate::types::constraints::ConstraintSetBuilder;
use crate::types::context::{LintDiagnosticGuard, LintDiagnosticGuardBuilder};
pub use crate::types::dedicated::role::{
    FrameworkRole, class_body_annotation_is_semantic, class_framework_role,
};
pub(crate) use crate::types::deferred::DeferredOperation;
pub use crate::types::deferred::DeferredType;
use crate::types::diagnostic::{
    AttributeAccessMethod, INVALID_AWAIT, report_bad_attribute_access_call,
    report_bad_dunder_get_call, report_bad_import_call,
};
pub use crate::types::display::{DisplaySettings, SourceSpelling, TypeDetail, TypeDisplayDetails};
pub(crate) use crate::types::enums::basedpython_is_plain_value;
pub(crate) use crate::types::enums::{EnumClassLiteral, EnumComplementType, enum_metadata};
pub(crate) use crate::types::equality::{ComparisonSoundnessPolicy, equality_truthiness};
pub use crate::types::function::declared_return_type;
use crate::types::function::{
    DataclassTransformerFlags, DataclassTransformerParams, FunctionDecorators, FunctionSpans,
    FunctionType, KnownFunction, OverloadLiteral,
};
pub(crate) use crate::types::generics::GenericContext;
pub use crate::types::generics::Specialization;
use crate::types::generics::{ApplySpecialization, bind_typevar};
use crate::types::infer::{InferenceFlags, MethodCall};
use crate::types::known_instance::{InternedConstraintSet, InternedType, SentinelInstance};
use crate::types::match_type::type_alias_application;
pub use crate::types::method::{BoundMethodType, KnownBoundMethodType, WrapperDescriptorKind};
use crate::types::mro::{MroIterator, StaticMroError};
pub(crate) use crate::types::narrow::{NarrowingConstraint, infer_narrowing_constraints};
use crate::types::newtype::NewType;
pub use crate::types::overlapping::OverlappingType;
use crate::types::regex::RegexGroups;
pub use crate::types::restricted::RestrictedType;
use crate::types::signatures::{CallableSignature, ConcatenateTail, walk_signature};
pub(crate) use crate::types::signatures::{Parameter, Parameters};
pub use crate::types::special_form::TypeQualifier;
pub use crate::types::tuple::{
    FixedLengthTuple, Tuple, TupleSpec, VariableLengthTuple, VariableSegment,
};
pub use crate::types::type_alias::TypeAliasType;
use crate::types::type_arguments::OpenTypeParameter;
pub use crate::types::type_form::TypeFormType;
pub(crate) use crate::types::typed_dict::TypedDictType;
pub(crate) use crate::types::typevar::{
    BindingContext, BoundTypeVarIdentity, ParamSpecAttrKind, SelfTypeVarOrigin,
    TypeVarBoundOrConstraints, TypeVarNonce,
};
pub use crate::types::typevar::{BoundTypeVarInstance, TypeVarKind};
use crate::types::typevar::{TypeVarDomain, TypeVarFreshening, TypeVarInstance, TypeVarSet};
use crate::types::union_type_instance::UnionTypeInstance;
pub use crate::types::unsafe_union::UnsafeUnionType;
pub use crate::types::variance::TypeVarVariance;
use crate::types::variance::{VarianceContext, VarianceInferable, VarianceTerm};
use crate::types::visitor::{
    any_over_type, any_over_type_including_alias_arguments, dynamic_content,
};
use crate::{Db, FxOrderSet, HasType, Program, SemanticModel};
pub(crate) use class::{
    ClassLiteral, ClassLiteralFlags, ClassType, GenericAlias, StaticClassLiteral,
};
pub use class::{KnownClass, MethodDecorator, SlotDescriptorType};
use instance::Protocol;
pub use instance::{NominalInstanceType, ProtocolInstanceType};
use protocol_class::ReifiedMember;

/// basedpython: how a bare `**X` in a callable arrow's parameter list expands.
/// See [`Type::unpacked_kwargs`].
pub enum UnpackedKwargs<'db> {
    /// a `ParamSpec` or keyword-variadic pack — the whole parameter list is the pack,
    /// so it lowers to `Callable[X, R]`
    ParameterPack,
    /// a `TypedDict` — its keys become keyword parameters, spelled `**kwargs: Unpack[X]`
    /// in python
    TypedDict,
    /// a protocol — its data members become keyword parameters. Python has no spelling
    /// for this, so the lowering emits them explicitly
    Protocol(Vec<(Name, Type<'db>)>),
}
pub(crate) use literal::{
    BytesLiteralType, EnumLiteralType, LiteralValueType, LiteralValueTypeKind, StringLiteralType,
};
use ruff_db::files::File;
pub use special_form::SpecialFormType;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::place::ScopedPlaceId;
use ty_python_core::scope::ScopeId;
use ty_python_core::{ProgramFile, Truthiness, place_table, semantic_index, use_def_map};

mod abstract_methods;
mod annotation_target;
mod anon_named_tuple;
mod attribute_write;
mod bool;
mod bound_super;
mod build_stamps;
mod call;
pub mod call_type_forms;
mod callable;
pub mod character;
pub(crate) mod check_order;
mod class;
mod class_base;
pub mod classinfo_spelling;
pub(crate) mod composition;
pub(crate) mod conformance;
mod constraints;
pub(crate) mod context;
mod context_manager;
pub mod context_params;
pub(crate) mod context_sensitive;
pub(crate) mod conversions;
pub(crate) mod creation;
mod cycle_marker;
mod cycle_widen;
mod cyclic;
pub(crate) mod dedicated;
mod deferred;
pub(crate) mod deferred_imports;
mod diagnostic;
mod dict;
pub(crate) mod display;
pub(crate) mod enums;
mod equality;
pub mod exceptions;
pub(crate) mod extensions;
pub mod format;
mod fresh_generator;
pub(crate) mod function;
mod generics;
mod gradual;
pub mod ide_support;
pub(crate) mod immutability;
pub(crate) mod implicit_names;
mod infer;
pub(crate) mod inferred_narrowing;
pub(crate) mod inferred_signature;
mod instance;
pub(crate) mod int_range;
mod iteration;
mod known_instance;
mod lifetimes;
pub mod list_members;
mod literal;
mod lowering_reads;
mod match_pattern;
pub(crate) mod match_type;
mod member;
mod method;
mod module_api;
mod mro;
pub(crate) mod name_fallback;
pub(crate) mod narrow;
pub(crate) mod narrowing_guards;
mod newtype;
pub(crate) mod normal_completion;
mod operator_domain;
mod operator_override;
pub(crate) mod optional_chain;
mod overlapping;
mod overrides;
mod passed_operand;
pub(crate) mod place_stability;
mod protocol_class;
pub(crate) mod range_object;
pub(crate) mod receivers;
mod recursive;
pub(crate) mod required_init;
pub mod return_value_markers;
pub(crate) use recursive::RecursiveMapping;
pub use recursive::{RecursiveType, RecursiveVar, UnfoldResult};
mod regex;
pub(crate) mod reified_infer;
pub(crate) mod relation;
mod relation_error;
pub mod repeated_underscore;
mod restricted;
pub(crate) mod runtime_reads;
pub(crate) mod runtime_spelling;
mod safe_variance;
mod set_theoretic;
pub(crate) mod shadowed_modules;
mod signatures;
pub mod soundness;
pub mod soundness_sites;
mod special_form;
pub(crate) mod state_invalidations;
pub(crate) mod state_reads;
pub mod static_resource;
mod string_annotation;
mod stub_consistency;
pub(crate) mod stub_implementation;
mod subclass_of;
pub(crate) mod template;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod told_classes;
pub(crate) mod trailing_lambda;
mod tuple;
pub(crate) mod type_alias;
pub mod type_arguments;
mod type_expansion;
pub(crate) mod type_fn;
mod type_form;
mod typed_dict;
mod typevar;
pub mod unbound_members;
pub(crate) mod underscore_names;
mod union_type_instance;
mod unpacker;
mod unsafe_union;
pub(crate) mod unused_imports;
mod variance;
pub(crate) mod visibility;
mod visitor;

mod definition;
pub(crate) mod definition_resolution;
mod descriptor_override;
#[cfg(test)]
mod property_tests;
pub(crate) mod subscript;

pub fn check_types(db: &dyn Db, file: ProgramFile<'_>) -> Vec<Diagnostic> {
    check_types_with(db, file, Vec::new()).0
}

/// basedpython: the imports of `file` that nothing reads, decided as `unused-import` decides it
/// for a `.by` file, but for a file of any kind and whatever rules are selected
pub fn unread_imports(db: &dyn Db, file: ProgramFile<'_>) -> Vec<unused_imports::UnreadImport> {
    let inferred = inferred_diagnostics(db, file);
    unused_imports::unread_imports(db, file, &inferred)
}

/// basedpython: the edits that remove every import of `file`, a `.by` file, that `unused-import`
/// has a fix for, whether or not the rule is selected, and every one unused once those that rebind
/// its name are gone, sorted and without overlaps. an import stays where `keep` answers `true` for
/// its qualified name (`a.b.c` for `from a.b import c`) and the name it is bound as
pub fn unused_import_removals(
    db: &dyn Db,
    file: ProgramFile<'_>,
    keep: &dyn Fn(&str, &str) -> bool,
) -> Vec<ruff_diagnostics::Edit> {
    let inferred = inferred_diagnostics(db, file);
    unused_imports::unused_import_removals(db, file, &inferred, keep)
}

/// basedpython: the edits that remove `imports`, some of what [`unread_imports`] answered for
/// `file`, as the fix of `unused-import` removes them, sorted and without overlaps
pub fn unread_import_removals(
    db: &dyn Db,
    file: ProgramFile<'_>,
    imports: &[unused_imports::UnreadImport],
) -> Vec<ruff_diagnostics::Edit> {
    unused_imports::unread_import_removals(db, file, imports)
}

/// [`check_types`], with lint diagnostics worked out elsewhere folded in, and every type
/// expression the transpiler writes as the type it means.
///
/// See [`crate::check_file_with`] for what `external` is and why its suppressions
/// are applied here rather than where it was computed.
pub(crate) fn check_types_with(
    db: &dyn Db,
    file: ProgramFile<'_>,
    external: Vec<Diagnostic>,
) -> (Vec<Diagnostic>, Vec<template::WrittenType>) {
    let source_file = file.file(db);
    let _span = tracing::trace_span!("check_types", ?source_file).entered();
    tracing::debug!("Checking file '{path}'", path = source_file.path(db));

    let index = semantic_index(db, file);
    let mut diagnostics = inferred_diagnostics(db, file);

    // basedpython: a diagnostic inside an operand of a boolean operation that another inference
    // reads is reported once the whole file says how each operation was read
    let read_as_types: FxHashSet<_> = diagnostics.type_read_bool_ops().collect();
    diagnostics.decide_reachability(|scope, range| {
        crate::reachability::is_range_reachable_reading(db, index, scope, range, &|bool_op| {
            read_as_types.contains(&bool_op)
        })
    });

    // basedpython: whether a name a lowering writes into code holds there the binding the
    // checker resolved is asked once the file is inferred
    for checks in runtime_reads::file_runtime_read_checks(db, file) {
        diagnostics.extend(&checks.diagnostics);
    }

    // basedpython: an import may be used only through an extension it makes applicable,
    // which only the whole file's inference knows
    let mut unused_imports = TypeCheckDiagnostics::default();
    unused_imports::report_unused_imports(db, file, &diagnostics, &mut unused_imports);
    diagnostics.extend(&unused_imports);

    // basedpython: a module another first-party root also provides is a fact about the roots,
    // decided once for all of them
    shadowed_modules::report_shadowed_module(db, file, &mut diagnostics);
    shadowed_modules::report_unshippable_module(db, file, &mut diagnostics);

    // basedpython: the value a setting holds is the settings module's once it has run, which may
    // be the value an assignment of another module gives it
    dedicated::django::report_invalid_setting_values(db, file, &mut diagnostics);
    dedicated::django::report_unimportable_setting_paths(db, file, &mut diagnostics);

    // basedpython: what pytest refuses as it collects a test module is read off every node it
    // collects a test under, which may be a class the test is not defined in
    dedicated::pytest::report_collection_failures(db, file, &mut diagnostics);
    // basedpython: a `usefixtures` mark of a class or a module applies to tests it does not
    // decorate, each under the nodes it applies to them under
    dedicated::pytest::report_unknown_fixture_strings(db, file, &mut diagnostics);
    // basedpython: a hook's write to the options pytest collects tests by may be made in any
    // module whose code a hook runs, which only the project's sessions say
    dedicated::pytest::report_unread_naming_patterns(db, file, &mut diagnostics);
    // basedpython: a fixture's requests are read for a cycle once every fixture is inferred, as
    // reading them may infer the fixture that asks
    dedicated::pytest::report_fixture_cycles(db, file, &mut diagnostics);
    // basedpython: what pytest refuses of a test, a fixture or a call is read off the nodes the
    // project collects it under, which the inference of a body must not ask
    dedicated::pytest::report_function_checks(db, file, &mut diagnostics);

    diagnostics.extend_diagnostics(
        index
            .semantic_syntax_errors()
            .iter()
            .map(|error| Diagnostic::invalid_syntax(source_file, error, error)),
    );

    report_external(db, source_file, external, &mut diagnostics);

    let written_types = diagnostics.written_types().to_vec();
    let diagnostics = check_suppressions(db, file.python_file(db), diagnostics);

    (diagnostics, written_types)
}

/// basedpython: every boolean operation `file`'s inference read as a type expression, sorted,
/// for a question about reachability asked once the file is inferred
/// ([`crate::reachability::is_range_reachable_reading`])
#[salsa::tracked(returns(deref), heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn type_read_bool_ops(db: &dyn Db, file: ProgramFile<'_>) -> Box<[NodeIndex]> {
    let mut bool_ops: Vec<_> = inferred_diagnostics(db, file)
        .type_read_bool_ops()
        .collect();
    bool_ops.sort_unstable();
    bool_ops.into_boxed_slice()
}

/// the diagnostics of `file`'s inference, every scope's and every implicit alias's, before
/// anything worked out from the whole of them is added
fn inferred_diagnostics(db: &dyn Db, file: ProgramFile<'_>) -> TypeCheckDiagnostics {
    let source_file = file.file(db);
    let mut diagnostics = TypeCheckDiagnostics::default();
    let mut legacy_aliases = Vec::new();

    check_order::infer_file_in_check_order(db, file, |_, result| {
        if let Some(scope_diagnostics) = result.diagnostics() {
            diagnostics.extend(scope_diagnostics);
        }
        legacy_aliases.extend_from_slice(result.legacy_aliases());
    });

    // Aliases can be referenced repeatedly, across scopes, or through mutually recursive
    // aliases. Collect their diagnostics once, outside the recursive inference queries.
    let mut checked_aliases = FxHashSet::default();
    let diagnostic_key = |diagnostic: &Diagnostic| {
        let span = diagnostic.primary_span()?;
        (span.file() == &UnifiedFile::Ty(source_file)).then_some((diagnostic.id(), span.range()))
    };
    let mut reported = if legacy_aliases.is_empty() {
        FxHashSet::default()
    } else {
        diagnostics
            .iter_with_undecided()
            .filter_map(diagnostic_key)
            .collect()
    };
    while let Some(definition) = legacy_aliases.pop() {
        if !checked_aliases.insert(definition) {
            continue;
        }
        let inference =
            infer_legacy_type_alias(db, definition, legacy_type_alias_parameters(db, definition));
        // Runtime-value inference can report the same error with different wording for its
        // expression context. Keep that diagnostic when the rule and source location match.
        // Compare with earlier inference results only: one alias can produce distinct errors
        // for the same rule and location.
        diagnostics.extend_filtered(&inference.context.diagnostics, |diagnostic| {
            diagnostic_key(diagnostic).is_none_or(|key| !reported.contains(&key))
        });
        reported.extend(
            inference
                .context
                .diagnostics
                .iter_with_undecided()
                .filter_map(diagnostic_key),
        );
        legacy_aliases.extend_from_slice(&inference.legacy_aliases);
    }
    diagnostics
}

/// Apply `file`'s suppression comments to diagnostics computed outside this crate.
///
/// A suppressed one is dropped and the comment that silenced it marked used, both
/// exactly as for a diagnostic the type checker raised itself. The marking is the
/// point: without it `unused-ignore-comment` reports the very comment that did the
/// silencing.
fn report_external(
    db: &dyn Db,
    file: File,
    external: Vec<Diagnostic>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    if external.is_empty() {
        return;
    }

    let suppressions = suppressions(db, crate::types::context::chosen_python_file(db, file));

    for diagnostic in external {
        let suppression = diagnostic
            .id()
            .as_lint()
            .and_then(|name| db.lint_registry().get(name.as_str()).ok())
            .zip(diagnostic.primary_span().and_then(|span| span.range()))
            .and_then(|(lint, range)| suppressions.find_suppression(range, lint));

        match suppression {
            Some(suppression) => diagnostics.mark_used(suppression.id()),
            None => diagnostics.push(diagnostic),
        }
    }
}

/// Infer the type of a binding.
pub(crate) fn binding_type<'db>(db: &'db dyn Db, definition: Definition<'db>) -> Type<'db> {
    let inference = infer_definition_types(db, definition);
    inference.binding_type(definition)
}

/// Returns whether a definition may represent a value that exists at runtime.
///
/// Type-checking-only decorators and guards never represent runtime values. Private type-variable
/// declarations, PEP 613 and PEP 695 aliases, and unambiguous implicit aliases in stub files
/// are also typing-only, while public aliases and genuine runtime values remain visible.
///
/// ```python
/// _T = TypeVar("_T")  # Typing-only helper.
/// _Alias: TypeAlias = list[int]  # Typing-only alias.
/// _runtime_typevar = make_typevar()  # Runtime value.
/// _runtime_callback = callbacks[0]  # Runtime value.
/// ```
///
/// basedpython: pytest's collection asks this of the bindings of the modules and classes it reads,
/// and typing a binding may type the parameters of a function it calls, which asks pytest whether
/// that function is a test. the fixpoint starts from a binding that exists
#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| true)]
pub(crate) fn may_exist_at_runtime<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let file = definition.program_file(db);
    let parsed = parsed_module(db, file.python_file(db));
    let module = parsed.load(db);

    // Definitions inside an `if TYPE_CHECKING` block are never available at runtime.
    if semantic_index(db, file).is_in_type_checking_block(
        definition.file_scope(db),
        definition.full_range(db, &module).range(),
    ) {
        return false;
    }

    // A declaration (without binding) can describe a value initialized elsewhere, but inference
    // only records its declared type. Treat it as a possible runtime value without querying the
    // type of its binding.
    let is_stub = file.file(db).is_stub(db);
    if !definition.kind(db).category(is_stub, &module).is_binding() {
        return true;
    }

    // basedpython: whether a function is typing-only is read off its decorators without applying
    // them. applying a decorator reads the function's signature, a return type recovered from the
    // body infers the body, and typing the body's parameters may ask whether this binding exists:
    // pytest asks it to decide whether the function is a test whose parameters are fixtures
    if let DefinitionKind::Function(function) = definition.kind(db) {
        return !(function_known_decorator_flags(db, definition)
            .contains(FunctionDecorators::TYPE_CHECK_ONLY)
            || KnownFunction::try_from_definition_and_name(
                db,
                definition,
                &function.node(&module).name,
            ) == Some(KnownFunction::TypeCheckOnly));
    }

    let inference = infer_definition_types(db, definition);
    let ty = inference.binding_type(definition);

    // A class or function decorated with `@type_check_only` never exists at runtime.
    if ty.is_type_check_only(db)
        || inference
            .undecorated_type()
            .is_some_and(|ty| ty.is_type_check_only(db))
    {
        return false;
    }

    // The remaining heuristics only apply to stub definitions.
    if !is_stub {
        return true;
    }

    let is_private = definition.place(db).as_symbol().is_some_and(|symbol| {
        matches!(
            NameKind::classify(place_table(db, definition.scope(db)).symbol(symbol).name()),
            NameKind::Sunder
        )
    });

    if !is_private {
        return true;
    }

    // Private type variables, parameter specifications, and type-variable tuples in stubs are
    // implementation details rather than runtime values.
    if let Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) = ty
        && typevar.definition(db) == Some(definition)
    {
        return false;
    }

    // Private PEP 613 and PEP 695 type aliases in stubs are also typing-only helpers.
    let model = SemanticModel::new(db, file);
    if model.is_type_alias_definition(definition) {
        return false;
    }

    let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
        return true;
    };

    // Treat only unambiguous union, `Literal`, and `Annotated` expressions as implicit aliases.
    // Other expressions may also be aliases, but a false negative is preferable to incorrectly
    // hiding a value that exists at runtime.
    match (ty, assignment.value(&module)) {
        (
            Type::KnownInstance(KnownInstanceType::UnionType(_)),
            ast::Expr::BinOp(ast::ExprBinOp {
                op: ast::Operator::BitOr,
                ..
            }),
        ) => false,
        (
            Type::KnownInstance(KnownInstanceType::Literal(_) | KnownInstanceType::Annotated(_)),
            ast::Expr::Subscript(subscript),
        ) => !matches!(
            subscript.value.inferred_type(&model),
            Some(Type::SpecialForm(_) | Type::ClassLiteral(_) | Type::GenericAlias(_))
        ),
        _ => true,
    }
}

/// Infer the type of a declaration, returning `Rejected` if it is not valid.
pub(crate) fn inferred_declaration<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> InferredDeclaration<'db> {
    let inference = infer_definition_types(db, definition);
    inference.inferred_declaration(definition)
}

/// Infer the type of a (possibly deferred) sub-expression of a [`Definition`].
///
/// Supports expressions that are evaluated within a type-params sub-scope.
///
/// ## Panics
/// If the expression is absent from the semantic index for the definition's file.
fn definition_expression_type<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> Type<'db> {
    let file = definition.program_file(db);
    let index = semantic_index(db, file);
    let file_scope = index.expression_scope_id(expression);
    let scope = file_scope.to_scope_id(db, file);
    definition_expression_type_in_scope(db, definition, expression, scope)
}

/// Find a factory's `name` argument. If it is supplied twice, use the positional
/// argument for error recovery.
fn factory_name_argument(arguments: &ast::Arguments) -> Option<&ast::Expr> {
    arguments
        .find_positional(0)
        .or_else(|| arguments.find_keyword("name").map(|keyword| &keyword.value))
}

/// Infer the literal name argument in a `TypeAliasType`, `TypeVar`, `ParamSpec`, or
/// `TypeVarTuple` assignment. These factories use `name` for the keyword argument.
///
/// Inferring the argument can re-enter the object's `__name__` lookup. Start cycle recovery
/// with no literal so the lookup can use `str`.
#[salsa::tracked(
    cycle_initial=|_, _, _, _| None,
    heap_size=ruff_memory_usage::heap_size,
)]
fn factory_name_literal<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> Option<StringLiteralType<'db>> {
    let assignment = definition.kind(db).as_unannotated_assignment()?;
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let call = assignment.value(&module).as_call_expr()?;
    let name_arg = factory_name_argument(&call.arguments)?;
    definition_expression_type(db, definition, name_arg).resolve_string_literal(db)
}

/// the type a class written with type arguments denotes in a type expression. a subscripted
/// based-enum sum type (`Tree[int]`) denotes the union of its variants specialized by the type
/// arguments (`Node[int] | Leaf`), mirroring the bare enum, so generic enums see the same closed
/// variant set
pub(crate) fn specialized_class_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
) -> Type<'db> {
    if let ClassType::Generic(alias) = class
        && let ClassLiteral::Static(origin) = alias.origin(db)
        && let Some(union) = crate::types::class::based_enum_variant_union(db, origin)
    {
        return union.apply_specialization(db, alias.specialization(db));
    }
    Type::instance(db, env, class)
}

/// the runtime `__name__` of a type parameter. a legacy factory call names it with its argument,
/// which need not match the variable it is assigned to, and may not be a literal at all
fn typevar_dunder_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    typevar: TypeVarInstance<'db>,
) -> Type<'db> {
    match (typevar.kind(db), typevar.definition(db)) {
        (
            TypeVarKind::LegacyTypeVar
            | TypeVarKind::LegacyParamSpec
            | TypeVarKind::LegacyTypeVarTuple,
            Some(definition),
        ) => factory_name_literal(db, definition)
            .map(|name| Type::string_literal(db, name.value(db)))
            .unwrap_or_else(|| KnownClass::Str.to_instance(db, env)),
        _ => Type::string_literal(db, typevar.name(db)),
    }
}

/// the runtime `__name__` of a type alias. a `TypeAliasType(...)` call names it with its
/// argument, as a legacy type parameter is named
fn type_alias_dunder_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    alias: TypeAliasType<'db>,
) -> Type<'db> {
    match alias {
        TypeAliasType::PEP695(alias) => Type::string_literal(db, alias.name(db)),
        TypeAliasType::ManualPEP695(alias) => factory_name_literal(db, alias.definition(db))
            .map(|name| Type::string_literal(db, name.value(db)))
            .unwrap_or_else(|| KnownClass::Str.to_instance(db, env)),
    }
}

/// Infer a definition's expression using an explicitly supplied evaluation scope.
///
/// [`definition_expression_type`] can look up the scope of a string literal used as an annotation,
/// but not the scope of nodes parsed from its contents: those nodes are absent from the semantic
/// index. This helper lets the caller supply the enclosing annotation's scope for such nodes.
fn definition_expression_type_in_scope<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
    scope: ScopeId<'db>,
) -> Type<'db> {
    if scope == definition.scope(db) {
        // expression is in the definition scope
        let inference = infer_definition_types(db, definition);
        if let Some(ty) = inference.try_expression_type(expression) {
            ty
        } else if let Some(ty) =
            infer_deferred_types(db, definition).try_expression_type(expression)
        {
            ty
        } else if matches!(definition.kind(db), DefinitionKind::Function(_)) {
            infer_function_default_types(db, definition).expression_type(expression)
        } else {
            Type::unknown()
        }
    } else {
        // The expression is evaluated in another scope, such as a type-parameter scope
        // or the scope containing a function's parameter annotations.
        infer_complete_scope_types(db, scope).expression_type(expression)
    }
}

/// Infer the type and qualifiers of a deferred annotation expression that is a sub-expression of
/// a [`Definition`].
///
/// Supports expressions that are evaluated within a type-params sub-scope.
fn definition_expression_annotation<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    expression: &ast::Expr,
) -> TypeAndQualifiers<'db> {
    let file = definition.program_file(db);
    let index = semantic_index(db, file);
    let file_scope = index.expression_scope_id(expression);
    let scope = file_scope.to_scope_id(db, file);
    if scope == definition.scope(db) {
        let inference = infer_deferred_types(db, definition);
        TypeAndQualifiers::new(
            inference.expression_type(expression),
            TypeOrigin::Declared,
            inference.qualifiers(expression),
        )
    } else {
        let inference = infer_complete_scope_types(db, scope);
        TypeAndQualifiers::new(
            inference.expression_type(expression),
            TypeOrigin::Declared,
            inference.qualifiers(expression),
        )
    }
}

/// Active recursion state shared across nested type operations.
///
/// A transformation cache belongs to one mapping, but recursion can span specialization,
/// materialization, and meta-type projection. Preserve this context when starting a new mapping
/// visitor. Each operation keeps its own guards because its recursion keys and cycle fallbacks
/// differ.
#[derive(Default)]
struct TypeRecursionContext<'db> {
    meta_type: MetaTypeRecursion<'db>,
}

/// Guards shared by meta-type projections and the specializations they trigger.
///
/// Each projection also tracks direct alias recursion locally: those cycles add no new classes,
/// whereas re-entering through another projection can introduce metaclasses.
#[derive(Default)]
struct MetaTypeRecursion<'db> {
    aliases: ActiveRecursionDetector<(Program<'db>, TypeAliasType<'db>)>,
    growing_aliases: ActiveRecursionDetector<(Program<'db>, Definition<'db>)>,
    typevars: ActiveRecursionDetector<(Program<'db>, BoundTypeVarIdentity<'db>)>,
}

impl MetaTypeRecursion<'_> {
    fn is_active(&self) -> bool {
        !self.aliases.is_empty() || !self.growing_aliases.is_empty() || !self.typevars.is_empty()
    }
}

struct ApplyTypeMappingTag;
struct ApplyMaterializationEquivalence;

type MaterializationEquivalenceVisitor<'db> =
    Rc<CycleDetector<'db, ApplyMaterializationEquivalence, (Type<'db>, Type<'db>), bool, 1>>;

type MaterializationDependency<'db> = (Type<'db>, MaterializationKind);

type FresheningCache<'db> =
    CycleDetector<'db, ApplyTypeMappingTag, Type<'db>, Option<(Type<'db>, bool)>, 3>;

struct DependentMaterialization<'db> {
    result: Type<'db>,
    dependencies: Box<[MaterializationDependency<'db>]>,
}

#[derive(Clone, Copy)]
struct SpecializedSelf<'db> {
    original: BoundTypeVarInstance<'db>,
    specialization: Specialization<'db>,
    result: BoundTypeVarInstance<'db>,
}

type ParamSpecChoices<'db> = Vec<Vec<(BoundTypeVarInstance<'db>, Type<'db>)>>;

/// A [`TypeTransformer`] that is used in `apply_type_mapping` methods.
///
/// Some recursive transformations visit the same type under more than one mapping mode within a
/// single call chain. Keep separate cycle caches for those modes so one transformation cannot
/// reuse the result of another.
pub(crate) struct ApplyTypeMappingVisitor<'env, 'db> {
    env: &'env ProgramEnvironment<'db>,
    recursion_context: Option<&'env TypeRecursionContext<'db>>,
    /// Whether materialization also transforms type-variable bounds and defaults.
    materialize_typevar_bounds_and_defaults: bool,
    default: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    /// A method's context, receiver, and return type often repeat the same `Self`.
    specialized_self: Cell<Option<SpecializedSelf<'db>>>,
    /// Transforms argument hints in contravariant positions, such as callback inputs.
    /// If sibling inference leaves `T` unsolved, these positions can still use
    /// the full call's binding for `T`. The default transformer caches by type
    /// alone, so reusing it could give both positions the same substitution.
    flipped_argument_transformer: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    freshening: OnceCell<Box<FresheningCache<'db>>>,
    freshening_expanded_alias: Cell<bool>,
    top_materialization: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    bottom_materialization: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    top_specialization_materialization: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    bottom_specialization_materialization: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    promotion: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    skip_promotion: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    /// basedpython: the range widening in contravariant positions, which maps a type differently
    /// from the covariant positions the default transformer caches
    contravariant_range_widening: OnceCell<Box<TypeTransformer<'db, ApplyTypeMappingTag>>>,
    materialization_equivalence: OnceCell<MaterializationEquivalenceVisitor<'db>>,
    materialization_dependencies: RefCell<Vec<MaterializationDependency<'db>>>,
    dependent_materializations:
        RefCell<FxHashMap<MaterializationDependency<'db>, DependentMaterialization<'db>>>,
}

impl<'env, 'db> ApplyTypeMappingVisitor<'env, 'db> {
    fn new(env: &'env ProgramEnvironment<'db>) -> Self {
        Self {
            env,
            recursion_context: None,
            materialize_typevar_bounds_and_defaults: true,
            default: OnceCell::default(),
            specialized_self: Cell::default(),
            flipped_argument_transformer: OnceCell::default(),
            freshening: OnceCell::default(),
            freshening_expanded_alias: Cell::default(),
            top_materialization: OnceCell::default(),
            bottom_materialization: OnceCell::default(),
            top_specialization_materialization: OnceCell::default(),
            bottom_specialization_materialization: OnceCell::default(),
            promotion: OnceCell::default(),
            skip_promotion: OnceCell::default(),
            contravariant_range_widening: OnceCell::default(),
            materialization_equivalence: OnceCell::default(),
            materialization_dependencies: RefCell::default(),
            dependent_materializations: RefCell::default(),
        }
    }

    fn with_recursion_context(mut self, context: Option<&'env TypeRecursionContext<'db>>) -> Self {
        self.recursion_context = context;
        self
    }

    fn project_meta_type(&self, db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
        match self.recursion_context {
            Some(context) => ty.to_meta_type_with_recursion(db, self.env, context),
            None => ty.to_meta_type(db, self.env),
        }
    }

    fn materialization_equivalence(&self) -> &MaterializationEquivalenceVisitor<'db> {
        self.materialization_equivalence
            .get_or_init(|| Rc::new(CycleDetector::new(true)))
    }

    /// Keep track of whether this part of a freshening exposed an alias body.
    /// An enclosing union may need to simplify even when the alias was inside a tuple.
    fn track_alias_expansion<T>(&self, f: impl FnOnce() -> T) -> (T, bool) {
        let previous = self.freshening_expanded_alias.replace(false);
        let result = f();
        let expanded = self.freshening_expanded_alias.get();
        self.freshening_expanded_alias.set(previous || expanded);
        (result, expanded)
    }

    fn visit(
        &self,
        db: &'db dyn Db,
        ty: Type<'db>,
        type_mapping: &TypeMapping<'_, 'db>,
        func: impl FnOnce() -> Type<'db>,
    ) -> Type<'db> {
        if matches!(type_mapping, TypeMapping::WidenRecursiveInference(_)) {
            // This mapping caches by both type and remaining depth.
            return func();
        }
        if matches!(type_mapping, TypeMapping::FreshenBoundTypeVars { .. }) {
            // Cache the expansion flag with the type so reusing a mapped operand has
            // the same effect on its enclosing union or intersection as visiting it.
            let cache = self.freshening.get_or_init(Box::default);
            let Some((mapped, expanded)) =
                cache.visit(db, ty, || Some(self.track_alias_expansion(func)))
            else {
                return ty;
            };
            if expanded {
                self.freshening_expanded_alias.set(true);
            }
            return mapped;
        }
        let type_transformer = match type_mapping {
            TypeMapping::ApplySpecialization(ApplySpecialization::ArgumentHint {
                flipped: true,
                ..
            }) => &self.flipped_argument_transformer,
            TypeMapping::Materialize(MaterializationKind::Top) => &self.top_materialization,
            TypeMapping::Materialize(MaterializationKind::Bottom) => &self.bottom_materialization,
            TypeMapping::ApplySpecializationWithMaterialization {
                materialization_kind: MaterializationKind::Top,
                ..
            } => &self.top_specialization_materialization,
            TypeMapping::ApplySpecializationWithMaterialization {
                materialization_kind: MaterializationKind::Bottom,
                ..
            } => &self.bottom_specialization_materialization,
            TypeMapping::Promote(PromotionMode::On, _) => &self.promotion,
            TypeMapping::Promote(PromotionMode::Off, _) => &self.skip_promotion,
            TypeMapping::WidenGrowingRanges(widening) if widening.is_contravariant() => {
                &self.contravariant_range_widening
            }
            _ => &self.default,
        };
        let type_transformer = type_transformer.get_or_init(Box::default);
        let TypeMapping::Materialize(kind) = type_mapping else {
            return type_transformer.visit_type(db, ty, func);
        };
        let key = (ty, *kind);
        if let Some(cached) = self.dependent_materializations.borrow().get(&key) {
            self.materialization_dependencies
                .borrow_mut()
                .extend_from_slice(&cached.dependencies);
            return cached.result;
        }
        let dependencies_start = self.materialization_dependencies.borrow().len();
        type_transformer.visit_type_with_cycle_fallback(
            db,
            ty,
            func,
            |active| {
                // A recursive alias can expand to an active callable or union before
                // its materialization is known. Let the alias's guard close the
                // cycle so the other parts of the expansion are materialized.
                if matches!(ty, Type::Callable(_) | Type::Union(_)) {
                    None
                } else {
                    self.materialization_dependencies
                        .borrow_mut()
                        .push((active, *kind));
                    Some(ty)
                }
            },
            |result| {
                // A fallback leaves a recursive reference unchanged. Intermediate results
                // depend on that active guard, even across a variance change. Once the
                // guard itself finishes, its result can be reused outside that cycle.
                let mut dependencies = self.materialization_dependencies.borrow_mut();
                let mut seen = FxHashSet::default();
                dependencies
                    .extract_if(dependencies_start.., |dependency| {
                        !seen.insert(*dependency) || *dependency == key
                    })
                    .for_each(drop);
                let mut dependent_materializations = self.dependent_materializations.borrow_mut();
                // Only scan when this guard was used as a dependency. Most children of a
                // recursive alias depend only on the alias, so scanning each is quadratic.
                if seen.contains(&key) {
                    dependent_materializations
                        .retain(|_, cached| !cached.dependencies.contains(&key));
                }
                if dependencies.len() == dependencies_start {
                    true
                } else {
                    // Reuse partial results while all their guards remain active. Without
                    // this cache, shared callables inside a recursive alias take exponential
                    // work. Finishing any dependency above evicts the partial result.
                    dependent_materializations.insert(
                        key,
                        DependentMaterialization {
                            result,
                            dependencies: dependencies[dependencies_start..].into(),
                        },
                    );
                    false
                }
            },
        )
    }

    fn is_equivalent_to_materialization(
        &self,
        db: &'db dyn Db,
        left: Type<'db>,
        right: Type<'db>,
    ) -> bool {
        // Equivalence is reflexive even for gradual types. An unchanged type
        // needs neither a recursion guard nor a pair of redundancy checks.
        if left == right {
            left.assert_not_recursive_var();
            return true;
        }

        // `type N[T] = list[N[list[T]]] | T` stands for the alias with other arguments each time it
        // is unfolded, so comparing what the two stand for would not end. One that materializing
        // changes has a dynamic type in it
        if matches!(
            left.to_relation_identity(db),
            TypeIdentity::GrowingTypeAlias(_) | TypeIdentity::GrowingUnion(_)
        ) {
            return false;
        }

        self.materialization_equivalence()
            .visit(db, (left, right), || {
                // Equivalence is symmetric, but empirically it's faster to check the top
                // materialization (`right`) against the original type (`left`) first, since we
                // can short-circuit the reverse check, which may walk deeply nested type arguments.
                right.is_equivalent_to_with_materialization_visitor(db, left, self)
            })
    }

    fn for_new_materialization_root(&self) -> Self {
        let materialization_equivalence = OnceCell::new();
        let was_empty =
            materialization_equivalence.set(Rc::clone(self.materialization_equivalence()));
        debug_assert!(was_empty.is_ok());

        Self {
            materialization_equivalence,
            recursion_context: self.recursion_context,
            materialize_typevar_bounds_and_defaults: self.materialize_typevar_bounds_and_defaults,
            ..Self::new(self.env)
        }
    }
}

/// A [`CycleDetector`] that is used in `find_legacy_typevars` methods.
pub(crate) type FindLegacyTypeVarsVisitor<'db> =
    CycleDetector<'db, FindLegacyTypeVars, Type<'db>, (), 3>;

#[derive(Debug)]
pub(crate) struct FindLegacyTypeVars;

/// A [`CycleDetector`] that is used in `visit_specialization` methods.
type SpecializationVisitor<'db> =
    CycleDetector<'db, VisitSpecialization, (Type<'db>, TypeVarVariance), (), 3>;
struct VisitSpecialization;

impl<'db> HasIdentity<'db> for (Type<'db>, TypeVarVariance) {
    type Id = (TypeIdentity<'db>, TypeVarVariance);

    fn may_share_identity(&self, db: &'db dyn Db, other: &Self) -> bool {
        let (self_ty, self_variance) = self;
        let (other_ty, other_variance) = other;
        self_variance == other_variance && self_ty.may_share_type_identity(db, *other_ty)
    }

    fn to_identity(&self, db: &'db dyn Db) -> Self::Id {
        let (ty, variance) = self;
        (ty.to_type_identity(db), *variance)
    }
}

/// The standard-library `typing` module or its `typing_extensions` backport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize)]
pub enum TypingModule {
    /// The standard-library `typing` module.
    Typing,
    /// The `typing_extensions` backport.
    TypingExtensions,
}

impl TypingModule {
    /// Return the module for a `TypedDict` special form, including a union of the special forms
    /// exported by `typing` and `typing_extensions`.
    fn from_typed_dict_type<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<Self> {
        match ty {
            Type::SpecialForm(SpecialFormType::TypedDict(module)) => Some(module),
            Type::Union(union) => {
                let mut elements = union.elements(db).iter();
                let Type::SpecialForm(SpecialFormType::TypedDict(module)) = elements.next()? else {
                    return None;
                };
                elements.try_fold(*module, |module, element| {
                    let Type::SpecialForm(SpecialFormType::TypedDict(element_module)) = element
                    else {
                        return None;
                    };
                    // `typing_extensions.TypedDict` always offers strictly more functionality than `typing.TypedDict`.
                    // If any element is from `typing`, we therefore infer that the type is a `typing.TypedDict`,
                    // since an operation on a union is only valid if the operation is valid on all elements in the
                    // union.
                    Some(match (module, element_module) {
                        (Self::TypingExtensions, Self::TypingExtensions) => Self::TypingExtensions,
                        _ => Self::Typing,
                    })
                })
            }
            _ => None,
        }
    }

    const fn from_type_alias_class(class: KnownClass) -> Option<Self> {
        match class {
            KnownClass::TypeAliasType => Some(Self::Typing),
            KnownClass::ExtensionsTypeAliasType => Some(Self::TypingExtensions),
            _ => None,
        }
    }

    const fn type_alias_class(self) -> KnownClass {
        match self {
            Self::Typing => KnownClass::TypeAliasType,
            Self::TypingExtensions => KnownClass::ExtensionsTypeAliasType,
        }
    }
}

/// Whether a type represents the upper or lower bound of a gradual type.
///
/// For generic specializations, this matters only if there is at least one invariant or constrained
/// type parameter. For example, we represent `Top[list[Any]]` as a `GenericAlias` with
/// `MaterializationKind` set to Top, which we denote as `Top[list[Any]]`.
/// A type `Top[list[T]]` includes all fully static list types `list[U]` where `U` is
/// a supertype of `Bottom[T]` and a subtype of `Top[T]`.
///
/// Similarly, there is `Bottom[list[Any]]`.
/// This type is harder to make sense of in a set-theoretic framework, but
/// it is a subtype of all materializations of `list[Any]`.
///
/// Recursive type aliases also retain their materialization kind so that materializing the alias
/// body preserves stable recursive references.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
pub enum MaterializationKind {
    Top,
    Bottom,
}

impl MaterializationKind {
    /// Flip the materialization type: `Top` becomes `Bottom` and vice versa.
    #[must_use]
    const fn flip(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
}

/// The descriptor protocol distinguishes two kinds of descriptors. Non-data descriptors
/// define a `__get__` method, while data descriptors additionally define a `__set__`
/// method or a `__delete__` method. This enum is used to categorize attributes into two
/// groups: (1) data descriptors and (2) normal attributes or non-data descriptors.
#[derive(Clone, Debug, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum AttributeKind {
    DataDescriptor,
    NormalOrNonDataDescriptor,
}

impl AttributeKind {
    const fn is_data(self) -> bool {
        matches!(self, Self::DataDescriptor)
    }
}

/// An interned description of an invalid implicit `__get__` call.
///
/// Member lookup carries this compact context through unions and fallbacks. Expression inference
/// reconstructs the concrete [`CallError`] if the invalid access remains after applying lookup
/// fallbacks and local assignment information.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
struct DescriptorGetCallContext<'db> {
    #[returns(copy)]
    descriptor_type: Type<'db>,
    #[returns(copy)]
    callable_type: Type<'db>,
    #[returns(copy)]
    instance: Option<Type<'db>>,
    #[returns(copy)]
    owner: Type<'db>,
}

impl get_size2::GetSize for DescriptorGetCallContext<'_> {}

impl<'db> DescriptorGetCallContext<'db> {
    /// Reconstructs the implicit call and returns its error if the call is still invalid.
    fn into_error(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Option<CallError<'db>> {
        let descriptor_type = self.descriptor_type(db);
        let instance = self.instance(db).unwrap_or_else(|| Type::none(db, env));
        let owner = self.owner(db);
        self.callable_type(db)
            .try_call(
                db,
                env,
                &CallArguments::positional([descriptor_type, instance, owner]),
            )
            .err()
    }
}

/// The type and descriptor kind produced by an implicit `__get__` call.
#[derive(Clone, Debug, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct DescriptorGetResult<'db> {
    pub(crate) return_type: Type<'db>,
    kind: AttributeKind,
}

/// A failed implicit descriptor call together with its recovery value.
#[derive(Clone, Debug, Copy, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct DescriptorGetError<'db> {
    fallback: DescriptorGetResult<'db>,
    context: DescriptorGetCallContext<'db>,
}

impl<'db> DescriptorGetError<'db> {
    /// Returns the descriptor's declared return type and kind despite the invalid call.
    pub(crate) const fn fallback(self) -> DescriptorGetResult<'db> {
        self.fallback
    }
}

fn descriptor_get_result<'db>(
    return_type: Type<'db>,
    kind: AttributeKind,
    error: Option<DescriptorGetCallContext<'db>>,
) -> Result<Option<DescriptorGetResult<'db>>, DescriptorGetError<'db>> {
    let result = DescriptorGetResult { return_type, kind };
    match error {
        Some(context) => Err(DescriptorGetError {
            fallback: result,
            context,
        }),
        None => Ok(Some(result)),
    }
}

/// An operation that failed while resolving an attribute.
#[derive(Clone, Debug, Copy, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
enum MemberLookupErrorKind<'db> {
    DescriptorGet(DescriptorGetCallContext<'db>),

    /// An invalid fallback call, represented by its receiver and requested attribute name.
    ///
    /// Retaining only these arguments avoids storing call bindings in cached lookup results.
    GetAttr {
        receiver: Type<'db>,
        name: Type<'db>,
    },

    /// An invalid module-level `__getattr__` call, stored without its call bindings.
    ModuleGetAttr {
        callable: Type<'db>,
        name: Type<'db>,
    },

    /// An invalid attribute-interception call, represented by its receiver and attribute name.
    GetAttribute {
        receiver: Type<'db>,
        name: Type<'db>,
    },
}

/// A failed member lookup together with the member used to recover from the error.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
struct MemberLookupError<'db> {
    #[returns(copy)]
    fallback_member: ResolvedMember<'db>,
    #[returns(copy)]
    kind: MemberLookupErrorKind<'db>,
}

impl get_size2::GetSize for MemberLookupError<'_> {}

impl<'db> MemberLookupError<'db> {
    /// Reports the failed implicit call unless the lookup is shadowed or used for deletion.
    fn report_diagnostic(
        self,
        context: &InferContext<'db, '_>,
        object_type: Type<'db>,
        target: &ast::ExprAttribute,
        assigned_type: Option<Type<'db>>,
    ) {
        if matches!(target.ctx, ast::ExprContext::Del) {
            return;
        }

        let db = context.db();
        let env = context.program_environment();

        match self.kind(db) {
            MemberLookupErrorKind::DescriptorGet(call_context)
                if (assigned_type.is_none()
                    || call_context.descriptor_type(db).is_data_descriptor(db, env))
                    && let Some(failure) = call_context.into_error(db, env) =>
            {
                report_bad_dunder_get_call(
                    context,
                    &failure,
                    object_type,
                    call_context.descriptor_type(db),
                    target,
                );
            }
            kind @ (MemberLookupErrorKind::GetAttr { receiver, name }
            | MemberLookupErrorKind::GetAttribute { receiver, name }) => {
                let method = if matches!(kind, MemberLookupErrorKind::GetAttr { .. }) {
                    AttributeAccessMethod::GetAttr
                } else {
                    AttributeAccessMethod::GetAttribute
                };

                if method == AttributeAccessMethod::GetAttr && assigned_type.is_some() {
                    return;
                }

                if let Err(CallDunderError::CallError(kind, bindings, _)) = receiver
                    .try_call_dunder(
                        db,
                        env,
                        method.as_str(),
                        CallArguments::positional([name]),
                        TypeContext::default(),
                    )
                {
                    let failure = CallError(kind, bindings);
                    report_bad_attribute_access_call(
                        context,
                        &failure,
                        object_type,
                        target,
                        method,
                    );
                }
            }
            MemberLookupErrorKind::ModuleGetAttr { .. }
                if assigned_type.is_none()
                    && let Some(failure) = self.module_getattr_call_failure(db, env) =>
            {
                report_bad_attribute_access_call(
                    context,
                    &failure,
                    object_type,
                    target,
                    AttributeAccessMethod::GetAttr,
                );
            }
            MemberLookupErrorKind::DescriptorGet(_)
            | MemberLookupErrorKind::ModuleGetAttr { .. } => {}
        }
    }

    /// Reports a failed module `__getattr__` call on a `from` import.
    ///
    /// Imports defer this diagnostic until they have ruled out a real submodule:
    ///
    /// ```python
    /// from package import missing  # Calls package.__getattr__("missing").
    /// ```
    fn report_module_getattr_import_diagnostic(
        self,
        context: &InferContext<'db, '_>,
        module: ModuleLiteralType<'db>,
        target: &ast::Alias,
        name: &str,
    ) {
        if let Some(failure) =
            self.module_getattr_call_failure(context.db(), context.program_environment())
        {
            report_bad_import_call(context, &failure, module, target, name);
        }
    }

    /// Recreates a failed module `__getattr__` call without caching its call bindings.
    fn module_getattr_call_failure(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<CallError<'db>> {
        let MemberLookupErrorKind::ModuleGetAttr { callable, name } = self.kind(db) else {
            return None;
        };

        callable
            .try_call(db, env, &CallArguments::positional([name]))
            .err()
    }
}

/// A resolved member or an implicit-call error that retains its recovery value.
///
/// Unlike [`crate::place::LookupResult`], errors here describe failed attribute-access operations,
/// not undefined or possibly undefined places.
type MemberLookupResult<'db> = Result<ResolvedMember<'db>, MemberLookupError<'db>>;

/// A member and the property accessors needed to report deprecations at its use site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
enum ResolvedMember<'db> {
    /// A member with no deprecated property accessors.
    Plain(PlaceAndQualifiers<'db>),
    /// A member with deprecated property accessors, stored separately to keep ordinary lookups compact.
    WithDeprecations(DeprecatedMember<'db>),
}

/// Only members with deprecated property accessors need this additional storage.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
struct DeprecatedMember<'db> {
    #[returns(copy)]
    member: PlaceAndQualifiers<'db>,
    #[returns(copy)]
    properties: PropertyDeprecations<'db>,
}

impl get_size2::GetSize for DeprecatedMember<'_> {}

/// Deprecated property accessors retained independently of descriptor types. Distinct property
/// objects are disjoint types, but either can implement an attribute on an intersection.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
struct PropertyDeprecations<'db> {
    #[returns(ref)]
    getters: Box<[OverloadLiteral<'db>]>,
    #[returns(ref)]
    setters: Box<[OverloadLiteral<'db>]>,
    #[returns(ref)]
    deleters: Box<[OverloadLiteral<'db>]>,
}

impl get_size2::GetSize for PropertyDeprecations<'_> {}

impl<'db> PropertyDeprecations<'db> {
    fn functions(self, db: &'db dyn Db, access: ast::ExprContext) -> &'db [OverloadLiteral<'db>] {
        match access {
            ast::ExprContext::Load => self.getters(db),
            ast::ExprContext::Store => self.setters(db),
            ast::ExprContext::Del => self.deleters(db),
            ast::ExprContext::Invalid => &[],
        }
    }

    fn getters_only(self, db: &'db dyn Db) -> Self {
        Self::new(db, self.getters(db), [].as_slice(), [].as_slice())
    }

    /// Retain either alternative's deprecations: a union can invoke either accessor.
    fn union(self, db: &'db dyn Db, other: Self) -> Self {
        self.combine(db, other, false)
    }

    /// Retain deprecations only for access kinds deprecated in both alternatives. A
    /// non-deprecated getter can suppress read warnings without suppressing write warnings.
    fn intersection(self, db: &'db dyn Db, other: Self) -> Self {
        self.combine(db, other, true)
    }

    fn combine(self, db: &'db dyn Db, other: Self, intersection: bool) -> Self {
        let combine = |left: &[OverloadLiteral<'db>], right: &[OverloadLiteral<'db>]| {
            if intersection && (left.is_empty() || right.is_empty()) {
                Box::<[_]>::default()
            } else {
                left.iter().chain(right).copied().unique().collect()
            }
        };
        Self::new(
            db,
            combine(self.getters(db), other.getters(db)),
            combine(self.setters(db), other.setters(db)),
            combine(self.deleters(db), other.deleters(db)),
        )
    }
}

impl<'db> ResolvedMember<'db> {
    fn member(self, db: &'db dyn Db) -> PlaceAndQualifiers<'db> {
        match self {
            Self::Plain(member) => member,
            Self::WithDeprecations(member) => member.member(db),
        }
    }

    fn deprecated_properties(self, db: &'db dyn Db) -> Option<PropertyDeprecations<'db>> {
        match self {
            Self::WithDeprecations(member) => Some(member.properties(db)),
            Self::Plain(_) => None,
        }
    }

    fn new(
        db: &'db dyn Db,
        member: PlaceAndQualifiers<'db>,
        properties: Option<PropertyDeprecations<'db>>,
    ) -> Self {
        match properties {
            Some(properties) => {
                Self::WithDeprecations(DeprecatedMember::new(db, member, properties))
            }
            None => Self::Plain(member),
        }
    }

    /// Transform the member's value type without changing its property accessor deprecations.
    fn map_type(self, db: &'db dyn Db, f: impl FnOnce(Type<'db>) -> Type<'db>) -> Self {
        Self::new(
            db,
            self.member(db).map_type(f),
            self.deprecated_properties(db),
        )
    }
}

/// Combine accessor deprecations from alternative lookup paths. A non-deprecated path (`None`)
/// does not suppress deprecations from another possible path.
fn union_deprecated_properties<'db>(
    db: &'db dyn Db,
    left: Option<PropertyDeprecations<'db>>,
    right: Option<PropertyDeprecations<'db>>,
) -> Option<PropertyDeprecations<'db>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.union(db, right)),
        _ => left.or(right),
    }
}

fn member_lookup_result<'db>(
    db: &'db dyn Db,
    member: PlaceAndQualifiers<'db>,
    error: Option<MemberLookupErrorKind<'db>>,
    properties: Option<PropertyDeprecations<'db>>,
) -> MemberLookupResult<'db> {
    let member = ResolvedMember::new(db, member, properties);
    match error {
        Some(kind) => Err(MemberLookupError::new(db, member, kind)),
        None => Ok(member),
    }
}

fn map_member_lookup_type<'db>(
    db: &'db dyn Db,
    result: MemberLookupResult<'db>,
    f: impl FnOnce(Type<'db>) -> Type<'db>,
) -> MemberLookupResult<'db> {
    match result {
        Ok(member) => Ok(member.map_type(db, f)),
        Err(error) => Err(MemberLookupError::new(
            db,
            error.fallback_member(db).map_type(db, f),
            error.kind(db),
        )),
    }
}

/// Callers pass each union alternative as `element`. If a receiver is provided, this function
/// intersects it with `element` before looking up the member.
fn lookup_member_on_union_element<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    element: Type<'db>,
    name: &str,
    policy: MemberLookupPolicy,
    receiver: Option<Type<'db>>,
) -> MemberLookupResult<'db> {
    let receiver = receiver.map(|ty| IntersectionType::from_two_elements(db, env, ty, element));
    element.member_lookup_with_policy_and_receiver(db, env, name, policy, receiver)
}

fn distribute_member_lookup_over_bound_or_constraints<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound_or_constraints: TypeVarBoundOrConstraints<'db>,
    symbolic_receiver: Type<'db>,
    name: &str,
    policy: MemberLookupPolicy,
) -> MemberLookupResult<'db> {
    match bound_or_constraints {
        TypeVarBoundOrConstraints::UpperBound(bound) => bound
            .member_lookup_with_policy_and_receiver(db, env, name, policy, Some(symbolic_receiver)),
        TypeVarBoundOrConstraints::Constraints(constraints) => {
            let mut error = None;
            let mut properties = None;
            let member = constraints.map_with_boundness_and_qualifiers(db, env, |constraint| {
                let result = constraint.member_lookup_with_policy_and_receiver(
                    db,
                    env,
                    name,
                    policy,
                    Some(*constraint),
                );
                let result = map_member_lookup_type(db, result, |ty| match ty {
                    Type::BoundMethod(method) => Type::BoundMethod(
                        method.with_constrained_receiver(db, symbolic_receiver, *constraint),
                    ),
                    _ => ty,
                });
                error = error.or_else(|| result.err().map(|error| error.kind(db)));
                let member = result.unwrap_or_else(|error| error.fallback_member(db));
                properties =
                    union_deprecated_properties(db, properties, member.deprecated_properties(db));
                member.member(db)
            });
            member_lookup_result(db, member, error, properties)
        }
    }
}

fn member_lookup_or_fall_back_to<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    result: MemberLookupResult<'db>,
    fallback_fn: impl FnOnce() -> MemberLookupResult<'db>,
) -> MemberLookupResult<'db> {
    let resolved = result.unwrap_or_else(|error| error.fallback_member(db));
    let member = resolved.member(db);
    match member.place {
        Place::Undefined => fallback_fn(),
        Place::Defined(DefinedPlace {
            definedness: Definedness::AlwaysDefined,
            ..
        }) => result,
        Place::Defined(DefinedPlace {
            definedness: Definedness::PossiblyUndefined,
            ..
        }) => {
            let fallback = fallback_fn();
            let fallback_member = fallback.unwrap_or_else(|error| error.fallback_member(db));
            member_lookup_result(
                db,
                member.or_fall_back_to(db, env, || fallback_member.member(db)),
                result
                    .err()
                    .map(|error| error.kind(db))
                    .or_else(|| fallback.err().map(|error| error.kind(db))),
                union_deprecated_properties(
                    db,
                    resolved.deprecated_properties(db),
                    fallback_member.deprecated_properties(db),
                ),
            )
        }
    }
}

fn cycle_normalized_member_lookup<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    result: MemberLookupResult<'db>,
    previous: MemberLookupResult<'db>,
    cycle: &salsa::Cycle,
) -> MemberLookupResult<'db> {
    let error = result
        .err()
        .map(|error| error.kind(db))
        .filter(|_| cycle.iteration() <= crate::TAINTED_CYCLES || previous.is_err());
    let member = result.unwrap_or_else(|error| error.fallback_member(db));
    let previous = previous.unwrap_or_else(|error| error.fallback_member(db));
    member_lookup_result(
        db,
        member
            .member(db)
            .cycle_normalized(db, env, previous.member(db), cycle),
        error,
        member.deprecated_properties(db),
    )
}

impl<'db> From<PlaceAndQualifiers<'db>> for MemberLookupResult<'db> {
    fn from(member: PlaceAndQualifiers<'db>) -> Self {
        Ok(ResolvedMember::Plain(member))
    }
}

impl<'db> From<Place<'db>> for MemberLookupResult<'db> {
    fn from(place: Place<'db>) -> Self {
        Ok(ResolvedMember::Plain(place.into()))
    }
}

/// This enum is used to control the behavior of the descriptor protocol implementation.
/// When invoked on a class object, the fallback type (a class attribute) can shadow a
/// non-data descriptor of the meta-type (the class's metaclass). However, this is not
/// true for instances. When invoked on an instance, the fallback type (an attribute on
/// the instance) cannot completely shadow a non-data descriptor of the meta-type (the
/// class), because we do not currently attempt to statically infer if an instance
/// attribute is definitely defined (i.e. to check whether a particular method has been
/// called).
#[derive(Clone, Debug, Copy, PartialEq)]
enum InstanceFallbackShadowsNonDataDescriptor {
    Yes,
    No,
}

bitflags! {
    #[derive(Clone, Debug, Copy, PartialEq, Eq, Hash)]
    pub(crate) struct MemberLookupPolicy: u8 {
        /// Dunder methods are looked up on the meta-type of a type without potentially falling
        /// back on attributes on the type itself. For example, when implicitly invoked on an
        /// instance, dunder methods are not looked up as instance attributes. And when invoked
        /// on a class, dunder methods are only looked up on the metaclass, not the class itself.
        ///
        /// All other attributes use the `WithInstanceFallback` policy.
        ///
        /// If this flag is set - look up the attribute on the meta-type only.
        const NO_INSTANCE_FALLBACK = 1 << 0;

        /// When looking up an attribute on a class, we sometimes need to avoid
        /// looking up attributes defined on the `object` class. Usually because
        /// typeshed doesn't properly encode runtime behavior (e.g. see how `__new__` & `__init__`
        /// are handled during class creation).
        ///
        /// If this flag is set - exclude attributes defined on `object` when looking up attributes.
        const MRO_NO_OBJECT_FALLBACK = 1 << 1;

        /// When looking up an attribute on a class, we sometimes need to avoid
        /// looking up attributes defined on `type` if this is the metaclass of the class.
        ///
        /// This is similar to no object fallback above
        const META_CLASS_NO_TYPE_FALLBACK = 1 << 2;

        /// Skip looking up attributes on the builtin `int` and `str` classes.
        const MRO_NO_INT_OR_STR_LOOKUP = 1 << 3;

        /// Do not call `__getattr__` during member lookup.
        const NO_GETATTR_LOOKUP = 1 << 4;

        /// Ignore members that are only available through a dynamic type or a divergent marker.
        ///
        /// This is used when detecting descriptors. An `Any` or `Unknown` base can provide any
        /// member, but that does not mean that every subclass should be treated as a descriptor.
        /// Likewise, a divergent marker from cyclic inference does not establish a concrete member.
        const REQUIRE_CONCRETE = 1 << 5;

        /// Add the class's type variables to constructor signatures so they can be inferred
        /// from the arguments. A method bound to an existing instance already has a fixed
        /// class specialization, including when it is accessed through `super()`.
        ///
        /// TODO: Arguably this does not deserve to be a member lookup policy; instead, we should
        /// track the owned and inherited generic contexts separately in `Signature` and not
        /// preemptively merge them.
        const INHERIT_GENERIC_CONTEXT = 1 << 6;

        /// basedpython: the receiver is an instance of exactly its class (`final A`, as a
        /// constructor call infers), which no subclass's `__init__` produced
        const EXACT_RECEIVER = 1 << 7;
    }
}

impl get_size2::GetSize for MemberLookupPolicy {}

impl MemberLookupPolicy {
    /// Only look up the attribute on the meta-type.
    ///
    /// If false - Look up the attribute on the meta-type, but fall back to attributes on the instance
    /// if the meta-type attribute is not found or if the meta-type attribute is not a data
    /// descriptor.
    const fn no_instance_fallback(self) -> bool {
        self.contains(Self::NO_INSTANCE_FALLBACK)
    }

    /// Exclude attributes defined on `object` when looking up attributes.
    const fn mro_no_object_fallback(self) -> bool {
        self.contains(Self::MRO_NO_OBJECT_FALLBACK)
    }

    /// Exclude attributes defined on `type` when looking up meta-class-attributes.
    const fn meta_class_no_type_fallback(self) -> bool {
        self.contains(Self::META_CLASS_NO_TYPE_FALLBACK)
    }

    /// Exclude attributes defined on `int` or `str` when looking up attributes.
    const fn mro_no_int_or_str_fallback(self) -> bool {
        self.contains(Self::MRO_NO_INT_OR_STR_LOOKUP)
    }

    /// Do not call `__getattr__` during member lookup.
    const fn no_getattr_lookup(self) -> bool {
        self.contains(Self::NO_GETATTR_LOOKUP)
    }

    /// Ignore members that are only available through a dynamic type.
    const fn require_concrete(self) -> bool {
        self.contains(Self::REQUIRE_CONCRETE)
    }

    /// Include the class's type variables when inferring a constructor signature.
    const fn inherit_generic_context(self) -> bool {
        self.contains(Self::INHERIT_GENERIC_CONTEXT)
    }
}

impl Default for MemberLookupPolicy {
    fn default() -> Self {
        Self::empty()
    }
}

/// The common key for class-member and instance-member lookup.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
struct MemberLookupKey<'db> {
    #[returns(copy)]
    program: Program<'db>,
    #[returns(copy)]
    ty: Type<'db>,
    #[returns(ref)]
    name: Name,
    #[returns(copy)]
    policy: MemberLookupPolicy,
}

/// Meta data for `Type::Todo`, which represents a known limitation in ty.
#[cfg(debug_assertions)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize)]
pub struct TodoType(&'static str);

#[cfg(debug_assertions)]
impl std::fmt::Display for TodoType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "({msg})", msg = self.0)
    }
}

#[cfg(not(debug_assertions))]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize)]
pub struct TodoType;

#[cfg(not(debug_assertions))]
impl std::fmt::Display for TodoType {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Ok(())
    }
}

/// Create a `Type::Todo` variant to represent a known limitation in the type system.
///
/// It can be created by specifying a custom message: `todo_type!("PEP 604 not supported")`.
#[cfg(debug_assertions)]
macro_rules! todo_type {
    ($message:literal) => {{
        const _: () = {
            let s = $message;

            if !s.is_ascii() {
                panic!("todo_type! message must be ASCII");
            }

            let bytes = s.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                // Check each byte for '(' or ')'
                let ch = bytes[i];

                assert!(
                    !40u8.eq_ignore_ascii_case(&ch) && !41u8.eq_ignore_ascii_case(&ch),
                    "todo_type! message must not contain parentheses",
                );
                i += 1;
            }
        };
        $crate::types::Type::Dynamic($crate::types::DynamicType::Todo($crate::types::TodoType(
            $message,
        )))
    }};
    ($message:ident) => {
        $crate::types::Type::Dynamic($crate::types::DynamicType::Todo($crate::types::TodoType(
            $message,
        )))
    };
}

#[cfg(not(debug_assertions))]
macro_rules! todo_type {
    () => {
        $crate::types::Type::Dynamic($crate::types::DynamicType::Todo(crate::types::TodoType))
    };
    ($message:literal) => {
        $crate::types::Type::Dynamic($crate::types::DynamicType::Todo(crate::types::TodoType))
    };
    ($message:ident) => {
        $crate::types::Type::Dynamic($crate::types::DynamicType::Todo(crate::types::TodoType))
    };
}

pub use crate::types::definition::TypeDefinition;
pub(crate) use todo_type;

/// The role a function definition plays in a property's descriptor protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyAccessorRole {
    /// `@property def x(self)` — runs on read.
    Getter,
    /// `@x.setter def x(self, value)` — runs on write.
    Setter,
    /// `@x.deleter def x(self)` — runs on `del`.
    Deleter,
}

/// The nominal class of a precise property. Known classes remain lazy so synthesized properties
/// do not need to resolve typeshed just to record their class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub enum PropertyInstanceClass<'db> {
    Builtin,
    Enum,
    Subclass(ClassType<'db>),
}

impl<'db> PropertyInstanceClass<'db> {
    fn from_class(db: &'db dyn Db, class: ClassType<'db>) -> Self {
        match class.known(db) {
            Some(KnownClass::Property) => Self::Builtin,
            Some(KnownClass::EnumProperty) => Self::Enum,
            _ => Self::Subclass(class),
        }
    }

    fn to_class_literal(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Self::Builtin => KnownClass::Property.to_class_literal(db, env),
            Self::Enum => KnownClass::EnumProperty.to_class_literal(db, env),
            Self::Subclass(class) => class.into(),
        }
    }

    fn to_instance(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Self::Builtin => KnownClass::Property.to_instance(db, env),
            Self::Enum => KnownClass::EnumProperty.to_instance(db, env),
            Self::Subclass(class) => Type::instance(db, env, class),
        }
    }
}

/// Identifies the actual implementation, rather than a method with the same name on a subclass.
fn is_property_method<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
) -> bool {
    let class = match file_to_module(db, function.program_file(db).resolver_file(db))
        .and_then(|module| module.known(db))
    {
        Some(KnownModule::Builtins) => KnownClass::Property,
        Some(KnownModule::Enum | KnownModule::Types) => KnownClass::EnumProperty,
        _ => return false,
    };

    class
        .try_to_class_literal(db, env)
        .and_then(|class| {
            ClassLiteral::Static(class)
                .class_member(db, env, function.name(db), MemberLookupPolicy::default())
                .place
                .ignore_possibly_undefined()
        })
        .and_then(Type::as_function_literal)
        // Comparing literals avoids the cross-module AST dependency of `FunctionType::definition`.
        .is_some_and(|original| original.literal(db) == function.literal(db))
}

/// Recognizes inherited property descriptor methods without replacing subclass overrides.
fn property_wrapper_descriptor<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
    member: Type<'db>,
) -> Type<'db> {
    let wrapper = match name {
        "__get__" => WrapperDescriptorKind::PropertyDunderGet,
        "__set__" => WrapperDescriptorKind::PropertyDunderSet,
        "__delete__" => WrapperDescriptorKind::PropertyDunderDelete,
        _ => return member,
    };
    if member
        .as_function_literal()
        .is_some_and(|function| is_property_method(db, env, function))
    {
        Type::WrapperDescriptor(wrapper)
    } else {
        member
    }
}

/// Source methods for property accessors, including accessors replaced by decorators.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue,
)]
pub struct PropertyAccessorDefinitions<'db> {
    getter: Option<Definition<'db>>,
    setter: Option<Definition<'db>>,
    deleter: Option<Definition<'db>>,
}

/// Represents a property with known accessors and the standard descriptor behavior.
#[salsa::interned(debug, constructor=new_internal, heap_size=ruff_memory_usage::heap_size)]
pub struct PropertyInstanceType<'db> {
    #[returns(copy)]
    pub getter: Option<Type<'db>>,
    #[returns(copy)]
    pub setter: Option<Type<'db>>,
    #[returns(copy)]
    pub deleter: Option<Type<'db>>,
    #[returns(copy)]
    instance_class: PropertyInstanceClass<'db>,
    /// Source definitions survive decorators that replace accessors with callable objects.
    #[returns(copy)]
    accessor_definitions: PropertyAccessorDefinitions<'db>,
}

fn walk_property_instance_type<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    property: PropertyInstanceType<'db>,
    visitor: &V,
) {
    if let PropertyInstanceClass::Subclass(class) = property.instance_class(db) {
        visitor.visit_type(db, class.into());
    }
    if let Some(getter) = property.getter(db) {
        visitor.visit_type(db, getter);
    }
    if let Some(setter) = property.setter(db) {
        visitor.visit_type(db, setter);
    }
    if let Some(deleter) = property.deleter(db) {
        visitor.visit_type(db, deleter);
    }
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for PropertyInstanceType<'_> {}

impl<'db> PropertyInstanceType<'db> {
    pub(crate) fn new(
        db: &'db dyn Db,
        getter: Option<Type<'db>>,
        setter: Option<Type<'db>>,
        deleter: Option<Type<'db>>,
    ) -> Self {
        Self::new_internal(
            db,
            getter,
            setter,
            deleter,
            PropertyInstanceClass::Builtin,
            PropertyAccessorDefinitions::default(),
        )
    }

    fn new_with_class(
        db: &'db dyn Db,
        class: ClassType<'db>,
        getter: Option<Type<'db>>,
        setter: Option<Type<'db>>,
        deleter: Option<Type<'db>>,
    ) -> Self {
        Self::new_internal(
            db,
            getter,
            setter,
            deleter,
            PropertyInstanceClass::from_class(db, class),
            PropertyAccessorDefinitions::default(),
        )
    }

    fn with_accessors(
        self,
        db: &'db dyn Db,
        getter: Option<Type<'db>>,
        setter: Option<Type<'db>>,
        deleter: Option<Type<'db>>,
    ) -> Self {
        let previous = self.accessor_definitions(db);
        let definitions = PropertyAccessorDefinitions {
            getter: previous.getter.filter(|_| getter == self.getter(db)),
            setter: previous.setter.filter(|_| setter == self.setter(db)),
            deleter: previous.deleter.filter(|_| deleter == self.deleter(db)),
        };
        Self::new_internal(
            db,
            getter,
            setter,
            deleter,
            self.instance_class(db),
            definitions,
        )
    }

    /// Records the source of an accessor supplied by a method decorator.
    fn with_accessor_definition(
        self,
        db: &'db dyn Db,
        decorator: Type<'db>,
        accessor: Type<'db>,
        definition: Definition<'db>,
    ) -> Self {
        let mut definitions = self.accessor_definitions(db);
        let (accessor_ty, accessor_definition) = match decorator {
            Type::BoundMethod(method)
                if method.self_instance(db).is_property_instance()
                    && let Some(function) = method.function(db) =>
            {
                match function.name(db).as_str() {
                    "getter" => (self.getter(db), &mut definitions.getter),
                    "setter" => (self.setter(db), &mut definitions.setter),
                    "deleter" => (self.deleter(db), &mut definitions.deleter),
                    _ => return self,
                }
            }
            _ => (self.getter(db), &mut definitions.getter),
        };
        if accessor_ty == Some(accessor) {
            *accessor_definition = Some(definition);
        }
        Self::new_internal(
            db,
            self.getter(db),
            self.setter(db),
            self.deleter(db),
            self.instance_class(db),
            definitions,
        )
    }

    /// Pairs retained accessor types with their source methods, independently of decorators.
    fn accessors_with_functions(
        self,
        db: &'db dyn Db,
    ) -> impl Iterator<Item = (Type<'db>, FunctionType<'db>)> {
        let definitions = self.accessor_definitions(db);
        [
            (self.getter(db), definitions.getter),
            (self.setter(db), definitions.setter),
            (self.deleter(db), definitions.deleter),
        ]
        .into_iter()
        .filter_map(move |(accessor, definition)| {
            let accessor = accessor?;
            let function = accessor.as_function_literal().or_else(|| {
                definition.and_then(|definition| {
                    infer_definition_types(db, definition).function_type(definition)
                })
            })?;
            Some((accessor, function))
        })
    }

    fn instance_fallback(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        self.instance_class(db).to_instance(db, env)
    }

    /// Resolves a built-in property read without binding the synthesized `property.__get__`
    /// overloads. Returns `None` when we need the full descriptor call to resolve the
    /// return type or report an error.
    fn try_builtin_get(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        instance: Type<'db>,
        owner: Type<'db>,
    ) -> Option<Type<'db>> {
        // Some non-nominal receivers, such as type variable objects, have their own
        // return types in `property.__get__`.
        if self.instance_class(db) != PropertyInstanceClass::Builtin
            || !matches!(instance, Type::NominalInstance(_))
            || !owner.is_assignable_to(db, env, KnownClass::Type.to_instance(db, env))
        {
            return None;
        }

        // Class access returns the property itself, even if it has no getter.
        if instance.is_none(db) {
            return Some(Type::PropertyInstance(self));
        }

        let getter = self.getter(db)?;
        let bindings = getter
            .try_call(db, env, &CallArguments::positional([instance]))
            .ok()?;
        Some(bindings.return_type(db, env))
    }

    /// Returns the [`PropertyAccessorRole`] that `def` plays in this property, or `None` when
    /// `def` is not one of this property's accessors.
    ///
    /// Each accessor slot is a function-literal `Type`; an accessor may be overloaded, so a
    /// definition is matched against every overload signature and the implementation, not just
    /// the implementation's definition.
    pub fn accessor_role(
        self,
        db: &'db dyn Db,
        def: Definition<'db>,
    ) -> Option<PropertyAccessorRole> {
        let slot_matches = |accessor: Option<Type<'db>>| -> bool {
            accessor
                .and_then(Type::as_function_literal)
                .into_iter()
                .flat_map(|function| function.iter_overloads_and_implementation(db))
                .filter_map(|overload| overload.signature(db).definition())
                .any(|accessor_def| accessor_def == def)
        };

        if slot_matches(self.getter(db)) {
            Some(PropertyAccessorRole::Getter)
        } else if slot_matches(self.setter(db)) {
            Some(PropertyAccessorRole::Setter)
        } else if slot_matches(self.deleter(db)) {
            Some(PropertyAccessorRole::Deleter)
        } else {
            None
        }
    }

    fn apply_type_mapping_impl<'a>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        let getter = self
            .getter(db)
            .map(|ty| ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor));
        let setter = self
            .setter(db)
            .map(|ty| ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor));
        let deleter = self
            .deleter(db)
            .map(|ty| ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor));
        let instance_class = match self.instance_class(db) {
            PropertyInstanceClass::Subclass(class) => PropertyInstanceClass::Subclass(
                class.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
            ),
            class => class,
        };
        Self::new_internal(
            db,
            getter,
            setter,
            deleter,
            instance_class,
            self.accessor_definitions(db),
        )
    }

    fn recursive_type_normalized_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        div: Type<'db>,
        nested: bool,
    ) -> Option<Self> {
        let getter = match self.getter(db) {
            Some(ty) if nested => Some(ty.recursive_type_normalized_impl(db, env, div, true)?),
            Some(ty) => Some(
                ty.recursive_type_normalized_impl(db, env, div, true)
                    .unwrap_or(div),
            ),
            None => None,
        };
        let setter = match self.setter(db) {
            Some(ty) if nested => Some(ty.recursive_type_normalized_impl(db, env, div, true)?),
            Some(ty) => Some(
                ty.recursive_type_normalized_impl(db, env, div, true)
                    .unwrap_or(div),
            ),
            None => None,
        };
        let deleter = match self.deleter(db) {
            Some(ty) if nested => Some(ty.recursive_type_normalized_impl(db, env, div, true)?),
            Some(ty) => Some(
                ty.recursive_type_normalized_impl(db, env, div, true)
                    .unwrap_or(div),
            ),
            None => None,
        };
        let instance_class = match self.instance_class(db) {
            PropertyInstanceClass::Subclass(class) => PropertyInstanceClass::Subclass(
                class.recursive_type_normalized_impl(db, env, div, nested)?,
            ),
            class => class,
        };
        Some(Self::new_internal(
            db,
            getter,
            setter,
            deleter,
            instance_class,
            self.accessor_definitions(db),
        ))
    }

    fn find_legacy_typevars_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        binding_context: Option<Definition<'db>>,
        typevars: &mut FxOrderSet<BoundTypeVarInstance<'db>>,
        visitor: &FindLegacyTypeVarsVisitor<'db>,
    ) {
        if let PropertyInstanceClass::Subclass(class) = self.instance_class(db) {
            class.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
        }
        if let Some(ty) = self.getter(db) {
            ty.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
        }
        if let Some(ty) = self.setter(db) {
            ty.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
        }
        if let Some(ty) = self.deleter(db) {
            ty.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
        }
    }
}

bitflags! {
    /// Used to store metadata about a dataclass or dataclass-like class.
    /// For the precise meaning of the fields, see [1].
    ///
    /// [1]: https://docs.python.org/3/library/dataclasses.html
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct DataclassFlags: u16 {
        const INIT = 1 << 0;
        const REPR = 1 << 1;
        const EQ = 1 << 2;
        const ORDER = 1 << 3;
        const UNSAFE_HASH = 1 << 4;
        const FROZEN = 1 << 5;
        const MATCH_ARGS = 1 << 6;
        const KW_ONLY = 1 << 7;
        const SLOTS = 1 << 8   ;
        const WEAKREF_SLOT = 1 << 9;
        const ATTRS = 1 << 10;
    }
}

pub(crate) const DATACLASS_FLAGS: &[(&str, DataclassFlags)] = &[
    ("init", DataclassFlags::INIT),
    ("repr", DataclassFlags::REPR),
    ("eq", DataclassFlags::EQ),
    ("order", DataclassFlags::ORDER),
    ("unsafe_hash", DataclassFlags::UNSAFE_HASH),
    ("frozen", DataclassFlags::FROZEN),
    ("match_args", DataclassFlags::MATCH_ARGS),
    ("kw_only", DataclassFlags::KW_ONLY),
    ("slots", DataclassFlags::SLOTS),
    ("weakref_slot", DataclassFlags::WEAKREF_SLOT),
];

impl get_size2::GetSize for DataclassFlags {}

impl Default for DataclassFlags {
    fn default() -> Self {
        Self::INIT | Self::REPR | Self::EQ | Self::MATCH_ARGS
    }
}

impl From<DataclassTransformerFlags> for DataclassFlags {
    fn from(params: DataclassTransformerFlags) -> Self {
        let mut result = Self::default();

        result.set(
            Self::EQ,
            params.contains(DataclassTransformerFlags::EQ_DEFAULT),
        );
        result.set(
            Self::ORDER,
            params.contains(DataclassTransformerFlags::ORDER_DEFAULT),
        );
        result.set(
            Self::KW_ONLY,
            params.contains(DataclassTransformerFlags::KW_ONLY_DEFAULT),
        );
        result.set(
            Self::FROZEN,
            params.contains(DataclassTransformerFlags::FROZEN_DEFAULT),
        );
        result.set(
            Self::SLOTS,
            params.contains(DataclassTransformerFlags::SLOTS_DEFAULT),
        );

        result
    }
}

/// Metadata for a dataclass. Stored inside a `Type::DataclassDecorator(…)`
/// instance that we use as the return type of a `dataclasses.dataclass` and
/// dataclass-transformer decorator calls.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct DataclassParams<'db> {
    #[returns(copy)]
    flags: DataclassFlags,

    #[returns(deref)]
    field_specifiers: Box<[Type<'db>]>,
}

impl get_size2::GetSize for DataclassParams<'_> {}

impl<'db> DataclassParams<'db> {
    fn default_params(db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        Self::from_flags(db, env, DataclassFlags::default())
    }

    fn from_flags(db: &'db dyn Db, env: &ProgramEnvironment<'db>, flags: DataclassFlags) -> Self {
        let dataclasses_field = known_module_symbol(db, env, KnownModule::Dataclasses, "field")
            .place
            .ignore_possibly_undefined()
            .unwrap_or_else(Type::unknown);

        Self::new(db, flags, [dataclasses_field].as_slice())
    }

    fn from_transformer_params(db: &'db dyn Db, params: DataclassTransformerParams<'db>) -> Self {
        Self::new(
            db,
            DataclassFlags::from(params.flags(db)),
            params.field_specifiers(db),
        )
    }

    fn recursive_type_normalized_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        div: Type<'db>,
        nested: bool,
    ) -> Option<Self> {
        let field_specifiers =
            normalize_field_specifiers(db, env, self.field_specifiers(db), div, nested)?;

        Some(Self::new(db, self.flags(db), field_specifiers))
    }
}

fn normalize_field_specifiers<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    field_specifiers: &[Type<'db>],
    div: Type<'db>,
    nested: bool,
) -> Option<Box<[Type<'db>]>> {
    field_specifiers
        .iter()
        .map(|ty| {
            let ty = ty.recursive_type_normalized_impl(db, env, div, true);
            if nested { ty } else { Some(ty.unwrap_or(div)) }
        })
        .collect()
}

/// Representation of a type: a set of possible values at runtime.
///
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub enum Type<'db> {
    /// The dynamic type: a statically unknown set of values
    Dynamic(DynamicType<'db>),
    /// An unresolved value during cyclic inference, or a recursive type marker.
    Divergent(DivergentType),
    /// A recursive type whose references are bound by its body.
    /// See the module documentation in `recursive.rs` for details.
    Recursive(RecursiveType<'db>),
    /// A variable in a recursive type body, with no standalone type semantics.
    ///
    /// This is syntax, not a dynamic type or an inference variable. It must remain
    /// under its binder during structural transformations. Semantic operations,
    /// including assignability, must only receive types with no unbound references.
    RecursiveVar(RecursiveVar<'db>),
    /// The empty set of values
    Never,
    /// A specific function object
    FunctionLiteral(FunctionType<'db>),
    /// Represents a callable `instance.method` where `instance` is an instance of a class
    /// and `method` is a method (of that class).
    ///
    /// See [`BoundMethodType`] for more information.
    ///
    /// TODO: consider replacing this with `Callable & Instance(MethodType)`?
    /// I.e. if we have a method `def f(self, x: int) -> str`, and see it being called as
    /// `instance.f`, we could partially apply (and check) the `instance` argument against
    /// the `self` parameter, and return a `MethodType & Callable[[int], str]`.
    /// One drawback would be that we could not show the bound instance when that type is displayed.
    BoundMethod(BoundMethodType<'db>),
    /// Represents a specific instance of a bound method type for a builtin class.
    ///
    /// TODO: consider replacing this with `Callable & types.MethodWrapperType` type?
    /// The `Callable` type would need to be overloaded -- e.g. `types.FunctionType.__get__` has
    /// this behaviour when a method is accessed on a class vs an instance:
    ///
    /// ```txt
    ///  * (None,   type)         ->  Literal[function_on_which_it_was_called]
    ///  * (object, type | None)  ->  BoundMethod[instance, function_on_which_it_was_called]
    /// ```
    KnownBoundMethod(KnownBoundMethodType<'db>),
    /// Represents a specific instance of `types.WrapperDescriptorType`.
    ///
    /// TODO: Similar to above, this could eventually be replaced by a generic `Callable`
    /// type.
    WrapperDescriptor(WrapperDescriptorKind),
    /// A special callable that is returned by a `dataclass(…)` call. It is usually
    /// used as a decorator. Note that this is only used as a return type for actual
    /// `dataclass` calls, not for the argumentless `@dataclass` decorator.
    DataclassDecorator(DataclassParams<'db>),
    /// A special callable that is returned by a `dataclass_transform(…)` call.
    DataclassTransformer(DataclassTransformerParams<'db>),
    /// The type of an arbitrary callable object with a certain specified signature.
    Callable(CallableType<'db>),
    /// A specific module object
    ModuleLiteral(ModuleLiteralType<'db>),
    /// A specific class object (either from a `class` statement or `type()` call)
    ClassLiteral(ClassLiteral<'db>),
    /// A specialization of a generic class
    GenericAlias(GenericAlias<'db>),
    /// The set of all class objects that are subclasses of the given class (C), spelled `type[C]`.
    SubclassOf(SubclassOfType<'db>),
    /// The set of Python objects with the given class in their __class__'s method resolution order.
    /// Construct this variant using the `Type::instance` constructor function.
    NominalInstance(NominalInstanceType<'db>),
    /// The set of Python objects that conform to the interface described by a given protocol.
    /// Construct this variant using the `Type::instance` constructor function.
    ProtocolInstance(ProtocolInstanceType<'db>),
    /// A single Python object that requires special treatment in the type system,
    /// and which exists at a location that can be known prior to any analysis by ty.
    SpecialForm(SpecialFormType),
    /// Singleton types that are heavily special-cased by ty, and which are usually
    /// created as a result of some runtime operation (e.g. a type-alias statement,
    /// a typevar definition, or `Generic[T]` in a class's bases list).
    KnownInstance(KnownInstanceType<'db>),
    /// A Python property with specialized getter, setter, and deleter types.
    PropertyInstance(PropertyInstanceType<'db>),
    /// An interpreter-created descriptor for an instance slot.
    SlotDescriptor(SlotDescriptorType<'db>),
    /// The set of objects in any of the types in the union
    Union(UnionType<'db>),
    /// The set of objects in all of the types in the intersection
    Intersection(IntersectionType<'db>),
    /// `basedpython_extensions.UnsafeUnion[A, B]`: a gradual type whose materializations are
    /// exactly `A` and `B`. It is a union in target position (both an `A` and a `B` can be assigned
    /// to it) and an intersection in source position (it can be used as an `A` or as a `B`,
    /// and offers the members of both). See [`UnsafeUnionType`].
    UnsafeUnion(UnsafeUnionType<'db>),
    /// An enum instance with one or more canonical enum members excluded.
    EnumComplement(EnumComplementType<'db>),
    /// Represents objects whose `__bool__` method is deterministic:
    /// - `AlwaysTruthy`: `__bool__` always returns `True`
    /// - `AlwaysFalsy`: `__bool__` always returns `False`
    AlwaysTruthy,
    AlwaysFalsy,
    /// A literal value type.
    LiteralValue(LiteralValueType<'db>),
    /// An instance of a typevar. When the generic class or function binding this typevar is
    /// specialized, we will replace the typevar with its specialization.
    TypeVar(BoundTypeVarInstance<'db>),
    /// A bound super object like `super()` or `super(A, A())`
    /// This type doesn't handle an unbound super object like `super(A)`; for that we just use
    /// a `Type::NominalInstance` of `builtins.super`.
    BoundSuper(BoundSuperType<'db>),
    /// A subtype of `bool` that allows narrowing in both positive and negative cases.
    TypeIs(TypeIsType<'db>),
    /// A subtype of `bool` that allows narrowing in only the positive case.
    TypeGuard(TypeGuardType<'db>),
    /// The set of type-form objects that represent a type assignable to the argument.
    TypeForm(TypeFormType<'db>),
    /// `basedpython_extensions.Overlapping[Key]`: a parameter-only marker whose argument is
    /// accepted iff it is not disjoint from `Key`. Only meaningful as a parameter
    /// annotation; inside a body it is erased to `Key`'s upper bound (see
    /// [`OverlappingType`]).
    Overlapping(OverlappingType<'db>),
    /// basedpython: a type expression narrowed by a use-site modifier keyword —
    /// `literal T` (only literal-typed values) or `final T` (only values whose
    /// runtime class is exactly `T`'s). The restriction applies in target
    /// position; in source position it behaves as the type it wraps (see
    /// [`RestrictedType`]).
    Restricted(RestrictedType<'db>),
    /// basedpython: an operation in a type expression whose operands still mention a
    /// type parameter, e.g. `Dim + 1` in `Array[Dim + 1]` or `s.startswith("foo")`.
    /// Kept symbolic so it can be re-evaluated when the type parameter is specialized;
    /// behaves like its reduced form (see [`DeferredType`]) everywhere else.
    Deferred(DeferredType<'db>),
    /// A type that represents an inhabitant of a `TypedDict`.
    TypedDict(TypedDictType<'db>),
    /// An aliased type (lazily not-yet-unpacked to its value type).
    TypeAlias(TypeAliasType<'db>),
    /// The set of Python objects that belong to a `typing.NewType` subtype. Note that
    /// `typing.NewType` itself is a `Type::ClassLiteral` with `KnownClass::NewType`, and the
    /// identity callables it returns (which behave like subtypes in type expressions) are of
    /// `Type::KnownInstance` with `KnownInstanceType::NewType`. This `Type` refers to the objects
    /// wrapped/returned by a specific one of those identity callables, or by another that inherits
    /// from it.
    NewTypeInstance(NewType<'db>),
}

/// A captured parameter list, another `ParamSpec`, or an intersection of those values.
///
/// An intersection of callables describes a callable supporting every constituent signature, so it
/// accurately represents a conjunction of upper bounds on a `ParamSpec`. A union of callables
/// describes alternative callable types rather than their shared calling interface, so it's not an
/// accurate representation of a conjunction of lower bounds on a `ParamSpec`.
///
/// For example, callbacks accepting `(int, object)` and `(object, int)` share the calling interface
/// `(int, int)`. A callable accepting only two integers satisfies that shared interface but
/// satisfies neither original callable type, so `(int, int)` does not belong to the union
/// `(int, object) | (object, int)`. Supporting conjunctions of lower bounds on a `ParamSpec`
/// requires constructing a common signature (e.g. constructing `(int, int)` from the conjunction
/// of `(object, int)` and `(int, object)`); until we implement that, union-valued solutions are
/// rejected.
///
/// Use [`Type::as_paramspec_value`] to validate callable kinds, whole `ParamSpec` references,
/// and the members of positive-only intersections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ParamSpecValue<'db> {
    Callable(CallableType<'db>),
    ParamSpec(BoundTypeVarInstance<'db>),
    Intersection(IntersectionType<'db>),
}

impl<'db> ParamSpecValue<'db> {
    /// Maps captured parameter lists and `ParamSpec` references, retaining their intersection.
    fn try_map(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        map: &mut impl FnMut(Self) -> Option<Type<'db>>,
    ) -> Option<Type<'db>> {
        match self {
            Self::Intersection(intersection) if intersection.negative(db).is_empty() => {
                let elements = intersection
                    .positive(db)
                    .iter()
                    .map(|element| element.as_paramspec_value(db)?.try_map(db, env, map))
                    .collect::<Option<Vec<_>>>()?;
                IntersectionType::bounded_from_elements(db, env, elements)
            }
            Self::Intersection(_) => None,
            Self::Callable(_) | Self::ParamSpec(_) => map(self),
        }
    }

    /// Reifies captured parameter lists as callables for argument matching and checking.
    fn to_callable_type(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Option<Type<'db>> {
        match self {
            Self::Callable(callable) => Some(Type::Callable(callable.into_regular(db))),
            Self::ParamSpec(paramspec) => Some(Type::Callable(CallableType::single(
                db,
                Signature::new(Parameters::paramspec(db, paramspec), Type::unknown()),
            ))),
            Self::Intersection(_) => {
                self.try_map(db, env, &mut |value| value.to_callable_type(db, env))
            }
        }
    }
}

impl<'db> From<ParamSpecValue<'db>> for Type<'db> {
    fn from(value: ParamSpecValue<'db>) -> Self {
        match value {
            ParamSpecValue::Callable(callable) => Self::Callable(callable),
            ParamSpecValue::ParamSpec(paramspec) => Self::TypeVar(paramspec),
            ParamSpecValue::Intersection(intersection) => Self::Intersection(intersection),
        }
    }
}

/// The result of discarding disjoint elements from a union.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DiscardDisjointUnionElementsResult<'db> {
    /// The remaining type, or the unchanged input if it is not a union.
    Retained(Type<'db>),
    /// Every union element is disjoint from the target.
    AllDisjoint,
}

impl<'db> DiscardDisjointUnionElementsResult<'db> {
    /// Returns the retained type, or `Never` if every union element was disjoint.
    fn or_never(self) -> Type<'db> {
        match self {
            Self::Retained(ty) => ty,
            Self::AllDisjoint => Type::Never,
        }
    }

    /// Returns the retained type, or `original` if every union element was disjoint.
    fn unless_all_disjoint(self, original: Type<'db>) -> Type<'db> {
        match self {
            Self::Retained(ty) => ty,
            Self::AllDisjoint => original,
        }
    }
}

/// The result of projecting class-object types into the corresponding instance types.
///
/// An exact projection preserves all class-object constraints relevant to a `type[T]` relation;
/// where `to_meta_type` is a faithful inverse, it round-trips semantically. An over-approximation
/// may discard class-object constraints and cannot establish a subtype relation in target
/// position.
///
/// For example, given these Python classes:
///
/// ```py
/// class Base: ...
/// class Child(Base): ...
/// ```
///
/// `type[Base]` projects to `Base` exactly: both admit `Child`. In contrast,
/// `TypeOf[Base]` (the type of the expression `Base`) admits only the `Base` class object, but
/// also projects to `Base`, which admits `Child` instances. That projection is an
/// over-approximation. For a final, non-generic nominal class, the projection is exact because
/// there are no subclasses. For a final generic class `C[T = int]`, projecting the bare class `C`
/// to the instance type `C[int]` is still an over-approximation: `type[C[int]]` also admits the
/// distinct alias object `C[int]`.
///
/// Protocol and `TypedDict` instance types admit structural subtypes whose class objects need not
/// inherit from the original class. Projecting their class literals or generic aliases is therefore
/// an over-approximation even when the class is final.
#[derive(Copy, Clone, Debug)]
pub(crate) enum InstanceProjection<T> {
    Exact(T),
    OverApproximation(T),
}

impl<T> InstanceProjection<T> {
    const fn is_exact(&self) -> bool {
        matches!(self, Self::Exact(_))
    }

    fn into_inner(self) -> T {
        match self {
            Self::Exact(value) | Self::OverApproximation(value) => value,
        }
    }

    fn map<U>(self, transform: impl FnOnce(T) -> U) -> InstanceProjection<U> {
        match self {
            Self::Exact(value) => InstanceProjection::Exact(transform(value)),
            Self::OverApproximation(value) => {
                InstanceProjection::OverApproximation(transform(value))
            }
        }
    }

    const fn new(value: T, is_exact: bool) -> Self {
        if is_exact {
            Self::Exact(value)
        } else {
            Self::OverApproximation(value)
        }
    }
}

/// An ordered pair of types and the program in which they are interpreted.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
struct TypePair<'db> {
    #[returns(copy)]
    program: Program<'db>,
    #[returns(copy)]
    first: Type<'db>,
    #[returns(copy)]
    second: Type<'db>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for TypePair<'_> {}

/// Helper for `recursive_type_normalized_impl` for `TypeGuardLike` types.
fn recursive_type_normalize_type_guard_like<'db, T: TypeGuardLike<'db>>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    guard: T,
    div: Type<'db>,
    nested: bool,
) -> Option<Type<'db>> {
    let ty = if nested {
        guard
            .type_argument(db)
            .recursive_type_normalized_impl(db, env, div, true)?
    } else {
        guard
            .type_argument(db)
            .recursive_type_normalized_impl(db, env, div, true)
            .unwrap_or(div)
    };
    Some(guard.with_type(db, ty))
}

/// Whether generator-type extraction supplies defaults for iterator annotations.
///
/// `Iterator[T]` and `AsyncIterator[T]` constrain yielded values but do not declare
/// send or return types. Defaults used to check a generator body do not describe
/// an arbitrary iterator's termination value or establish a send requirement.
#[derive(Clone, Copy)]
enum GeneratorTypeMode {
    /// Extract parameters exposed by `Generator` or `AsyncGenerator`, without
    /// supplying defaults for plain iterators.
    ///
    /// Use this when inferring a delegated iterator's `yield from` result or
    /// determining whether an outer generator annotation declares a send type.
    /// An `Iterator[T]` can terminate with `StopIteration(42)`, so its annotation
    /// does not imply that the `yield from` result is `None`.
    GeneratorOnly,
    /// Also recognize `Iterator[T]` and `AsyncIterator[T]`, using `T` as the yield
    /// type and `None` as both the send and return types.
    ///
    /// These defaults support inference of `yield` expressions and validation of
    /// `yield` and `return` statements in generator bodies. Return-type extraction
    /// also uses this mode, including when inferring `await` expressions.
    IteratorDefaults,
}

#[derive(Debug, Clone, Copy)]
#[expect(clippy::struct_field_names)]
struct GeneratorTypes<'db> {
    yield_ty: Option<Type<'db>>,
    send_ty: Option<Type<'db>>,
    return_ty: Option<Type<'db>>,
}

impl<'db> GeneratorTypes<'db> {
    /// Apply a generator's materialization with the variance of each operation.
    fn materialize(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        kind: MaterializationKind,
    ) -> Self {
        let visitor = ApplyTypeMappingVisitor::new(env);
        Self {
            yield_ty: self
                .yield_ty
                .map(|ty| ty.materialize(db, env, kind, &visitor)),
            send_ty: self
                .send_ty
                .map(|ty| ty.materialize(db, env, kind.flip(), &visitor)),
            return_ty: self
                .return_ty
                .map(|ty| ty.materialize(db, env, kind, &visitor)),
        }
    }
}

fn object_type_form(db: &dyn Db) -> Type<'_> {
    TypeFormType::from_type_expression(db, Type::object())
}

const NESTING_LIMIT: usize = 8;

/// how deeply `ty` nests generic instances inside one another, saturating at `limit`
fn nesting_depth<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    limit: usize,
) -> usize {
    if limit == 0 {
        return 0;
    }
    if let Type::Union(union) = ty {
        return union
            .elements(db)
            .iter()
            .map(|element| nesting_depth(db, env, *element, limit))
            .max()
            .unwrap_or(0);
    }
    let Some(instance) = ty.as_nominal_instance() else {
        return 0;
    };
    let argument = match instance.tuple_spec(db, env) {
        Some(spec) => spec.homogeneous_element_type(db, env),
        None => match instance
            .class(db, env)
            .class_literal_and_specialization(db)
            .1
        {
            Some(specialization) => UnionType::from_elements(db, env, specialization.types(db)),
            None => return 1,
        },
    };
    1 + nesting_depth(db, env, argument, limit - 1)
}

/// Normalizes types for one cycle marker. Both arms of `list[U] | set[U]` visit
/// `U` as a nested type. If `U` branches the same way, each layer doubles the
/// work unless we reuse the result.
///
/// Share the union cache through unions, intersections, tuples and generic arguments.
/// Start a fresh cache for the types inside a function, where revisiting that function
/// would trigger its recursion guard and could change the result for the same union.
struct RecursiveTypeNormalizer<'env, 'db> {
    env: &'env ProgramEnvironment<'db>,
    marker: CycleMarker<'db>,
    nested_unions: FxHashMap<UnionType<'db>, Option<Type<'db>>>,
}

impl<'env, 'db> RecursiveTypeNormalizer<'env, 'db> {
    fn new(env: &'env ProgramEnvironment<'db>, marker: Type<'db>) -> Self {
        Self {
            env,
            marker: CycleMarker::new(marker),
            nested_unions: FxHashMap::default(),
        }
    }

    /// Record that the result may depend on this head, even if the marker is
    /// only passed to a fresh normalizer or compared with a different marker.
    fn marker(&mut self) -> Type<'db> {
        self.marker.read()
    }

    fn matches_marker(&mut self, ty: Type<'db>) -> bool {
        ty.is_divergent() && ty.same_divergent_marker(self.marker())
    }

    /// Propagate divergence through nested constructors and keep the outermost one.
    fn normalize_argument(
        &mut self,
        db: &'db dyn Db,
        ty: Type<'db>,
        parent_is_nested: bool,
    ) -> Option<Type<'db>> {
        let result = ty.normalize_recursive(db, self, true);
        if parent_is_nested {
            result
        } else {
            Some(result.unwrap_or_else(|| self.marker()))
        }
    }
}

#[salsa::tracked]
impl<'db> Type<'db> {
    pub(crate) const fn any() -> Self {
        Self::Dynamic(DynamicType::Any)
    }

    pub const fn unknown() -> Self {
        Self::Dynamic(DynamicType::Unknown)
    }

    pub(crate) fn divergent(id: salsa::Id) -> Self {
        Self::Divergent(DivergentType::new(id))
    }

    /// Returns a divergent marker for a cycle in type alias inference.
    fn divergent_alias(id: salsa::Id) -> Self {
        Self::Divergent(DivergentType {
            flags: DivergentFlags::FROM_TYPE_ALIAS,
            ..DivergentType::new(id)
        })
    }

    const fn pending_narrowing() -> Self {
        Self::Divergent(DivergentType {
            origin: DivergentOrigin::PendingNarrowing,
            flags: DivergentFlags::empty(),
            materialization: None,
        })
    }

    const fn is_pending_narrowing(&self) -> bool {
        matches!(
            self,
            Self::Divergent(DivergentType {
                origin: DivergentOrigin::PendingNarrowing,
                ..
            })
        )
    }

    const fn is_recursive_divergent(&self) -> bool {
        matches!(
            self,
            Self::Divergent(DivergentType {
                origin: DivergentOrigin::Recursive(_),
                ..
            })
        )
    }

    const fn is_divergent(&self) -> bool {
        matches!(self, Type::Divergent(_))
    }

    /// Whether a divergence marker appears anywhere inside this type.
    ///
    /// A marker stands for a type a cycle has not reached yet, so a type carrying one is not an
    /// answer — it is the shape of an answer with a hole where the cycle still is.
    fn mentions_divergence(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        any_over_type(db, env, self, false, |ty| ty.is_divergent())
    }

    /// The first divergence marker inside this type, if one appears anywhere in it.
    fn divergence_marker(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        let marker = std::cell::Cell::new(None);
        any_over_type(db, env, self, false, |ty| {
            ty.is_divergent().then(|| marker.set(Some(ty))).is_some()
        });
        marker.get()
    }

    const fn as_divergent(self) -> Option<DivergentType> {
        match self {
            Type::Divergent(divergent) => Some(divergent),
            _ => None,
        }
    }

    /// Returns `true` if both types reference the same recursive query, or both represent
    /// pending narrowing, regardless of materialization state.
    fn same_divergent_marker(self, other: Type<'db>) -> bool {
        match (self, other) {
            (Type::Divergent(left), Type::Divergent(right)) => left.same_marker(right),
            _ => false,
        }
    }

    /// If `self` is a materialized `Divergent` type, returns the concrete type it should
    /// behave as: `object` for top-materialized, `Never` for bottom-materialized.
    /// Returns `None` if `self` is not `Divergent` or has not been materialized.
    fn materialized_divergent_fallback(self) -> Option<Type<'db>> {
        let Type::Divergent(divergent) = self else {
            return None;
        };

        match divergent.materialization_kind() {
            Some(MaterializationKind::Top) => Some(Type::object()),
            Some(MaterializationKind::Bottom) => Some(Type::Never),
            None => None,
        }
    }

    /// Negating a divergent marker preserves the marker and flips its materialization, if any.
    fn negated_divergent(self) -> Option<Type<'db>> {
        let Type::Divergent(divergent) = self else {
            return None;
        };

        Some(match divergent.materialization_kind() {
            Some(materialization_kind) => {
                Type::Divergent(divergent.materialized(materialization_kind.flip()))
            }
            None => Type::Divergent(divergent),
        })
    }

    /// Checks whether the visited type contents contain no dynamic types.
    ///
    /// This is not a complete test for semantic staticness: the visitor skips original function
    /// signatures and can find `Any` inside already-materialized types such as `Top[list[Any]]`.
    /// Callers that need to determine whether top and bottom materializations differ should compare
    /// those materializations directly.
    fn is_fully_static(self, db: &'db dyn Db, env: &ProgramEnvironment) -> bool {
        dynamic_content(db, env, self).is_absent()
    }

    const fn as_intersection(self) -> Option<IntersectionType<'db>> {
        match self {
            Type::Intersection(intersection) => Some(intersection),
            _ => None,
        }
    }

    pub const fn is_unknown(&self) -> bool {
        matches!(
            self,
            Type::Dynamic(
                DynamicType::Unknown
                    | DynamicType::Widened(_)
                    | DynamicType::UnknownGeneric(_)
                    | DynamicType::UnknownLambdaParameter
                    | DynamicType::OpenElement
                    | DynamicType::AmbiguousOverload
            )
        )
    }

    pub const fn is_never(&self) -> bool {
        matches!(
            self,
            Type::Never
                | Type::Divergent(DivergentType {
                    materialization: Some(MaterializationKind::Bottom),
                    ..
                })
        )
    }

    /// Returns `true` if this type contains a `Self` type variable.
    fn contains_self(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        if let Type::NominalInstance(instance) = self
            && !instance.is_definition_generic(db)
        {
            return false;
        }

        // Type alias bodies cannot declare `Self`, but their explicit type arguments can
        // contain the `Self` from an enclosing method or class.
        any_over_type_including_alias_arguments(db, env, self, |ty| {
            ty.as_typevar().is_some_and(|tv| tv.typevar(db).is_self(db))
        })
    }

    /// Returns `true` if this type supports eager `Self` binding via `bind_self_typevars`.
    ///
    /// `FunctionLiteral`, `BoundMethod`, and function-like `Callable` types return `false`
    /// because their `Self` binding is deferred to call time via the signature binding path.
    fn supports_self_binding(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        match self {
            Type::FunctionLiteral(_) | Type::BoundMethod(_) | Type::KnownBoundMethod(_) => false,
            Type::Callable(callable) if callable.is_function_like(db) => false,
            _ => self.contains_self(db, env),
        }
    }

    /// Bind `Self` in this attribute type to `receiver`.
    ///
    /// Each class has its own `Self`. [`SelfBinding::should_bind`] checks whether the class
    /// that introduced a `Self` appears in the MRO of `lookup_ty`. This lets us bind `Self`
    /// in inherited annotations while leaving `Self` from unrelated classes unchanged.
    ///
    /// For example, a receiver of type `Child & P` has no MRO of its own. If we look up the
    /// attribute on `Child` (`lookup_ty`), we replace `Self` from `Child` or its bases with `Child & P`.
    fn bind_self_typevars_for_lookup(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        lookup_ty: Type<'db>,
        receiver: Type<'db>,
    ) -> Self {
        // Property accessors are function literals, whose signatures are opaque to the ordinary
        // `Self`-occurrence check. Their receiver and value annotations still need this binding.
        if !self.is_property_instance() && !self.supports_self_binding(db, env) {
            return self;
        }
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::BindSelf(SelfBinding {
                ty: receiver,
                class_literal: lookup_ty
                    .nominal_class(db, env)
                    .map(|class| class.class_literal(db)),
                binding_context: None,
                class_bound_only: false,
            }),
            TypeContext::default(),
        )
    }

    /// Bind `Self` type variables in this type to a concrete self type.
    ///
    /// Uses MRO-based matching: a `Self` typevar is only bound if its owner class
    /// is in the MRO of the self type's class.
    ///
    /// Types that defer `Self` binding to call time (functions, bound methods, function-like
    /// callables) are skipped; see `supports_self_binding`.
    fn bind_self_typevars(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_type: Type<'db>,
    ) -> Self {
        if !self.supports_self_binding(db, env) {
            return self;
        }

        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::BindSelf(SelfBinding::new(db, env, self_type, None)),
            TypeContext::default(),
        )
    }

    /// Returns `true` if `self` is [`Type::Callable`].
    const fn is_callable_type(&self) -> bool {
        matches!(self, Type::Callable(..))
    }

    /// Returns `true` if `self` is [`Type::ProtocolInstance`].
    const fn is_protocol_instance(&self) -> bool {
        matches!(self, Type::ProtocolInstance(..))
    }

    pub(crate) fn cycle_normalized(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        self.cycle_normalized_impl(db, env, previous, cycle)
    }

    fn cycle_normalized_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        // When we encounter a salsa cycle, we want to avoid oscillating between two or more types
        // without converging on a fixed-point result. Most of the time, we union together the
        // types from each cycle iteration to ensure that our result is monotonic, even if we
        // encounter oscillation.
        //
        // However, for the first couple iterations we are prone to get values including Divergent
        // that will soon converge, but where unioning in the early value causes a loss of
        // precision that we can't recover from. For example, a narrowing condition that looks like
        // `is not Divergent` instead of `is not None` in the first iteration may cause us to lose
        // the effect of that narrowing permanently, due to the union-previous-iteration behavior.
        // So we avoid unioning in the first couple iterations, and just use the later iteration's
        // result directly. We still ensure monotonicity after the first couple iterations, which
        // still ensures convergence in cases that are prone to oscillation.
        let result = if cycle.iteration() <= crate::TAINTED_CYCLES {
            let self_degraded_by_overload =
                any_over_type(db, env, self, false, |ty| {
                    matches!(
                        ty,
                        Type::Dynamic(DynamicType::AmbiguousOverload) | Type::UnsafeUnion(_)
                    )
                }) && !any_over_type(db, env, self, false, |ty| ty.is_divergent())
                    && any_over_type(db, env, previous, false, |ty| ty.is_divergent());
            // Generally, the precision of type inference improves with each iteration.
            // However, overload is an exception; as iterations progress, overload matching may become ambiguous, and a reversal of precision can occur.
            // This kind of precision degradation can be determined by whether the type contains
            // `DynamicType::AmbiguousOverload` or an unsafe union, the two results of an ambiguous overload match.
            if self_degraded_by_overload {
                UnionType::from_elements_cycle_recovery(db, env, [previous, self])
            } else {
                self
            }
        } else if let (Type::GenericAlias(current), Type::GenericAlias(previous)) = (self, previous)
            && let Some(merged) = current.merge_cycle_recovery(db, previous)
        {
            Type::GenericAlias(merged)
        } else {
            // The current type is unioned to the previous type. Unioning in the reverse order can
            // cause the fixed-point iterations to converge slowly or even fail. Consider the case
            // where the order of union types is different between the previous and current cycle.
            // We should use the previous union type as the base and only add new element types in
            // this cycle, if any.
            let unioned = UnionType::from_elements_cycle_recovery(db, env, [previous, self]);
            unioned.collapse_tuple_lengths(db, env, previous)
        };
        // An inferred attribute updated with `self.items += (item,)` can settle on the
        // initializer plus a single update during the first few iterations. Widen new tuple
        // lengths during those iterations too, so repeated updates are represented.
        let result = UnionType::widen_growing_tuples(db, env, previous, result).unwrap_or(result);
        // basedpython: a range can grow by a value every round as one union member, which no
        // member-counting limit stops. the rounds before `TAINTED_CYCLES` are still incomplete and
        // are not compared
        let result = if cycle.iteration() > crate::TAINTED_CYCLES {
            result.widen_growing_ranges(db, env, previous)
        } else {
            result
        };
        let result = result
            // the widening comes before the normalizer, never after it: the tuple it builds has
            // an element unioned out of the members it replaced, and an element mentioning the
            // cycle's own marker is exactly what the normalizer folds back onto that marker.
            // widening last would hand back a type the normalizer never saw, the next round
            // would normalize it, and the widened and marked forms would alternate without
            // either being reached
            .without_growing_tuple_lengths(db, env, previous)
            .without_growing_self_nesting(db, env, previous, cycle)
            .recursive_type_normalized_impl_with_cycle(db, env, cycle);
        result.widen_growing_inference(db, env, previous)
    }

    /// basedpython: `self`, with each range whose ends moved since the `previous` round of a
    /// fixed-point iteration widened where it sits, so that the iteration reaches a fixed point.
    /// an end is stable when `previous` holds an int literal or range with that end on that
    /// side; see [`int_range::RangeWidening`]
    ///
    /// ```python
    /// i = 0
    /// while cond():
    ///     i += 1
    /// ```
    ///
    /// grows `i` until the union limit makes its literals the range `LiteralRange[0, 5]`. its lower
    /// end is the literal 0 of the previous round and stays, its upper end is new and opens, giving
    /// `LiteralRange[0, None]`. every closed end left is an end of `previous`, so the ends cannot
    /// keep moving
    fn widen_growing_ranges(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Self,
    ) -> Self {
        let stable = int_range::StableEnds::of(db, env, previous);
        if !stable.holds_growing_range(db, env, self) {
            return self;
        }
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::WidenGrowingRanges(int_range::RangeWidening::new(&stable)),
            TypeContext::default(),
        )
    }

    /// basedpython: `self`, with a class nested inside itself that the fixed-point iteration
    /// is burying one level deeper every round given up.
    ///
    /// An unannotated function whose return value is built out of its own return value gains a
    /// level of nesting on every round:
    ///
    /// ```python
    /// def factory():
    ///     return Box(factory)
    /// ```
    ///
    /// is inferred `Box[Never]`, then `Box[Box[Never]]`, then `Box[Box[Box[Never]]]`, and so on.
    /// That depth is the iteration's own artefact — a round is only deeper because the round
    /// before it was, and nothing in the program says where the recursion stops — so the rounds
    /// never settle and the query runs until salsa gives up, or until the machine does.
    ///
    /// This is the same shape [`Self::without_growing_tuple_lengths`] handles for tuple lengths;
    /// the dimension that grows here is how deeply a class sits inside itself. Cycle recovery
    /// already knows how to collapse such a nesting, but only when it can *see* it: it looks for
    /// the cycle's own `Divergent` marker, and by the first round that marker has been solved
    /// away (`Box[Divergent]` comes back as `Box[Never]`), leaving nothing to recognize. So when
    /// a round is seen to add nothing but depth, the marker is put back where it starts. The next
    /// round then sees `Box[Divergent]` again, [`Self::recursive_type_normalized`] collapses it,
    /// and the iteration converges on `Box[Divergent]` — the recursive type the program means.
    fn without_growing_self_nesting(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        let Some(div) = cycle.head_ids().next().map(Type::divergent) else {
            return self;
        };
        // deeper than last round is not on its own evidence of anything: an ordinary nested type
        // is built up a level at a time too, and `list[dict[str, list[int] | int]]` is a type a
        // program writes. what gives divergence away is that the round added *nothing but* depth
        // — this round's answer is last round's answer with one more layer wrapped around it, so
        // the round learned only what the round before it had already said
        if self.self_nesting_depth(db, &mut Vec::new())
            <= previous.self_nesting_depth(db, &mut Vec::new())
            || !self.wraps(db, previous)
        {
            return self;
        }
        // a round that first sets a deeper alternative beside a shallower one can be a nesting
        // that is made once and then stops, as `{"templates": [DEFAULT]}` merged into `DEFAULT`
        // is: that round is given the chance to settle, and only a nesting that keeps growing
        // past it is given up
        if self.has_distinct_self_nesting_depths(db)
            && !previous.has_distinct_self_nesting_depths(db)
        {
            return self;
        }
        // only the depth this round added is given up: every member of `previous` keeps its
        // nesting, and at least one level is kept, as collapsing `Box[…]` itself would throw away
        // the class the program does name. so once rounds union in `previous`, a truncated round
        // still holds all of it and the rounds only grow, and a union spared above stays the
        // `previous` of every later round, which is never spared again. cutting deeper than
        // `previous` would drop the spared alternative, re-arm the spare, and alternate forever
        let budget = previous.self_nesting_depth(db, &mut Vec::new()).max(1);
        self.truncate_self_nesting(db, env, div, budget, &mut Vec::new())
    }

    /// Whether `inner` sits somewhere strictly inside `self`, as `Box[Never]` does in
    /// `Box[Box[Never]]`.
    ///
    /// Only a class's type arguments wrap: `inner` as a member of `self`'s own union, as
    /// `Divergent` is in `Nest[int] | Divergent`, is an alternative beside the rest, which adds
    /// no layer around it.
    fn wraps(self, db: &'db dyn Db, inner: Self) -> bool {
        let mut outer = vec![self];
        let mut parts: Vec<Type<'db>> = Vec::new();
        while let Some(part) = outer.pop() {
            if let Type::Union(_) = part {
                outer.extend(part.union_elements(db).filter(|element| *element != part));
            } else if let Some((_, specialization)) = part.generic_instance_parts(db) {
                parts.extend(specialization.types(db).iter().copied());
            }
        }
        while let Some(part) = parts.pop() {
            if part == inner {
                return true;
            }
            if let Type::Union(_) = part {
                parts.extend(part.union_elements(db).filter(|element| *element != part));
            } else if let Some((_, specialization)) = part.generic_instance_parts(db) {
                parts.extend(specialization.types(db).iter().copied());
            }
        }
        false
    }

    /// Whether the members of the union `self` are nested inside themselves to different depths,
    /// as `Box[int] | Box[Box[int]]` is.
    fn has_distinct_self_nesting_depths(self, db: &'db dyn Db) -> bool {
        if !matches!(self, Type::Union(_)) {
            return false;
        }
        self.union_elements(db)
            .map(|element| element.self_nesting_depth(db, &mut Vec::new()))
            .dedup()
            .nth(1)
            .is_some()
    }

    /// How many times any one class is nested inside itself along the deepest path through
    /// `self`, e.g. 2 for `Box[Box[int]]` and 1 for `Box[list[int]]`.
    ///
    /// `ancestors` is the classes enclosing `self`, innermost last.
    fn self_nesting_depth(
        self,
        db: &'db dyn Db,
        ancestors: &mut Vec<StaticClassLiteral<'db>>,
    ) -> usize {
        if let Type::Union(_) = self {
            return self
                .union_elements(db)
                .map(|element| element.self_nesting_depth(db, ancestors))
                .max()
                .unwrap_or(0);
        }
        let Some((origin, specialization)) = self.generic_instance_parts(db) else {
            return 0;
        };
        let here = ancestors.iter().filter(|seen| **seen == origin).count() + 1;
        ancestors.push(origin);
        let deepest = specialization
            .types(db)
            .iter()
            .map(|argument| argument.self_nesting_depth(db, ancestors))
            .max()
            .unwrap_or(0);
        ancestors.pop();
        here.max(deepest)
    }

    /// `self` with any class nested inside itself more than `budget` times replaced by `div`.
    fn truncate_self_nesting(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        div: Type<'db>,
        budget: usize,
        ancestors: &mut Vec<StaticClassLiteral<'db>>,
    ) -> Self {
        if let Type::Union(_) = self {
            let elements: Vec<_> = self
                .union_elements(db)
                .map(|element| element.truncate_self_nesting(db, env, div, budget, ancestors))
                .collect();
            return UnionType::from_elements_cycle_recovery(db, env, elements);
        }
        let (Type::NominalInstance(instance), Some((origin, specialization))) =
            (self, self.generic_instance_parts(db))
        else {
            return self;
        };
        if ancestors.iter().filter(|seen| **seen == origin).count() >= budget {
            return div;
        }
        ancestors.push(origin);
        let arguments: Box<[_]> = specialization
            .types(db)
            .iter()
            .map(|argument| argument.truncate_self_nesting(db, env, div, budget, ancestors))
            .collect();
        ancestors.pop();
        if arguments.as_ref() == specialization.types(db) {
            return self;
        }
        let truncated = specialization.with_types(db, arguments);
        match instance.with_specialization(db, truncated) {
            Some(instance) => Type::NominalInstance(instance),
            None => self,
        }
    }

    /// The class and specialization of `self` when it is an instance of a generic class whose
    /// specialization can be swapped on its own.
    fn generic_instance_parts(
        self,
        db: &'db dyn Db,
    ) -> Option<(StaticClassLiteral<'db>, Specialization<'db>)> {
        match self {
            Type::NominalInstance(instance) => instance.generic_parts(db),
            _ => None,
        }
    }

    /// The elements of `self` when it is a union, and `self` itself otherwise.
    fn union_elements(self, db: &'db dyn Db) -> impl Iterator<Item = Type<'db>> + 'db {
        match self {
            Type::Union(union) => Either::Left(union.elements(db).iter().copied()),
            _ => Either::Right(std::iter::once(self)),
        }
    }

    /// basedpython: `self`, with a family of tuple lengths the fixed-point iteration is growing
    /// collapsed into a single variable-length tuple.
    ///
    /// A value built out of the very value being inferred — `return (x,) + f(...)` — gains an
    /// element on every round, so unioning the rounds enumerates every length and never settles
    /// on one. That length is the iteration's own artefact: a round only adds an element because
    /// the round before it did, and nothing in the program says where the recursion stops. So the
    /// moment the lengths are seen to grow they are given up, and what is kept is the element
    /// type — which the program really does determine.
    ///
    /// Only exact tuples are collapsed. A named tuple is a class whose length its author wrote
    /// down.
    fn without_growing_tuple_lengths(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Self,
    ) -> Self {
        let longest_tuple = |ty: Self| {
            ty.union_elements(db)
                .filter_map(|element| Some(element.exact_tuple_instance_spec(db)?.len().minimum()))
                .max()
        };
        let (Some(before), Some(after)) = (longest_tuple(previous), longest_tuple(self)) else {
            return self;
        };
        if after <= before {
            return self;
        }

        let mut rest = Vec::new();
        let mut elements = Vec::new();
        for element in self.union_elements(db) {
            match element.exact_tuple_instance_spec(db) {
                Some(spec) => {
                    elements.push(spec.homogeneous_element_type_in_cycle_recovery(db, env));
                }
                None => rest.push(element),
            }
        }
        rest.push(Type::homogeneous_tuple(
            db,
            env,
            UnionType::from_elements_cycle_recovery(db, env, elements),
        ));
        UnionType::from_elements_cycle_recovery(db, env, rest)
    }

    /// collapse a union that is accumulating one tuple per *length* into a single
    /// variable-length tuple
    ///
    /// a tuple grown in a loop — `key += (x,)` — gives the fixpoint `tuple[T]`, then
    /// `tuple[T] | tuple[T, T]`, then one more member every iteration. that union has no
    /// fixed point: it is one element longer each time round, and the cycle runs until
    /// salsa gives up. `tuple[T, ...]` *is* one, it is a supertype of every member, and
    /// it is what upstream infers for the same loop.
    ///
    /// where every one of them has the same length, that length is kept, as
    /// [`Self::fold_tuples_of_one_length`] describes.
    ///
    /// only fixed-length members are folded, and only when there are several: two
    /// tuples of different length in a union is an ordinary type a program can mean,
    /// while a growing run of them is the shape that does not converge
    fn collapse_tuple_lengths(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Self,
    ) -> Self {
        const GROWING: usize = 3;
        let Type::Union(union) = self else {
            return self;
        };
        let elements = union.elements(db);
        let fixed = elements
            .iter()
            .filter(|element| {
                element
                    .as_nominal_instance()
                    .and_then(|instance| instance.tuple_spec(db, env))
                    .is_some_and(|spec| spec.as_fixed_length().is_some())
            })
            .count();
        if fixed < GROWING {
            return self;
        }
        if let Some(folded) = Self::fold_tuples_of_one_length(db, env, elements, previous) {
            return folded;
        }
        let mut kept: Vec<Type<'db>> = Vec::with_capacity(elements.len() - fixed + 1);
        let mut element_types: Vec<Type<'db>> = Vec::new();
        for element in elements {
            match element
                .as_nominal_instance()
                .and_then(|instance| instance.tuple_spec(db, env))
                .filter(|spec| spec.as_fixed_length().is_some())
            {
                Some(spec) => {
                    element_types.push(spec.homogeneous_element_type_in_cycle_recovery(db, env));
                }
                None => kept.push(*element),
            }
        }
        let element = UnionType::from_elements_cycle_recovery(db, env, element_types);
        kept.push(Type::tuple(crate::types::tuple::TupleType::homogeneous(
            db, env, element,
        )));
        UnionType::from_elements_cycle_recovery(db, env, kept)
    }

    /// a union in cycle recovery whose fixed-length members are all exact tuples of one length,
    /// folded into a single tuple of that length whose every element is the union of theirs, or
    /// `None` where they are anything else, or may still be growing
    ///
    /// a loop that rebuilds a pair, as `pair = pair[1], pair[0]` does, never makes anything but a
    /// pair, so its length is known however many pairs it goes through. one that wraps an element
    /// in the next pair, as `pair = [pair[0]], 1` does, only settles once the length is given up.
    /// what tells them apart is whether a round makes an element with a type inside it that the
    /// `previous` one didn't have
    fn fold_tuples_of_one_length(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        elements: &[Self],
        previous: Self,
    ) -> Option<Self> {
        let known: FxHashSet<Self> = previous
            .union_elements(db)
            .filter_map(|element| element.exact_tuple_instance_spec(db))
            .flat_map(|tuple| tuple.iter_element_types(db).collect::<Vec<_>>())
            .flat_map(|ty| ty.union_elements(db))
            .collect();
        // a literal is widened below, and there are only so many classes
        let is_settled = |ty: Self| {
            known.contains(&ty)
                || ty.as_literal_value().is_some()
                || ty.as_nominal_instance().is_some() && ty.generic_instance_parts(db).is_none()
        };
        let mut kept = Vec::new();
        let mut positions: Vec<Vec<Self>> = Vec::new();
        for element in elements {
            let tuple_spec = element
                .as_nominal_instance()
                .and_then(|instance| instance.tuple_spec(db, env));
            let Some(fixed) = tuple_spec.as_ref().and_then(|spec| spec.as_fixed_length()) else {
                kept.push(*element);
                continue;
            };
            element.exact_tuple_instance_spec(db)?;
            let types = fixed.elements_slice();
            if !types
                .iter()
                .flat_map(|ty| ty.union_elements(db))
                .all(is_settled)
            {
                return None;
            }
            if positions.is_empty() {
                positions.resize(types.len(), Vec::new());
            } else if positions.len() != types.len() {
                return None;
            }
            for (position, ty) in positions.iter_mut().zip(types) {
                position.push(*ty);
            }
        }
        // marked recursive so that a literal that grows by a value every round is widened
        let folded = Self::heterogeneous_tuple(
            db,
            env,
            positions.into_iter().map(|types| {
                let mut builder = UnionBuilder::new(db, env)
                    .cycle_recovery(true)
                    .or_recursively_defined(RecursivelyDefined::Yes);
                for ty in types {
                    builder.add_in_place(ty);
                }
                builder.build()
            }),
        );
        // an element standing for the cycle is what the divergence marker replaces, so folding it
        // into a union would undo the marker, which undoes the fold the next round
        if folded.self_nesting_depth(db, &mut Vec::new()) > 1
            || any_over_type(db, env, folded, false, |ty| ty.is_divergent())
        {
            return None;
        }
        kept.push(folded);
        Some(UnionType::from_elements_cycle_recovery(db, env, kept))
    }

    /// whether a class is nested inside itself more than `limit` times, as `list` is once in
    /// `list[list[int]]`
    fn nests_itself_beyond(self, db: &'db dyn Db, limit: usize) -> bool {
        self.self_nesting_depth(db, &mut Vec::new()) > limit + 1
    }

    fn is_deeply_nested(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        nesting_depth(db, env, self, NESTING_LIMIT) == NESTING_LIMIT
    }

    pub fn is_none(&self, db: &'db dyn Db) -> bool {
        self.is_instance_of(db, KnownClass::NoneType)
    }

    /// basedpython: the wrapped optional whose present case holds a `present`, `Some[present] |
    /// None`. `None` is its absent case, and every other value is the runtime wrapper that `Some(…)`
    /// makes, so `int??` is `Some[int | None] | None` and keeps a present `None` apart from an
    /// absent one
    fn wrapped_optional(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        present: Type<'db>,
    ) -> Type<'db> {
        UnionType::from_elements_leave_aliases(
            db,
            env,
            [
                Type::KnownInstance(KnownInstanceType::WrappedOptional(InternedType::new(
                    db, present,
                ))),
                Type::none(db, env),
            ],
        )
    }

    /// basedpython: what a value of this type holds where it is present, read from the runtime
    /// wrapper's `.value`: `X` for a `Some[X]`, and for a union each of whose arms besides `None` is
    /// a `Some[…]`, as `int??` is, the union of what those arms hold. a type alias is read as the
    /// type it aliases, an arm of a union included. `None` for any other type, one with an arm that
    /// is not read through the wrapper, which `.value` would not unwrap
    pub fn wrapped_optional_value(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        /// pushes what each arm of `ty` holds, `false` where an arm is not the wrapper
        fn present_arms<'db>(db: &'db dyn Db, ty: Type<'db>, present: &mut Vec<Type<'db>>) -> bool {
            match ty.resolve_type_alias(db) {
                Type::KnownInstance(KnownInstanceType::WrappedOptional(inner)) => {
                    present.push(inner.inner(db));
                    true
                }
                Type::Union(union) => union
                    .elements(db)
                    .iter()
                    .all(|element| present_arms(db, *element, present)),
                ty => ty.is_none(db),
            }
        }
        let mut present = Vec::new();
        (present_arms(db, self, &mut present) && !present.is_empty())
            .then(|| UnionType::from_elements(db, env, present))
    }

    fn is_bool(&self, db: &'db dyn Db) -> bool {
        self.is_instance_of(db, KnownClass::Bool)
    }

    fn is_enum(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        self.as_nominal_instance()
            .is_some_and(|instance| enum_metadata(db, instance.class_literal(db, env)).is_some())
    }

    fn is_typealias_special_form(&self) -> bool {
        matches!(self, Type::SpecialForm(SpecialFormType::TypeAlias))
    }

    /// Whether this type wraps an alias body that can be unfolded.
    const fn is_alias_like(self) -> bool {
        matches!(self, Type::TypeAlias(_) | Type::Recursive(_))
    }

    pub fn is_notimplemented(&self, db: &'db dyn Db) -> bool {
        self.is_instance_of(db, KnownClass::NotImplementedType)
    }

    fn is_todo(&self) -> bool {
        self.as_dynamic().is_some_and(|dynamic| match dynamic {
            DynamicType::Any
            | DynamicType::Unknown
            | DynamicType::Widened(_)
            | DynamicType::InvalidConcatenateUnknown
            | DynamicType::UnknownGeneric(_)
            | DynamicType::UnspecializedTypeVar
            | DynamicType::PendingTypeVar
            | DynamicType::UnknownLambdaParameter
            | DynamicType::OpenElement
            | DynamicType::AmbiguousOverload => false,
            DynamicType::Todo(_) => true,
        })
    }

    pub const fn is_generic_alias(&self) -> bool {
        matches!(self, Type::GenericAlias(_))
    }

    /// Returns whether this type represents a specialization of a generic type.
    ///
    /// For example, whereas `<class 'list'>` is a generic type, `<class 'list[int]'>`
    /// is a specialization of that type.
    fn is_specialized_generic(self, db: &'db dyn Db) -> bool {
        match self {
            Type::Union(union) => union
                .elements(db)
                .iter()
                .any(|ty| ty.is_specialized_generic(db)),
            Type::Intersection(intersection) => {
                intersection
                    .positive(db)
                    .iter()
                    .any(|ty| ty.is_specialized_generic(db))
                    || intersection
                        .negative(db)
                        .iter()
                        .any(|ty| ty.is_specialized_generic(db))
            }
            Type::NominalInstance(instance_type) => instance_type.is_definition_generic(db),
            Type::ProtocolInstance(protocol) => protocol
                .class_origin(db)
                .is_some_and(|class| class.is_generic()),
            Type::TypedDict(typed_dict) => typed_dict
                .defining_class()
                .is_some_and(ClassType::is_generic),
            Type::Dynamic(dynamic) => {
                matches!(dynamic, DynamicType::UnknownGeneric(_))
            }
            // Due to inheritance rules, enums cannot be generic.
            Type::LiteralValue(literal) if literal.is_enum() => false,
            // Once generic NewType is officially specified, handle it.
            _ => false,
        }
    }

    /// Whether this type has a *member* that is gradual, without being gradual itself.
    ///
    /// A gradual type is assignable to and from everything, so a set-theoretic type with
    /// one in it answers "yes" to every question about what it can hold. Anything that
    /// decides a representation from an assignability test has to rule this out first,
    /// or `Unknown | None` reads as `None` and `Unknown & None` reads the same way.
    ///
    /// Only the *positive* members of an intersection are consulted: a negative one says
    /// what the type is not, which constrains rather than widens what it can hold.
    ///
    /// The whole set-theoretic structure is walked, not just its outermost level: a
    /// gradual member widens the type it sits in, and that widening carries out through
    /// every enclosing union and intersection. `(Unknown & A) | (Unknown & B)` is as
    /// assignable to `None` as `Unknown` itself is. Only unions and intersections are
    /// descended into — a generic argument is not a member, so `list[Unknown]` is still a
    /// proof that the value is a `list`.
    ///
    /// basedpython: a type variable is answered by its upper bound, because that is what
    /// every assignability test about it consults. The common one is the hole
    /// `infer-unannotated-signatures` opens for an unannotated parameter: nothing in the
    /// body bounded it, so it is `Unknown` wearing a name and it proves exactly as little.
    ///
    /// basedpython: a type alias is answered by what it stands for, which is the same
    /// type under another spelling. `_socket` writes `type _RetAddress = dynamic`, so
    /// `socket.getsockname()` is a gradual type wearing a name — and a consumer that
    /// took the name for a proof gave `self._address = sock.getsockname()` the `None`
    /// representation, `None` being the first thing a gradual type is assignable to.
    ///
    /// basedpython: a class with a gradual base in its MRO is answered as gradual too, and so
    /// is the class object of one. python's `class C(Any)` is assignable to every class that
    /// is not final, so `C()` proves no more about its representation than `Unknown` does.
    pub fn has_gradual_member(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        self.has_gradual_member_impl(db, env, true)
    }

    /// `descend_typevars` is spent on the way into a bound, so a bound that mentions its own
    /// type variable — `T: T | int` — is walked once rather than for ever.
    fn has_gradual_member_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        descend_typevars: bool,
    ) -> bool {
        let gradual = |element: Type<'db>| {
            element.is_dynamic() || element.has_gradual_member_impl(db, env, descend_typevars)
        };
        match self {
            Type::Union(union) => union.elements(db).iter().copied().any(gradual),
            Type::Intersection(intersection) => {
                intersection.positive_elements_or_object(db).any(gradual)
            }
            Type::TypeVar(bound_typevar) if descend_typevars => bound_typevar
                .typevar(db)
                .upper_bound(db, env)
                .is_some_and(|bound| {
                    bound.is_dynamic() || bound.has_gradual_member_impl(db, env, false)
                }),
            Type::TypeAlias(alias) => gradual(alias.value_type(db)),
            // basedpython: an instance of a class with a gradual base is assignable to every
            // class that is not final, and the class object to whatever its unknown
            // metaclass could be. `type(name, bases, namespace)` over bases the checker
            // cannot see is the common way to meet one
            Type::NominalInstance(instance) => {
                inherits_gradually(instance.class(db, env).iter_mro(db))
            }
            Type::ClassLiteral(literal) => {
                literal.metaclass(db).is_dynamic() || inherits_gradually(literal.iter_mro(db))
            }
            Type::GenericAlias(alias) => {
                let class = ClassType::Generic(alias);
                class.class_literal(db).metaclass(db).is_dynamic()
                    || inherits_gradually(class.iter_mro(db))
            }
            Type::SubclassOf(subclass_of) => match subclass_of.subclass_of() {
                SubclassOfInner::Class(class) => {
                    class.class_literal(db).metaclass(db).is_dynamic()
                        || inherits_gradually(class.iter_mro(db))
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether this type is a class whose metaclass is exactly `type`.
    ///
    /// A C extension type built with `PyType_FromSpecWithBases` gets `type` as its
    /// metaclass, so a base with any other one — `ABCMeta`, most commonly — is a
    /// metaclass conflict that CPython rejects when the module is imported.
    pub fn has_default_metaclass(self, db: &'db dyn Db) -> bool {
        self.to_class_type(db).is_some_and(|class| {
            class
                .metaclass(db)
                .as_class_literal()
                .is_some_and(|meta| meta.is_known(db, KnownClass::Type))
        })
    }

    /// Whether this type is a class, in the sense [`Type::has_default_metaclass`] asks
    /// about: something with a metaclass to read at all.
    ///
    /// The native backend needs the two reasons apart. A base whose metaclass is
    /// `ABCMeta` is a class that cannot carry a type spec; a base that is not a class in
    /// the first place — a name in a branch this platform never reaches, most often —
    /// says nothing about a metaclass either way, and telling a reader it "has" one
    /// would be an invention.
    pub fn is_class_object(self, db: &'db dyn Db) -> bool {
        self.to_class_type(db).is_some()
    }

    /// Whether this type is a class with `type` in its MRO, whose instances are classes.
    ///
    /// The native backend needs it: what such a class's methods assign on their receiver
    /// lands in the receiving class's own namespace, which no instance layout can hold.
    pub fn is_subclass_of_type(self, db: &'db dyn Db) -> bool {
        self.to_class_type(db).is_some_and(|class| {
            class
                .iter_mro(db)
                .filter_map(ClassBase::into_class)
                .any(|base| base.is_known(db, KnownClass::Type))
        })
    }

    /// The name of this class's metaclass, where the type is a class and its metaclass
    /// settles on one class rather than on a union or a gradual type.
    ///
    /// This is the companion of [`Type::has_default_metaclass`]: where that answers no,
    /// the native backend declines, and the decline is far easier to act on when it
    /// names the metaclass it found instead of only the one it wanted.
    pub fn metaclass_name(self, db: &'db dyn Db) -> Option<&'db str> {
        self.to_class_type(db)
            .and_then(|class| class.metaclass(db).as_class_literal())
            .map(|meta| meta.name(db).as_str())
    }

    pub const fn is_dynamic(&self) -> bool {
        matches!(
            self,
            Type::Dynamic(_)
                | Type::Divergent(DivergentType {
                    materialization: None,
                    ..
                })
        )
    }

    const fn is_non_divergent_dynamic(&self) -> bool {
        self.is_dynamic() && !self.is_divergent()
    }

    /// Wraps `self` in `types.CoroutineType[Any, Any, T]`, where `T` is `self`.
    fn wrap_in_coroutine(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        KnownClass::CoroutineType.to_specialized_instance(
            db,
            env,
            &[Self::any(), Self::any(), self],
        )
    }

    /// Returns whether discarding a value of this type should trigger `unused-coroutine`.
    ///
    /// Checking the MRO catches explicit subclasses of `Coroutine`, such as the
    /// [request context manager] returned by [`aiohttp.ClientSession.post()`].
    /// Explicit inheritance signals that the author intends the object to be used
    /// as a coroutine, though the ABC doesn't dictate when the work starts.
    /// Checking structural conformance on every expression statement slows down
    /// call-heavy code without finding more cases in the projects we checked.
    ///
    /// [request context manager]: https://github.com/aio-libs/aiohttp/blob/719cbefb370bcee89449d55680969edf23a10931/aiohttp/client.py#L1545-L1582
    /// [`aiohttp.ClientSession.post()`]: https://github.com/aio-libs/aiohttp/blob/719cbefb370bcee89449d55680969edf23a10931/aiohttp/client.py#L1406-L1412
    fn is_coroutine(self, db: &'db dyn Db) -> bool {
        let is_coroutine_class = |class: ClassType<'db>| {
            // Type arguments don't affect which classes appear in the MRO.
            let class = class.class_literal(db);
            // Avoid walking the MRO for common results like `str` and `None`.
            // Third-party classes can have different bases across package versions.
            if let Some(known) = class.known(db)
                && !known.is_third_party()
            {
                return matches!(known, KnownClass::CoroutineType | KnownClass::Coroutine);
            }
            class
                .iter_mro(db)
                .skip(1)
                .filter_map(ClassBase::into_class)
                .any(|base| base.is_known(db, KnownClass::Coroutine))
        };

        match self.resolve_type_alias(db) {
            Type::NominalInstance(instance) => {
                instance.ordinary_class(db).is_some_and(is_coroutine_class)
            }
            Type::ProtocolInstance(protocol) => protocol
                .class_origin(db)
                .is_some_and(|class| is_coroutine_class(*class)),
            Type::Union(union) => {
                let elements = union.elements(db);
                // Guard against empty unions (`Never`), since `all()` on an empty
                // iterator returns `true`.
                !elements.is_empty() && elements.iter().all(|ty| ty.is_coroutine(db))
            }
            Type::Intersection(intersection) => intersection
                .positive(db)
                .iter()
                .any(|ty| ty.is_coroutine(db)),
            _ => false,
        }
    }

    /// Is a value of this type only usable in typing contexts?
    pub fn is_type_check_only(&self, db: &'db dyn Db) -> bool {
        match self {
            Type::ClassLiteral(class_literal) => class_literal.type_check_only(db),
            Type::FunctionLiteral(f) => {
                f.has_known_decorator(db, FunctionDecorators::TYPE_CHECK_ONLY)
            }
            _ => false,
        }
    }

    /// Returns whether this type is marked as deprecated via `@warnings.deprecated`.
    pub fn is_deprecated(&self, db: &'db dyn Db) -> bool {
        match self {
            Type::FunctionLiteral(f) => f.implementation_deprecated(db).is_some(),
            Type::Callable(callable) => callable.deprecated(db).is_some(),
            Type::ClassLiteral(c) => c.deprecated(db).is_some(),
            _ => false,
        }
    }

    /// If the type is a specialized instance of the given `KnownClass`, returns the specialization.
    pub fn known_specialization(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        known_class: KnownClass,
    ) -> Option<Specialization<'db>> {
        let class_literal = known_class.try_to_class_literal(db, env)?;
        self.specialization_of(db, env, ClassLiteral::Static(class_literal))
    }

    /// If the type is a specialized instance of the given class, returns the specialization.
    fn specialization_of(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        expected_class: ClassLiteral<'_>,
    ) -> Option<Specialization<'db>> {
        self.class_specialization(db, env)
            .filter(|(class_literal, _)| *class_literal == expected_class)
            .map(|(_, specialization)| specialization)
    }

    /// If this type is a class instance or class-backed `TypedDict`, returns its specialization.
    fn class_specialization(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<(ClassLiteral<'db>, Specialization<'db>)> {
        let class = match self {
            Type::TypedDict(typed_dict) => typed_dict.defining_class()?,
            _ => self.nominal_class(db, env)?,
        };

        let alias = class.into_generic_alias()?;
        Some((alias.origin(db), alias.specialization(db)))
    }

    /// If this type is a class instance, returns its class.
    pub(crate) fn nominal_class(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<ClassType<'db>> {
        match self.resolve_type_alias(db) {
            Type::NominalInstance(instance) => Some(instance.class(db, env)),
            Type::ProtocolInstance(instance) => instance.class_origin(db).map(|class| *class),
            Type::NewTypeInstance(newtype) => newtype.concrete_base_type(db).nominal_class(db, env),
            Type::TypeVar(typevar) => {
                let TypeVarBoundOrConstraints::UpperBound(bound) =
                    typevar.typevar(db).bound_or_constraints(db, env)?
                else {
                    return None;
                };
                bound.nominal_class(db, env)
            }
            Type::LiteralValue(literal) => {
                literal.fallback_instance(db, env).nominal_class(db, env)
            }
            Type::PropertyInstance(property) => {
                property.instance_fallback(db, env).nominal_class(db, env)
            }
            Type::SlotDescriptor(_) => KnownClass::MemberDescriptorType
                .to_instance(db, env)
                .nominal_class(db, env),
            _ => None,
        }
    }

    /// Returns `true` if this type may contain preferred type mappings when provided as type context
    /// during generic call inference.
    ///
    /// This is the case for any type which may contain types in non-covariant position within it,
    /// e.g., nominal instances of a generic class, or callables.
    fn may_prefer_declared_type(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        self.class_specialization(db, env).is_some()
            || self.expand_eagerly(db, env).is_callable_type()
    }

    /// Returns the top materialization (or upper bound materialization) of this type, which is the
    /// most general form of the type that is fully static.
    #[must_use]
    fn top_materialization(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        (*self).materialization(db, env, MaterializationKind::Top)
    }

    /// Returns the bottom materialization (or lower bound materialization) of this type, which is
    /// the most specific form of the type that is fully static.
    #[must_use]
    fn bottom_materialization(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        (*self).materialization(db, env, MaterializationKind::Bottom)
    }

    fn materialization(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        materialization_kind: MaterializationKind,
    ) -> Type<'db> {
        match self {
            Type::Dynamic(_) => match materialization_kind {
                MaterializationKind::Top => Type::object(),
                MaterializationKind::Bottom => Type::Never,
            },
            Type::Divergent(divergent) => {
                Type::Divergent(divergent.materialized(materialization_kind))
            }
            Type::Never
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::ClassLiteral(_)
            | Type::LiteralValue(_)
            | Type::ModuleLiteral(_)
            | Type::WrapperDescriptor(_)
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::BoundSuper(_)
            | Type::SpecialForm(_) => self,
            Type::NominalInstance(instance) if !instance.is_definition_generic(db) => self,
            _ => self.cached_materialization(db, env.program(db), materialization_kind),
        }
    }

    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, id, _, _, _, materialization_kind| {
            Type::Divergent(DivergentType::new(id).materialized(materialization_kind))
        },
        cycle_fn=|db, cycle, previous: &Type<'db>, value: Type<'db>, _, program, _| {
            value.cycle_normalized_impl(db, &ProgramEnvironment::from_program(program), *previous, cycle)
        },
        heap_size=ruff_memory_usage::heap_size
    )]
    fn cached_materialization(
        self,
        db: &'db dyn Db,
        program: Program<'db>,
        materialization_kind: MaterializationKind,
    ) -> Type<'db> {
        let env = &ProgramEnvironment::from_program(program);
        self.materialize(
            db,
            env,
            materialization_kind,
            &ApplyTypeMappingVisitor::new(env),
        )
    }

    /// If this type is an instance type where the class has a tuple spec, returns the tuple spec.
    ///
    /// I.e., for the type `tuple[int, str]`, this will return the tuple spec `[int, str]`.
    /// For a subclass of `tuple[int, str]`, it will return the same tuple spec.
    pub fn tuple_instance_spec(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Cow<'db, TupleSpec<'db>>> {
        self.as_nominal_instance()
            .and_then(|instance| instance.tuple_spec(db, env))
    }

    /// If this type is an *exact* tuple type (*not* a subclass of `tuple`), returns the
    /// tuple spec.
    ///
    /// You usually don't want to use this method, as you usually want to consider a subclass
    /// of a tuple type in the same way as the `tuple` type itself. Only use this method if you
    /// are certain that a *literal tuple* is required, and that a subclass of tuple will not
    /// do.
    ///
    /// I.e., for the type `tuple[int, str]`, this will return the tuple spec `[int, str]`.
    /// But for a subclass of `tuple[int, str]`, it will return `None`.
    pub(crate) fn exact_tuple_instance_spec(
        &self,
        db: &'db dyn Db,
    ) -> Option<Cow<'db, TupleSpec<'db>>> {
        self.as_nominal_instance()
            .and_then(|instance| instance.own_tuple_spec(db))
    }

    /// Returns the materialization of this type depending on the given `variance`.
    ///
    /// More concretely, `T'`, the materialization of `T`, is the type `T` with all occurrences of
    /// the dynamic types (`Any`, `Unknown`, `Todo`) replaced as follows:
    ///
    /// - In covariant position, it's replaced with `object`, or the type variable's upper bound
    ///   when the dynamic type is a bounded generic argument
    /// - In contravariant position, it's replaced with `Never`
    /// - In invariant position, we replace the object with a special form recording that it's the top
    ///   or bottom materialization.
    ///
    /// This is implemented as a type mapping. Some specific objects have `materialize()` or
    /// `materialize_impl()` methods. The rule of thumb is:
    ///
    /// - `materialize()` calls `apply_type_mapping()` (or `apply_type_mapping_impl()`)
    /// - `materialize_impl()` gets called from `apply_type_mapping()` or from another
    ///   `materialize_impl()`
    fn materialize(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        materialization_kind: MaterializationKind,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Type<'db> {
        self.apply_type_mapping_impl(
            db,
            env,
            &TypeMapping::Materialize(materialization_kind),
            TypeContext::default(),
            visitor,
        )
    }

    pub fn has_dynamic(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        any_over_type(db, env, self, false, |ty| ty.is_dynamic())
    }

    /// Returns the specialized Python property represented by this type.
    pub const fn as_property_instance(self) -> Option<PropertyInstanceType<'db>> {
        match self {
            Type::PropertyInstance(property) => Some(property),
            _ => None,
        }
    }

    pub const fn as_class_literal(self) -> Option<ClassLiteral<'db>> {
        match self {
            Type::ClassLiteral(class_type) => Some(class_type),
            _ => None,
        }
    }

    const fn as_type_alias(self) -> Option<TypeAliasType<'db>> {
        match self {
            Type::KnownInstance(KnownInstanceType::TypeAliasType(type_alias)) => Some(type_alias),
            _ => None,
        }
    }

    /// Resolve aliases and recursive binders at the outermost level.
    #[inline]
    fn resolve_type_alias(self, db: &'db dyn Db) -> Type<'db> {
        match self {
            Type::TypeAlias(_) | Type::Recursive(_) | Type::RecursiveVar(_) => {
                self.resolve_type_alias_chain(db)
            }
            _ => self,
        }
    }

    fn resolve_type_alias_chain(self, db: &'db dyn Db) -> Type<'db> {
        let mut ty = self;
        let mut seen = SmallVec::<[Type<'db>; 4]>::new();
        loop {
            if seen.contains(&ty) {
                return ty;
            }
            match ty {
                Type::TypeAlias(alias) => {
                    seen.push(ty);
                    ty = alias.value_type(db);
                }
                Type::Recursive(recursive) => {
                    seen.push(ty);
                    ty = recursive.unfold(db, &recursive.environment(db)).into_type();
                }
                Type::RecursiveVar(_) => {
                    unreachable!("semantic operation on an unbound recursive variable")
                }
                _ => return ty,
            }
        }
    }

    /// Resolve outermost aliases and expand aliases that expose top-level union elements.
    ///
    /// Aliases nested inside non-union types remain unexpanded.
    fn expand_top_level_aliases(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        match self.resolve_type_alias(db) {
            Type::Union(union) if union.has_aliases(db) => union.expand_aliases(db, env),
            ty => ty,
        }
    }

    /// Selects the constructor used for a type variable's upper bound.
    ///
    /// The meta-type of `object` simplifies to permissive bare `type`, so retain the exact class
    /// object instead. Resolve aliases first so an alias of `object` cannot bypass that behavior.
    fn constructor_for_typevar_bound(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        let bound = self.resolve_type_alias(db);
        if bound.is_object() {
            KnownClass::Object.to_class_literal(db, env)
        } else {
            bound.to_meta_type(db, env)
        }
    }

    /// Returns `Some(UnionType)` if this type behaves like a union. Apart from explicit unions,
    /// this returns `Some` for `TypeAlias`es of unions and `NewType`s of `float` and `complex`.
    fn as_union_like(self, db: &'db dyn Db) -> Option<UnionType<'db>> {
        match self.resolve_type_alias(db) {
            Type::Union(union) => Some(union),
            Type::NewTypeInstance(newtype) => newtype.concrete_base_type(db).as_union_like(db),
            _ => None,
        }
    }

    const fn as_dynamic(self) -> Option<DynamicType<'db>> {
        match self {
            Type::Dynamic(dynamic_type) => Some(dynamic_type),
            _ => None,
        }
    }

    const fn as_callable(self) -> Option<CallableType<'db>> {
        match self {
            Type::Callable(callable_type) => Some(callable_type),
            _ => None,
        }
    }

    fn as_paramspec_value(self, db: &'db dyn Db) -> Option<ParamSpecValue<'db>> {
        match self {
            Self::Callable(callable) if callable.kind(db) == CallableTypeKind::ParamSpecValue => {
                Some(ParamSpecValue::Callable(callable))
            }
            Self::TypeVar(typevar) if typevar.domain(db) == TypeVarDomain::ParameterSignature => {
                Some(ParamSpecValue::ParamSpec(typevar))
            }
            Self::Intersection(intersection)
                if intersection.negative(db).is_empty()
                    && intersection
                        .positive(db)
                        .iter()
                        .all(|element| element.as_paramspec_value(db).is_some()) =>
            {
                Some(ParamSpecValue::Intersection(intersection))
            }
            _ => None,
        }
    }

    const fn expect_dynamic(self) -> DynamicType<'db> {
        self.as_dynamic().expect("Expected a Type::Dynamic variant")
    }

    const fn as_protocol_instance(self) -> Option<ProtocolInstanceType<'db>> {
        match self {
            Type::ProtocolInstance(instance) => Some(instance),
            _ => None,
        }
    }

    /// basedpython: the protocol's data members, as `(name, instance-access type)` pairs —
    /// the keyword parameters `(**P) -> R` unpacks to. Methods are excluded: they describe
    /// how the value behaves, not a keyword a caller can pass.
    fn protocol_data_members(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Vec<(Name, Type<'db>)>> {
        let protocol = self.as_protocol_instance()?;
        Some(
            protocol
                .interface(db)
                .base()
                .non_method_members(db)
                .into_iter()
                .filter_map(|member| match member.reified_member_shape(db, env)? {
                    ReifiedMember::Attribute { read, write } => {
                        Some((Name::new(member.name()), read.or(write)?))
                    }
                    ReifiedMember::Method { .. } => None,
                })
                .collect(),
        )
    }

    /// basedpython: how a bare `**X` in a callable arrow's parameter list expands.
    ///
    /// The type checker and the transpiler must agree on this, or a `.by` file means one
    /// thing to `by check` and another to whatever reads its lowered `.py` — so both go
    /// through this one classifier.
    pub fn unpacked_kwargs(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<UnpackedKwargs<'db>> {
        let is_pack = match self {
            Type::TypeVar(typevar) => typevar.is_parameter_pack(db),
            Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) => {
                typevar.is_parameter_pack(db)
            }
            _ => false,
        };
        if is_pack {
            return Some(UnpackedKwargs::ParameterPack);
        }
        let resolved = self.resolve_type_alias(db);
        if resolved.as_typed_dict().is_some() {
            return Some(UnpackedKwargs::TypedDict);
        }
        resolved
            .protocol_data_members(db, env)
            .map(UnpackedKwargs::Protocol)
    }

    #[cfg(test)]
    #[track_caller]
    const fn expect_class_literal(self) -> ClassLiteral<'db> {
        self.as_class_literal()
            .expect("Expected a Type::ClassLiteral variant")
    }

    pub const fn is_subclass_of(&self) -> bool {
        matches!(self, Type::SubclassOf(..))
    }

    pub const fn is_class_literal(&self) -> bool {
        matches!(self, Type::ClassLiteral(..))
    }

    /// whether `X[…]` where `X` evaluates to this type treats the slice as
    /// type arguments rather than a runtime subscript key. a value the checker could not
    /// resolve counts as one, since what it reads there are type expressions if anything
    pub fn is_subscript_type_context(self, db: &'db dyn Db) -> bool {
        self.is_dynamic() || subscript::specializes_on_subscript(db, self)
    }

    /// whether this type represents a module or type-level object whose
    /// attributes are likely to be types (used for `base.attr[…]` context detection)
    pub const fn is_module_or_type(self) -> bool {
        matches!(
            self,
            Type::ModuleLiteral(_)
                | Type::ClassLiteral(_)
                | Type::GenericAlias(_)
                | Type::SpecialForm(_)
                | Type::KnownInstance(_)
                | Type::SubclassOf(_)
        )
    }

    const fn as_literal_value(self) -> Option<LiteralValueType<'db>> {
        match self {
            Type::LiteralValue(literal) => Some(literal),
            _ => None,
        }
    }

    pub(crate) fn as_literal_value_kind(self) -> Option<LiteralValueTypeKind<'db>> {
        match self {
            Type::LiteralValue(literal) => Some(literal.kind()),
            _ => None,
        }
    }

    const fn is_typed_dict(&self) -> bool {
        matches!(self, Type::TypedDict(..))
    }

    const fn as_typed_dict(self) -> Option<TypedDictType<'db>> {
        match self {
            Type::TypedDict(typed_dict) => Some(typed_dict),
            _ => None,
        }
    }

    /// Turn a class literal (`Type::ClassLiteral` or `Type::GenericAlias`) into a `ClassType`.
    /// Since a `ClassType` must be specialized, apply the default specialization to any
    /// unspecialized generic class literal.
    pub(crate) fn to_class_type(self, db: &'db dyn Db) -> Option<ClassType<'db>> {
        match self {
            Type::ClassLiteral(class_literal) => Some(class_literal.default_specialization(db)),
            Type::GenericAlias(alias) => Some(ClassType::Generic(alias)),
            _ => None,
        }
    }

    const fn is_property_instance(&self) -> bool {
        matches!(self, Type::PropertyInstance(..))
    }

    pub(crate) fn module_literal(
        db: &'db dyn Db,
        importing_file: ProgramFile<'db>,
        submodule: Module<'db>,
    ) -> Self {
        Self::ModuleLiteral(ModuleLiteralType::new(
            db,
            submodule,
            submodule.kind(db).is_package().then_some(importing_file),
        ))
    }

    const fn is_union(self) -> bool {
        matches!(self, Type::Union(_))
    }

    /// basedpython: whether this is a symbolic type whose value is only known once its type
    /// parameters are, so reducing it before a comparison would lose what it names
    const fn is_deferred(self) -> bool {
        matches!(self, Type::Deferred(_))
    }

    pub const fn as_union(self) -> Option<UnionType<'db>> {
        match self {
            Type::Union(union_type) => Some(union_type),
            _ => None,
        }
    }

    #[cfg(test)]
    #[track_caller]
    const fn expect_union(self) -> UnionType<'db> {
        self.as_union().expect("Expected a Type::Union variant")
    }

    const fn is_intersection(self) -> bool {
        matches!(self, Type::Intersection(_))
    }

    /// Returns whether this is a "real" intersection type. (Negated types are represented by an
    /// intersection containing a single negative branch, which this method does _not_ consider a
    /// "real" intersection.)
    fn is_nontrivial_intersection(self, db: &'db dyn Db) -> bool {
        match self {
            Type::Intersection(intersection) => !intersection.is_simple_negation(db),
            _ => false,
        }
    }

    pub const fn as_function_literal(self) -> Option<FunctionType<'db>> {
        match self {
            Type::FunctionLiteral(function_type) => Some(function_type),
            _ => None,
        }
    }

    #[cfg(test)]
    #[track_caller]
    fn expect_function_literal(self) -> FunctionType<'db> {
        self.as_function_literal()
            .expect("Expected a Type::FunctionLiteral variant")
    }

    pub(crate) const fn is_function_literal(&self) -> bool {
        matches!(self, Type::FunctionLiteral(..))
    }

    fn as_string_literal(self) -> Option<StringLiteralType<'db>> {
        match self {
            Type::LiteralValue(literal) => literal.as_string(),
            _ => None,
        }
    }

    /// Return the string literal after resolving outermost type aliases.
    fn resolve_string_literal(self, db: &'db dyn Db) -> Option<StringLiteralType<'db>> {
        self.resolve_type_alias(db).as_string_literal()
    }

    fn is_int_literal(&self) -> bool {
        self.as_literal_value()
            .is_some_and(LiteralValueType::is_int)
    }

    fn as_int_literal(self) -> Option<i64> {
        match self {
            Type::LiteralValue(literal) => literal.as_int(),
            _ => None,
        }
    }

    fn as_int_like_literal(self) -> Option<i64> {
        match self.as_literal_value_kind() {
            Some(LiteralValueTypeKind::Int(value)) => Some(value.as_i64()),
            Some(LiteralValueTypeKind::Bool(value)) => Some(i64::from(value)),
            _ => None,
        }
    }

    const fn as_bool_literal(self) -> Option<bool> {
        match self {
            Type::LiteralValue(literal) => literal.as_bool(),
            _ => None,
        }
    }

    const fn is_bool_literal(&self) -> bool {
        self.as_bool_literal().is_some()
    }

    /// Whether this type is a concrete built-in literal or `bool`, whose only values
    /// are `Literal[True]` and `Literal[False]`. This does not expand aliases.
    fn is_builtin_literal_or_bool(self, db: &'db dyn Db) -> bool {
        match self {
            Type::LiteralValue(literal) => literal.is_concrete_builtin(),
            _ => self.is_bool(db),
        }
    }

    pub(crate) const fn as_enum_literal(self) -> Option<EnumLiteralType<'db>> {
        match self {
            Type::LiteralValue(literal) => literal.as_enum(),
            _ => None,
        }
    }

    const fn is_enum_literal(&self) -> bool {
        self.as_enum_literal().is_some()
    }

    #[cfg(test)]
    #[track_caller]
    fn expect_enum_literal(self) -> EnumLiteralType<'db> {
        match self.as_literal_value_kind() {
            Some(LiteralValueTypeKind::Enum(e)) => e,
            _ => panic!("Expected a `LiteralValueTypeKind::Enum` variant"),
        }
    }

    fn is_string_literal(&self) -> bool {
        self.as_literal_value()
            .is_some_and(literal::LiteralValueType::is_string)
    }

    /// Detects types which are valid to appear inside a `Literal[…]` type annotation.
    fn is_literal_or_union_of_literals(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        match self {
            Type::Union(union) => union
                .elements(db)
                .iter()
                .all(|ty| ty.is_literal_or_union_of_literals(db, env)),
            Type::LiteralValue(literal) => literal.kind().holds_one_value(),
            Type::NominalInstance(_) => {
                self.is_none(db) || self.is_bool(db) || self.is_enum(db, env)
            }
            _ => false,
        }
    }

    /// Create a promotable string literal.
    pub(crate) fn string_literal<T>(db: &'db dyn Db, string: T) -> Self
    where
        T: salsa::Lookup<CompactString> + std::hash::Hash,
        CompactString: salsa::HashEqLike<T>,
    {
        Self::LiteralValue(LiteralValueType::promotable(StringLiteralType::new(
            db, string,
        )))
    }

    /// Create a promotable enum literal.
    pub(crate) fn enum_literal(value: EnumLiteralType<'db>) -> Self {
        Self::LiteralValue(LiteralValueType::promotable(value))
    }

    /// Create a promotable integer literal.
    pub(crate) fn int_literal(int: i64) -> Self {
        Self::LiteralValue(LiteralValueType::promotable(int))
    }

    /// basedpython: create a promotable float literal
    pub(crate) fn float_literal(value: f64) -> Self {
        Self::LiteralValue(LiteralValueType::promotable(
            literal::FloatLiteralType::from_f64(value),
        ))
    }

    /// basedpython: create an unpromotable float literal, used for explicit
    /// `float.inf` / `float.nan` annotations that must not widen to `float`
    fn unpromotable_float_literal(value: f64) -> Self {
        Self::LiteralValue(LiteralValueType::unpromotable(
            literal::FloatLiteralType::from_f64(value),
        ))
    }

    /// basedpython: create a promotable complex literal
    fn complex_literal(db: &'db dyn Db, re: f64, im: f64) -> Self {
        Self::LiteralValue(LiteralValueType::promotable(
            literal::ComplexLiteralType::from_parts(db, re, im),
        ))
    }

    /// Create a promotable single-character string literal.
    fn single_char_string_literal(db: &'db dyn Db, c: char) -> Self {
        Self::LiteralValue(LiteralValueType::promotable(StringLiteralType::new(
            db,
            c.to_compact_string(),
        )))
    }

    /// Create a promotable bytes literal.
    pub(crate) fn bytes_literal(db: &'db dyn Db, bytes: &[u8]) -> Self {
        Self::LiteralValue(LiteralValueType::promotable(BytesLiteralType::new(
            db, bytes,
        )))
    }

    /// Create a promotable boolean literal.
    pub fn bool_literal(value: bool) -> Self {
        Self::LiteralValue(LiteralValueType::promotable(value))
    }

    /// Create a `LiteralString`.
    fn literal_string() -> Self {
        Self::LiteralValue(LiteralValueType::unpromotable(
            LiteralValueTypeKind::LiteralString,
        ))
    }

    fn typed_dict(defining_class: impl Into<ClassType<'db>>) -> Self {
        Self::TypedDict(TypedDictType::new(defining_class.into()))
    }

    #[must_use]
    fn negate(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        // Avoid invoking the `IntersectionBuilder` for negations that are trivial.
        //
        // We verify that this always produces the same result as
        // `IntersectionBuilder::new(db, env).add_negative(*self).build()` via the
        // property test `all_negated_types_identical_to_intersection_with_single_negated_element`
        match self {
            Type::Overlapping(overlapping) => overlapping.value_type(db, env).negate(db, env),
            Type::Restricted(restricted) => restricted.value_type(db).negate(db, env),
            Type::Deferred(deferred) => deferred.reduced(db, env).negate(db, env),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::Never => Type::object(),

            Type::Dynamic(_) => *self,

            Type::Divergent(_) => (*self)
                .negated_divergent()
                .expect("matched `Type::Divergent` above"),

            Type::NominalInstance(instance) if instance.is_object() => Type::Never,

            Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::KnownBoundMethod(_)
            | Type::KnownInstance(_)
            | Type::SpecialForm(_)
            | Type::BoundSuper(_)
            | Type::FunctionLiteral(_)
            | Type::TypeIs(_)
            | Type::TypeGuard(_)
            | Type::TypeForm(_)
            | Type::TypeVar(_)
            | Type::TypedDict(_)
            | Type::NewTypeInstance(_)
            | Type::NominalInstance(_)
            | Type::ProtocolInstance(_)
            | Type::ModuleLiteral(_)
            | Type::ClassLiteral(_)
            | Type::GenericAlias(_)
            | Type::SubclassOf(_)
            | Type::PropertyInstance(_)
            | Type::SlotDescriptor(_)
            | Type::LiteralValue(_)
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::Callable(_)
            | Type::WrapperDescriptor(_)
            | Type::BoundMethod(_) => Type::Intersection(IntersectionType::new(
                db,
                IntersectionElements::default(),
                IntersectionElements::from_iter([*self]),
            )),

            Type::TypeAlias(_)
            | Type::Recursive(_)
            | Type::Union(_)
            | Type::Intersection(_)
            | Type::EnumComplement(_)
            | Type::UnsafeUnion(_) => IntersectionBuilder::new(db, env)
                .add_negative(*self)
                .build(),
        }
    }

    #[must_use]
    fn negate_if(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>, yes: bool) -> Type<'db> {
        if yes { self.negate(db, env) } else { *self }
    }

    /// Return `true` if it is possible to spell an equivalent type to this one
    /// in user annotations without nonstandard extensions to the type system
    fn is_spellable(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        match self {
            Type::Overlapping(overlapping) => overlapping.value_type(db, env).is_spellable(db, env),
            Type::Restricted(restricted) => restricted.value_type(db).is_spellable(db, env),
            Type::Deferred(deferred) => deferred.reduced(db, env).is_spellable(db, env),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::LiteralValue(_)
            | Type::Never
            | Type::NewTypeInstance(_)
            | Type::NominalInstance(_) => true,
            // `TypedDict` and `Protocol` can be synthesized,
            // but it's always possible to create an equivalent type using a class definition.
            Type::TypedDict(_) | Type::ProtocolInstance(_) => true,
            // Not all `Callable` types are spellable using the `Callable` type form,
            // but they are all spellable using callback protocols.
            Type::Callable(_) => true,
            // `Unknown` and `@Todo` are nonstandard extensions,
            // but they are both exactly equivalent to `Any`
            Type::Dynamic(_) => true,
            Type::TypeVar(_) | Type::SubclassOf(_) => true,
            // `Recursive` currently only represents legacy type aliases with declared names.
            // Revisit this and `is_hintable` when general recursive type inference can produce
            // types without a declared alias.
            Type::TypeAlias(_) | Type::Recursive(_) => true,
            Type::TypeForm(typeform) => typeform.type_argument(db).is_spellable(db, env),
            Type::Intersection(_) | Type::UnsafeUnion(_) => false,
            Type::EnumComplement(complement) => complement.is_spellable(db),
            Type::Divergent(_)
            | Type::SpecialForm(_)
            | Type::BoundSuper(_)
            | Type::BoundMethod(_)
            | Type::KnownBoundMethod(_)
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::TypeIs(_)
            | Type::TypeGuard(_)
            | Type::PropertyInstance(_)
            | Type::SlotDescriptor(_)
            | Type::FunctionLiteral(_)
            | Type::ModuleLiteral(_)
            | Type::WrapperDescriptor(_)
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::ClassLiteral(_)
            | Type::GenericAlias(_)
            | Type::KnownInstance(_) => false,
            Type::Union(union) => union.elements(db).iter().all(|ty| ty.is_spellable(db, env)),
        }
    }

    /// Return `true` if `self` is a type that is suitable for displaying
    /// in a "Did you mean...?" hint message in diagnostics
    fn is_hintable(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        match self {
            Type::Overlapping(overlapping) => overlapping.value_type(db, env).is_hintable(db, env),
            Type::Restricted(restricted) => restricted.value_type(db).is_hintable(db, env),
            Type::Deferred(deferred) => deferred.reduced(db, env).is_hintable(db, env),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::NominalInstance(_)
            | Type::NewTypeInstance(_)
            | Type::LiteralValue(_)
            | Type::TypeAlias(_)
            | Type::Recursive(_) => true,

            Type::Intersection(_)
            | Type::UnsafeUnion(_)
            | Type::EnumComplement(_)
            | Type::Divergent(_)
            | Type::SpecialForm(_)
            | Type::BoundSuper(_)
            | Type::BoundMethod(_)
            | Type::KnownBoundMethod(_)
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::TypeIs(_)
            | Type::TypeGuard(_)
            | Type::TypeForm(_)
            | Type::PropertyInstance(_)
            | Type::SlotDescriptor(_)
            | Type::FunctionLiteral(_)
            | Type::ModuleLiteral(_)
            | Type::WrapperDescriptor(_)
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::ClassLiteral(_)
            | Type::GenericAlias(_)
            | Type::KnownInstance(_) => false,

            // `Never` is spellable and could result from an explicit type annotation,
            // but also could just be the result of us inferring an unreachable region.
            // Best to avoid showing it in hints.
            Type::Never => false,

            // All `Callable` types are spellable in some way,
            // but they're generally not spellable with the syntax we use by default
            // in our type display
            Type::Callable(_) => false,

            Type::SubclassOf(subclass_of) => match subclass_of.subclass_of() {
                SubclassOfInner::Class(_) => true,
                SubclassOfInner::Protocol(_) => true,
                SubclassOfInner::Dynamic(dynamic) => Type::Dynamic(dynamic).is_hintable(db, env),
                SubclassOfInner::TypeVar(tvar) => Type::TypeVar(tvar).is_hintable(db, env),
            },

            Type::TypeVar(tvar) => tvar.typevar(db).definition(db).is_some(),

            Type::Union(union) => union.elements(db).iter().all(|ty| ty.is_hintable(db, env)),

            Type::TypedDict(td) => td.defining_class().is_some(),

            Type::ProtocolInstance(protocol) => protocol.class_origin(db).is_some(),

            Type::Dynamic(dynamic) => match dynamic {
                DynamicType::Any => true,
                DynamicType::Unknown
                | DynamicType::Widened(_)
                | DynamicType::UnknownGeneric(_)
                | DynamicType::UnspecializedTypeVar
                | DynamicType::PendingTypeVar
                | DynamicType::UnknownLambdaParameter
                | DynamicType::OpenElement
                | DynamicType::Todo(_)
                | DynamicType::InvalidConcatenateUnknown
                | DynamicType::AmbiguousOverload => false,
            },
        }
    }

    /// If the type is a union (or a type alias that resolves to a union), filters union elements
    /// based on the provided predicate.
    ///
    /// Aliases among the elements are expanded first. An element may itself be an alias for a
    /// union, which is otherwise left unexpanded so diagnostics can name it, but filtering is a
    /// set operation and has to see the members rather than the name.
    ///
    /// Otherwise, returns the type unchanged.
    fn filter_union(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        mut f: impl FnMut(&Type<'db>) -> bool,
    ) -> Type<'db> {
        let Type::Union(union) = self.resolve_type_alias(db) else {
            return self;
        };
        let union = if union.has_aliases(db) {
            match union.expand_aliases(db, env) {
                Type::Union(expanded) => expanded,
                // Expanding collapsed the union to a single type, leaving nothing to filter
                // between, so apply the predicate to it directly.
                expanded => return if f(&expanded) { expanded } else { Type::Never },
            }
        } else {
            union
        };
        union.filter(db, f)
    }

    /// If the type is a union, removes union elements that are disjoint from `target`.
    ///
    /// Returns [`DiscardDisjointUnionElementsResult::AllDisjoint`] if every union element is removed.
    /// Non-union inputs, including `Never`, are returned unchanged as
    /// [`DiscardDisjointUnionElementsResult::Retained`].
    #[expect(clippy::unnecessary_wraps, reason = "Salsa returns None during cycles")]
    fn discard_disjoint_union_elements(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        target: Type<'db>,
        inferable: TypeVarSet<'db>,
    ) -> DiscardDisjointUnionElementsResult<'db> {
        #[salsa::tracked(returns(copy), cycle_result=|_, _, _, _, _, _| None, heap_size=ruff_memory_usage::heap_size)]
        fn cached_filter<'db>(
            db: &'db dyn Db,
            program: Program<'db>,
            union: UnionType<'db>,
            target: Type<'db>,
            inferable: TypeVarSet<'db>,
        ) -> Option<Type<'db>> {
            let env = ProgramEnvironment::from_program(program);
            Some(filter(db, &env, union, target, inferable))
        }

        fn filter<'db>(
            db: &'db dyn Db,
            env: &ProgramEnvironment<'db>,
            union: UnionType<'db>,
            target: Type<'db>,
            inferable: TypeVarSet<'db>,
        ) -> Type<'db> {
            let builder = ConstraintSetBuilder::new();
            let constraints = builder.unlimited();
            Type::Union(union).filter_union(db, env, |elem| {
                !elem
                    .when_disjoint_from(db, env, target, constraints, inferable)
                    .is_always_satisfied(db, env, inferable)
            })
        }

        let Type::Union(union) = self.resolve_type_alias(db) else {
            return DiscardDisjointUnionElementsResult::Retained(self);
        };

        // Recompute against the current provisional types while resolving a cycle.
        let filtered = cached_filter(db, env.program(db), union, target, inferable)
            .unwrap_or_else(|| filter(db, env, union, target, inferable));
        if filtered.is_never() {
            DiscardDisjointUnionElementsResult::AllDisjoint
        } else {
            DiscardDisjointUnionElementsResult::Retained(filtered)
        }
    }

    /// basedpython: the type a type expression written where a value is expected denotes. such
    /// an expression, as `cast`'s first argument is, is inferred as the form of the type
    #[must_use]
    pub fn through_type_form(self, db: &'db dyn Db) -> Type<'db> {
        match self {
            Type::TypeForm(form) => form.type_argument(db),
            other => other,
        }
    }

    /// basedpython: whether this is a `type def` — a type function, applied with
    /// `[]` in a type expression and evaluated by executing its body
    pub fn is_type_fn(self, db: &'db dyn Db) -> bool {
        matches!(self, Type::FunctionLiteral(function)
            if function.has_known_decorator(db, crate::types::function::FunctionDecorators::TYPE_FN))
    }

    /// basedpython: whether this is an *attribute type* — the member lookup `T.a` on a
    /// type parameter, kept symbolic until the parameter is substituted. Python has no
    /// way to spell the dependency, so the transpiler folds these to their reduced form.
    pub fn is_attribute_type(self, db: &'db dyn Db) -> bool {
        matches!(self, Type::Deferred(deferred) if deferred.is_attribute(db))
    }

    /// basedpython: whether this is `LiteralString` — the one literal type the stdlib
    /// can spell, and therefore the one use-site `literal T` the transpiler can lower
    /// to real Python rather than erase. `literal str` reduces to it on construction,
    /// so this answers for both spellings.
    pub fn is_literal_string(self) -> bool {
        self == Type::literal_string()
    }

    /// basedpython: the type parameters that a bare generic of this type leaves without an
    /// argument, in order. the ones with a default are not among them, and come last
    pub fn open_type_parameters(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Vec<OpenTypeParameter>> {
        if matches!(self, Type::Callable(_)) {
            return Some(vec![
                OpenTypeParameter::Parameters,
                OpenTypeParameter::Single,
            ]);
        }
        let (class, specialization) = self.class_specialization(db, env)?;
        if class.is_tuple(db) {
            return Some(vec![OpenTypeParameter::Run]);
        }
        Some(
            specialization
                .generic_context(db)
                .variables(db)
                .take_while(|typevar| typevar.default_type(db).is_none())
                .map(|typevar| {
                    if typevar.is_typevartuple(db) {
                        OpenTypeParameter::Run
                    } else if typevar.is_paramspec(db) || typevar.is_keyword_variadic(db) {
                        OpenTypeParameter::Parameters
                    } else {
                        OpenTypeParameter::Single
                    }
                })
                .collect(),
        )
    }

    /// basedpython: whether this is an argument that `_` leaves out and nothing has given yet
    pub fn is_type_hole(self, db: &'db dyn Db) -> bool {
        matches!(self, Type::TypeVar(typevar) if typevar.is_hole(db))
    }

    /// Returns the fallback instance type that a literal is an instance of, or `None` if the type
    /// is not a literal.
    fn literal_fallback_instance(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        // There are other literal types that could conceivable be included here: class literals
        // falling back to `type[X]`, for instance. For now, there is not much rigorous thought put
        // into what's included vs not; this is just an empirical choice that makes our ecosystem
        // report look better until we have proper bidirectional type inference.
        match self {
            Type::ModuleLiteral(_) => Some(KnownClass::ModuleType.to_instance(db, env)),
            Type::FunctionLiteral(function) => {
                Some(function.runtime_class(db).to_instance(db, env))
            }
            Type::LiteralValue(literal) => Some(literal.fallback_instance(db, env)),
            _ => None,
        }
    }

    /// Promote (possibly nested) literals to types that these literals are instances of, with
    /// `float` and `complex` widened as they are in `file`, the module doing the widening,
    /// wherever the type came from
    #[must_use]
    pub fn promote_numbers_in(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ruff_db::files::File,
    ) -> Type<'db> {
        self.promote_numbers(db, env, NumericPromotion::of_file(db, file))
    }

    /// Promote (possibly nested) literals to types that these literals are instances of, with
    /// `float` and `complex` widened under `numeric`.
    ///
    /// Note that this function tries to promote literals to a more user-friendly form than their
    /// fallback instance type. For example, `def _() -> int` is promoted to `Callable[[], int]`,
    /// as opposed to `FunctionType`.
    #[must_use]
    fn promote_numbers(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        numeric: NumericPromotion,
    ) -> Type<'db> {
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::Promote(
                PromotionMode::On,
                PromotionKind::regular(numeric, FunctionPromotion::ToCallable),
            ),
            TypeContext::default(),
        )
    }

    /// As [`Type::promote_numbers`], but honouring the model of the file the type came from.
    ///
    /// An *inferred* type is widened through the same promotion that applies the numeric
    /// special case, so a module that opted out of the special case in its annotations would
    /// otherwise get it back through inference — `self.x = x` with `x: float` would declare
    /// the attribute `int | float` however strict the parameter was.
    ///
    /// A `.by` file has that numeric model by definition rather than by configuration, so it
    /// takes the strict path whatever `strict-float` says. It also keeps a function's own type
    /// ([`FunctionPromotion::Keep`]), which is a property of the language rather than of its
    /// numbers, so `strict-float` has no say in it.
    #[must_use]
    fn promote_in(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ruff_db::files::File,
    ) -> Type<'db> {
        self.promote_with_literals_in(db, env, file, LiteralPromotion::Widen)
    }

    /// [`Self::promote_in`], except that a literal value stays as it is, wherever in the type
    /// it is. the exactness of a constructor call (`final A[int]`) still drops, since that
    /// says nothing about the type's arguments
    fn promote_keeping_literals_in(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ruff_db::files::File,
    ) -> Type<'db> {
        match self.promote_with_literals_in(db, env, file, LiteralPromotion::Keep) {
            Type::Restricted(restricted) if restricted.modifier(db) == TypeModifier::Final => {
                restricted.type_argument(db)
            }
            promoted => promoted,
        }
    }

    fn promote_with_literals_in(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ruff_db::files::File,
        literals: LiteralPromotion,
    ) -> Type<'db> {
        let numeric = NumericPromotion::of_file(db, file);
        let functions = if file.source_type(db).is_basedpython() {
            FunctionPromotion::Keep
        } else {
            FunctionPromotion::ToCallable
        };
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::Promote(
                PromotionMode::On,
                PromotionKind::Regular {
                    literals,
                    numeric,
                    functions,
                },
            ),
            TypeContext::default(),
        )
    }

    /// Finalizes the element type of a mutable collection after combining its element evidence.
    /// Literal types supplied by explicit annotations remain unpromotable. Without contextual
    /// constraints, singleton types also widen: `[None]` permits later mutation, as does the list
    /// created by `*rest, = (None,)`.
    /// Evidence from later collection uses also passes through this helper, since those types
    /// have not necessarily undergone the promotion applied to literal elements during inference.
    ///
    /// basedpython: promotion of an *inferred* element widens through the same numeric special
    /// case as an annotation would, so a module that opted out of it has to opt out here too.
    fn promote_collection_element_type_in(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ruff_db::files::File,
        allow_tuple_size_promotion: bool,
        unconstrained: bool,
    ) -> Type<'db> {
        let ty = if unconstrained {
            self.promote_in(db, env, file)
        } else {
            self
        };
        let ty = if allow_tuple_size_promotion {
            ty.promote_tuple_size_in_union(db, env)
        } else {
            ty
        };
        if unconstrained {
            ty.promote_singletons_recursively(db, env)
        } else {
            ty
        }
    }

    /// Promote a top-level singleton type (like `None`, `EllipsisType`) to `T | Unknown`.
    pub(crate) fn promote_singletons(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        self.promote_singletons_impl(db, env)
    }

    /// Promote class literals to the class objects represented by `type[...]`.
    ///
    /// This is intentionally separate from regular promotion. Applying it during collection
    /// inference would lose useful precision for local and module-level collections of class
    /// objects.
    #[must_use]
    pub fn promote_class_literals(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::Promote(PromotionMode::On, PromotionKind::ClassLiteralsOnly),
            TypeContext::default(),
        )
    }

    /// Recursively promote singleton types (like `None`, `EllipsisType`) to
    /// `T | Unknown` within nominal type parameters, without recursing into unions.
    /// Used for collection literal inference so that `[None]` is inferred as
    /// `list[None | Unknown]` rather than `list[None]`.
    fn promote_singletons_recursively(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::Promote(PromotionMode::On, PromotionKind::SingletonsOnly),
            TypeContext::default(),
        )
    }

    /// Like [`Type::promote_numbers`], but does not recurse into nested types.
    fn promote_impl(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Type::LiteralValue(literal) if literal.is_promotable() => {
                literal.fallback_instance(db, env)
            }
            Type::FunctionLiteral(literal) => Type::Callable(literal.into_callable_type(db)),
            _ => self,
        }
    }

    /// Like [`Type::promote_impl`], but leaves a literal value as it is.
    fn promote_impl_keeping_literals(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        match self {
            Type::LiteralValue(_) => self,
            _ => self.promote_impl(db, env),
        }
    }

    /// Like [`Type::promote_singletons_recursively`], but does not recurse into nested types.
    fn promote_singletons_impl(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Type::NominalInstance(instance) if instance.is_singleton(db) => {
                UnionType::from_two_elements(db, env, self, Type::unknown())
            }
            _ => self,
        }
    }

    /// Performs nest reduction for recursive types (types that contain `Divergent` types).
    /// For example, consider the following implicit attribute inference:
    /// ```python
    /// class C:
    ///     def f(self, other: "C"):
    ///         self.x = (other.x, 1)
    ///
    /// reveal_type(C().x) # revealed: Unknown | tuple[Divergent, Literal[1]]
    /// ```
    ///
    /// A query that performs implicit attribute type inference enters a cycle because the attribute is recursively defined, and the cycle initial value is set to `Divergent`.
    /// In the next (1st) cycle it is inferred to be `tuple[Divergent, Literal[1]]`, and in the 2nd cycle it becomes `tuple[tuple[Divergent, Literal[1]], Literal[1]]`.
    /// If this continues, the query will not converge, so this method is called in the cycle recovery function.
    /// Then `tuple[tuple[Divergent, Literal[1]], Literal[1]]` is replaced with `tuple[Divergent, Literal[1]]` and the query converges.
    #[must_use]
    pub(crate) fn recursive_type_normalized(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        cycle: &salsa::Cycle,
    ) -> Self {
        self.recursive_type_normalized_impl_with_cycle(db, env, cycle)
    }

    fn recursive_type_normalized_impl_with_cycle(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        cycle: &salsa::Cycle,
    ) -> Self {
        let mut normalized =
            self.pending_narrowing_normalized(db, env, Type::divergent(cycle.id()), &|ty| {
                cycle
                    .head_ids()
                    .any(|id| ty.same_divergent_marker(Type::divergent(id)))
            });
        for id in cycle.head_ids() {
            let mut normalizer = RecursiveTypeNormalizer::new(env, Type::divergent(id));
            let next = normalized
                .normalize_recursive(db, &mut normalizer, false)
                .unwrap_or_else(|| normalizer.marker());
            // If this pass left the type unchanged without reading the marker, the
            // remaining cycle heads would all repeat the same work.
            if !normalizer.marker.was_read() && next == normalized {
                break;
            }
            normalized = next;
        }
        normalized
    }

    /// Discard unresolved narrowing while preserving recursive structure around it. A bare
    /// pending marker carries no recursive identity and must not make a union recursively defined.
    fn pending_narrowing_normalized(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        recursive: Self,
        is_cycle_marker: &impl Fn(Self) -> bool,
    ) -> Self {
        let contains_pending = |ty| {
            any_over_type_including_alias_arguments(db, env, ty, |ty| ty.is_pending_narrowing())
        };
        if !contains_pending(self) {
            return self;
        }
        match self {
            Type::Divergent(_) => self,
            Type::Union(union) => {
                let mut builder = UnionBuilder::new(db, env)
                    .unpack_aliases(false)
                    .cycle_recovery(true)
                    .or_recursively_defined(union.recursively_defined(db));
                for &element in union.elements(db) {
                    // A bare marker for this cycle provides no independent type information
                    // either. Preserve markers from other queries and nested recursive types.
                    if is_cycle_marker(element) {
                        continue;
                    }
                    let element =
                        element.pending_narrowing_normalized(db, env, recursive, is_cycle_marker);
                    if !element.is_pending_narrowing() {
                        builder.add_in_place(element);
                    }
                }
                if builder.is_empty() {
                    Self::pending_narrowing()
                } else {
                    builder.build()
                }
            }
            Type::NominalInstance(_)
            | Type::GenericAlias(_)
            | Type::Callable(_)
            | Type::FunctionLiteral(_)
            | Type::BoundMethod(_) => {
                // Preserve the constructor with this query's recursive marker in its unresolved
                // parts. Dropping `list[PendingNarrowing]` from `int | list[PendingNarrowing]`
                // would leave no marker to stop subsequent iterations from growing nested lists.
                let normalized = self
                    .recursive_type_normalized_impl(db, env, recursive, false)
                    .unwrap_or(recursive);
                // Some stored metadata, such as a callable's generic context, is opaque to
                // recursive normalization. Use a recursive placeholder until that metadata resolves.
                if contains_pending(normalized) {
                    recursive
                } else {
                    normalized
                }
            }
            _ => Self::pending_narrowing(),
        }
    }

    /// Normalizes types including divergent types (recursive types), which is necessary for convergence of fixed-point iteration.
    /// When `nested` is true, propagate `None`. That is, if the type contains a `Divergent` type, the return value of this method is `None` (so we can use the `?` operator).
    /// When `nested` is false, create a type containing `Divergent` types instead of propagating `None` (we should use `unwrap_or(Divergent)`).
    /// This is to preserve the structure of the non-divergent parts of the type instead of completely collapsing the type containing a `Divergent` type into a `Divergent` type.
    /// ```python
    /// tuple[tuple[Divergent, Literal[1]], Literal[1]].recursive_type_normalized(nested: false)
    /// => tuple[
    ///     tuple[Divergent, Literal[1]].recursive_type_normalized_impl(nested: true).unwrap_or(Divergent),
    ///     Literal[1].recursive_type_normalized_impl(nested: true).unwrap_or(Divergent)
    /// ]
    /// => tuple[Divergent, Literal[1]]
    /// ```
    /// Generic nominal types such as `list[T]` and `tuple[T]` should send `nested=true` for `T`. This is necessary for normalization.
    /// Structural types such as union and intersection do not need to send `nested=true` for element types; that is, types that are "flat" from the perspective of recursive types. `T | U` should send `nested` as is for `T`, `U`.
    /// For other types, the decision depends on whether they are interpreted as nominal or structural.
    /// For example, `KnownInstanceType::UnionType` should simply send `nested` as is.
    fn recursive_type_normalized_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        div: Type<'db>,
        nested: bool,
    ) -> Option<Self> {
        self.normalize_recursive(db, &mut RecursiveTypeNormalizer::new(env, div), nested)
    }

    /// Continue normalization under the same cycle marker and function recursion guards.
    fn normalize_recursive(
        self,
        db: &'db dyn Db,
        normalizer: &mut RecursiveTypeNormalizer<'_, 'db>,
        nested: bool,
    ) -> Option<Self> {
        let env = normalizer.env;
        if nested && (normalizer.matches_marker(self) || self.is_pending_narrowing()) {
            return None;
        }
        // Some of these types stay opaque, but pending values in their stored arguments, bounds, or
        // fields still invalidate the enclosing constructor's approximation.
        if nested
            && matches!(
                self,
                Type::TypeAlias(_) | Type::Recursive(_) | Type::TypedDict(_) | Type::TypeVar(_)
            )
            && any_over_type_including_alias_arguments(db, env, self, |ty| {
                ty.is_pending_narrowing()
            })
        {
            return None;
        }
        match self {
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::Union(union) if nested => {
                if let Some(result) = normalizer.nested_unions.get(&union) {
                    return *result;
                }
                let result = union.normalize_recursive(db, normalizer, true);
                normalizer.nested_unions.insert(union, result);
                result
            }
            Type::Union(union) => union.normalize_recursive(db, normalizer, false),
            Type::Intersection(intersection) => intersection
                .normalize_recursive(db, normalizer, nested)
                .map(Type::Intersection),
            // Like unions and intersections, an unsafe union is "flat" from the perspective
            // of recursive types, so `nested` is passed through unchanged.
            Type::UnsafeUnion(unsafe_union) => unsafe_union.try_map_elements(db, env, |element| {
                element.normalize_recursive(db, normalizer, nested)
            }),
            Type::EnumComplement(complement) => complement
                .to_intersection(db, env)
                .normalize_recursive(db, normalizer, nested),
            Type::Callable(callable) => callable
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::Callable),
            Type::ProtocolInstance(protocol) => protocol
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::ProtocolInstance),
            Type::NominalInstance(instance) => instance
                .normalize_recursive(db, normalizer, nested)
                .map(Type::NominalInstance),
            Type::FunctionLiteral(function) => function
                .normalize_recursive(db, normalizer, nested)
                .map(Type::FunctionLiteral),
            Type::PropertyInstance(property) => property
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::PropertyInstance),
            Type::SlotDescriptor(descriptor) => {
                let marker = normalizer.marker();
                let value_type = descriptor
                    .value_type(db)
                    .recursive_type_normalized_impl(db, env, marker, true);
                // Preserve the outer descriptor so recursive values do not prevent slot lookup
                // from using the receiver's independently inferred instance storage type.
                let value_type = if nested {
                    value_type?
                } else {
                    value_type.unwrap_or(marker)
                };
                Some(Type::SlotDescriptor(SlotDescriptorType::new(
                    db, value_type,
                )))
            }
            Type::KnownBoundMethod(method_kind) => method_kind
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::KnownBoundMethod),
            Type::BoundMethod(method) => method
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::BoundMethod),
            Type::BoundSuper(bound_super) => bound_super
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::BoundSuper),
            Type::GenericAlias(generic) => generic
                .normalize_recursive(db, normalizer, nested)
                .map(Type::GenericAlias),
            Type::Recursive(_) => Some(self),
            Type::ClassLiteral(class) => class
                .normalize_recursive(db, normalizer, nested)
                .map(Type::ClassLiteral),
            Type::SubclassOf(subclass_of) => subclass_of
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::SubclassOf),
            Type::TypeVar(_) => Some(self),
            Type::KnownInstance(known_instance) => known_instance
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::KnownInstance),
            Type::TypeIs(type_is) => recursive_type_normalize_type_guard_like(
                db,
                env,
                type_is,
                normalizer.marker(),
                nested,
            ),
            Type::TypeGuard(type_guard) => recursive_type_normalize_type_guard_like(
                db,
                env,
                type_guard,
                normalizer.marker(),
                nested,
            ),
            Type::TypeForm(typeform) => typeform
                .type_argument(db)
                .recursive_type_normalized_impl(db, env, normalizer.marker(), true)
                .map(|ty| TypeFormType::from_type_expression(db, ty)),
            Type::Overlapping(overlapping) => {
                let marker = normalizer.marker();
                overlapping.try_map(db, env, |ty| {
                    ty.recursive_type_normalized_impl(db, env, marker, true)
                })
            }
            // `final T` and `literal T` narrow which values fit without changing what a value is,
            // so the modifier is not a level of nesting: a top-level `final list[Divergent]`
            // keeps its shape like `list[Divergent]` does, rather than collapsing to the bare
            // marker a union then drops, which made the two alternate between rounds
            Type::Restricted(restricted) => restricted
                .type_argument(db)
                .normalize_recursive(db, normalizer, nested)
                .map(|ty| {
                    RestrictedType::from_type_expression(db, env, restricted.modifier(db), ty)
                }),
            Type::Deferred(deferred) => {
                let mut operands = Vec::with_capacity(deferred.operands(db).len());
                for operand in deferred.operands(db) {
                    operands.push(operand.normalize_recursive(db, normalizer, true)?);
                }
                Some(deferred.re_evaluate(db, env, operands.into_boxed_slice()))
            }
            Type::Divergent(_) => Some(self),
            Type::Dynamic(dynamic) => Some(Type::Dynamic(dynamic.recursive_type_normalized())),
            Type::TypedDict(typed_dict) => typed_dict
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::TypedDict),
            Type::TypeAlias(_) => Some(self),
            Type::NewTypeInstance(newtype) => newtype
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::NewTypeInstance),
            Type::DataclassDecorator(params) => params
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::DataclassDecorator),
            Type::DataclassTransformer(params) => params
                .recursive_type_normalized_impl(db, env, normalizer.marker(), nested)
                .map(Type::DataclassTransformer),
            Type::AlwaysFalsy
            | Type::AlwaysTruthy
            | Type::Never
            | Type::WrapperDescriptor(_)
            | Type::ModuleLiteral(_)
            | Type::SpecialForm(_)
            | Type::LiteralValue(_) => Some(self),
        }
    }

    /// Recursively visit a type and its specializations.
    ///
    /// The provided closure will be called on the type itself and its nested types, along with
    /// their variance with respect to the outermost type. Repeated types with the same variance
    /// may be skipped.
    fn visit_specialization<F>(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>, mut f: F)
    where
        F: FnMut(Type<'db>, TypeVarVariance),
    {
        self.visit_specialization_impl(
            db,
            env,
            TypeVarVariance::Covariant,
            &mut f,
            &SpecializationVisitor::default(),
        );
    }

    fn visit_specialization_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        polarity: TypeVarVariance,
        f: &mut dyn FnMut(Type<'db>, TypeVarVariance),
        visitor: &SpecializationVisitor<'db>,
    ) {
        f(self, polarity);

        visitor.visit(db, (self, polarity), || {
            let Some((_, specialization)) = self.class_specialization(db, env) else {
                match self {
                    Type::Union(union) => {
                        for element in union.elements(db) {
                            element.visit_specialization_impl(db, env, polarity, f, visitor);
                        }
                    }
                    Type::Intersection(intersection) => {
                        for element in intersection.positive(db) {
                            element.visit_specialization_impl(db, env, polarity, f, visitor);
                        }
                        for element in intersection.negative(db) {
                            element.visit_specialization_impl(db, env, polarity.flip(), f, visitor);
                        }
                    }
                    Type::TypeAlias(alias) => alias
                        .value_type(db)
                        .visit_specialization_impl(db, env, polarity, f, visitor),
                    Type::Recursive(recursive) => {
                        if let UnfoldResult::Unfolded(unfolded) = recursive.unfold(db, env) {
                            unfolded.visit_specialization_impl(db, env, polarity, f, visitor);
                        }
                    }
                    Type::Callable(callable) => {
                        for signature in callable.signatures(db) {
                            // a bound limits what the signature can be called with, as a
                            // parameter's type does
                            for typevar in signature
                                .generic_context
                                .into_iter()
                                .flat_map(|context| context.variables(db))
                            {
                                if let Some(TypeVarBoundOrConstraints::UpperBound(bound)) =
                                    typevar.typevar(db).bound_or_constraints(db, env)
                                    && !typevar.typevar(db).is_self(db)
                                {
                                    bound.visit_specialization_impl(
                                        db,
                                        env,
                                        polarity.flip(),
                                        f,
                                        visitor,
                                    );
                                }
                            }
                            for parameter in signature.parameters() {
                                parameter.annotated_type().visit_specialization_impl(
                                    db,
                                    env,
                                    polarity.flip(),
                                    f,
                                    visitor,
                                );
                            }

                            signature
                                .return_ty
                                .visit_specialization_impl(db, env, polarity, f, visitor);
                        }
                    }
                    _ => {}
                }

                return;
            };

            for (typevar, ty) in iter::zip(
                specialization.generic_context(db).variables(db),
                specialization.types(db),
            ) {
                let variance = typevar.variance_with_polarity(db, polarity);
                ty.visit_specialization_impl(db, env, variance, f, visitor);
            }
        });
    }

    /// basedpython-ui: whether no value of this type can change after it is
    /// created — the framework's notion of a *stable* value, one that may be
    /// held in state. See the `immutability` module for exactly what counts.
    fn is_deeply_immutable(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        immutability::is_deeply_immutable(db, env, self)
    }

    /// Return true if there is just a single inhabitant for this type.
    ///
    /// Note: This function aims to have no false positives, but might return `false`
    /// for more complicated types that are actually singletons.
    fn is_singleton(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        match self {
            Type::Overlapping(overlapping) => overlapping.value_type(db, env).is_singleton(db, env),
            Type::Restricted(restricted) => restricted.value_type(db).is_singleton(db, env),
            Type::Deferred(deferred) => deferred.reduced(db, env).is_singleton(db, env),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::Dynamic(_) | Type::Divergent(_) | Type::Never => false,
            Type::Recursive(recursive) => recursive
                .unfold(db, env)
                .is_unfolded_and(|unfolded| unfolded.is_singleton(db, env)),

            Type::LiteralValue(literal) => match literal.kind() {
                LiteralValueTypeKind::Int(..)
                | LiteralValueTypeKind::String(..)
                | LiteralValueTypeKind::Bytes(..)
                | LiteralValueTypeKind::LiteralString
                | LiteralValueTypeKind::Template(..)
                | LiteralValueTypeKind::IntRange(..)
                | LiteralValueTypeKind::Float(..)
                | LiteralValueTypeKind::Complex(..) => {
                    // Note: The literal types included in this pattern are not true singletons.
                    // There can be multiple Python objects (at different memory locations) that
                    // are both of type Literal[345], for example.
                    false
                }

                LiteralValueTypeKind::Bool(_) | LiteralValueTypeKind::Enum(_) => true,
            },

            Type::ProtocolInstance(..) => {
                // It *might* be possible to have a singleton protocol-instance type...?
                //
                // E.g.:
                //
                // ```py
                // from typing import Protocol, Callable
                //
                // class WeirdAndWacky(Protocol):
                //     @property
                //     def __class__(self) -> Callable[[], None]: ...
                // ```
                //
                // `WeirdAndWacky` only has a single possible inhabitant: `None`!
                // It is thus a singleton type.
                // However, going out of our way to recognise it as such is probably not worth it.
                // Such cases should anyway be exceedingly rare and/or contrived.
                false
            }

            // An unbounded, unconstrained typevar is not a singleton, because it can be
            // specialized to a non-singleton type. A bounded typevar is not a singleton, even if
            // the bound is a final singleton class, since it can still be specialized to `Never`.
            // A constrained typevar is a singleton if all of its constraints are singletons. (Note
            // that you cannot specialize a constrained typevar to a subtype of a constraint.)
            Type::TypeVar(bound_typevar) => {
                match bound_typevar.typevar(db).bound_or_constraints(db, env) {
                    None => false,
                    Some(TypeVarBoundOrConstraints::UpperBound(_)) => false,
                    Some(TypeVarBoundOrConstraints::Constraints(constraints)) => constraints
                        .elements(db)
                        .iter()
                        .all(|constraint| constraint.is_singleton(db, env)),
                }
            }

            // We eagerly transform `SubclassOf` to `ClassLiteral` for final types, so `SubclassOf` is never a singleton.
            Type::SubclassOf(..) => false,
            Type::BoundSuper(..) => false,
            Type::GenericAlias(..) => false,
            Type::FunctionLiteral(..)
            | Type::WrapperDescriptor(..)
            | Type::ClassLiteral(..)
            | Type::ModuleLiteral(..) => true,
            Type::SpecialForm(special_form) => special_form.is_guaranteed_singleton(),
            Type::KnownInstance(KnownInstanceType::Sentinel(_)) => true,
            Type::KnownInstance(_) => false,
            Type::Callable(_) => {
                // A callable type is never a singleton because for any given signature,
                // there could be any number of distinct objects that are all callable with that
                // signature.
                false
            }
            Type::BoundMethod(..) => {
                // `BoundMethod` types are not singleton types:
                // ```pycon
                // >>> class Foo:
                // ...     def bar(self): pass
                // >>> f = Foo()
                // >>> f.bar is f.bar
                // False
                // ```
                false
            }
            Type::KnownBoundMethod(_) => {
                // Just a special case of `BoundMethod` really
                // (this variant represents `f.__get__`, where `f` is any function)
                false
            }
            Type::DataclassDecorator(_) | Type::DataclassTransformer(_) => false,
            Type::NominalInstance(instance) => instance.is_singleton(db),
            Type::PropertyInstance(_) | Type::SlotDescriptor(_) => false,
            Type::Union(..) => {
                // A single-element union, where the sole element was a singleton, would itself
                // be a singleton type. However, unions with length < 2 should never appear in
                // our model due to [`UnionBuilder::build`].
                false
            }
            Type::Intersection(intersection) => intersection
                .enum_complement(db, env)
                .is_some_and(|complement| complement.is_singleton(db)),
            Type::EnumComplement(complement) => complement.is_singleton(db),
            // Even if every element were a singleton, they are different singletons; which one
            // this type is remains unknown.
            Type::UnsafeUnion(_) => false,
            Type::AlwaysTruthy | Type::AlwaysFalsy => false,
            Type::TypeIs(type_is) => type_is.is_bound(db),
            Type::TypeGuard(type_guard) => type_guard.is_bound(db),
            Type::TypeForm(_) => false,
            Type::TypedDict(_) => false,
            Type::TypeAlias(alias) => alias.value_type(db).is_singleton(db, env),
            Type::NewTypeInstance(newtype) => newtype.concrete_base_type(db).is_singleton(db, env),
        }
    }

    /// This function is roughly equivalent to `find_name_in_mro` as defined in the [descriptor guide] or
    /// [`_PyType_Lookup`] in CPython's `Objects/typeobject.c`. It should typically be called through
    /// [`Type::class_member`], unless it is known that `self` is a class-like type. This function returns
    /// `None` if called on an instance-like type.
    ///
    /// [descriptor guide]: https://docs.python.org/3/howto/descriptor.html#invocation-from-an-instance
    /// [`_PyType_Lookup`]: https://github.com/python/cpython/blob/e285232c76606e3be7bf216efb1be1e742423e4b/Objects/typeobject.c#L5223
    fn find_name_in_mro(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> Option<PlaceAndQualifiers<'db>> {
        self.find_name_in_mro_with_policy(db, env, name, MemberLookupPolicy::default())
    }

    fn find_name_in_mro_with_policy(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        policy: MemberLookupPolicy,
    ) -> Option<PlaceAndQualifiers<'db>> {
        if let Some(fallback) = (*self).materialized_divergent_fallback() {
            return fallback.find_name_in_mro_with_policy(db, env, name, policy);
        }

        match self {
            Type::Overlapping(overlapping) => overlapping
                .value_type(db, env)
                .find_name_in_mro_with_policy(db, env, name, policy),
            Type::Restricted(restricted) => restricted
                .value_type(db)
                .find_name_in_mro_with_policy(db, env, name, policy),
            Type::Deferred(deferred) => deferred
                .reduced(db, env)
                .find_name_in_mro_with_policy(db, env, name, policy),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::Union(union) => Some(union.map_with_boundness_and_qualifiers(db, env, |elem| {
                elem.find_name_in_mro_with_policy(db, env, name, policy)
                    // If some elements are classes, and some are not, we simply fall back to `Unbound` for the non-class
                    // elements instead of short-circuiting the whole result to `None`. We would need a more detailed
                    // return type otherwise, and since `find_name_in_mro` is usually called via `class_member`, this is
                    // not a problem.
                    .unwrap_or_default()
            })),
            Type::Intersection(inter) => {
                Some(inter.map_with_boundness_and_qualifiers(db, env, |elem| {
                    elem.find_name_in_mro_with_policy(db, env, name, policy)
                        // Fall back to Unbound, similar to the union case (see above).
                        .unwrap_or_default()
                }))
            }

            Type::UnsafeUnion(unsafe_union) => {
                Some(
                    unsafe_union.map_with_boundness_and_qualifiers(db, env, |elem| {
                        elem.find_name_in_mro_with_policy(db, env, name, policy)
                            // Fall back to Unbound, similar to the union case (see above).
                            .unwrap_or_default()
                    }),
                )
            }

            Type::Dynamic(_) | Type::Divergent(_) if policy.require_concrete() => {
                Some(Place::Undefined.into())
            }

            Type::Recursive(recursive) => recursive
                .unfold(db, env)
                .map(|unfolded| unfolded.find_name_in_mro_with_policy(db, env, name, policy))
                .unwrap_or(Some(Place::bound(self).into())),

            Type::Dynamic(_) | Type::Divergent(_) | Type::Never => Some(Place::bound(self).into()),

            Type::ClassLiteral(class) if class.is_typed_dict(db) => {
                Some(class.typed_dict_member(db, env, None, name, policy))
            }

            Type::ClassLiteral(class) => {
                match (class.known(db), name) {
                    (Some(KnownClass::FunctionType), "__get__") => Some(
                        Place::bound(Type::WrapperDescriptor(
                            WrapperDescriptorKind::FunctionTypeDunderGet,
                        ))
                        .into(),
                    ),
                    (Some(KnownClass::FunctionType), "__set__" | "__delete__") => {
                        // Hard code this knowledge, as we look up `__set__` and `__delete__` on `FunctionType` often.
                        Some(Place::Undefined.into())
                    }
                    (Some(KnownClass::Property | KnownClass::EnumProperty), "__get__") => Some(
                        Place::bound(Type::WrapperDescriptor(
                            WrapperDescriptorKind::PropertyDunderGet,
                        ))
                        .into(),
                    ),
                    (Some(KnownClass::Property | KnownClass::EnumProperty), "__set__") => Some(
                        Place::bound(Type::WrapperDescriptor(
                            WrapperDescriptorKind::PropertyDunderSet,
                        ))
                        .into(),
                    ),
                    (Some(KnownClass::Property), "__delete__") => Some(
                        Place::bound(Type::WrapperDescriptor(
                            WrapperDescriptorKind::PropertyDunderDelete,
                        ))
                        .into(),
                    ),

                    _ => Some(
                        class
                            .class_member(db, env, name, policy)
                            .map_type(|member| property_wrapper_descriptor(db, env, name, member)),
                    ),
                }
            }

            Type::GenericAlias(alias) if alias.is_typed_dict(db) => {
                Some(alias.origin(db).typed_dict_member(
                    db,
                    env,
                    Some(alias.specialization(db)),
                    name,
                    policy,
                ))
            }

            Type::GenericAlias(alias) => Some(
                ClassType::from(*alias)
                    .class_member(db, env, name, policy)
                    .map_type(|member| property_wrapper_descriptor(db, env, name, member)),
            ),

            Type::SubclassOf(subclass_of_ty) => {
                subclass_of_ty.find_name_in_mro_with_policy(db, env, name, policy)
            }

            // Note: `super(pivot, owner).__class__` is `builtins.super`, not the owner's class.
            // `BoundSuper` should look up the name in the MRO of `builtins.super`.
            Type::BoundSuper(_) => KnownClass::Super
                .to_class_literal(db, env)
                .find_name_in_mro_with_policy(db, env, name, policy),

            // We eagerly normalize type[object], i.e. Type::SubclassOf(object) to `type`,
            // i.e. Type::NominalInstance(type). So looking up a name in the MRO of
            // `Type::NominalInstance(type)` is equivalent to looking up the name in the
            // MRO of the class `object`.
            Type::NominalInstance(instance) if instance.has_known_class(db, KnownClass::Type) => {
                if policy.mro_no_object_fallback() {
                    Some(Place::Undefined.into())
                } else {
                    KnownClass::Object
                        .to_class_literal(db, env)
                        .find_name_in_mro_with_policy(db, env, name, policy)
                }
            }

            Type::TypeAlias(alias) => alias
                .value_type(db)
                .find_name_in_mro_with_policy(db, env, name, policy),

            Type::FunctionLiteral(_)
            | Type::Callable(_)
            | Type::BoundMethod(_)
            | Type::WrapperDescriptor(_)
            | Type::KnownBoundMethod(_)
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::ModuleLiteral(_)
            | Type::SpecialForm(_)
            | Type::KnownInstance(_)
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::LiteralValue(_)
            | Type::TypeVar(_)
            | Type::NominalInstance(_)
            | Type::ProtocolInstance(_)
            | Type::PropertyInstance(_)
            | Type::SlotDescriptor(_)
            | Type::TypeIs(_)
            | Type::TypeGuard(_)
            | Type::TypeForm(_)
            | Type::TypedDict(_)
            | Type::EnumComplement(_)
            | Type::NewTypeInstance(_) => None,
        }
    }

    fn lookup_dunder_new(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        policy: MemberLookupPolicy,
    ) -> Option<PlaceAndQualifiers<'db>> {
        #[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _, _, _| None, heap_size=ruff_memory_usage::heap_size)]
        fn lookup_dunder_new_inner<'db>(
            db: &'db dyn Db,
            program: Program<'db>,
            ty: Type<'db>,
            policy: MemberLookupPolicy,
        ) -> Option<PlaceAndQualifiers<'db>> {
            let env = &ProgramEnvironment::from_program(program);
            let mut flags = policy | MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK;
            if !ty.is_subtype_of(db, env, KnownClass::Type.to_instance(db, env)) {
                flags |= MemberLookupPolicy::META_CLASS_NO_TYPE_FALLBACK;
            }
            ty.find_name_in_mro_with_policy(db, env, "__new__", flags)
        }

        lookup_dunder_new_inner(db, env.program(db), self, policy)
    }

    /// Look up an attribute in the MRO of the meta-type of `self`. This returns class-level attributes
    /// when called on an instance-like type, and metaclass attributes when called on a class-like type.
    ///
    /// Basically corresponds to `self.to_meta_type().find_name_in_mro(name)`, except for the handling
    /// of union and intersection types.
    fn class_member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> PlaceAndQualifiers<'db> {
        self.class_member_with_policy(db, env, name, MemberLookupPolicy::default())
    }

    fn class_member_with_policy(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        policy: MemberLookupPolicy,
    ) -> PlaceAndQualifiers<'db> {
        Self::class_member_with_policy_inner(
            db,
            MemberLookupKey::new(
                db,
                env.program(db),
                self.literal_member_representative(name).unwrap_or(self),
                name,
                policy,
            ),
        )
    }

    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, id, _, _| Place::bound(Type::divergent(id)).into(),
        cycle_fn=|db, cycle, previous: &PlaceAndQualifiers<'db>, member: PlaceAndQualifiers<'db>, key: MemberLookupKey<'db>| {
            member.cycle_normalized(db, &ProgramEnvironment::from_program(key.program(db)), *previous, cycle)
        },
        heap_size=ruff_memory_usage::heap_size
    )]
    fn class_member_with_policy_inner(
        db: &'db dyn Db,
        key: MemberLookupKey<'db>,
    ) -> PlaceAndQualifiers<'db> {
        let ty = key.ty(db);
        let name = key.name(db);
        let policy = key.policy(db);
        let program = key.program(db);
        let env = &ProgramEnvironment::from_program(program);

        tracing::trace!("class_member: {}.{}", ty.display(db, env), name);
        if let Some(fallback) = ty.materialized_divergent_fallback() {
            return fallback.class_member_with_policy(db, env, name, policy);
        }
        if name == "__hash__"
            && let Type::ProtocolInstance(protocol) = ty
            && let interface = protocol.interface(db)
            && interface.includes_member(db, "__eq__")
        {
            return if interface.includes_member(db, name) {
                interface.instance_member(db, env, name)
            } else {
                Self::unspecified_protocol_hash(db, env, policy)
            };
        }
        if let Type::ProtocolInstance(protocol) = ty
            && let Some(origin) = protocol.materialized_origin(db)
        {
            let interface = protocol.interface(db);
            return if interface.includes_member(db, name) {
                interface.instance_member(db, env, name)
            } else {
                Type::instance(db, env, *origin).class_member_with_policy(db, env, name, policy)
            };
        }

        match ty {
            Type::Union(union) => union.map_with_boundness_and_qualifiers(db, env, |elem| {
                elem.class_member_with_policy(db, env, name, policy)
            }),
            Type::Intersection(inter) => inter.map_with_boundness_and_qualifiers(db, env, |elem| {
                elem.class_member_with_policy(db, env, name, policy)
            }),
            Type::TypedDict(TypedDictType::Synthesized(synthesized)) => {
                class::synthesized_typed_dict_class_member(db, env, synthesized, policy, name)
            }
            // TODO: Remove this once synthesized protocols have a precise meta-type.
            Type::ProtocolInstance(protocol) if protocol.class_origin(db).is_none() => {
                ty.instance_member(db, env, name)
            }

            Type::LiteralValue(literal)
                if name == "__len__"
                    && let Some(length) = match literal.kind() {
                        LiteralValueTypeKind::Bytes(bytes) => Some(bytes.python_len(db)),
                        LiteralValueTypeKind::String(string) => Some(string.python_len(db)),
                        _ => None,
                    }
                    && let Ok(length) = i64::try_from(length) =>
            {
                let parameters = Parameters::standard([Parameter::positional_only(Some(
                    Name::new_static("self"),
                ))
                .with_annotated_type(ty)]);
                Place::bound(Type::function_like_callable(
                    db,
                    Signature::new(parameters, Type::int_literal(length)),
                ))
                .into()
            }

            // `type[Any]` (or `type[Unknown]`, etc.) has an unknown metaclass, but all
            // metaclasses inherit from `type`. Check `type`'s class-level attributes
            // first so that data descriptors like `__mro__` and `__bases__` resolve to
            // their correct types instead of collapsing to `Any`/`Unknown`.
            Type::SubclassOf(subclass_of) if subclass_of.is_dynamic() => {
                let type_result = KnownClass::Type
                    .to_class_literal(db, env)
                    .find_name_in_mro_with_policy(db, env, name, policy)
                    .expect("`find_name_in_mro` should return `Some` for a class literal");
                if !type_result.place.is_undefined() {
                    type_result
                } else {
                    ty.to_meta_type(db, env)
                        .find_name_in_mro_with_policy(db, env, name, policy)
                        .expect(
                            "`Type::find_name_in_mro()` should return `Some()` \
                            when called on a meta-type",
                        )
                }
            }

            _ if let Some(class) = ty.nominal_class(db, env) => ty
                .to_meta_type(db, env)
                .class_namespace_member(db, env, class, name, policy),

            Type::ClassLiteral(_) | Type::GenericAlias(_) | Type::SubclassOf(_) => ty
                .to_meta_type(db, env)
                .class_object_member(db, env, name, policy),

            _ => ty
                .to_meta_type(db, env)
                .find_name_in_mro_with_policy(db, env, name, policy)
                .expect(
                    "`Type::find_name_in_mro()` should return `Some()` \
                    when called on a meta-type",
                ),
        }
    }

    /// Share the raw class member across ordinary literals. The descriptor
    /// still binds to the original value, and `__len__` uses the literal's length.
    fn literal_member_representative(self, name: &str) -> Option<Self> {
        match self.as_literal_value()?.kind() {
            LiteralValueTypeKind::String(_) if name != "__len__" => Some(Self::literal_string()),
            LiteralValueTypeKind::Int(_) => Some(Self::int_literal(0)),
            _ => None,
        }
    }

    /// A protocol's implicit `__hash__ = None` belongs to the protocol class itself.
    /// A structural implementation can provide a hash or disable hashing.
    fn unspecified_protocol_hash(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        policy: MemberLookupPolicy,
    ) -> PlaceAndQualifiers<'db> {
        Type::object()
            .class_member_with_policy(db, env, "__hash__", policy)
            .map_type(|hash| UnionType::from_two_elements(db, env, hash, Type::none(db, env)))
    }

    /// Look up the class member that participates in descriptor access through an instance.
    fn instance_lookup_class_member_with_policy(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        key: MemberLookupKey<'db>,
        receiver: Type<'db>,
    ) -> PlaceAndQualifiers<'db> {
        let ty = key.ty(db);

        // `object.__dict__` is a typeshed approximation: a concrete slotted instance without
        // dictionary storage does not inherit that attribute at runtime. Keep normal lookup for
        // `Self` and other type variables because their subclasses can introduce a dictionary.
        let key = if key.name(db) == "__dict__"
            && let Type::NominalInstance(instance) = receiver
            && let Some(class) = instance.class(db, env).static_class_literal(db)
            && class.lacks_instance_storage(db, "__dict__")
        {
            MemberLookupKey::new(
                db,
                key.program(db),
                ty,
                key.name(db).as_str(),
                key.policy(db) | MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK,
            )
        } else {
            key
        };

        if let Some(literal) = ty.literal_member_representative(key.name(db)) {
            return literal.class_member_with_policy(db, env, key.name(db), key.policy(db));
        }
        Self::class_member_with_policy_inner(db, key)
    }

    /// Look up attributes stored in the namespace of a class object.
    ///
    /// Besides attributes present in the class MRO, this includes attributes assigned to
    /// instances of its metaclass. For example, `cls.x = ...` in `Meta.__init__` stores `x`
    /// on each class object constructed by `Meta`.
    fn class_object_member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        policy: MemberLookupPolicy,
    ) -> PlaceAndQualifiers<'db> {
        let class_attr = self
            .find_name_in_mro_with_policy(db, env, name, policy)
            .expect(
                "Calling `class_object_member` on class literals and subclass-of types \
                should always find an MRO",
            );

        let own_class = match self {
            Type::SubclassOf(subclass_of) => match subclass_of.subclass_of() {
                SubclassOfInner::Protocol(protocol) => {
                    protocol.class_origin(db).map(|origin| *origin)
                }
                subclass_of => subclass_of.into_class(db, env),
            },
            _ => self.to_class_type(db),
        };
        let own_class_attr =
            own_class.map(|class| class.own_class_member(db, env, None, name).inner);

        // A definitely-declared attribute in this class's own namespace is the contract for
        // values populated by metaclass initialization, analogous to a declared instance
        // attribute initialized in `__init__`. An inherited declaration does not mask a value
        // that the metaclass stores directly on the newly constructed subclass.
        let own_declaration_definedness = match own_class_attr {
            Some(PlaceAndQualifiers {
                place:
                    Place::Defined(DefinedPlace {
                        origin: TypeOrigin::Declared,
                        definedness,
                        ..
                    }),
                ..
            }) => Some(definedness),
            _ => None,
        };
        if own_declaration_definedness == Some(Definedness::AlwaysDefined) {
            return class_attr;
        }

        let Some(metaclass_instance) = self
            .to_meta_type(db, env)
            .to_instance_approximation(db, env)
        else {
            return class_attr;
        };
        let metaclass_attr = metaclass_instance.instance_member(db, env, name);

        if own_declaration_definedness.is_some() {
            // A conditionally-declared attribute is a contract only on paths where that
            // declaration is present; the metaclass value is the fallback on other paths.
            class_attr.or_fall_back_to(db, env, || metaclass_attr)
        } else {
            metaclass_attr.or_fall_back_to(db, env, || class_attr)
        }
    }

    fn with_definedness(
        member: PlaceAndQualifiers<'db>,
        definedness: Definedness,
    ) -> PlaceAndQualifiers<'db> {
        match member {
            PlaceAndQualifiers {
                place: Place::Defined(member),
                qualifiers,
            } => Place::Defined(member.with_definedness(definedness)).with_qualifiers(qualifiers),
            member => member,
        }
    }

    /// The metaclass contributes the same instance storage to every class it creates.
    /// Cache that contribution before mixing in the class's own or inherited bindings.
    /// Keep the specialized metaclass in the key, since a declaration can use its type parameters.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "Salsa supplies None when the metaclass member lookup encounters a cycle"
    )]
    fn metaclass_instance_member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> PlaceAndQualifiers<'db> {
        fn lookup<'db>(
            db: &'db dyn Db,
            env: &ProgramEnvironment<'db>,
            metaclass: Type<'db>,
            name: &str,
        ) -> PlaceAndQualifiers<'db> {
            metaclass
                .to_instance_approximation(db, env)
                .and_then(|instance| instance.nominal_class(db, env))
                .map_or_else(PlaceAndQualifiers::unbound, |class| {
                    class.instance_member(db, env, name)
                })
        }

        // A dedicated key keeps Salsa's memo slot off ordinary member lookups.
        #[salsa::interned(heap_size=ruff_memory_usage::heap_size)]
        struct MetaclassMemberKey<'db> {
            #[returns(copy)]
            program: Program<'db>,
            #[returns(copy)]
            metaclass: Type<'db>,
            #[returns(ref)]
            name: Name,
        }

        #[salsa::tracked(
            returns(copy),
            cycle_initial=|_, _, _, _| None,
            heap_size=ruff_memory_usage::heap_size
        )]
        fn cached<'db>(
            db: &'db dyn Db,
            key: MetaclassMemberKey<'db>,
        ) -> Option<PlaceAndQualifiers<'db>> {
            let env = ProgramEnvironment::from_program(key.program(db));
            Some(lookup(db, &env, key.metaclass(db), key.name(db)))
        }

        /// Collects possible instance attributes of `type`, including those inherited
        /// from a custom typeshed. An incomplete MRO cannot rule out any names.
        #[salsa::tracked(
            returns(as_ref),
            cycle_initial=|_, _, _, _| None,
            heap_size=ruff_memory_usage::heap_size
        )]
        fn type_instance_member_names<'db>(
            db: &'db dyn Db,
            metaclass: StaticClassLiteral<'db>,
        ) -> Option<FxHashSet<Name>> {
            let mut names = FxHashSet::default();
            for base in metaclass.iter_mro(db, None) {
                let class = base.into_class()?.static_class_literal(db)?;
                names.extend(
                    place_table(db, class.body_scope(db))
                        .symbols()
                        .map(|symbol| symbol.name().clone()),
                );
                names.extend(
                    class
                        .implicit_attribute_definition_names(db)
                        .iter()
                        .cloned(),
                );
            }
            names.shrink_to_fit();
            Some(names)
        }

        // Most classes share `type` as their metaclass. Avoid interning a key for
        // every distinct attribute name looked up on those classes.
        if let Type::ClassLiteral(ClassLiteral::Static(metaclass)) = self
            && metaclass.is_known(db, KnownClass::Type)
            && let Some(names) = type_instance_member_names(db, metaclass)
            && !names.contains(name)
        {
            return PlaceAndQualifiers::unbound();
        }

        // The raw storage lookup has no policy. Descriptor precedence is applied by the caller.
        let key = MetaclassMemberKey::new(db, env.program(db), self, name);
        // During a cycle, let the enclosing class-member query recover as it did without the cache.
        cached(db, key).unwrap_or_else(|| lookup(db, env, self, name))
    }

    /// Look up metaclass instance members in a constructed class's namespace.
    ///
    /// A class object is an instance of its metaclass, and its instance storage is also the class
    /// namespace consulted when looking up attributes through instances of that class.
    ///
    /// ```python
    /// class Meta(type):
    ///     generated: int
    ///
    /// class C(metaclass=Meta): ...
    ///
    /// reveal_type(C().generated)  # int
    /// ```
    ///
    /// An own class binding or `ClassVar` contract shadows a normal generated attribute. During
    /// instance lookup, the result participates in the existing descriptor and instance-fallback
    /// logic.
    ///
    /// Metaclass instance members participate, including inherited declarations and attributes
    /// inferred from instance methods. Class-body-only bindings remain attributes of the
    /// metaclass itself and are excluded.
    fn class_namespace_member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassType<'db>,
        name: &str,
        policy: MemberLookupPolicy,
    ) -> PlaceAndQualifiers<'db> {
        let class_attr = self
            .find_name_in_mro_with_policy(db, env, name, policy)
            .expect("The meta-type of an instance-like type should always have an MRO");
        let metaclass_member = class
            .inferred_metaclass(db)
            .for_inheritance(db, env)
            .metaclass_instance_member(db, env, name);
        if metaclass_member.is_undefined() {
            return class_attr;
        }
        let metaclass_member_is_implicit = metaclass_member
            .qualifiers
            .contains(TypeQualifiers::IMPLICIT_INSTANCE_ATTRIBUTE);

        let own_class_member = class.class_literal(db).class_member_from_mro(
            db,
            env,
            name,
            policy,
            class.iter_mro(db).take(1),
        );
        // A non-ClassVar declaration-only member describes instance storage but does not add a
        // value to the class namespace.
        let own_class_member = if !own_class_member.is_class_var()
            && class.static_class_literal(db).is_some_and(|class| {
                let scope = class.body_scope(db);
                place_table(db, scope)
                    .symbol_id(name)
                    .is_some_and(|symbol| {
                        place_from_bindings(
                            db,
                            env,
                            use_def_map(db, scope).end_of_scope_symbol_bindings(symbol),
                        )
                        .place
                        .is_undefined()
                    })
            }) {
            PlaceAndQualifiers::default()
        } else {
            own_class_member
        };
        let inherited_class_member = class.class_literal(db).class_member_from_mro(
            db,
            env,
            name,
            policy,
            class.iter_mro(db).skip(1),
        );

        let metaclass_member = if metaclass_member_is_implicit {
            Self::with_definedness(metaclass_member, Definedness::PossiblyUndefined)
        } else {
            metaclass_member
        };
        let class_member = own_class_member
            .or_fall_back_to(db, env, || metaclass_member)
            .or_fall_back_to(db, env, || inherited_class_member);
        let class_member = if metaclass_member_is_implicit {
            // Preserve the existing convention that an inferred instance member is assumed to be
            // available even when no lower-precedence fallback exists.
            Self::with_definedness(class_member, Definedness::AlwaysDefined)
        } else {
            class_member
        };
        if policy.no_instance_fallback() || policy.require_concrete() {
            return class_member;
        }
        let Some(dynamic_instance_type) = class.iter_mro(db).find_map(|base| match base {
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_) => {
                Some(Type::from(base))
            }
            _ => None,
        }) else {
            return class_member;
        };
        let dynamic_instance_fallback = Place::bound(dynamic_instance_type).into();

        // A dynamic base can provide arbitrary instance storage that shadows non-data class
        // attributes. Preserve only the data-descriptor alternatives before falling back to the
        // actual dynamic type.
        let Some(class_member_ty) = class_member.ignore_possibly_undefined() else {
            return dynamic_instance_fallback;
        };
        if !class_member_ty.may_be_data_descriptor(db, env) {
            return dynamic_instance_fallback;
        }
        let PlaceAndQualifiers {
            place: Place::Defined(declaration),
            qualifiers,
        } = class_member
        else {
            return dynamic_instance_fallback;
        };
        let mut all_arms_are_possible_data_descriptors = true;
        let descriptor_ty = declaration.ty.filter_union(db, env, |ty| {
            let is_possible_data_descriptor = ty.may_be_data_descriptor(db, env);
            all_arms_are_possible_data_descriptors &= is_possible_data_descriptor;
            is_possible_data_descriptor
        });
        Place::Defined(DefinedPlace {
            ty: descriptor_ty,
            definedness: if all_arms_are_possible_data_descriptors {
                declaration.definedness
            } else {
                Definedness::PossiblyUndefined
            },
            ..declaration
        })
        .with_qualifiers(qualifiers)
        .or_fall_back_to(db, env, || dynamic_instance_fallback)
    }

    /// This function roughly corresponds to looking up an attribute in the `__dict__` of an object.
    /// For instance-like types, this goes through the classes MRO and discovers attribute assignments
    /// in methods, as well as class-body declarations that we consider to be evidence for the presence
    /// of an instance attribute.
    ///
    /// For example, an instance of the following class has instance members `a` and `b`, but `c` is
    /// just a class attribute that would not be discovered by this method:
    /// ```py
    /// class C:
    ///     a: int
    ///
    ///     c = 1
    ///
    ///     def __init__(self):
    ///         self.b: str = "a"
    /// ```
    fn instance_member(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> PlaceAndQualifiers<'db> {
        match self {
            Type::Overlapping(overlapping) => overlapping
                .value_type(db, env)
                .instance_member(db, env, name),
            Type::Restricted(restricted) => {
                restricted.value_type(db).instance_member(db, env, name)
            }
            Type::Deferred(deferred) => deferred.reduced(db, env).instance_member(db, env, name),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::Union(union) => union.map_with_boundness_and_qualifiers(db, env, |elem| {
                elem.instance_member(db, env, name)
            }),

            Type::Intersection(intersection) => {
                if let Some(complement) = intersection.enum_complement(db, env) {
                    enums::instance_member_for_enum_complement(db, env, complement, name)
                } else {
                    intersection.map_with_boundness_and_qualifiers(db, env, |elem| {
                        elem.instance_member(db, env, name)
                    })
                }
            }

            Type::EnumComplement(complement) => {
                enums::instance_member_for_enum_complement(db, env, *complement, name)
            }

            Type::UnsafeUnion(unsafe_union) => {
                unsafe_union.map_with_boundness_and_qualifiers(db, env, |elem| {
                    elem.instance_member(db, env, name)
                })
            }

            Type::Recursive(recursive) => recursive
                .unfold(db, env)
                .map(|unfolded| unfolded.instance_member(db, env, name))
                .unwrap_or(Place::bound(self).into()),

            Type::Dynamic(_) | Type::Divergent(_) | Type::Never => Place::bound(self).into(),

            Type::NominalInstance(instance) => {
                instance.class(db, env).instance_member(db, env, name)
            }
            Type::NewTypeInstance(newtype) => newtype
                .concrete_base_type(db)
                .instance_member(db, env, name),

            Type::ProtocolInstance(protocol) => protocol.instance_member(db, env, name),

            Type::FunctionLiteral(function) => function
                .runtime_class(db)
                .to_instance(db, env)
                .instance_member(db, env, name),

            Type::BoundMethod(_) => KnownClass::MethodType
                .to_instance(db, env)
                .instance_member(db, env, name),
            Type::KnownBoundMethod(method) => method
                .class()
                .to_instance(db, env)
                .instance_member(db, env, name),
            Type::WrapperDescriptor(_) => KnownClass::WrapperDescriptorType
                .to_instance(db, env)
                .instance_member(db, env, name),
            Type::DataclassDecorator(_) => KnownClass::FunctionType
                .to_instance(db, env)
                .instance_member(db, env, name),
            Type::Callable(_) | Type::DataclassTransformer(_) => {
                Type::object().instance_member(db, env, name)
            }

            Type::TypeVar(bound_typevar) => {
                match bound_typevar.require_bound_or_constraints(db, env) {
                    TypeVarBoundOrConstraints::UpperBound(bound) => {
                        bound.instance_member(db, env, name)
                    }
                    TypeVarBoundOrConstraints::Constraints(constraints) => constraints
                        .map_with_boundness_and_qualifiers(db, env, |constraint| {
                            constraint.instance_member(db, env, name)
                        }),
                }
            }

            Type::TypeIs(_) | Type::TypeGuard(_) => KnownClass::Bool
                .to_instance(db, env)
                .instance_member(db, env, name),

            Type::LiteralValue(literal) => literal
                .fallback_instance(db, env)
                .instance_member(db, env, name),

            Type::AlwaysTruthy | Type::AlwaysFalsy | Type::TypeForm(_) => {
                Type::object().instance_member(db, env, name)
            }
            Type::ModuleLiteral(_) => KnownClass::ModuleType
                .to_instance(db, env)
                .instance_member(db, env, name),

            Type::SpecialForm(_) | Type::KnownInstance(_) => Place::Undefined.into(),

            Type::PropertyInstance(property) => property
                .instance_class(db)
                .to_instance(db, env)
                .instance_member(db, env, name),

            Type::SlotDescriptor(_) => KnownClass::MemberDescriptorType
                .to_instance(db, env)
                .instance_member(db, env, name),

            // Note: `super(pivot, owner).__dict__` refers to the `__dict__` of the `builtins.super` instance,
            // not that of the owner.
            // This means we should only look up instance members defined on the `builtins.super()` instance itself.
            // If you want to look up a member in the MRO of the `super`'s owner,
            // refer to [`Type::member`] instead.
            Type::BoundSuper(_) => KnownClass::Super
                .to_instance(db, env)
                .instance_member(db, env, name),

            // TODO: we currently don't model the fact that class literals and subclass-of types have
            // a `__dict__` that is filled with class level attributes. Modeling this is currently not
            // required, as `instance_member` is only called for instance-like types through `member`,
            // but we might want to add this in the future.
            Type::ClassLiteral(_) | Type::GenericAlias(_) | Type::SubclassOf(_) => {
                Place::Undefined.into()
            }

            Type::TypedDict(_) => Place::Undefined.into(),

            Type::TypeAlias(alias) => alias.value_type(db).instance_member(db, env, name),
        }
    }

    /// Access an attribute of this type without invoking the descriptor protocol. This
    /// method corresponds to `inspect.getattr_static(<object of type 'self'>, name)`.
    ///
    /// See also: [`Type::member`]
    fn static_member(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> Place<'db> {
        if let Type::ModuleLiteral(module) = self {
            module
                .static_member(db, env, name)
                .map_or(Place::Undefined, |member| member.member(db).place)
        } else if let place @ Place::Defined(_) = self.class_member(db, env, name).place {
            place
        } else if let Some(place @ Place::Defined(_)) = self
            .find_name_in_mro(db, env, name)
            .map(|inner| inner.place)
        {
            place
        } else {
            self.instance_member(db, env, name).place
        }
    }

    /// Collect deprecated accessor implementations without inferring their signatures or
    /// intersecting their function or descriptor types. Retain the declarations so callers can
    /// report deprecations after descriptor lookup replaces the property with its value type:
    ///
    /// ```python
    /// from typing_extensions import deprecated
    ///
    /// class C:
    ///     @property
    ///     @deprecated("old getter")
    ///     def value(self) -> int: ...
    ///
    /// C().value  # Warn about the getter, even though the attribute has type `int`.
    /// ```
    ///
    /// Overload deprecations require a resolved call and do not apply to accessor references.
    fn property_deprecations(self, db: &'db dyn Db) -> Option<PropertyDeprecations<'db>> {
        /// Append deprecated implementations, preserving earlier entries if a non-deprecated
        /// intersection alternative suppresses this accessor's deprecations.
        fn collect<'db>(
            db: &'db dyn Db,
            accessor: Type<'db>,
            functions: &mut Vec<OverloadLiteral<'db>>,
        ) {
            match accessor {
                Type::FunctionLiteral(function) => {
                    let (_, implementation) = function.overloads_and_implementation(db);
                    functions.extend(
                        implementation.filter(|function| function.deprecated(db).is_some()),
                    );
                }
                Type::BoundMethod(method) => {
                    collect(db, method.func(db), functions);
                }
                Type::Union(union) => {
                    for element in union.elements(db) {
                        collect(db, *element, functions);
                    }
                }
                Type::Intersection(intersection) => {
                    let start = functions.len();
                    for element in intersection.positive(db) {
                        let element_start = functions.len();
                        collect(db, *element, functions);
                        if functions.len() == element_start {
                            // A non-deprecated intersection member can supply the accessor.
                            functions.truncate(start);
                            break;
                        }
                    }
                }
                _ => {}
            }
        }

        match self {
            Type::PropertyInstance(property) => {
                let [getters, setters, deleters] = [
                    property.getter(db),
                    property.setter(db),
                    property.deleter(db),
                ]
                .map(|accessor| {
                    let mut functions = Vec::new();
                    if let Some(accessor) = accessor {
                        collect(db, accessor, &mut functions);
                    }
                    functions.into_iter().unique().collect::<Box<[_]>>()
                });
                if getters.is_empty() && setters.is_empty() && deleters.is_empty() {
                    None
                } else {
                    Some(PropertyDeprecations::new(db, getters, setters, deleters))
                }
            }
            Type::Union(union) => union
                .elements(db)
                .iter()
                .filter_map(|ty| ty.property_deprecations(db))
                .reduce(|left, right| left.union(db, right)),
            Type::Intersection(intersection) => {
                let mut elements = intersection.positive(db).iter();
                let first = elements.next()?.property_deprecations(db)?;
                elements.try_fold(first, |properties, ty| {
                    Some(properties.intersection(db, ty.property_deprecations(db)?))
                })
            }
            _ => None,
        }
    }

    /// Returns the descriptor result type for directly dynamic values and gradual class-object
    /// values.
    fn dynamic_descriptor_type(self) -> Option<Type<'db>> {
        match self {
            Type::Dynamic(_) => Some(self),
            Type::SubclassOf(subclass_of) => {
                subclass_of.subclass_of().into_dynamic().map(Type::Dynamic)
            }
            _ => None,
        }
    }

    /// Looks up `__get__` on the meta-type of `self` and calls it with `self`, `instance`, and
    /// `owner`. Unlike other dunder methods, `__get__` is not itself looked up using the
    /// descriptor protocol.
    ///
    /// Returns the resulting type and descriptor kind, or an error retaining the recovery value
    /// when the implicit call is invalid. Returns `Ok(None)` when `__get__` is not defined.
    ///
    /// For example, accessing `C().value` below implicitly supplies the descriptor value, the
    /// `C` instance, and `C`, so the declared method is missing two parameters:
    ///
    /// ```python
    /// class Descriptor:
    ///     def __get__(self): ...
    ///
    /// class C:
    ///     value = Descriptor()
    ///
    /// C().value
    /// ```
    pub(crate) fn try_call_dunder_get(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        instance: Option<Type<'db>>,
        owner: Type<'db>,
    ) -> Result<Option<DescriptorGetResult<'db>>, DescriptorGetError<'db>> {
        #[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _, _, _, _| Ok(None), heap_size=ruff_memory_usage::heap_size)]
        fn try_call_dunder_get_inner<'db>(
            db: &'db dyn Db,
            program: Program<'db>,
            ty: Type<'db>,
            instance: Option<Type<'db>>,
            owner: Type<'db>,
        ) -> Result<Option<DescriptorGetResult<'db>>, DescriptorGetError<'db>> {
            let env = &ProgramEnvironment::from_program(program);
            if let Some(fallback) = ty.materialized_divergent_fallback() {
                return fallback.try_call_dunder_get(db, env, instance, owner);
            }

            if let Some(dynamic) = ty.dynamic_descriptor_type() {
                return Ok(Some(DescriptorGetResult {
                    return_type: dynamic,
                    kind: AttributeKind::DataDescriptor,
                }));
            }

            if let Some(union) = ty.as_union_like(db) {
                let mut return_types = UnionBuilder::new(db, env);
                let mut error = None;
                let mut any_descriptor = false;
                let mut all_data_descriptors = true;

                for alternative in union.elements(db) {
                    let result = alternative
                        .try_call_dunder_get(db, env, instance, owner)
                        .unwrap_or_else(|failure| {
                            error = error.or(Some(failure.context));
                            Some(failure.fallback())
                        });
                    if let Some(DescriptorGetResult { return_type, kind }) = result {
                        any_descriptor = true;
                        all_data_descriptors &= kind.is_data();
                        return_types = return_types.add(return_type);
                    } else {
                        all_data_descriptors = false;
                        return_types = return_types.add(*alternative);
                    }
                }

                return if any_descriptor {
                    descriptor_get_result(
                        return_types.build(),
                        if all_data_descriptors {
                            AttributeKind::DataDescriptor
                        } else {
                            AttributeKind::NormalOrNonDataDescriptor
                        },
                        error,
                    )
                } else {
                    Ok(None)
                };
            }

            let Place::Defined(DefinedPlace {
                ty: concrete_descr_get,
                ..
            }) = ty
                .class_member_with_policy(db, env, "__get__", MemberLookupPolicy::REQUIRE_CONCRETE)
                .place
            else {
                return Ok(None);
            };

            // A recursive member lookup can yield the internal cycle marker. It does not
            // represent a concrete descriptor method and must not escape through the access.
            if concrete_descr_get.is_divergent() {
                return Ok(None);
            }

            // Descriptor special-method lookup checks the descriptor's type, so instance storage
            // cannot shadow `__get__`. Dynamic MRO entries still participate in the lookup.
            let Place::Defined(DefinedPlace {
                ty: descr_get,
                definedness: descr_get_boundness,
                ..
            }) = ty
                .class_member_with_policy(
                    db,
                    env,
                    "__get__",
                    MemberLookupPolicy::NO_INSTANCE_FALLBACK,
                )
                .place
            else {
                return Ok(None);
            };

            let instance_ty = instance.unwrap_or_else(|| Type::none(db, env));

            if let Type::PropertyInstance(property) = ty
                && let Some(return_type) = property.try_builtin_get(db, env, instance_ty, owner)
            {
                return descriptor_get_result(return_type, AttributeKind::DataDescriptor, None);
            }

            let kind = if ty.is_data_descriptor(db, env) {
                AttributeKind::DataDescriptor
            } else {
                AttributeKind::NormalOrNonDataDescriptor
            };
            let (return_type, error) = match descr_get.try_call(
                db,
                env,
                &CallArguments::positional([ty, instance_ty, owner]),
            ) {
                Ok(bindings) => (bindings.return_type(db, env), None),
                Err(error) => (
                    error.return_type(db, env),
                    Some(DescriptorGetCallContext::new(
                        db, ty, descr_get, instance, owner,
                    )),
                ),
            };
            let return_type = if descr_get_boundness == Definedness::AlwaysDefined {
                return_type
            } else {
                UnionType::from_two_elements(db, env, return_type, ty)
            };

            descriptor_get_result(return_type, kind, error)
        }

        tracing::trace!(
            "try_call_dunder_get: {}, {}, {}",
            self.display(db, env),
            instance
                .unwrap_or_else(|| Type::none(db, env))
                .display(db, env),
            owner.display(db, env)
        );

        // Function descriptors have fixed binding behavior, so avoid retaining a tracked query
        // for every function and access context.
        if matches!(self, Type::BoundMethod(_)) {
            // A stored bound method keeps its receiver. In Python 3.13+ its native `__get__`
            // returns the method itself; older versions have no descriptor slot on MethodType.
            return Ok(None);
        }
        // Bind known callable descriptors outside the tracked lookup. Checking a protocol
        // receiver can recursively access this method; the lookup's `None` cycle value would
        // leave it unbound and falsely reject the protocol match.
        if let Some(return_type) = self.function_like_dunder_get(db, env, instance, Some(owner)) {
            return Ok(Some(DescriptorGetResult {
                return_type,
                kind: AttributeKind::NormalOrNonDataDescriptor,
            }));
        }

        // The interpreter returns the descriptor itself on class access and its stored value on
        // instance access; no Python property accessors participate in either operation.
        if let Type::SlotDescriptor(descriptor) = self {
            return Ok(Some(DescriptorGetResult {
                return_type: instance.map_or(self, |_| descriptor.value_type(db)),
                kind: AttributeKind::DataDescriptor,
            }));
        }

        try_call_dunder_get_inner(db, env.program(db), self, instance, owner)
    }

    /// Reads a value stored on a class, binding its descriptor to the given instance or class.
    /// A descriptor that rejects this access cannot satisfy a read requirement.
    fn class_variable_read_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        instance: Option<Type<'db>>,
        owner: Type<'db>,
    ) -> Option<Type<'db>> {
        let (member, _, error) = Self::try_call_dunder_get_on_attribute(
            db,
            env,
            Place::bound(self).into(),
            instance,
            owner,
        );
        member
            .ignore_possibly_undefined()
            .filter(|_| error.is_none())
    }

    /// Look up `__get__` on the meta-type of `attribute`, and call it with `attribute`, `instance`,
    /// and `owner` as arguments. This method exists as a separate step as we need to handle unions
    /// and intersections explicitly.
    fn try_call_dunder_get_on_attribute(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        attribute: PlaceAndQualifiers<'db>,
        instance: Option<Type<'db>>,
        owner: Type<'db>,
    ) -> (
        PlaceAndQualifiers<'db>,
        AttributeKind,
        Option<DescriptorGetCallContext<'db>>,
    ) {
        if let PlaceAndQualifiers {
            place:
                Place::Defined(DefinedPlace {
                    ty,
                    origin,
                    definedness,
                    public_type_policy,
                    provenance,
                }),
            qualifiers,
        } = attribute
            && let Some(fallback) = ty.materialized_divergent_fallback()
        {
            return Self::try_call_dunder_get_on_attribute(
                db,
                env,
                Place::Defined(DefinedPlace {
                    ty: fallback,
                    origin,
                    definedness,
                    public_type_policy,
                    provenance,
                })
                .with_qualifiers(qualifiers),
                instance,
                owner,
            );
        }

        if attribute
            .qualifiers
            .contains(TypeQualifiers::STORED_ON_INSTANCE)
        {
            return (attribute, AttributeKind::NormalOrNonDataDescriptor, None);
        }

        let (member, kind, error) = match attribute {
            // A directly dynamic attribute could be a data descriptor even though we cannot see
            // its methods. Preserve that uncertainty, along with the existing bottom and cycle
            // behavior, without performing member lookups that cannot add information.
            PlaceAndQualifiers {
                place:
                    Place::Defined(DefinedPlace {
                        ty: Type::Dynamic(_) | Type::Divergent(_) | Type::Never,
                        ..
                    }),
                qualifiers: _,
            } => (attribute, AttributeKind::DataDescriptor, None),

            PlaceAndQualifiers {
                place:
                    Place::Defined(DefinedPlace {
                        ty: Type::Union(union),
                        origin,
                        definedness: boundness,
                        public_type_policy,
                        provenance: attribute_provenance,
                    }),
                qualifiers,
            } => {
                let mut all_data_descriptors = true;
                let mut error = None;
                let place = union
                    .map_with_boundness(db, env, |elem| {
                        let result = elem
                            .try_call_dunder_get(db, env, instance, owner)
                            .unwrap_or_else(|failure| {
                                error = error.or(Some(failure.context));
                                Some(failure.fallback())
                            });
                        let ty = match result {
                            Some(DescriptorGetResult { return_type, kind }) => {
                                all_data_descriptors &= kind.is_data();
                                return_type
                            }
                            None => {
                                all_data_descriptors = false;
                                *elem
                            }
                        };

                        Place::Defined(DefinedPlace {
                            ty,
                            origin,
                            definedness: boundness,
                            public_type_policy,
                            provenance: attribute_provenance,
                        })
                    })
                    .with_qualifiers(qualifiers);

                let kind = if all_data_descriptors {
                    AttributeKind::DataDescriptor
                } else {
                    AttributeKind::NormalOrNonDataDescriptor
                };

                (place, kind, error)
            }

            attribute @ PlaceAndQualifiers {
                place:
                    Place::Defined(DefinedPlace {
                        ty: Type::Intersection(intersection),
                        origin,
                        definedness,
                        public_type_policy,
                        provenance: attribute_provenance,
                    }),
                qualifiers,
            } => {
                let mut error = None;
                let place = if intersection.positive(db).is_empty() {
                    attribute
                } else {
                    intersection
                        .map_with_boundness(db, env, |elem| {
                            let ty = elem
                                .try_call_dunder_get(db, env, instance, owner)
                                .unwrap_or_else(|failure| {
                                    error = error.or(Some(failure.context));
                                    Some(failure.fallback())
                                })
                                .map_or(*elem, |result| result.return_type);
                            Place::Defined(DefinedPlace {
                                ty,
                                origin,
                                definedness,
                                public_type_policy,
                                provenance: attribute_provenance,
                            })
                        })
                        .with_qualifiers(qualifiers)
                };
                (
                    place,
                    // TODO: Discover data descriptors in intersections without decomposing the
                    // descriptor return type into an unsound intersection.
                    AttributeKind::NormalOrNonDataDescriptor,
                    error,
                )
            }

            PlaceAndQualifiers {
                place:
                    Place::Defined(DefinedPlace {
                        ty: attribute_ty,
                        origin,
                        definedness: boundness,
                        public_type_policy,
                        provenance,
                    }),
                qualifiers: _,
            } => {
                let mut error = None;
                let result = attribute_ty
                    .try_call_dunder_get(db, env, instance, owner)
                    .unwrap_or_else(|failure| {
                        error = Some(failure.context);
                        Some(failure.fallback())
                    });
                if let Some(DescriptorGetResult { return_type, kind }) = result {
                    (
                        Place::Defined(DefinedPlace {
                            ty: return_type,
                            origin,
                            definedness: boundness,
                            public_type_policy,
                            provenance,
                        })
                        .into(),
                        kind,
                        error,
                    )
                } else {
                    (attribute, AttributeKind::NormalOrNonDataDescriptor, None)
                }
            }

            _ => (attribute, AttributeKind::NormalOrNonDataDescriptor, None),
        };

        (member, kind, error)
    }

    /// Looks for a concrete `__set__` or `__delete__` method. A type such as `type[Any]`
    /// can hold a data descriptor without declaring either method.
    fn has_data_descriptor_method(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        matches!(self, Type::PropertyInstance(_) | Type::SlotDescriptor(_))
            || ["__set__", "__delete__"].into_iter().any(|name| {
                !self
                    .class_member_with_policy(db, env, name, MemberLookupPolicy::REQUIRE_CONCRETE)
                    .is_undefined()
            })
    }

    /// Returns whether this type is a data descriptor, i.e. defines `__set__` or `__delete__`.
    /// If this type is a union, requires all elements of union to be data descriptors.
    /// A directly dynamic type is treated as a data descriptor because it could inhabit one.
    fn is_data_descriptor(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        self.is_data_descriptor_impl(db, env.program(db), false)
    }

    /// Returns whether this type should be considered a possible data descriptor.
    /// If this type is a union, returns true if _any_ element is a data descriptor.
    /// This is used to determine whether an attribute assignment is valid for narrowing.
    /// For practical convenience, dynamic union elements are not considered possible data
    /// descriptors here, because doing so would disable narrowing too frequently.
    fn may_be_data_descriptor(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        self.is_data_descriptor_impl(db, env.program(db), true)
    }

    /// Returns whether this type is known not to be a data descriptor.
    ///
    /// Descriptor uncertainty propagates through outer unions, intersections, and aliases.
    /// `TypeForm` values and inexact `type[...]` values are also uncertain because their bounds
    /// describe the represented instance types, not the runtime values whose metaclasses determine
    /// descriptor behavior.
    fn is_definitely_non_data_descriptor(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> bool {
        self.is_definitely_non_data_descriptor_impl(db, env.program(db))
    }

    // Recursive aliases use `true`, the identity for the all-of classifications above.
    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, _, _, _, _| true,
        heap_size=ruff_memory_usage::heap_size
    )]
    fn is_definitely_non_data_descriptor_impl(
        self,
        db: &'db dyn Db,
        program: Program<'db>,
    ) -> bool {
        let env = &ProgramEnvironment::from_program(program);
        match self {
            Type::Dynamic(_) | Type::Divergent(_) | Type::TypeVar(_) => false,
            Type::Union(union) => union
                .elements(db)
                .iter()
                .all(|ty| ty.is_definitely_non_data_descriptor_impl(db, program)),
            Type::Intersection(intersection) => intersection
                .iter_positive(db)
                .all(|ty| ty.is_definitely_non_data_descriptor_impl(db, program)),
            Type::TypeAlias(alias) => alias
                .value_type(db)
                .is_definitely_non_data_descriptor_impl(db, program),
            Type::Recursive(recursive) => recursive.unfold(db, env).is_unchanged_or(|unfolded| {
                unfolded.is_definitely_non_data_descriptor_impl(db, program)
            }),
            Type::NominalInstance(instance) if instance.has_known_class(db, KnownClass::Type) => {
                false
            }
            Type::TypeForm(_) | Type::SubclassOf(_) => false,
            _ => !self.may_be_data_descriptor(db, env),
        }
    }

    // Definite data descriptors use an all-of union fold; possible data descriptors use any-of.
    // Seed recursive aliases with the corresponding identity value.
    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, _, _, _, _, any_of_union: bool| !any_of_union,
        heap_size=ruff_memory_usage::heap_size
    )]
    fn is_data_descriptor_impl(
        self,
        db: &'db dyn Db,
        program: Program<'db>,
        any_of_union: bool,
    ) -> bool {
        let env = &ProgramEnvironment::from_program(program);
        match self {
            Type::Dynamic(_) => !any_of_union,
            Type::SubclassOf(_) if self.dynamic_descriptor_type().is_some() => true,
            Type::Never => true,
            Type::Union(union) if any_of_union => union
                .elements(db)
                .iter()
                .any(|ty| ty.is_data_descriptor_impl(db, program, any_of_union)),
            Type::Union(union) => union
                .elements(db)
                .iter()
                .all(|ty| ty.is_data_descriptor_impl(db, program, any_of_union)),
            Type::Intersection(intersection) => intersection
                .iter_positive(db)
                .any(|ty| ty.is_data_descriptor_impl(db, program, any_of_union)),
            Type::TypeAlias(alias) => {
                alias
                    .value_type(db)
                    .is_data_descriptor_impl(db, program, any_of_union)
            }
            Type::Recursive(recursive) => recursive
                .unfold(db, env)
                .map(|unfolded| unfolded.is_data_descriptor_impl(db, program, any_of_union))
                .unwrap_or(!any_of_union),
            _ => self.has_data_descriptor_method(db, env),
        }
    }

    /// Implementation of the descriptor protocol.
    ///
    /// This method roughly performs the following steps:
    ///
    /// - Look up the attribute `name` on the meta-type of `self`. Call the result `meta_attr`.
    /// - Call `__get__` on the meta-type of `meta_attr`, if it exists. If the call succeeds,
    ///   replace `meta_attr` with the result of the call. Also check if `meta_attr` is a *data*
    ///   descriptor by testing if `__set__` or `__delete__` exist.
    /// - If `meta_attr` is a data descriptor, return it.
    /// - Otherwise, if `fallback` is bound, return `fallback`.
    /// - Otherwise, return `meta_attr`.
    ///
    /// In addition to that, we also handle various cases of possibly-unbound symbols and fall
    /// back to lower-precedence stages of the descriptor protocol by building union types.
    fn invoke_descriptor_protocol(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        key: MemberLookupKey<'db>,
        receiver: Type<'db>,
        fallback: MemberLookupResult<'db>,
        policy: InstanceFallbackShadowsNonDataDescriptor,
    ) -> MemberLookupResult<'db> {
        let meta_attr_plain =
            Self::instance_lookup_class_member_with_policy(db, env, key, receiver);
        Self::resolve_descriptor_access(db, env, meta_attr_plain, receiver, fallback, policy)
    }

    /// Apply descriptor precedence to already-resolved class and instance members.
    ///
    /// Override checks supply one owner's declarations here, retaining the same descriptor,
    /// slot, and instance-storage behavior as ordinary access without looking up an override.
    fn resolve_descriptor_access(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        meta_attr_plain: PlaceAndQualifiers<'db>,
        receiver: Type<'db>,
        fallback: MemberLookupResult<'db>,
        policy: InstanceFallbackShadowsNonDataDescriptor,
    ) -> MemberLookupResult<'db> {
        let meta_attr_ty = meta_attr_plain.place.ignore_possibly_undefined();
        // Preserve the receiver's type variables and all its narrowed class constraints.
        let owner = receiver.to_meta_type(db, env);
        let (
            PlaceAndQualifiers {
                place: meta_attr,
                qualifiers: meta_attr_qualifiers,
            },
            meta_attr_kind,
            meta_attr_error,
        ) = Self::try_call_dunder_get_on_attribute(db, env, meta_attr_plain, Some(receiver), owner);

        let meta_attr_error = meta_attr_error.map(MemberLookupErrorKind::DescriptorGet);
        let meta_properties = meta_attr_ty.and_then(|ty| ty.property_deprecations(db));
        let fallback_error = fallback.err().map(|error| error.kind(db));
        let fallback_member = fallback.unwrap_or_else(|error| error.fallback_member(db));
        let fallback_properties = fallback_member.deprecated_properties(db);
        let fallback_member = fallback_member.member(db);

        // We do explicitly allow instance attributes to shadow methods defined on the class.
        // If we see a definitely-bound meta-attribute (the method), and if the fallback is
        // an instance attribute (e.g. `self.method = ...`) with a compatible type, we pretend
        // that there is no fallback, i.e. attribute lookup simply yields the meta-attribute
        // (the actual method on the class).
        let fallback_member = if meta_attr.is_definitely_bound()
            && let Place::Defined(DefinedPlace { origin, ty, .. }) = fallback_member.place
            && !origin.is_declared()
            && let Some(contract) =
                meta_attr_ty.and_then(|method| method.method_shadowing_contract(db, env, receiver))
            && ty.is_assignable_to(db, env, contract)
        {
            PlaceAndQualifiers::unbound()
        } else {
            fallback_member
        };

        // A slot stores the same instance attribute described by the receiver's declarations.
        // Unlike an arbitrary data descriptor, its inherited getter must not hide a more precise
        // declaration established by the receiver's class.
        if matches!(meta_attr, Place::Defined(_))
            && matches!(meta_attr_ty, Some(Type::SlotDescriptor(_)))
            && !fallback_member.place.is_undefined()
        {
            return fallback;
        }

        let PlaceAndQualifiers {
            place: fallback,
            qualifiers: fallback_qualifiers,
        } = fallback_member;

        match (meta_attr, meta_attr_kind, fallback) {
            // The fallback type is unbound, so we can just return `meta_attr` unconditionally,
            // no matter if it's data descriptor, a non-data descriptor, or a normal attribute.
            (meta_attr @ Place::Defined(_), _, Place::Undefined) => member_lookup_result(
                db,
                meta_attr.with_qualifiers(meta_attr_qualifiers),
                meta_attr_error,
                meta_properties,
            ),

            // `meta_attr` is the return type of a data descriptor and definitely bound, so we
            // return it.
            (
                meta_attr @ Place::Defined(DefinedPlace {
                    definedness: Definedness::AlwaysDefined,
                    ..
                }),
                AttributeKind::DataDescriptor,
                _,
            ) => member_lookup_result(
                db,
                meta_attr.with_qualifiers(meta_attr_qualifiers),
                meta_attr_error,
                meta_properties,
            ),

            // `meta_attr` is the return type of a data descriptor, but the attribute on the
            // meta-type is possibly-unbound. This means that we "fall through" to the next
            // stage of the descriptor protocol and union with the fallback type.
            (
                Place::Defined(DefinedPlace {
                    ty: meta_attr_ty,
                    origin: meta_origin,
                    definedness: Definedness::PossiblyUndefined,
                    provenance: meta_attr_provenance,
                    ..
                }),
                AttributeKind::DataDescriptor,
                Place::Defined(DefinedPlace {
                    ty: fallback_ty,
                    origin: fallback_origin,
                    definedness: fallback_boundness,
                    public_type_policy: fallback_public_type_policy,
                    provenance: fallback_provenance,
                }),
            ) => member_lookup_result(
                db,
                Place::Defined(DefinedPlace {
                    ty: UnionType::from_two_elements(db, env, meta_attr_ty, fallback_ty),
                    origin: meta_origin.merge(fallback_origin),
                    definedness: fallback_boundness,
                    public_type_policy: fallback_public_type_policy,
                    provenance: fallback_provenance.or(meta_attr_provenance),
                })
                .with_qualifiers(meta_attr_qualifiers.union(fallback_qualifiers)),
                meta_attr_error.or(fallback_error),
                union_deprecated_properties(db, meta_properties, fallback_properties),
            ),

            // `meta_attr` is *not* a data descriptor. This means that the `fallback` type has
            // now the highest priority. However, we only return the pure `fallback` type if the
            // policy allows it. When invoked on class objects, the policy is set to `Yes`, which
            // means that class-level attributes (the fallback) can shadow non-data descriptors
            // on metaclasses. However, for instances, the policy is set to `No`, because we do
            // allow instance-level attributes to shadow class-level non-data descriptors. This
            // would require us to statically infer if an instance attribute is always set, which
            // is something we currently don't attempt to do.
            //
            // basedpython: except for an attribute known to be stored on the instance, such as
            // a field a dataclass's synthesized `__init__` assigns (see
            // `StaticClassLiteral::stored_field_type`)
            (
                Place::Defined(_),
                AttributeKind::NormalOrNonDataDescriptor,
                fallback @ Place::Defined(DefinedPlace {
                    definedness: Definedness::AlwaysDefined,
                    ..
                }),
            ) if policy == InstanceFallbackShadowsNonDataDescriptor::Yes
                || fallback_qualifiers.contains(TypeQualifiers::STORED_ON_INSTANCE) =>
            {
                member_lookup_result(
                    db,
                    fallback.with_qualifiers(fallback_qualifiers),
                    fallback_error,
                    fallback_properties,
                )
            }

            // `meta_attr` is *not* a data descriptor. The `fallback` symbol is either possibly
            // unbound or the policy argument is `No`. In both cases, the `fallback` type does
            // not completely shadow the non-data descriptor, so we build a union of the two.
            (
                Place::Defined(DefinedPlace {
                    ty: meta_attr_ty,
                    origin: meta_origin,
                    definedness: meta_attr_boundness,
                    provenance: meta_attr_provenance,
                    ..
                }),
                AttributeKind::NormalOrNonDataDescriptor,
                Place::Defined(DefinedPlace {
                    ty: fallback_ty,
                    origin: fallback_origin,
                    definedness: fallback_boundness,
                    public_type_policy: fallback_public_type_policy,
                    provenance: fallback_provenance,
                }),
            ) => member_lookup_result(
                db,
                Place::Defined(DefinedPlace {
                    ty: UnionType::from_two_elements(db, env, meta_attr_ty, fallback_ty),
                    origin: meta_origin.merge(fallback_origin),
                    definedness: meta_attr_boundness.max(fallback_boundness),
                    public_type_policy: fallback_public_type_policy,
                    provenance: fallback_provenance.or(meta_attr_provenance),
                })
                .with_qualifiers(meta_attr_qualifiers.union(fallback_qualifiers)),
                meta_attr_error.or(fallback_error),
                union_deprecated_properties(db, meta_properties, fallback_properties),
            ),

            // If the attribute is not found on the meta-type, we simply return the fallback.
            (Place::Undefined, _, fallback) => member_lookup_result(
                db,
                fallback.with_qualifiers(fallback_qualifiers),
                fallback_error,
                fallback_properties,
            ),
        }
    }

    /// Access an attribute of this type, potentially invoking the descriptor protocol.
    /// Corresponds to `getattr(<object of type 'self'>, name)`.
    ///
    /// See also: [`Type::static_member`]
    ///
    #[must_use]
    pub(crate) fn member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> PlaceAndQualifiers<'db> {
        self.try_member_lookup(db, env, name)
            .unwrap_or_else(|error| error.fallback_member(db))
            .member(db)
    }

    /// Performs member lookup while retaining errors from implicit attribute-access methods.
    fn try_member_lookup(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> MemberLookupResult<'db> {
        self.member_lookup_with_policy_and_receiver(
            db,
            env,
            name,
            MemberLookupPolicy::default(),
            None,
        )
    }

    /// Variance accounts for aliases without expanding recursive specializations and ignores
    /// parameters used only in bivariant positions, such as unused type alias arguments.
    fn depends_on_type_parameters(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        generic_context: GenericContext<'db>,
    ) -> bool {
        generic_context.variables(db).any(|typevar| {
            self.variance_of(db, env, typevar.identity(db)).evaluate(db)
                != TypeVarVariance::Bivariant
        })
    }

    /// Whether class access exposes an instance attribute whose type depends on the class's
    /// type parameters. Specializing a class does not give it separate attribute storage:
    /// `Box[int].value` and `Box[str].value` both refer to `Box.value` at runtime.
    /// A `type[Box[int]]` receiver can refer to a concrete subclass with its own attributes,
    /// so this restriction only applies to class literals and generic aliases.
    /// basedpython: the same type seen through `projections`, when it is a generic instance whose
    /// parameters they line up with.
    ///
    /// Substituting into a generic rebuilds its specialization from the arguments, which is where
    /// a use-site projection would otherwise be dropped.
    fn with_use_site_projections(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        projections: &[Option<ruff_python_ast::helpers::UseSiteVariance>],
    ) -> Self {
        if projections.iter().all(Option::is_none) {
            return self;
        }
        let Some(instance) = self.as_nominal_instance() else {
            return self;
        };
        let ClassType::Generic(alias) = instance.class(db, env) else {
            return self;
        };
        let specialization = alias.specialization(db);
        if specialization.types(db).len() != projections.len() {
            return self;
        }
        let projected =
            specialization.with_projections(db, projections.to_vec().into_boxed_slice());
        Type::instance(
            db,
            env,
            ClassType::Generic(GenericAlias::new(db, alias.origin(db), projected)),
        )
    }

    /// basedpython: whether this type is a *view* of a generic instance rather than the plain
    /// instance — `list[out int]`, which its holder has undertaken only to read.
    ///
    /// A projection changes what the members of the object offer, not which object it is, so
    /// anything asking whether a type *is* something has to see past it.
    fn has_use_site_projection(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        self.union_elements(db).any(|element| {
            let Some(instance) = element.as_nominal_instance() else {
                return false;
            };
            let ClassType::Generic(alias) = instance.class(db, env) else {
                return false;
            };
            alias
                .specialization(db)
                .projections(db)
                .iter()
                .any(Option::is_some)
        })
    }

    fn has_generic_instance_attribute(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> bool {
        let class = match self {
            Type::Union(union) => {
                return union
                    .elements(db)
                    .iter()
                    .any(|element| element.has_generic_instance_attribute(db, env, name));
            }
            Type::ClassLiteral(class) => class,
            Type::GenericAlias(alias) => alias.origin(db),
            _ => return false,
        };
        let Some(generic_context) = class
            .as_static()
            .and_then(|class| class.generic_context(db))
        else {
            return false;
        };
        // A metaclass data descriptor takes precedence over the instance declaration.
        if class
            .metaclass(db)
            .find_name_in_mro_with_policy(db, env, name, MemberLookupPolicy::default())
            .and_then(|member| member.place.ignore_possibly_undefined())
            .is_some_and(|ty| ty.is_data_descriptor(db, env))
        {
            return false;
        }
        let member = Type::from(class.identity_specialization(db)).class_object_member(
            db,
            env,
            name,
            MemberLookupPolicy::default(),
        );
        let Place::Defined(DefinedPlace {
            ty,
            origin: TypeOrigin::Declared,
            ..
        }) = member.place
        else {
            return false;
        };
        if member.is_class_var() {
            return false;
        }
        let ty = ty.expand_top_level_aliases(db, env);
        let alternatives = match &ty {
            Type::Union(union) => union.elements(db),
            _ => std::slice::from_ref(&ty),
        };
        alternatives.iter().any(|ty| {
            // basedpython: a class is not instance storage, and reading one off the class is how
            // it is named. python cannot reach an enclosing class's type parameter from a nested
            // class body, so only a lowered construct puts one here — an enum variant, whose
            // `Tree.Leaf` mentions `Tree`'s own `T` because the variant subclasses the enum.
            if matches!(ty, Type::ClassLiteral(_) | Type::GenericAlias(_)) {
                return false;
            }

            // Synthesized methods bind through `try_call_dunder_get` without necessarily
            // exposing a `__get__` member on their meta-type.
            if let Type::Callable(callable) = ty
                && callable.is_method_like(db)
            {
                return false;
            }

            // Descriptors define their own class-access behavior, but do not exempt other
            // alternatives in a union from the restriction on generic instance storage.
            ty.class_member(db, env, "__get__").is_undefined()
                && ty.depends_on_type_parameters(db, env, generic_context)
        })
    }

    /// Similar to [`Type::member`], but allows the caller to specify what policy should be used
    /// when looking up attributes. See [`MemberLookupPolicy`] for more information.
    pub(crate) fn member_lookup_with_policy(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        policy: MemberLookupPolicy,
    ) -> PlaceAndQualifiers<'db> {
        self.member_lookup_with_policy_and_receiver(db, env, name, policy, None)
            .unwrap_or_else(|error| error.fallback_member(db))
            .member(db)
    }

    /// Perform member lookup while optionally binding descriptors and `Self` to a more precise
    /// receiver than the type whose members are being searched.
    ///
    /// Intersection member lookup searches each positive element separately, but the resulting
    /// attribute is still bound to the full intersection.
    fn member_lookup_with_policy_and_receiver(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        policy: MemberLookupPolicy,
        receiver: Option<Type<'db>>,
    ) -> MemberLookupResult<'db> {
        #[salsa::tracked(
            returns(copy),
            cycle_initial=|_, id, _, _| Place::bound(Type::divergent(id)).into(),
            cycle_fn=|db, cycle, previous: &MemberLookupResult<'db>, member: MemberLookupResult<'db>, key: MemberLookupKey<'db>| {
                cycle_normalized_member_lookup(db, &ProgramEnvironment::from_program(key.program(db)), member, *previous, cycle)
            },
            heap_size=ruff_memory_usage::heap_size
        )]
        fn member_lookup_with_policy_inner<'db>(
            db: &'db dyn Db,
            key: MemberLookupKey<'db>,
        ) -> MemberLookupResult<'db> {
            member_lookup_with_policy_impl(db, key, None)
        }

        #[salsa::tracked(
            returns(copy),
            cycle_initial=|_, id, _, _, _| Place::bound(Type::divergent(id)).into(),
            cycle_fn=|db, cycle, previous: &MemberLookupResult<'db>, member: MemberLookupResult<'db>, key: MemberLookupKey<'db>, _| {
                cycle_normalized_member_lookup(db, &ProgramEnvironment::from_program(key.program(db)), member, *previous, cycle)
            },
            heap_size=ruff_memory_usage::heap_size
        )]
        fn member_lookup_with_policy_and_receiver_inner<'db>(
            db: &'db dyn Db,
            key: MemberLookupKey<'db>,
            receiver: Type<'db>,
        ) -> MemberLookupResult<'db> {
            member_lookup_with_policy_impl(db, key, Some(receiver))
        }

        fn member_lookup_with_policy_impl<'db>(
            db: &'db dyn Db,
            key: MemberLookupKey<'db>,
            receiver: Option<Type<'db>>,
        ) -> MemberLookupResult<'db> {
            /// Widen a class literal `<class 'C'>` to `type[C]` when this attribute read can
            /// produce a different class.
            fn promote_attribute_class_literals<'db>(
                db: &'db dyn Db,
                env: &ProgramEnvironment<'db>,
                lookup_ty: Type<'db>,
                result: MemberLookupResult<'db>,
            ) -> MemberLookupResult<'db> {
                let member = result
                    .unwrap_or_else(|error| error.fallback_member(db))
                    .member(db);
                let should_promote = if member.qualifiers.contains(TypeQualifiers::NESTED_CLASS) {
                    // A final class fixes which nested class its instances see. A final protocol
                    // can still have structural implementations with different nested classes.
                    !lookup_ty
                        .nominal_class(db, env)
                        .is_some_and(|class| class.is_final(db) && !class.is_protocol(db))
                } else {
                    matches!(
                        member.place,
                        Place::Defined(DefinedPlace {
                            origin: TypeOrigin::Inferred,
                            ..
                        })
                    )
                };

                if should_promote && !member.qualifiers.contains(TypeQualifiers::FINAL) {
                    map_member_lookup_type(db, result, |ty| ty.promote_class_literals(db, env))
                } else {
                    result
                }
            }

            fn instance_like_member_lookup<'db>(
                db: &'db dyn Db,
                env: &ProgramEnvironment<'db>,
                key: MemberLookupKey<'db>,
                receiver: Type<'db>,
            ) -> MemberLookupResult<'db> {
                let this = key.ty(db);
                let name = key.name(db);
                let name_str = name.as_str();

                let enum_class = match this {
                    Type::LiteralValue(literal) => literal
                        .as_enum()
                        .map(|enum_literal| enum_literal.enum_class_literal(db)),
                    _ => this
                        .nominal_class(db, env)
                        .and_then(|class| class.class_literal(db).into_enum_class(db)),
                };
                let class_member = match enum_class {
                    Some(class) if matches!(name_str, "name" | "_name_" | "value" | "_value_") => {
                        let Some(overridden) =
                            enums::enum_attribute_override(db, env, class, name_str)
                        else {
                            let member = this.as_enum_literal().map(|literal| literal.name(db));
                            let ty = class.instance_attribute_type(db, env, name_str, member);
                            return ty
                                .map(|ty| ty.bind_self_typevars_for_lookup(db, env, this, receiver))
                                .map_or_default(Place::bound)
                                .into();
                        };
                        overridden
                    }
                    // Enum members can be accessed through enum instances and other enum members,
                    // e.g. `answer.YES` or `Answer.YES.NO`.
                    Some(class) if let Some(member) = class.member_type(db, env, name) => {
                        return Place::bound(member).into();
                    }
                    _ => Type::instance_lookup_class_member_with_policy(db, env, key, receiver),
                };
                let fallback = this.instance_member(db, env, name_str);
                // basedpython: a field the `__init__` an instance runs stores in its `__dict__`
                // is always there, and shadows a non-data descriptor on the class. that is only
                // known of an instance of exactly the class, as a subclass may provide its own
                // `__init__`, so for any other the read may find either
                let nominal_class = this.nominal_class(db, env);
                let fallback = match nominal_class
                    .and_then(|class| class.stored_field_type(db, env, name_str))
                {
                    Some(stored) => {
                        let is_exact = key.policy(db).contains(MemberLookupPolicy::EXACT_RECEIVER)
                            || nominal_class.is_some_and(|class| class.is_final(db));
                        let qualifiers = if is_exact {
                            fallback.qualifiers | TypeQualifiers::STORED_ON_INSTANCE
                        } else {
                            fallback.qualifiers
                        };
                        Place::declared(stored).with_qualifiers(qualifiers)
                    }
                    None => fallback,
                };
                let result = Type::resolve_descriptor_access(
                    db,
                    env,
                    class_member,
                    receiver,
                    fallback.into(),
                    InstanceFallbackShadowsNonDataDescriptor::No,
                );

                if result
                    .unwrap_or_else(|error| error.fallback_member(db))
                    .member(db)
                    .is_class_var()
                    && this.is_typed_dict()
                {
                    // `ClassVar`s on `TypedDictFallback` cannot be accessed on inhabitants of `SomeTypedDict`.
                    // They can only be accessed on `SomeTypedDict` directly.
                    return Place::Undefined.into();
                }

                let result = this.fallback_to_getattr(db, env, name, result, key.policy(db));
                let result = map_member_lookup_type(db, result, |ty| {
                    ty.bind_self_typevars(db, env, receiver)
                });
                promote_attribute_class_literals(db, env, this, result)
            }

            let program = key.program(db);
            let env = &ProgramEnvironment::from_program(program);
            let this = key.ty(db);
            let name = key.name(db);
            let name_str = name.as_str();
            let policy = key.policy(db);

            tracing::trace!(
                "member_lookup_with_policy: {}.{}",
                this.display(db, env),
                name
            );
            if let Some(fallback) = this.materialized_divergent_fallback() {
                return fallback
                    .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver);
            }

            match this {
                Type::Overlapping(overlapping) => overlapping
                    .value_type(db, env)
                    .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver),
                Type::Restricted(restricted) => {
                    let policy = if restricted.modifier(db) == TypeModifier::Final {
                        policy | MemberLookupPolicy::EXACT_RECEIVER
                    } else {
                        policy
                    };
                    restricted
                        .value_type(db)
                        .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver)
                }
                // basedpython: the deferral stands for the value, so it is the receiver the
                // lookup binds — the same way a type parameter is, rather than the bound it
                // resolves through. that is what lets `x.foo().foo()` stay one symbolic chain
                Type::Deferred(deferred) => deferred
                    .reduced(db, env)
                    .member_lookup_with_policy_and_receiver(
                        db,
                        env,
                        name_str,
                        policy,
                        Some(receiver.unwrap_or(this)),
                    ),
                Type::Recursive(recursive) => recursive
                    .unfold(db, env)
                    .map(|unfolded| {
                        unfolded.member_lookup_with_policy_and_receiver(
                            db, env, name_str, policy, receiver,
                        )
                    })
                    .unwrap_or(Place::bound(Type::unknown()).into()),
                Type::RecursiveVar(_) => {
                    unreachable!("semantic operation on an unbound recursive variable")
                }
                Type::Union(union) => {
                    let mut error = None;
                    let mut properties = None;
                    let member = union.map_with_boundness_and_qualifiers(db, env, |elem| {
                        // Consider a method call on an object of type `T: E1 | E2`:
                        //
                        // ```py
                        // from typing import Self, reveal_type
                        //
                        // class E1:
                        //     def f(self) -> list[Self]:
                        //         return [self]
                        //
                        // class E2:
                        //     def f(self) -> set[Self]:
                        //         return {self}
                        //
                        // def _[T: E1 | E2](obj: T):
                        //     reveal_type(obj.f())
                        // ```
                        //
                        // For `T: E1 | E2`, we can't bind `E1.f` to the full receiver type `T`,
                        // since that would invalidate the implicit `self: Self` annotation of
                        // `E1.f`, with `Self: E1`. But we can observe that `T = T & (E1 | E2)`:
                        // `T` is a subtype of `E1 | E2` due to its bound, so intersecting the two
                        // just gives us `T`. Expanding this gives `T = (T & E1) | (T & E2)`.
                        //
                        // On the first union element, we can bind `E1.f` to a receiver of type
                        // `T & E1`, which is accepted by `Self: E1`, and similarly for `E2.f`.
                        // In this example, the result is `list[T & E1] | set[T & E2]`.
                        //
                        // The `Type::TypeVar` match arm below delegates member lookup to the
                        // type variable's upper bound (`E1 | E2` in this example), preserving
                        // the original receiver (`T`). Here, we distribute lookup over the union
                        // and intersect each member with that receiver to obtain `T & E1`
                        // and `T & E2`, respectively.
                        let result = lookup_member_on_union_element(
                            db, env, *elem, name_str, policy, receiver,
                        );
                        error = error.or_else(|| result.err().map(|error| error.kind(db)));
                        let member = result.unwrap_or_else(|error| error.fallback_member(db));
                        properties = union_deprecated_properties(
                            db,
                            properties,
                            member.deprecated_properties(db),
                        );
                        member.member(db)
                    });
                    member_lookup_result(db, member, error, properties)
                }

                Type::Intersection(intersection) => {
                    if let Some(complement) = intersection.enum_complement(db, env) {
                        enums::member_lookup_for_enum_complement(
                            db, env, complement, name_str, policy,
                        )
                        .into()
                    } else {
                        let receiver = Some(receiver.unwrap_or(this));
                        let mut error = None;
                        let mut properties: Option<PropertyDeprecations<'db>> = None;
                        let mut all_deprecated = true;
                        let member =
                            intersection.map_with_boundness_and_qualifiers(db, env, |elem| {
                                let result = elem.member_lookup_with_policy_and_receiver(
                                    db, env, name_str, policy, receiver,
                                );
                                error = error.or_else(|| result.err().map(|error| error.kind(db)));
                                let member =
                                    result.unwrap_or_else(|error| error.fallback_member(db));
                                if let Some(deprecated) = member.deprecated_properties(db) {
                                    properties =
                                        Some(properties.map_or(deprecated, |properties| {
                                            properties.intersection(db, deprecated)
                                        }));
                                } else if !member.member(db).place.is_undefined() {
                                    all_deprecated = false;
                                }
                                member.member(db)
                            });
                        member_lookup_result(
                            db,
                            member,
                            error,
                            properties.filter(|_| all_deprecated && !member.place.is_undefined()),
                        )
                    }
                }

                Type::EnumComplement(complement) => {
                    enums::member_lookup_for_enum_complement(db, env, complement, name_str, policy)
                        .into()
                }

                // The member is available as long as *some* materialization has it. This is the
                // intersection face of an unsafe union, and the reason `UnsafeUnion[int, str]`
                // answers both `.imag` and `.upper`.
                Type::UnsafeUnion(unsafe_union) => unsafe_union
                    .map_with_boundness_and_qualifiers(db, env, |elem| {
                        let receiver = Some(receiver.unwrap_or(this));
                        elem.member_lookup_with_policy_and_receiver(
                            db, env, name_str, policy, receiver,
                        )
                        .unwrap_or_else(|error| error.fallback_member(db))
                        .member(db)
                    })
                    .into(),

                Type::Dynamic(..) | Type::Divergent(_) | Type::Never => Place::bound(this).into(),

                _ if name == "__get__" && this.function_like_kind(db).is_some() => {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::FunctionTypeDunderGet(InternedType::new(db, this)),
                    ))
                    .into()
                }
                Type::FunctionLiteral(_) if name == "__call__" => {
                    Place::bound(Type::KnownBoundMethod(KnownBoundMethodType::DunderCall(
                        InternedType::new(db, this),
                    )))
                    .into()
                }
                Type::FunctionLiteral(function)
                    if matches!(name_str, "__func__" | "__wrapped__")
                        && (function.is_staticmethod(db) || function.is_classmethod(db)) =>
                {
                    Place::bound(this.underlying_function(db)).into()
                }
                Type::PropertyInstance(property) if name == "__get__" => Place::bound(
                    Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderGet(property)),
                )
                .into(),
                Type::PropertyInstance(property) if name == "__set__" => Place::bound(
                    Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderSet(property)),
                )
                .into(),
                Type::PropertyInstance(property) if name == "__delete__" => Place::bound(
                    Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderDelete(property)),
                )
                .into(),

                Type::LiteralValue(literal)
                    if name == "startswith"
                        && let Some(string_literal) = literal.as_string() =>
                {
                    Place::bound(Type::KnownBoundMethod(KnownBoundMethodType::StrStartswith(
                        string_literal,
                    )))
                    .into()
                }

                Type::KnownInstance(KnownInstanceType::Range(range)) if name == "__contains__" => {
                    Place::bound(Type::KnownBoundMethod(KnownBoundMethodType::RangeContains(
                        range,
                    )))
                    .into()
                }

                Type::ClassLiteral(class)
                    if name == "lower_bound" && class.is_known(db, KnownClass::ConstraintSet) =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetLowerBound,
                    ))
                    .into()
                }
                Type::ClassLiteral(class)
                    if name == "upper_bound" && class.is_known(db, KnownClass::ConstraintSet) =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetUpperBound,
                    ))
                    .into()
                }
                Type::ClassLiteral(class)
                    if name == "equality" && class.is_known(db, KnownClass::ConstraintSet) =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetEquality,
                    ))
                    .into()
                }
                Type::ClassLiteral(class)
                    if name == "range" && class.is_known(db, KnownClass::ConstraintSet) =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetRange,
                    ))
                    .into()
                }
                Type::ClassLiteral(class)
                    if name == "always" && class.is_known(db, KnownClass::ConstraintSet) =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetAlways,
                    ))
                    .into()
                }
                Type::ClassLiteral(class)
                    if name == "never" && class.is_known(db, KnownClass::ConstraintSet) =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetNever,
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "implies_subtype_of" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetImpliesSubtypeOf(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "satisfies" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetSatisfies(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "exists" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetExists(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "for_all" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetForAll(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "solutions_for" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetSolutionsFor(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "solutions" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetSolutions(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "is_always_satisfied" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetIsAlwaysSatisfied(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "is_never_satisfied" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetIsNeverSatisfied(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "is_trivially_always_satisfied" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetIsTriviallyAlwaysSatisfied(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "is_trivially_never_satisfied" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetIsTriviallyNeverSatisfied(tracked),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::ConstraintSet(tracked))
                    if name == "with_detailed_display" =>
                {
                    Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::ConstraintSetWithDetailedDisplay(tracked),
                    ))
                    .into()
                }

                // introspection dunders on a type parameter carry precise types
                // that only depend on the type parameter itself, not on how
                // typeshed spells the member. resolving them here — rather than
                // in the property `__get__` binding — means they read the same
                // whether typeshed declares them as a `@property` or a `let`
                // attribute
                Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) if name == "__name__" => {
                    Place::bound(typevar_dunder_name(db, env, typevar)).into()
                }
                Type::KnownInstance(KnownInstanceType::TypeVar(typevar)) if name == "__bound__" => {
                    Place::bound(
                        typevar
                            .upper_bound(db, env)
                            .unwrap_or_else(|| Type::none(db, env)),
                    )
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::TypeVar(typevar))
                    if name == "__constraints__" =>
                {
                    Place::bound(Type::heterogeneous_tuple(
                        db,
                        env,
                        typevar.constraints(db, env).into_iter().flatten(),
                    ))
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::TypeVar(typevar))
                    if name == "__default__" =>
                {
                    Place::bound(
                        typevar
                            .default_type(db, env)
                            .unwrap_or_else(|| KnownClass::NoDefaultType.to_instance(db, env)),
                    )
                    .into()
                }
                Type::KnownInstance(KnownInstanceType::TypeAliasType(alias))
                    if name == "__name__" =>
                {
                    Place::bound(type_alias_dunder_name(db, env, alias)).into()
                }

                Type::ClassLiteral(class)
                    if name == "__get__" && class.is_known(db, KnownClass::FunctionType) =>
                {
                    Place::bound(Type::WrapperDescriptor(
                        WrapperDescriptorKind::FunctionTypeDunderGet,
                    ))
                    .into()
                }
                Type::ClassLiteral(_) | Type::GenericAlias(_)
                    if matches!(name_str, "__get__" | "__set__" | "__delete__")
                        && let Some(wrapper @ Type::WrapperDescriptor(_)) = this
                            .find_name_in_mro_with_policy(db, env, name_str, policy)
                            .and_then(|member| member.place.ignore_possibly_undefined()) =>
                {
                    Place::bound(wrapper).into()
                }
                Type::KnownInstance(KnownInstanceType::MethodWrapper(wrapper)) => match name_str {
                    "__func__" | "__wrapped__" => Place::bound(wrapper.wrapped(db)).into(),
                    "__call__" if wrapper.class(db) == KnownClass::Staticmethod => {
                        Place::bound(Type::KnownBoundMethod(KnownBoundMethodType::DunderCall(
                            InternedType::new(db, this),
                        )))
                        .into()
                    }
                    _ => wrapper
                        .instance_fallback(db, env)
                        .member_lookup_with_policy_and_receiver(
                            db, env, name_str, policy, receiver,
                        ),
                },
                Type::BoundMethod(bound_method) => match name_str {
                    "__call__" => Place::bound(Type::KnownBoundMethod(
                        KnownBoundMethodType::DunderCall(InternedType::new(db, this)),
                    ))
                    .into(),
                    "__get__" if env.python_version(db) >= ast::PythonVersion::PY313 => {
                        Place::bound(Type::KnownBoundMethod(
                            KnownBoundMethodType::MethodTypeDunderGet(bound_method),
                        ))
                        .into()
                    }
                    "__self__" => Place::bound(bound_method.self_instance(db)).into(),
                    "__func__" => Place::bound(bound_method.func(db)).into(),
                    _ => {
                        let result = KnownClass::MethodType
                            .to_instance(db, env)
                            .member_lookup_with_policy_and_receiver(
                                db, env, name_str, policy, receiver,
                            );
                        member_lookup_or_fall_back_to(db, env, result, || {
                            // If an attribute is not available on the bound method object,
                            // it will be looked up on the underlying function object. This
                            // changes the lookup object, so do not forward the bound-method
                            // receiver.
                            bound_method
                                .func(db)
                                .member_lookup_with_policy_and_receiver(
                                    db, env, name_str, policy, None,
                                )
                        })
                    }
                },
                Type::KnownBoundMethod(method) => method
                    .class()
                    .to_instance(db, env)
                    .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver),
                Type::WrapperDescriptor(_) => KnownClass::WrapperDescriptorType
                    .to_instance(db, env)
                    .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver),
                Type::DataclassDecorator(_) => KnownClass::FunctionType
                    .to_instance(db, env)
                    .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver),

                Type::Callable(callable)
                    if name_str == "__call__"
                        && (callable.is_function_like(db) || callable.is_staticmethod_like(db)) =>
                {
                    Place::bound(Type::KnownBoundMethod(KnownBoundMethodType::DunderCall(
                        InternedType::new(db, this),
                    )))
                    .into()
                }
                Type::Callable(_) | Type::DataclassTransformer(_) if name_str == "__call__" => {
                    Place::bound(this).into()
                }

                Type::Callable(callable)
                    if matches!(name_str, "__func__" | "__wrapped__")
                        && (callable.is_staticmethod_like(db)
                            || callable.is_classmethod_like(db)) =>
                {
                    Place::bound(this.underlying_function(db)).into()
                }
                Type::Callable(callable) if let Some(class) = callable.runtime_class(db) => class
                    .to_instance(db, env)
                    .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver),

                Type::Callable(_) | Type::DataclassTransformer(_) => Type::object()
                    .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver),

                Type::NominalInstance(instance)
                    if matches!(name_str, "major" | "minor") && instance.is_sys_version_info() =>
                {
                    let python_version = env.python_version(db);
                    let segment = if name == "major" {
                        python_version.major
                    } else {
                        python_version.minor
                    };
                    Place::bound(Type::int_literal(segment.into())).into()
                }

                Type::PropertyInstance(property) if name == "fget" => {
                    Place::bound(property.getter(db).unwrap_or(Type::none(db, env))).into()
                }
                Type::PropertyInstance(property) if name == "fset" => {
                    Place::bound(property.setter(db).unwrap_or(Type::none(db, env))).into()
                }
                Type::PropertyInstance(property) if name == "fdel" => {
                    Place::bound(property.deleter(db).unwrap_or(Type::none(db, env))).into()
                }

                Type::LiteralValue(literal)
                    if literal.is_int() && matches!(name_str, "real" | "numerator") =>
                {
                    Place::bound(this).into()
                }

                Type::LiteralValue(literal)
                    if matches!(name_str, "real" | "numerator")
                        && let Some(bool_value) = literal.as_bool() =>
                {
                    Place::bound(Type::int_literal(i64::from(bool_value))).into()
                }

                Type::ModuleLiteral(module) => module.static_member(db, env, name_str),

                // If a protocol does not include a member and the policy disables falling back to
                // `object`, we return `Place::Undefined` here. This short-circuits attribute lookup
                // before we find the "fallback to attribute access on `object`" logic later on
                // (otherwise we would infer that all synthesized protocols have `__getattribute__`
                // methods, and therefore that all synthesized protocols have all possible attributes.)
                //
                // Note that we could do this for *all* protocols, but it's only *necessary* for synthesized
                // ones, and the standard logic is *probably* more performant for class-based protocols?
                Type::ProtocolInstance(protocol)
                    if protocol.class_origin(db).is_none()
                        && policy.mro_no_object_fallback()
                        && !protocol.interface(db).includes_member(db, name_str) =>
                {
                    Place::Undefined.into()
                }

                // basedpython: a method member of a structural protocol keeps the receiver it
                // was accessed on, the way a class-defined protocol's method does through its
                // bound method — see `protocol_class::symbolic_method_member`
                Type::ProtocolInstance(_) | Type::TypeVar(_)
                    if let Some(member) =
                        protocol_class::symbolic_method_member(db, env, this, name, receiver) =>
                {
                    Place::bound(member).into()
                }

                // This case needs to come before the `no_instance_fallback` catch-all, so that we
                // treat `NewType`s of `float` and `complex` as their special-case union base types.
                // Otherwise we'll look up e.g. `__add__` with a `self` type bound to the `NewType`,
                // which will fail to match e.g. `float.__add__` (because its `self` parameter is just
                // `float` and not `int | float`). However, all other `NewType` cases need to fall
                // through, because we generally do want e.g. methods that return `Self` to return the
                // `NewType`.
                Type::NewTypeInstance(new_type_instance) if this.as_union_like(db).is_some() => {
                    new_type_instance
                        .concrete_base_type(db)
                        .member_lookup_with_policy_and_receiver(db, env, name_str, policy, None)
                }

                Type::TypeAlias(alias) => alias
                    .value_type(db)
                    .member_lookup_with_policy_and_receiver(db, env, name_str, policy, receiver),

                // basedpython: an implicit dunder call resolves the method on the elements of an
                // intersection bound that have class objects, and a structural protocol beside
                // them answers only what none of them states — see
                // `protocol_class::intersected_symbolic_method_member`
                Type::TypeVar(typevar)
                    if policy.no_instance_fallback()
                        && let Some(stated) =
                            typevar.typevar(db).upper_bound(db, env).and_then(|bound| {
                                protocol_class::bound_without_structural_protocols(db, env, bound)
                            }) =>
                {
                    let receiver = receiver.unwrap_or(this);
                    let result = stated.member_lookup_with_policy_and_receiver(
                        db,
                        env,
                        name_str,
                        policy,
                        Some(receiver),
                    );
                    member_lookup_or_fall_back_to(db, env, result, || {
                        protocol_class::intersected_symbolic_method_member(
                            db,
                            env,
                            this,
                            name,
                            Some(receiver),
                        )
                        .map_or_else(
                            || Place::Undefined.into(),
                            |member| Place::bound(member).into(),
                        )
                    })
                }

                Type::TypeVar(typevar)
                    if let Some(bound_or_constraints) =
                        typevar.typevar(db).bound_or_constraints(db, env) =>
                {
                    distribute_member_lookup_over_bound_or_constraints(
                        db,
                        env,
                        bound_or_constraints,
                        receiver.unwrap_or(this),
                        name_str,
                        policy,
                    )
                }

                _ if policy.no_instance_fallback() => {
                    let receiver = receiver.unwrap_or(this);
                    let result = Type::invoke_descriptor_protocol(
                        db,
                        env,
                        key,
                        receiver,
                        Place::Undefined.into(),
                        InstanceFallbackShadowsNonDataDescriptor::No,
                    );
                    let result = map_member_lookup_type(db, result, |ty| {
                        ty.bind_self_typevars(db, env, receiver)
                    });
                    // basedpython: a structural protocol that is one element of a type
                    // parameter's bound has no class object for this lookup to have found the
                    // method on — see `protocol_class::intersected_symbolic_method_member`
                    member_lookup_or_fall_back_to(db, env, result, || {
                        protocol_class::intersected_symbolic_method_member(
                            db,
                            env,
                            this,
                            name,
                            Some(receiver),
                        )
                        .map_or_else(
                            || Place::Undefined.into(),
                            |member| Place::bound(member).into(),
                        )
                    })
                }

                // a keyword-variadic pack shares the `ParamSpec` value representation, so it
                // resolves the same two components — basedpython has no source spelling for
                // them, and the type expression that names one is reported there
                Type::TypeVar(typevar)
                    if typevar.is_parameter_pack(db)
                        && let Some(attr) = ParamSpecAttrKind::from_name(name_str) =>
                {
                    Place::declared(Type::TypeVar(typevar.with_paramspec_attr(db, attr))).into()
                }
                Type::TypeVar(_) => {
                    instance_like_member_lookup(db, env, key, receiver.unwrap_or(this))
                }

                // attrs defines the methods `validator`, `default`, and `converter` on field instances.
                Type::KnownInstance(KnownInstanceType::Field(field))
                    if matches!(name_str, "validator" | "default" | "converter")
                        && field.kind(db).is_attrs() =>
                {
                    Place::bound(dedicated::attrs::generic_identity_function(db, env)).into()
                }

                Type::KnownInstance(KnownInstanceType::FunctoolsPartial(partial))
                    if name_str == "__call__" =>
                {
                    Place::bound(Type::KnownInstance(
                        KnownInstanceType::FunctoolsPartialCall(partial),
                    ))
                    .into()
                }

                Type::KnownInstance(KnownInstanceType::FunctoolsPartialCall(_))
                    if name_str == "__call__" =>
                {
                    Place::bound(this).into()
                }

                Type::KnownInstance(KnownInstanceType::FunctoolsPartial(partial)) => {
                    let wrapped = partial.wrapped(db).inner(db);
                    let nominal_lookup = partial
                        .partial(db)
                        .into_functools_partial_instance(db, env)
                        .member_lookup_with_policy_and_receiver(
                            db, env, name_str, policy, receiver,
                        );
                    if name_str == "func" {
                        match nominal_lookup
                            .unwrap_or_else(|error| error.fallback_member(db))
                            .member(db)
                            .place
                        {
                            Place::Defined(DefinedPlace {
                                origin,
                                definedness,
                                public_type_policy,
                                provenance,
                                ..
                            }) => Place::Defined(DefinedPlace {
                                ty: wrapped,
                                origin,
                                definedness,
                                public_type_policy,
                                provenance,
                            })
                            .into(),
                            Place::Undefined => Place::bound(wrapped).into(),
                        }
                    } else {
                        nominal_lookup
                    }
                }

                Type::NominalInstance(..)
                | Type::ProtocolInstance(..)
                | Type::NewTypeInstance(..)
                | Type::LiteralValue(..)
                | Type::SpecialForm(..)
                | Type::KnownInstance(..)
                | Type::PropertyInstance(..)
                | Type::SlotDescriptor(..)
                | Type::FunctionLiteral(..)
                | Type::AlwaysTruthy
                | Type::AlwaysFalsy
                | Type::TypeIs(..)
                | Type::TypeGuard(..)
                | Type::TypeForm(..)
                | Type::TypedDict(_) => {
                    let receiver = receiver.unwrap_or(this);
                    instance_like_member_lookup(db, env, key, receiver)
                }

                Type::ClassLiteral(..) | Type::GenericAlias(..) | Type::SubclassOf(..) => {
                    // A class-object lookup can originate from a TypeVar bound such as `type[A]`.
                    // Retain that TypeVar as the receiver so `Self` binds to `T'instance`, not `A`,
                    // unless its constraints also include non-class-object types.
                    let receiver = receiver
                        .filter(|receiver| receiver.to_instance_approximation(db, env).is_some())
                        .unwrap_or(this);
                    let enum_class = match this {
                        Type::ClassLiteral(literal) => literal.into_enum_class(db),
                        // a subscripted generic enum still reaches its own members:
                        // `Tree[int].Leaf` is the same value as `Tree.Leaf`, and
                        // reading it off the class instead makes the member a class
                        Type::GenericAlias(alias) => {
                            ClassType::from(alias).class_literal(db).into_enum_class(db)
                        }
                        Type::SubclassOf(subclass_of) => subclass_of
                            .subclass_of()
                            .into_class(db, env)
                            .and_then(|class| class.class_literal(db).into_enum_class(db)),
                        _ => None,
                    };
                    if let Some(enum_class) = enum_class
                        && let Some(member) = enum_class.member_type(db, env, name)
                    {
                        return Place::bound(member).into();
                    }

                    // basedpython: the manager django's `ModelBase` reads off a model's `_meta`
                    if let Some(manager) =
                        dedicated::django::model_meta_manager(db, env, this, name_str)
                    {
                        return Place::bound(manager).into();
                    }

                    let class_attr_plain = this.class_object_member(db, env, name_str, policy);

                    let self_instance = receiver.to_instance_approximation(db, env).expect(
                        "The receiver for a class-object lookup should always be instantiable",
                    );
                    let class_attr_plain = class_attr_plain
                        .map_type(|ty| ty.bind_self_typevars(db, env, self_instance));
                    // basedpython: a manager django contributes to a model is of the model it
                    // is read through
                    let class_attr_plain = class_attr_plain.map_type(|ty| {
                        dedicated::django::manager_read_through_model(
                            db,
                            env,
                            this,
                            self_instance,
                            name_str,
                            ty,
                        )
                        .unwrap_or(ty)
                    });

                    let (class_attr_fallback, _, class_attr_error) =
                        Type::try_call_dunder_get_on_attribute(
                            db,
                            env,
                            class_attr_plain,
                            None,
                            receiver,
                        );

                    let result = Type::invoke_descriptor_protocol(
                        db,
                        env,
                        key,
                        receiver,
                        member_lookup_result(
                            db,
                            class_attr_fallback,
                            class_attr_error.map(MemberLookupErrorKind::DescriptorGet),
                            None,
                        ),
                        InstanceFallbackShadowsNonDataDescriptor::Yes,
                    );

                    // A class is an instance of its metaclass. If attribute lookup on the class
                    // fails, Python falls back to `type(cls).__getattr__` and
                    // `type(cls).__getattribute__` on the metaclass, analogous to how instance
                    // attribute access falls back to `__getattr__`/`__getattribute__` on the
                    // class. `try_call_dunder` adds `NO_INSTANCE_FALLBACK`, which causes the
                    // lookup to hit the catch-all that only checks the meta-type (the metaclass).
                    let result = this.fallback_to_getattr(db, env, name, result, policy);
                    // Unlike a specific class literal, `type[C]` can represent any subclass of
                    // `C`, unless a `TypeVar` upper bound normalizes to a final class.
                    let result = if let Type::SubclassOf(subclass_of) = this
                        && subclass_of.exact_typevar_upper_bound(db, env).is_none()
                    {
                        promote_attribute_class_literals(db, env, this, result)
                    } else {
                        result
                    };

                    // `type[Any]`/`type[Unknown]` are gradual forms with an unknown metaclass
                    // (which is at least `type`). Attributes resolved via `type`'s descriptors
                    // are intersected with the dynamic type to reflect uncertainty about
                    // whether the unknown metaclass overrides them.
                    if let Type::SubclassOf(subclass_of) = this
                        && let SubclassOfInner::Dynamic(dynamic) = subclass_of.subclass_of()
                    {
                        map_member_lookup_type(db, result, |ty| {
                            if ty.is_dynamic() {
                                ty
                            } else {
                                IntersectionType::from_two_elements(
                                    db,
                                    env,
                                    ty,
                                    Type::Dynamic(dynamic),
                                )
                            }
                        })
                    } else {
                        result
                    }
                }

                // Unlike other objects, `super` has a unique member lookup behavior.
                // It's simpler than other objects:
                //
                // 1. Search for the attribute in the MRO, starting just after the pivot class.
                // 2. If the attribute is a descriptor, invoke its `__get__` method.
                Type::BoundSuper(bound_super) => {
                    let owner_attr =
                        bound_super.find_name_in_mro_after_pivot(db, env, name_str, policy);

                    bound_super
                        .try_call_dunder_get_on_attribute(db, env, owner_attr)
                        .unwrap_or_else(|| owner_attr.into())
                }
            }
        }

        if self.materialized_divergent_fallback().is_none() {
            if name == "__class__" {
                return Place::bound(self.dunder_class(db, env)).into();
            }

            if matches!(self, Type::Dynamic(_) | Type::Divergent(_) | Type::Never) {
                return Place::bound(self).into();
            }
        }

        let key = MemberLookupKey::new(db, env.program(db), self, name, policy);
        match receiver {
            Some(receiver) => member_lookup_with_policy_and_receiver_inner(db, key, receiver),
            None => member_lookup_with_policy_inner(db, key),
        }
    }

    /// Return the type of `len()` on a type if it is known more precisely than `int`,
    /// or `None` otherwise.
    ///
    /// In the second case, the return type of `len()` in `typeshed` (`int`)
    /// is used as a fallback.
    fn len(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Option<Type<'db>> {
        fn non_negative_int_literal<'db>(
            db: &'db dyn Db,
            env: &ProgramEnvironment<'db>,
            ty: Type<'db>,
        ) -> Option<Type<'db>> {
            match ty {
                // TODO: Emit diagnostic for non-integers and negative integers
                Type::LiteralValue(literal) => match literal.kind() {
                    LiteralValueTypeKind::Int(value) => (value.as_i64() >= 0).then_some(ty),
                    LiteralValueTypeKind::Bool(value) => Some(Type::int_literal(i64::from(value))),
                    _ => None,
                },
                Type::Union(union) => union.try_map(db, env, |element| {
                    non_negative_int_literal(db, env, *element)
                }),
                _ => None,
            }
        }

        // Eagerly distribute over unions as a fast path to avoid building a large union of bound methods.
        if let Type::Union(union) = self {
            return union.try_map(db, env, |element| element.len(db, env));
        }

        if let Type::KnownInstance(KnownInstanceType::Range(range)) = self {
            return range.len_type(db);
        }

        if let Type::LiteralValue(literal) = self
            && let Some(length) = match literal.kind() {
                LiteralValueTypeKind::String(string) => Some(string.python_len(db)),
                LiteralValueTypeKind::Bytes(bytes) => Some(bytes.python_len(db)),
                _ => None,
            }
        {
            return i64::try_from(length).ok().map(Type::int_literal);
        }

        let return_ty = match self.try_call_dunder(
            db,
            env,
            "__len__",
            CallArguments::none(),
            TypeContext::default(),
        ) {
            Ok(bindings) => bindings.return_type(db, env),
            Err(CallDunderError::PossiblyUnbound { bindings, .. }) => bindings.return_type(db, env),

            // TODO: emit a diagnostic
            Err(CallDunderError::MethodNotAvailable) => return None,
            Err(CallDunderError::CallError(_, bindings, _)) => bindings.return_type(db, env),
        };

        non_negative_int_literal(db, env, return_ty)
    }

    /// If this type is a `ParamSpec` type variable, returns it. Otherwise, returns `None`.
    fn as_paramspec_typevar(self, db: &'db dyn Db) -> Option<Type<'db>> {
        match self {
            Type::TypeVar(tv) if tv.is_paramspec(db) => Some(self),
            _ => None,
        }
    }

    /// Infer the value supplied by `**mapping` for a particular key, or for an unknown key.
    /// Matching a call against overloads can request the same key once per overload.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "Salsa supplies None during cycle recovery"
    )]
    fn unpacked_value_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        key: Option<&str>,
    ) -> Type<'db> {
        #[salsa::tracked(returns(copy), cycle_result=|_, _, _| None, heap_size=ruff_memory_usage::heap_size)]
        fn cached<'db>(db: &'db dyn Db, types: TypePair<'db>) -> Option<Type<'db>> {
            let env = ProgramEnvironment::from_program(types.program(db));
            Some(
                types
                    .first(db)
                    .compute_unpacked_value_type(db, &env, types.second(db)),
            )
        }

        let key = key.map_or_else(Type::unknown, |key| Type::string_literal(db, key));
        // If `__getitem__` unpacks the same mapping in its body, let its return type
        // inference recover the cycle as it would for a direct call.
        cached(db, TypePair::new(db, env.program(db), self, key))
            .unwrap_or_else(|| self.compute_unpacked_value_type(db, env, key))
    }

    fn compute_unpacked_value_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        key: Type<'db>,
    ) -> Type<'db> {
        match self
            .member_lookup_with_policy(
                db,
                env,
                "__getitem__",
                MemberLookupPolicy::NO_INSTANCE_FALLBACK,
            )
            .place
        {
            Place::Defined(DefinedPlace {
                ty: getitem_method,
                definedness: Definedness::AlwaysDefined,
                ..
            }) => getitem_method
                .try_call(db, env, &CallArguments::positional([key]))
                .map_or_else(
                    |_| Type::unknown(),
                    |bindings| bindings.return_type(db, env),
                ),

            _ => Type::unknown(),
        }
    }

    /// Returns the key and value types of this object if it was unpacked using `**`,
    /// or `None` if the object does not support unpacking.
    fn unpack_keys_and_items(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<(Type<'db>, Type<'db>)> {
        match self.expand_top_level_aliases(db, env) {
            // An unknown key can make the `TypedDict.__getitem__` overloads ambiguous,
            // even when we know all possible value types.
            Type::TypedDict(td) => Some((td.key_type(db, env), td.value_type(db, env))),
            Type::Union(union) => {
                let mut keys = UnionBuilder::new(db, env);
                let mut values = UnionBuilder::new(db, env);
                for element in union.elements(db) {
                    let (key, value) = element.unpack_keys_and_items(db, env)?;
                    keys.add_in_place(key);
                    values.add_in_place(value);
                }
                Some((keys.build(), values.build()))
            }
            _ => {
                let policy = MemberLookupPolicy::NO_INSTANCE_FALLBACK;
                let Place::Defined(DefinedPlace {
                    ty: keys_method,
                    definedness: Definedness::AlwaysDefined,
                    ..
                }) = self
                    .member_lookup_with_policy(db, env, "keys", policy)
                    .place
                else {
                    return None;
                };

                let key_ty = keys_method
                    .try_call(db, env, &CallArguments::none())
                    .ok()?
                    .return_type(db, env)
                    .try_iterate(db, env)
                    .ok()?
                    .homogeneous_element_type(db, env);
                Some((key_ty, self.unpacked_value_type(db, env, None)))
            }
        }
    }

    /// Returns a [`Bindings`] that can be used to analyze a call to this type. You must call
    /// [`match_parameters`][Bindings::match_parameters] and [`check_types`][Bindings::check_types]
    /// to fully analyze a particular call site.
    ///
    /// Note that we return a [`Bindings`] for all types, even if the type is not callable.
    /// "Callable" can be subtle for a union type, since some union elements might be callable and
    /// some not. A union is callable if every element type is callable — but even then, the
    /// elements might be inconsistent, such that there's no argument list that's valid for all
    /// elements. It's usually best to only worry about "callability" relative to a particular
    /// argument list, via [`try_call`][Self::try_call] and [`CallErrorKind::NotCallable`].
    fn bindings(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Bindings<'db> {
        self.bindings_for_method_call(db, env, None)
    }

    /// Allows synthesized methods to discard inapplicable overloads before cloning them.
    fn bindings_for_method_call(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        call: Option<&MethodCall<'_>>,
    ) -> Bindings<'db> {
        if let Type::ClassLiteral(ClassLiteral::Static(class)) = self {
            return Self::static_class_bindings(db, env, class);
        }
        self.bindings_inner(db, env, &ActiveRecursionDetector::default(), None, call)
    }

    /// Caches constructors for static classes in their own program.
    /// Keeping this out of line leaves other call frames small.
    #[inline(never)]
    #[expect(
        clippy::unnecessary_wraps,
        reason = "Salsa uses None if constructor preparation participates in a cycle"
    )]
    fn static_class_bindings(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: StaticClassLiteral<'db>,
    ) -> Bindings<'db> {
        #[salsa::tracked(returns(ref), no_eq, cycle_result=|_,_,_| None, heap_size=ruff_memory_usage::heap_size)]
        fn prepared_class_bindings<'db>(
            db: &'db dyn Db,
            class: StaticClassLiteral<'db>,
        ) -> Option<Box<Bindings<'db>>> {
            let env = ProgramEnvironment::from_file(class.program_file(db));
            let class = ClassLiteral::Static(class);
            // Returning a pointer keeps query frames small when a field default
            // constructs another class.
            let mut bindings = Box::new(Type::class_literal_bindings(
                db,
                &env,
                class,
                &ActiveRecursionDetector::default(),
            ));
            bindings.shrink_to_fit();
            Some(bindings)
        }
        // The class alone identifies the template only when the caller uses the class's program.
        if class.program_file(db).program(db) == env.program(db)
            && let Some(bindings) = prepared_class_bindings(db, class)
        {
            // Argument matching and generic freshening mutate the bindings for each call.
            return bindings.as_ref().clone();
        }
        Self::class_literal_bindings(
            db,
            env,
            ClassLiteral::Static(class),
            &ActiveRecursionDetector::default(),
        )
    }

    fn bindings_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        recursion_guard: &ActiveRecursionDetector<Type<'db>>,
    ) -> Bindings<'db> {
        self.bindings_with_receiver(db, env, recursion_guard, None)
    }

    fn bindings_with_receiver(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        recursion_guard: &ActiveRecursionDetector<Type<'db>>,
        receiver: Option<Type<'db>>,
    ) -> Bindings<'db> {
        self.bindings_inner(db, env, recursion_guard, receiver, None)
    }

    fn bindings_inner(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        recursion_guard: &ActiveRecursionDetector<Type<'db>>,
        receiver: Option<Type<'db>>,
        call: Option<&MethodCall<'_>>,
    ) -> Bindings<'db> {
        if let Some(fallback) = self.materialized_divergent_fallback() {
            return fallback.bindings_with_receiver(db, env, recursion_guard, receiver);
        }

        match self {
            Type::Overlapping(overlapping) => overlapping
                .value_type(db, env)
                .bindings_with_receiver(db, env, recursion_guard, receiver),
            Type::Restricted(restricted) => {
                restricted
                    .value_type(db)
                    .bindings_with_receiver(db, env, recursion_guard, receiver)
            }
            Type::Deferred(deferred) => {
                deferred
                    .reduced(db, env)
                    .bindings_with_receiver(db, env, recursion_guard, receiver)
            }
            Type::Recursive(recursive) => recursive
                .unfold(db, env)
                .map(|unfolded| unfolded.bindings_with_receiver(db, env, recursion_guard, receiver))
                .unwrap_or_else(|| CallableBinding::not_callable(self).into()),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::Callable(callable) => {
                CallableBinding::from_overloads(self, callable.signatures(db).iter().cloned())
                    .into()
            }

            Type::TypeVar(bound_typevar) => {
                match bound_typevar.require_bound_or_constraints(db, env) {
                    TypeVarBoundOrConstraints::UpperBound(bound) => {
                        bound.bindings_with_receiver(db, env, recursion_guard, receiver)
                    }
                    TypeVarBoundOrConstraints::Constraints(constraints) => Bindings::from_union(
                        self,
                        constraints.elements(db).iter().map(|ty| {
                            ty.bindings_with_receiver(db, env, recursion_guard, receiver)
                        }),
                    ),
                }
            }

            Type::BoundMethod(bound_method) => {
                let Some(signature) = bound_method.unbound_signatures_with_inferred_return_type(db)
                else {
                    return bound_method
                        .func(db)
                        .try_upcast_to_callable(db, env)
                        .map_or_else(
                            || CallableBinding::not_callable(self).into(),
                            |callables| {
                                // Retain the receiver parameter so ordinary argument checking can
                                // validate the captured class as well as the explicit arguments.
                                Bindings::from_union(
                                    self,
                                    callables.iter().map(|callable| {
                                        CallableBinding::from_overloads(
                                            self,
                                            callable.signatures(db).overloads.iter().cloned(),
                                        )
                                        .with_bound_type(bound_method.signature_receiver(db))
                                        .into()
                                    }),
                                )
                            },
                        );
                };
                let self_instance = bound_method.self_instance(db);
                let signature_receiver = bound_method.signature_receiver(db);
                // Class-based protocol member lookup has already specialized the method for this
                // receiver. Bake an implicit positional receiver into the signature instead of
                // checking it structurally again during call inference.
                let protocol_receiver_is_specialized = self_instance
                    .as_protocol_instance()
                    .is_some_and(|protocol| protocol.class_origin(db).is_some())
                    && signature
                        .overloads
                        .iter()
                        .all(Signature::has_implicit_positional_receiver_annotation);
                // TODO: Remove this fallback once generic decorators preserve method type
                // variables: https://github.com/astral-sh/ty/issues/3186. A decorator can leave a
                // type variable in the receiver without a generic context that can infer it.
                // Declared aliases retain their definition, and generated `Self` methods have a
                // generic context, so their receivers still participate in argument checking.
                let receiver_needs_eager_binding = signature.overloads.iter().all(|overload| {
                    overload.definition.is_none()
                        && overload.generic_context.is_none()
                        && overload.parameters().get(0).is_some_and(|parameter| {
                            parameter.annotated_type().has_typevar(db, env)
                        })
                });
                if receiver_needs_eager_binding
                    || protocol_receiver_is_specialized
                    || signature_receiver != self_instance
                {
                    let mut binding =
                        CallableBinding::from_overloads(self, signature.overloads.iter().cloned())
                            .with_bound_type(signature_receiver);
                    binding.bake_bound_type_into_overloads(db, env);
                    binding.into()
                } else {
                    let selection = call.and_then(|call| call.overloads(db, env, bound_method));
                    let candidates = signature.iter().filter(|overload| {
                        selection.is_none_or(|selection| selection.includes(overload))
                    });

                    // Solve exact receiver constraints before checking the other arguments, but
                    // retain the receiver itself for call inference and receiver diagnostics.
                    let mut binding =
                        CallableBinding::with_capacity(self, signature.overloads.len());
                    for overload in candidates {
                        if overload.has_receiver_determined_method_typevar(db, env)
                            && let Some(specialized) = overload.specialize_for_bound_receiver(
                                db,
                                env,
                                self_instance,
                                bound_method.typing_self_type(db),
                            )
                        {
                            for specialized in specialized.overloads {
                                binding.push_overload(specialized);
                            }
                        } else {
                            // basedpython: a method type variable can be bounded by `Self` —
                            // `def link[T: Self](self, other: T)`. The receiver is known here, so
                            // the bound is settled here too; leaving `Self` standing in it makes
                            // the receiver fail a bound derived from itself.
                            binding.push_overload(
                                overload
                                    .with_unused_self_upper_bound(db, env)
                                    .unwrap_or_else(|| {
                                        overload.with_self_bounded_typevars(
                                            db,
                                            env,
                                            bound_method.typing_self_type(db),
                                        )
                                    }),
                            );
                        }
                    }

                    binding.with_bound_type(self_instance).into()
                }
            }

            // Keep the receiver constraints and known-function handling of a direct call.
            Type::KnownBoundMethod(KnownBoundMethodType::DunderCall(callable)) => callable
                .inner(db)
                .bindings_impl(db, env, recursion_guard)
                .with_callable_type(self),
            Type::KnownBoundMethod(method) => method.callables(db, env).map_or_else(
                || CallableBinding::not_callable(self).into(),
                |callables| {
                    Bindings::from_union(
                        self,
                        callables.iter().map(|callable| {
                            CallableBinding::from_overloads(
                                self,
                                callable.signatures(db).iter().cloned(),
                            )
                            .into()
                        }),
                    )
                },
            ),

            Type::WrapperDescriptor(wrapper_descriptor) => {
                CallableBinding::from_overloads(self, wrapper_descriptor.signatures(db, env)).into()
            }

            // TODO: We should probably also check the original return type of the function
            // that was decorated with `@dataclass_transform`, to see if it is consistent with
            // with what we configure here.
            Type::DataclassTransformer(_) => Binding::single(
                self,
                Signature::new(
                    Parameters::standard([Parameter::positional_only(Some(Name::new_static(
                        "func",
                    )))
                    .with_annotated_type(Type::object())]),
                    Type::unknown(),
                ),
            )
            .into(),

            Type::FunctionLiteral(function_type) => match function_type.known(db) {
                Some(KnownFunction::AssertType) => {
                    let val_ty = BoundTypeVarInstance::synthetic(
                        db,
                        env,
                        Name::new_static("T"),
                        TypeVarVariance::Invariant,
                    );

                    Binding::single(
                        self,
                        Signature::new_generic(
                            Some(GenericContext::from_typevar_instances(db, env, [val_ty])),
                            Parameters::standard([
                                Parameter::positional_only(Some(Name::new_static("value")))
                                    .with_annotated_type(Type::TypeVar(val_ty)),
                                Parameter::positional_only(Some(Name::new_static("type")))
                                    .with_annotated_type(object_type_form(db)),
                            ]),
                            Type::TypeVar(val_ty),
                        ),
                    )
                    .into()
                }

                Some(KnownFunction::AssertNever) => {
                    Binding::single(
                        self,
                        Signature::new(
                            Parameters::standard([Parameter::positional_only(Some(
                                Name::new_static("arg"),
                            ))
                            // We need to set the type to `Any` here (instead of `Never`),
                            // in order for every `assert_never` call to pass the argument
                            // check. If we set it to `Never`, we'll get invalid-argument-type
                            // errors instead of `type-assertion-failure` errors.
                            .with_annotated_type(Type::any())]),
                            Type::Never,
                        ),
                    )
                    .into()
                }

                Some(KnownFunction::Cast) => Binding::single(
                    self,
                    Signature::new(
                        Parameters::standard([
                            Parameter::positional_or_keyword(Name::new_static("typ"))
                                .with_annotated_type(object_type_form(db)),
                            Parameter::positional_or_keyword(Name::new_static("val"))
                                .with_annotated_type(Type::any()),
                        ]),
                        Type::any(),
                    ),
                )
                .into(),

                Some(KnownFunction::Dataclass) => {
                    let python_version = env.python_version(db);
                    let bool_parameter = |name: &'static str, default: bool| {
                        Parameter::keyword_only(Name::new_static(name))
                            .with_annotated_type(KnownClass::Bool.to_instance(db, env))
                            .with_default_type(Type::bool_literal(default))
                    };

                    let mut decorator_factory_parameters = vec![
                        bool_parameter("init", true),
                        bool_parameter("repr", true),
                        bool_parameter("eq", true),
                        bool_parameter("order", false),
                        bool_parameter("unsafe_hash", false),
                        bool_parameter("frozen", false),
                    ];

                    if python_version >= ast::PythonVersion::PY310 {
                        decorator_factory_parameters.extend([
                            bool_parameter("match_args", true),
                            bool_parameter("kw_only", false),
                            bool_parameter("slots", false),
                        ]);
                    }

                    if python_version >= ast::PythonVersion::PY311 {
                        decorator_factory_parameters.push(bool_parameter("weakref_slot", false));
                    }

                    let parameters_with_cls = |cls_ty| {
                        let mut parameters =
                            Vec::with_capacity(decorator_factory_parameters.len() + 1);
                        parameters.push(
                            Parameter::positional_only(Some(Name::new_static("cls")))
                                .with_annotated_type(cls_ty),
                        );
                        parameters.extend_from_slice(&decorator_factory_parameters);
                        parameters
                    };

                    CallableBinding::from_overloads(
                        self,
                        [
                            // def dataclass(cls: None, /, *, ...) -> Callable[[type[_T]], type[_T]]: ...
                            Signature::new(
                                Parameters::standard(parameters_with_cls(Type::none(db, env))),
                                Type::unknown(),
                            ),
                            // def dataclass(cls: type[_T], /, *, ...) -> type[_T]: ...
                            Signature::new(
                                Parameters::standard(parameters_with_cls(
                                    KnownClass::Type.to_instance(db, env),
                                )),
                                Type::unknown(),
                            ),
                            // def dataclass(
                            //     *,
                            //     init: bool = True,
                            //     repr: bool = True,
                            //     eq: bool = True,
                            //     order: bool = False,
                            //     unsafe_hash: bool = False,
                            //     frozen: bool = False,
                            //     match_args: bool = True,
                            //     kw_only: bool = False,
                            //     slots: bool = False,
                            //     weakref_slot: bool = False,
                            // ) -> Callable[[type[_T]], type[_T]]: ...
                            Signature::new(
                                Parameters::standard(decorator_factory_parameters),
                                Type::unknown(),
                            ),
                        ],
                    )
                    .into()
                }

                _ => CallableBinding::from_overloads(
                    self,
                    function_type
                        .signature_with_inferred_return_type(db)
                        .overloads
                        .iter()
                        .cloned(),
                )
                .into(),
            },

            Type::ClassLiteral(class) => {
                Self::class_literal_bindings(db, env, class, recursion_guard)
            }

            Type::GenericAlias(alias) => {
                self.constructor_bindings(db, env, ClassType::Generic(alias), recursion_guard)
            }

            Type::SubclassOf(subclass_of_type) => match subclass_of_type.subclass_of() {
                SubclassOfInner::Dynamic(dynamic_type) => {
                    Binding::single(self, Signature::dynamic(Type::Dynamic(dynamic_type))).into()
                }
                SubclassOfInner::Class(class) => {
                    self.constructor_bindings(db, env, class, recursion_guard)
                }
                SubclassOfInner::Protocol(protocol) => protocol.class_origin(db).map_or_else(
                    || Binding::single(self, Signature::dynamic(Type::unknown())).into(),
                    |origin| {
                        let bindings = self.constructor_bindings(db, env, *origin, recursion_guard);
                        if protocol.materialization_kind(db).is_some() {
                            bindings.with_constructed_instance_type(
                                db,
                                Type::ProtocolInstance(protocol),
                            )
                        } else {
                            bindings
                        }
                    },
                ),
                SubclassOfInner::TypeVar(tvar) => {
                    let constructor_instance_type = Type::TypeVar(tvar);
                    let bindings = match tvar.require_bound_or_constraints(db, env) {
                        TypeVarBoundOrConstraints::UpperBound(bound) => {
                            let constructor = bound.constructor_for_typevar_bound(db, env);
                            if let Type::ClassLiteral(class) = constructor
                                && let Some(bindings) =
                                    self.known_class_literal_bindings(db, env, class)
                            {
                                bindings
                            } else {
                                constructor.bindings_impl(db, env, recursion_guard)
                            }
                        }
                        TypeVarBoundOrConstraints::Constraints(constraints) => {
                            Bindings::from_union(
                                self,
                                constraints.elements(db).iter().map(|ty| {
                                    ty.to_meta_type(db, env)
                                        .bindings_impl(db, env, recursion_guard)
                                }),
                            )
                        }
                    };
                    // Some built-in constructors, including `object`, are special-cased as regular
                    // callable bindings. Wrap them so that every bound or constrained call has
                    // constructor context and constructs `T`; existing constructor bindings keep
                    // their original kind.
                    bindings
                        .into_constructor_bindings(
                            constructor_instance_type,
                            ConstructorCallableKind::MetaclassCall,
                        )
                        .with_constructed_instance_type(db, constructor_instance_type)
                }
            },

            Type::SpecialForm(SpecialFormType::TypeQualifier(TypeQualifier::InitVar)) => {
                let parameter = Parameter::positional_or_keyword(Name::new_static("type"))
                    .with_annotated_type(Type::any());
                let signature = Signature::new(Parameters::standard([parameter]), Type::any());
                Binding::single(self, signature).into()
            }

            Type::NominalInstance(_) | Type::ProtocolInstance(_) | Type::NewTypeInstance(_) => {
                // Note that for objects that have a (possibly not callable!) `__call__` attribute,
                // we will get the signature of the `__call__` attribute, but will pass in the type
                // of the original object as the "callable type". That ensures that we get errors
                // like "`X` is not callable" instead of "`<type of illegal '__call__'>` is not
                // callable".
                match self
                    .member_lookup_with_policy_and_receiver(
                        db,
                        env,
                        "__call__",
                        MemberLookupPolicy::NO_INSTANCE_FALLBACK,
                        receiver,
                    )
                    .unwrap_or_else(|error| error.fallback_member(db))
                    .member(db)
                    .place
                {
                    Place::Defined(DefinedPlace {
                        ty: dunder_callable,
                        definedness: boundness,
                        ..
                    }) => {
                        let mut bindings = dunder_callable.bindings_impl(db, env, recursion_guard);
                        bindings.replace_callable_type(dunder_callable, self);
                        bindings.set_implicitly_invoked();
                        if boundness == Definedness::PossiblyUndefined {
                            bindings.set_dunder_call_is_possibly_unbound();
                        }
                        bindings
                    }
                    Place::Undefined => CallableBinding::not_callable(self).into(),
                }
            }

            // Dynamic types are callable, and the return type is the same dynamic type. Similarly,
            // `Never` is always callable and returns `Never`.
            Type::Dynamic(_) | Type::Divergent(_) | Type::Never => {
                Binding::single(self, Signature::dynamic(self)).into()
            }

            Type::Union(union) => {
                let elements = union.elements(db);
                // Limit early selection to calls where each alternative is a bound method.
                let call =
                    call.filter(|_| elements.iter().all(|ty| matches!(ty, Type::BoundMethod(_))));
                Bindings::from_union(
                    self,
                    elements.iter().map(|element| {
                        element.bindings_inner(db, env, recursion_guard, receiver, call)
                    }),
                )
            }

            // A narrowed `type[T: Base] & type[Child]` still needs to construct `T & Child`,
            // but its constructor must come from `Child`, not from `Base` as an independent,
            // competing alternative. Flattening the projected instance lets intersection
            // simplification select that constructor without discarding unrelated providers.
            //
            // basedpython: in `C[int] & C[str]` each operand is a signature of its own to pick
            // from, so they are not simplified into one
            Type::Intersection(intersection)
                if !are_specializations_of_one(db, self)
                    && intersection.positive(db).iter().all(|element| {
                        // A metaclass instance also has an instance-space projection, but it can
                        // provide an independent `__call__`. Only simplify actual class-object
                        // variants so `type[Base] & Meta` retains both callable candidates.
                        matches!(
                            element.resolve_type_alias(db),
                            Type::ClassLiteral(_) | Type::GenericAlias(_) | Type::SubclassOf(_)
                        )
                    })
                    && let Some(instance_type) = self.to_instance_approximation(db, env)
                    && let Type::NominalInstance(lookup_instance) =
                        instance_type.flatten_typevars(db, env)
                    && let Some(bindings) = {
                        let bindings = lookup_instance.to_meta_type(db, env).bindings_impl(
                            db,
                            env,
                            recursion_guard,
                        );
                        bindings.has_only_constructor_items().then_some(bindings)
                    } =>
            {
                bindings
                    .with_constructed_instance_type(db, instance_type)
                    .with_callable_type(self)
            }

            Type::Intersection(intersection) => Bindings::from_intersection(
                db,
                self,
                intersection.positive_elements_or_object(db).map(|element| {
                    // Each callable candidate describes the same object, so bind its
                    // `__call__` to the full intersection rather than just this element.
                    element.bindings_with_receiver(
                        db,
                        env,
                        recursion_guard,
                        Some(receiver.unwrap_or(self)),
                    )
                }),
            ),

            // Callable as long as *some* materialization is, like an intersection; but the
            // results of the callable materializations combine back into an unsafe union
            // rather than an intersection.
            Type::UnsafeUnion(unsafe_union) => Bindings::from_unsafe_union(
                self,
                unsafe_union.elements(db).iter().map(|element| {
                    element.bindings_with_receiver(db, env, recursion_guard, receiver)
                }),
            ),

            Type::EnumComplement(complement) => {
                complement
                    .to_intersection(db, env)
                    .bindings_impl(db, env, recursion_guard)
            }

            Type::DataclassDecorator(_) => {
                let typevar = BoundTypeVarInstance::synthetic(
                    db,
                    env,
                    Name::new_static("T"),
                    TypeVarVariance::Invariant,
                );
                let typevar_meta = SubclassOfType::from(db, env, typevar);
                let context = GenericContext::from_typevar_instances(db, env, [typevar]);
                let parameters = [Parameter::positional_only(Some(Name::new_static("cls")))
                    .with_annotated_type(typevar_meta)];
                // Intersect with `Any` for the return type to reflect the fact that the `dataclass()`
                // decorator adds methods to the class
                let returns =
                    IntersectionType::from_two_elements(db, env, typevar_meta, Type::any());
                let signature = Signature::new_generic(
                    Some(context),
                    Parameters::standard(parameters),
                    returns,
                );
                Binding::single(self, signature).into()
            }

            // TODO: some `SpecialForm`s are callable (e.g. TypedDicts)
            Type::SpecialForm(_) => CallableBinding::not_callable(self).into(),

            Type::LiteralValue(literal) => match literal.kind() {
                LiteralValueTypeKind::Enum(enum_literal) => enum_literal
                    .enum_class_instance(db, env)
                    .bindings_impl(db, env, recursion_guard),
                _ => CallableBinding::not_callable(self).into(),
            },

            Type::KnownInstance(KnownInstanceType::NewType(newtype)) => Binding::single(
                self,
                Signature::new(
                    Parameters::standard([Parameter::positional_only(None)
                        .with_annotated_type(newtype.base(db).instance_type(db, env))]),
                    Type::NewTypeInstance(newtype),
                ),
            )
            .into(),

            Type::KnownInstance(
                KnownInstanceType::FunctoolsPartial(partial)
                | KnownInstanceType::FunctoolsPartialCall(partial),
            ) => Type::Callable(partial.partial(db)).bindings_impl(db, env, recursion_guard),

            Type::KnownInstance(KnownInstanceType::MethodWrapper(wrapper)) => {
                wrapper.callables(db, env).map_or_else(
                    || CallableBinding::not_callable(self).into(),
                    |callables| {
                        callables
                            .to_type(db, env)
                            .bindings_impl(db, env, recursion_guard)
                    },
                )
            }

            Type::KnownInstance(known_instance) => known_instance
                .instance_fallback(db, env)
                .bindings_impl(db, env, recursion_guard),

            Type::TypeAlias(alias) => {
                alias
                    .value_type(db)
                    .bindings_with_receiver(db, env, recursion_guard, receiver)
            }

            Type::PropertyInstance(_)
            | Type::SlotDescriptor(_)
            | Type::AlwaysFalsy
            | Type::AlwaysTruthy
            | Type::BoundSuper(_)
            | Type::ModuleLiteral(_)
            | Type::TypeIs(_)
            | Type::TypeGuard(_)
            | Type::TypeForm(_)
            | Type::TypedDict(_) => CallableBinding::not_callable(self).into(),
        }
    }

    /// Prepares the built-in or inferred constructor signature for a class literal.
    fn class_literal_bindings(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassLiteral<'db>,
        recursion_guard: &ActiveRecursionDetector<Type<'db>>,
    ) -> Bindings<'db> {
        let ty = Type::ClassLiteral(class);
        // TODO this should be called from `constructor_bindings` for better consistency
        ty.known_class_literal_bindings(db, env, class)
            .unwrap_or_else(|| {
                ty.constructor_bindings(db, env, ClassType::NonGeneric(class), recursion_guard)
            })
    }

    fn known_class_literal_bindings(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassLiteral<'db>,
    ) -> Option<Bindings<'db>> {
        // TODO: Some of these cases date back to when we didn't even support overloads yet; see if
        // any can be removed: https://github.com/astral-sh/ty/issues/2715
        match class.known(db)? {
            KnownClass::Bool => {
                // ```py
                // class bool(int):
                //     def __new__(cls, o: object = ..., /) -> Self: ...
                // ```
                Some(
                    Binding::single(
                        self,
                        Signature::new(
                            Parameters::standard([Parameter::positional_only(Some(
                                Name::new_static("o"),
                            ))
                            .with_annotated_type(Type::any())
                            .with_default_type(Type::bool_literal(false))]),
                            KnownClass::Bool.to_instance(db, env),
                        ),
                    )
                    .into(),
                )
            }

            KnownClass::Object => {
                // ```py
                // class object:
                //    def __init__(self) -> None: ...
                //    def __new__(cls) -> Self: ...
                // ```
                Some(
                    Binding::single(self, Signature::new(Parameters::empty(), Type::object()))
                        .into(),
                )
            }

            KnownClass::Super => {
                // ```py
                // class super:
                //     @overload
                //     def __init__(self, t: Any, obj: Any, /) -> None: ...
                //     @overload
                //     def __init__(self, t: Any, /) -> None: ...
                //     @overload
                //     def __init__(self) -> None: ...
                // ```
                Some(
                    CallableBinding::from_overloads(
                        self,
                        [
                            Signature::new(
                                Parameters::standard([
                                    Parameter::positional_only(Some(Name::new_static("t")))
                                        .with_annotated_type(Type::any()),
                                    Parameter::positional_only(Some(Name::new_static("obj")))
                                        .with_annotated_type(Type::any()),
                                ]),
                                KnownClass::Super.to_instance(db, env),
                            ),
                            Signature::new(
                                Parameters::standard([Parameter::positional_only(Some(
                                    Name::new_static("t"),
                                ))
                                .with_annotated_type(Type::any())]),
                                KnownClass::Super.to_instance(db, env),
                            ),
                            Signature::new(
                                Parameters::empty(),
                                KnownClass::Super.to_instance(db, env),
                            ),
                        ],
                    )
                    .into(),
                )
            }

            KnownClass::Deprecated => {
                // ```py
                // class deprecated:
                //     def __new__(
                //         cls,
                //         message: LiteralString,
                //         /,
                //         *,
                //         category: type[Warning] | None = ...,
                //         stacklevel: int = 1
                //     ) -> Self: ...
                // ```
                let warning_class_type = KnownClass::Warning.to_subclass_of(db, env);

                Some(
                    Binding::single(
                        self,
                        Signature::new(
                            Parameters::standard([
                                Parameter::positional_only(Some(Name::new_static("message")))
                                    .with_annotated_type(Type::literal_string()),
                                Parameter::keyword_only(Name::new_static("category"))
                                    .with_annotated_type(UnionType::from_two_elements(
                                        db,
                                        env,
                                        warning_class_type,
                                        Type::none(db, env),
                                    ))
                                    .with_default_type(warning_class_type),
                                Parameter::keyword_only(Name::new_static("stacklevel"))
                                    .with_annotated_type(KnownClass::Int.to_instance(db, env))
                                    .with_default_type(Type::int_literal(1)),
                            ]),
                            KnownClass::Deprecated.to_instance(db, env),
                        ),
                    )
                    .into(),
                )
            }

            KnownClass::TypeAliasType | KnownClass::ExtensionsTypeAliasType => {
                // ```py
                // def __new__(
                //     cls,
                //     name: str,
                //     value: Any,
                //     *,
                //     type_params: tuple[TypeVar | ParamSpec | TypeVarTuple, ...] = (),
                //     qualname: str | None = None,  # Python 3.15+
                // ) -> Self: ...
                // ```
                let parameters = [
                    Parameter::positional_or_keyword(Name::new_static("name"))
                        .with_annotated_type(KnownClass::Str.to_instance(db, env)),
                    Parameter::positional_or_keyword(Name::new_static("value"))
                        .with_annotated_type(object_type_form(db)),
                    Parameter::keyword_only(Name::new_static("type_params"))
                        .with_annotated_type(Type::homogeneous_tuple(
                            db,
                            env,
                            UnionType::from_elements(
                                db,
                                env,
                                [
                                    KnownClass::TypeVar.to_instance(db, env),
                                    KnownClass::ParamSpec.to_instance(db, env),
                                    KnownClass::TypeVarTuple.to_instance(db, env),
                                ],
                            ),
                        ))
                        .with_default_type(Type::empty_tuple(db, env)),
                ];
                let qualname = (env.python_version(db) >= ast::PythonVersion::PY315).then(|| {
                    let none = Type::none(db, env);
                    Parameter::keyword_only(Name::new_static("qualname"))
                        .with_annotated_type(UnionType::from_two_elements(
                            db,
                            env,
                            KnownClass::Str.to_instance(db, env),
                            none,
                        ))
                        .with_default_type(none)
                });
                Some(
                    Binding::single(
                        self,
                        Signature::new(
                            Parameters::standard(parameters.into_iter().chain(qualname)),
                            Type::unknown(),
                        ),
                    )
                    .into(),
                )
            }

            // Keep the argument's full type in `MethodWrapper` instead of inferring one shared
            // ParamSpec and return type, which would lose attributes and overload correlations.
            KnownClass::Classmethod | KnownClass::Staticmethod => Some(
                Binding::single(
                    self,
                    Signature::new(
                        Parameters::standard([Parameter::positional_only(Some(Name::new_static(
                            "f",
                        )))
                        .with_annotated_type(Type::single_callable(
                            db,
                            Signature::new(Parameters::gradual_form(), Type::object()),
                        ))]),
                        Type::unknown(),
                    ),
                )
                .into(),
            ),

            KnownClass::Property => {
                let getter_signature = Signature::new(
                    Parameters::standard([
                        Parameter::positional_only(None).with_annotated_type(Type::any())
                    ]),
                    Type::any(),
                );
                let setter_signature = Signature::new(
                    Parameters::standard([
                        Parameter::positional_only(None).with_annotated_type(Type::any()),
                        Parameter::positional_only(None).with_annotated_type(Type::any()),
                    ]),
                    Type::none(db, env),
                );
                let deleter_signature = Signature::new(
                    Parameters::standard([
                        Parameter::positional_only(None).with_annotated_type(Type::any())
                    ]),
                    Type::any(),
                );

                Some(
                    Binding::single(
                        self,
                        Signature::new(
                            Parameters::standard([
                                Parameter::positional_or_keyword(Name::new_static("fget"))
                                    .with_annotated_type(UnionType::from_two_elements(
                                        db,
                                        env,
                                        Type::single_callable(db, getter_signature),
                                        Type::none(db, env),
                                    ))
                                    .with_default_type(Type::none(db, env)),
                                Parameter::positional_or_keyword(Name::new_static("fset"))
                                    .with_annotated_type(UnionType::from_two_elements(
                                        db,
                                        env,
                                        Type::single_callable(db, setter_signature),
                                        Type::none(db, env),
                                    ))
                                    .with_default_type(Type::none(db, env)),
                                Parameter::positional_or_keyword(Name::new_static("fdel"))
                                    .with_annotated_type(UnionType::from_two_elements(
                                        db,
                                        env,
                                        Type::single_callable(db, deleter_signature),
                                        Type::none(db, env),
                                    ))
                                    .with_default_type(Type::none(db, env)),
                                Parameter::positional_or_keyword(Name::new_static("doc"))
                                    .with_annotated_type(UnionType::from_two_elements(
                                        db,
                                        env,
                                        KnownClass::Str.to_instance(db, env),
                                        Type::none(db, env),
                                    ))
                                    .with_default_type(Type::none(db, env)),
                            ]),
                            Type::unknown(),
                        ),
                    )
                    .into(),
                )
            }

            KnownClass::FunctoolsPartial => {
                // ```py
                // class partial(Generic[_T]):
                //     def __new__(cls, func: Callable[..., _T], /, *args: Any, **kwargs: Any) -> Self: ...
                // ```
                let return_ty = BoundTypeVarInstance::synthetic(
                    db,
                    env,
                    Name::new_static("_T"),
                    TypeVarVariance::Covariant,
                );

                Some(
                    Binding::single(
                        self,
                        Signature::new_generic(
                            Some(GenericContext::from_typevar_instances(db, env, [return_ty])),
                            Parameters::concatenate(
                                db,
                                vec![
                                    Parameter::positional_only(Some(Name::new_static("func")))
                                        .with_annotated_type(Type::single_callable(
                                            db,
                                            Signature::new(
                                                Parameters::gradual_form(),
                                                Type::TypeVar(return_ty),
                                            ),
                                        )),
                                ],
                                ConcatenateTail::Gradual,
                            ),
                            KnownClass::FunctoolsPartial.to_specialized_instance(
                                db,
                                env,
                                &[Type::TypeVar(return_ty)],
                            ),
                        ),
                    )
                    .into(),
                )
            }

            KnownClass::Tuple => {
                let element_ty = BoundTypeVarInstance::synthetic(
                    db,
                    env,
                    Name::new_static("T"),
                    TypeVarVariance::Covariant,
                );

                // ```py
                // class tuple(Sequence[_T_co]):
                //     @overload
                //     def __new__(cls) -> tuple[()]: ...
                //     @overload
                //     def __new__(cls, iterable: Iterable[_T_co]) -> tuple[_T_co, ...]: ...
                // ```
                Some(
                    CallableBinding::from_overloads(
                        self,
                        [
                            Signature::new(Parameters::empty(), Type::empty_tuple(db, env)),
                            Signature::new_generic(
                                Some(GenericContext::from_typevar_instances(
                                    db,
                                    env,
                                    [element_ty],
                                )),
                                Parameters::standard([Parameter::positional_only(Some(
                                    Name::new_static("iterable"),
                                ))
                                .with_annotated_type(
                                    KnownClass::Iterable.to_specialized_instance(
                                        db,
                                        env,
                                        &[Type::TypeVar(element_ty)],
                                    ),
                                )]),
                                Type::homogeneous_tuple(db, env, Type::TypeVar(element_ty)),
                            ),
                        ],
                    )
                    .into(),
                )
            }

            _ => None,
        }
    }

    /// Resolves a `__new__` descriptor before the constructor supplies its implicit `cls`.
    fn resolve_dunder_new_callable(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        place: Place<'db>,
    ) -> Place<'db> {
        // If `__new__` itself resolved to `Any`, treat it as absent rather than as a real
        // constructor override. This preserves the known nominal constructor result for
        // subclasses of `Any` while still allowing explicitly typed `__new__` callables
        // returning `Any` to keep their annotated behavior.
        if matches!(
            place,
            Place::Defined(DefinedPlace {
                ty: Type::Dynamic(DynamicType::Any),
                ..
            })
        ) {
            return Place::Undefined;
        }
        place.try_call_dunder_get(db, env, self)
    }

    // Build bindings for constructor calls by combining `__new__`/`__init__` signatures.
    // Returns fallback bindings for cases that intentionally keep bespoke call behavior.
    fn constructor_bindings(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        class: ClassType<'db>,
        recursion_guard: &ActiveRecursionDetector<Type<'db>>,
    ) -> Bindings<'db> {
        fn bind_constructor_new<'db>(
            db: &'db dyn Db,
            env: &ProgramEnvironment<'db>,
            bindings: Bindings<'db>,
            self_type: Type<'db>,
            instance_type: Type<'db>,
        ) -> Bindings<'db> {
            bindings.map(|binding| {
                let mut binding = binding;
                // If descriptor binding produced a bound callable, bake that into the signature
                // first, then bind `cls` for constructor-call semantics (the call site omits `cls`).
                // Note: This intentionally preserves `type.__call__` behavior for `@classmethod __new__`,
                // which receives an extra implicit `cls` and errors at call sites.
                binding.bake_bound_type_into_overloads(db, env);
                binding = binding.with_bound_type(self_type);
                binding.bind_unused_self(db, env, instance_type);
                binding
            })
        }

        let class_literal = class.class_literal(db);
        let class_generic_context = class_literal.generic_context(db);
        let inferable_class_context = if matches!(self, Type::ClassLiteral(_)) {
            class_generic_context
        } else {
            // basedpython: the call gives the arguments that `dict[str, _]` leaves out
            GenericContext::of_holes(db, env, self)
        };
        let constructor_member_policy =
            if matches!(self, Type::ClassLiteral(_)) && inferable_class_context.is_some() {
                MemberLookupPolicy::INHERIT_GENERIC_CONTEXT
            } else {
                MemberLookupPolicy::default()
            };

        // Keep bespoke constructor behavior for cases that don't map cleanly to `__new__`/`__init__`.
        let fallback_bindings = || {
            let return_type = self
                .to_instance_approximation(db, env)
                .unwrap_or(Type::unknown());
            Binding::single(
                self,
                Signature::new_generic(
                    inferable_class_context,
                    Parameters::gradual_form(),
                    return_type,
                ),
            )
            .into()
        };

        // Specialized and non-generic TypedDict constructors use their dedicated validation.
        // An unspecialized generic constructor also needs its real `__init__` signature so
        // ordinary call inference can solve the class type variables.
        if (class_literal.is_typed_dict(db)
            || class::CodeGeneratorKind::TypedDict.matches(db, class_literal))
            && (!matches!(self, Type::ClassLiteral(_)) || class_generic_context.is_none())
        {
            return fallback_bindings();
        }

        // These cases are checked in `Type::known_class_literal_bindings`, but currently we only
        // call that for `ClassLiteral` types, so we need a permissive fallback here. TODO Ideally
        // that would be called from `constructor_bindings` for better consistency, but that causes
        // some test failures deserving separate investigation.
        let known = class.known(db);
        if matches!(
            known,
            Some(
                KnownClass::Bool
                    | KnownClass::Type
                    | KnownClass::Object
                    | KnownClass::FunctoolsPartial
                    | KnownClass::Property
                    | KnownClass::Super
                    | KnownClass::TypeAliasType
                    | KnownClass::ExtensionsTypeAliasType
                    | KnownClass::Deprecated
            )
        ) {
            return fallback_bindings();
        }

        // Temporary special-casing for all subclasses of `enum.Enum` until we support the
        // functional syntax for creating enum classes. TODO we should ideally check e.g.
        // `MyEnum(1)` to make sure `1` is a valid value for `MyEnum`.
        if KnownClass::Enum
            .to_class_literal(db, env)
            .to_class_type(db)
            .is_some_and(|enum_class| class.is_subclass_of(db, env, enum_class))
        {
            return fallback_bindings();
        }

        // If we are trying to construct a non-specialized generic class, we should use the
        // constructor parameters to try to infer the class specialization. To do this, we need to
        // tweak our member lookup logic a bit. Normally, when looking up a class or instance
        // member, we first apply the class's default specialization, and apply that specialization
        // to the type of the member. To infer a specialization from the argument types, we need to
        // have the class's typevars still in the method signature when we attempt to call it. To
        // do this, we instead use the _identity_ specialization, which maps each of the class's
        // generic typevars to itself.
        let self_type = match self {
            Type::ClassLiteral(class) if class.generic_context(db).is_some() => {
                Type::from(class.identity_specialization(db))
            }
            _ => self,
        };

        let on_cycle = || {
            // Leave the return type unknown so the enclosing constructor supplies its own
            // instance type, rather than the class where the cycle happened to be detected.
            Binding::single(self_type, Signature::dynamic(Type::unknown())).into()
        };
        // Key recursion by the full receiver type. Descriptor overloads can distinguish `C` from
        // `type[C]`, and different specializations need separate expansion even if one contains
        // the other, because a constructor may ignore its nested type arguments.
        recursion_guard.visit(&self_type, on_cycle, || {
            // Check for a custom `__call__` on the metaclass (excluding `type.__call__`).
            // We preserve its full overload set here and defer constructor branching decisions
            // until call-time overload resolution.
            let metaclass_dunder_call = self_type.member_lookup_with_policy(
                db,
                env,
                "__call__",
                MemberLookupPolicy::NO_INSTANCE_FALLBACK
                    | MemberLookupPolicy::META_CLASS_NO_TYPE_FALLBACK,
            );

            let Some(constructor_instance_ty) = self_type.to_instance_approximation(db, env) else {
                return fallback_bindings();
            };

            // TypedDict classes inherit `dict.__new__`, whose gradual `**kwargs` signature cannot
            // constrain their type variables. Their synthesized `__init__` contains the actual field
            // types, including generic extra items, so constructor inference should start there.
            let new_method = if class_literal.is_typed_dict(db) {
                None
            } else {
                self_type.lookup_dunder_new(db, env, constructor_member_policy)
            };

            let init_method_no_object = constructor_instance_ty.member_lookup_with_policy(
                db,
                env,
                "__init__",
                MemberLookupPolicy::NO_INSTANCE_FALLBACK
                    | MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK
                    | constructor_member_policy,
            );

            let new_bindings = if let Some(method) = &new_method
                && let Place::Defined(DefinedPlace {
                    ty: new_callable,
                    definedness,
                    ..
                }) = self_type.resolve_dunder_new_callable(db, env, method.place)
            {
                let bindings = new_callable.bindings_impl(db, env, recursion_guard);
                let mut bindings =
                    bind_constructor_new(db, env, bindings, self_type, constructor_instance_ty)
                        .into_constructor_bindings(
                            constructor_instance_ty,
                            ConstructorCallableKind::New,
                        )
                        .with_constructed_instance_type(db, constructor_instance_ty);
                if definedness == Definedness::PossiblyUndefined {
                    bindings.set_implicit_dunder_new_is_possibly_unbound();
                }
                Some(bindings)
            } else {
                None
            };

            // Only fall back to `object.__init__` when `__new__` is absent.
            let init_bindings = match (&init_method_no_object.place, new_bindings.is_some()) {
                (
                    Place::Defined(DefinedPlace {
                        ty: init_method,
                        definedness,
                        ..
                    }),
                    _,
                ) => {
                    let mut bindings = init_method
                        .bindings_impl(db, env, recursion_guard)
                        .into_constructor_bindings(
                            constructor_instance_ty,
                            ConstructorCallableKind::Init,
                        )
                        .with_constructed_instance_type(db, constructor_instance_ty);
                    if *definedness == Definedness::PossiblyUndefined {
                        bindings.set_implicit_dunder_init_is_possibly_unbound();
                    }
                    Some(bindings)
                }
                (Place::Undefined, false) => {
                    let init_method_with_object = constructor_instance_ty
                        .member_lookup_with_policy(
                            db,
                            env,
                            "__init__",
                            MemberLookupPolicy::NO_INSTANCE_FALLBACK | constructor_member_policy,
                        );
                    match init_method_with_object.place {
                        Place::Defined(DefinedPlace {
                            ty: init_method,
                            definedness,
                            ..
                        }) => {
                            let mut bindings = init_method
                                .bindings_impl(db, env, recursion_guard)
                                .into_constructor_bindings(
                                    constructor_instance_ty,
                                    ConstructorCallableKind::Init,
                                )
                                .with_constructed_instance_type(db, constructor_instance_ty);
                            if definedness == Definedness::PossiblyUndefined {
                                bindings.set_implicit_dunder_init_is_possibly_unbound();
                            }
                            Some(bindings)
                        }
                        Place::Undefined => {
                            // If we are using vendored typeshed, it should be impossible to have missing
                            // or unbound `__init__` method on a class, as all classes have `object` in MRO.
                            // Thus the following may only trigger if a custom typeshed is used.
                            // Custom/broken typeshed: no `__init__` available even after falling back
                            // to `object`. Keep analysis going and surface the missing-implicit-call
                            // lint via the builder.
                            let mut bindings: Bindings<'db> = Binding::single(
                                self_type,
                                Signature::new(Parameters::gradual_form(), constructor_instance_ty),
                            )
                            .into();
                            bindings = bindings
                                .into_constructor_bindings(
                                    constructor_instance_ty,
                                    ConstructorCallableKind::Init,
                                )
                                .with_constructed_instance_type(db, constructor_instance_ty);
                            bindings.set_implicit_dunder_init_is_possibly_unbound();
                            Some(bindings)
                        }
                    }
                }
                (Place::Undefined, true) => None,
            }
            .map(|mut bindings| {
                for binding in bindings.iter_flat_mut() {
                    if let Some(self_type) = binding.typing_self_type(db) {
                        binding.bind_unused_self(db, env, self_type);
                    }
                }
                bindings
            });

            let constructor_bindings = if let Some(mut new_bindings) = new_bindings {
                // Preserve the full `__new__` signature and defer `__init__` validation until we know
                // which `__new__` overload matched at call time.
                if let Some(init_bindings) = init_bindings.as_ref() {
                    new_bindings.set_downstream_constructor(init_bindings);
                }
                Some(new_bindings)
            } else {
                init_bindings
            };

            let bindings = if let Place::Defined(DefinedPlace {
                ty: metaclass_call_method,
                ..
            }) = metaclass_dunder_call.place
            {
                let mut metaclass_bindings = metaclass_call_method
                    .bindings_impl(db, env, recursion_guard)
                    .into_constructor_bindings(
                        constructor_instance_ty,
                        ConstructorCallableKind::MetaclassCall,
                    )
                    .with_constructed_instance_type(db, constructor_instance_ty);
                if let Some(downstream_bindings) = constructor_bindings.as_ref() {
                    // Preserve the full metaclass `__call__` signature and defer whether constructor
                    // downstream checks apply until the matched overload is known.
                    metaclass_bindings.set_downstream_constructor(downstream_bindings);
                }
                metaclass_bindings
            } else if let Some(constructor_bindings) = constructor_bindings {
                constructor_bindings
            } else {
                return fallback_bindings();
            };

            bindings.with_generic_context(db, inferable_class_context)
        })
    }

    /// Calls `self`. Returns a [`CallError`] if `self` is (always or possibly) not callable, or if
    /// the arguments are not compatible with the formal parameters.
    ///
    /// You get back a [`Bindings`] for both successful and unsuccessful calls.
    /// It contains information about which formal parameters each argument was matched to,
    /// and about any errors matching arguments and parameters.
    fn try_call(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        argument_types: &CallArguments<'_, 'db>,
    ) -> Result<Bindings<'db>, CallError<'db>> {
        let constraints = ConstraintSetBuilder::new();
        self.bindings(db, env)
            .match_parameters(db, env, argument_types)
            .check_types(
                db,
                env,
                &constraints,
                argument_types,
                TypeContext::default(),
                &[],
            )
    }

    /// Call a unary operator's dunder, retaining the original receiver when evaluating a bound.
    fn try_call_unary_dunder(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        receiver: Option<Type<'db>>,
    ) -> Result<OperatorResult<'db>, CallDunderError<'db>> {
        let mut arguments = CallArguments::none();
        let tcx = TypeContext::default();
        let bindings = match (self, receiver) {
            (Type::Union(union), Some(receiver)) => {
                union.try_call_dunder(db, env, &mut arguments, tcx, |element| {
                    lookup_member_on_union_element(
                        db,
                        env,
                        element,
                        name,
                        MemberLookupPolicy::NO_INSTANCE_FALLBACK,
                        Some(receiver),
                    )
                })
            }
            (Type::Intersection(intersection), _) => {
                let bindings = intersection.try_call_dunder_with_policy(
                    db,
                    env,
                    receiver.unwrap_or(self),
                    name,
                    &mut arguments,
                    tcx,
                    MemberLookupPolicy::default(),
                )?;
                return Ok(bindings.operator_result(db, env));
            }
            _ => receiver
                .unwrap_or(self)
                .try_call_dunder(db, env, name, arguments, tcx),
        }?;
        Ok(OperatorResult::from_bindings(db, env, &bindings))
    }

    /// Look up a dunder method on the meta-type of `self` and call it.
    ///
    /// Returns an `Err` if the dunder method can't be called,
    /// or the given arguments are not valid.
    fn try_call_dunder(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        mut argument_types: CallArguments<'_, 'db>,
        tcx: TypeContext<'db>,
    ) -> Result<Bindings<'db>, CallDunderError<'db>> {
        self.try_call_dunder_with_policy(
            db,
            env,
            name,
            &mut argument_types,
            tcx,
            MemberLookupPolicy::default(),
        )
    }

    /// Same as `try_call_dunder`, but allows specifying a policy for the member lookup. In
    /// particular, this allows to specify `MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK` to avoid
    /// looking up dunder methods on `object`, which is needed for functions like `__init__`,
    /// `__new__`, or `__setattr__`.
    ///
    /// Note that `NO_INSTANCE_FALLBACK` is always added to the policy, since implicit calls to
    /// dunder methods never access instance members.
    fn try_call_dunder_with_policy(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        argument_types: &mut CallArguments<'_, 'db>,
        tcx: TypeContext<'db>,
        policy: MemberLookupPolicy,
    ) -> Result<Bindings<'db>, CallDunderError<'db>> {
        if let Type::Intersection(intersection) = self {
            return intersection
                .try_call_dunder_with_policy(db, env, self, name, argument_types, tcx, policy)
                .map(|bindings| bindings.into_bindings(db, self));
        }

        // Implicit calls to dunder methods never access instance members, so we pass
        // `NO_INSTANCE_FALLBACK` here in addition to other policies.
        let policy = policy | MemberLookupPolicy::NO_INSTANCE_FALLBACK;
        if let Type::Union(union) = self {
            return union.try_call_dunder(db, env, argument_types, tcx, |element| {
                element.member_lookup_with_policy_and_receiver(db, env, name, policy, None)
            });
        }

        Self::try_call_dunder_member_impl(
            db,
            env,
            self.member_lookup_with_policy_and_receiver(db, env, name, policy, None),
            argument_types,
            tcx,
        )
    }

    fn try_call_dunder_member_impl(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        member: MemberLookupResult<'db>,
        argument_types: &mut CallArguments<'_, 'db>,
        tcx: TypeContext<'db>,
    ) -> Result<Bindings<'db>, CallDunderError<'db>> {
        match member
            .unwrap_or_else(|error| error.fallback_member(db))
            .member(db)
            .place
        {
            Place::Defined(DefinedPlace {
                ty: dunder_callable,
                definedness: boundness,
                provenance,
                ..
            }) => {
                let constraints = ConstraintSetBuilder::new();
                let bindings = dunder_callable
                    .bindings(db, env)
                    .match_parameters(db, env, argument_types)
                    .check_types(db, env, &constraints, argument_types, tcx, &[]);

                let bindings = match bindings {
                    Ok(bindings) => bindings,
                    Err(CallError(kind, bindings)) => {
                        return Err(CallDunderError::CallError(kind, bindings, provenance));
                    }
                };

                if boundness == Definedness::PossiblyUndefined {
                    return Err(CallDunderError::PossiblyUnbound {
                        bindings: Box::new(bindings),
                        unbound_on: None,
                    });
                }
                Ok(bindings)
            }
            Place::Undefined => Err(CallDunderError::MethodNotAvailable),
        }
    }

    /// Attempt to call a dunder method defined on a class itself.
    ///
    /// This is used for methods like `__class_getitem__` which are implicitly called
    /// when subscripting the class itself (e.g., `MyClass[int]`). These dunder methods
    /// need to be looked up on the metaclass AND the class itself. So unlike
    /// `try_call_dunder`, this does NOT add `NO_INSTANCE_FALLBACK`, allowing the lookup
    /// to find methods defined on the class when `self` is a class literal.
    fn try_call_dunder_on_class(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
        argument_types: &CallArguments<'_, 'db>,
        tcx: TypeContext<'db>,
    ) -> Result<Bindings<'db>, CallDunderError<'db>> {
        match self.member(db, env, name).place {
            Place::Defined(DefinedPlace {
                ty: dunder_callable,
                definedness: boundness,
                provenance,
                ..
            }) => {
                let constraints = ConstraintSetBuilder::new();
                let bindings = dunder_callable
                    .bindings(db, env)
                    .match_parameters(db, env, argument_types)
                    .check_types(db, env, &constraints, argument_types, tcx, &[]);

                let bindings = match bindings {
                    Ok(bindings) => bindings,
                    Err(CallError(kind, bindings)) => {
                        return Err(CallDunderError::CallError(kind, bindings, provenance));
                    }
                };

                if boundness == Definedness::PossiblyUndefined {
                    return Err(CallDunderError::PossiblyUnbound {
                        bindings: Box::new(bindings),
                        unbound_on: None,
                    });
                }
                Ok(bindings)
            }
            Place::Undefined => Err(CallDunderError::MethodNotAvailable),
        }
    }

    /// Return whether a custom `__getattribute__` could affect this lookup.
    ///
    /// Reusing the receiver class's existing MRO classification avoids interning a member-lookup
    /// key just to determine whether an override exists. Class objects use their metaclass instead.
    /// An unknown base can intercept a missing attribute or bypass a failing descriptor, but cannot
    /// invalidate a definitely defined member.
    fn custom_getattribute_may_affect_lookup(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        result: MemberLookupResult<'db>,
    ) -> bool {
        let Some(class) = self.nominal_class(db, env).or_else(|| {
            self.to_meta_type(db, env)
                .to_instance_approximation(db, env)
                .and_then(|instance| instance.nominal_class(db, env))
        }) else {
            return true;
        };

        let class = class.class_literal(db);
        if class.as_static().is_none() {
            return true;
        }

        let flags = class.instance_flags(db);
        if flags.contains(ClassInstanceFlags::HAS_CUSTOM_GETATTRIBUTE) {
            return true;
        }

        if !flags.contains(ClassInstanceFlags::HAS_DYNAMIC_GETATTRIBUTE) {
            return false;
        }

        !result.is_ok_and(|member| {
            matches!(
                member.member(db).place,
                Place::Defined(place) if place.is_definitely_defined()
            )
        })
    }

    /// Apply `__getattr__` / `__getattribute__` fallback to an attribute-lookup result.
    ///
    /// A custom `__getattribute__` can intercept even an always-defined normal lookup result.
    /// Otherwise, an undefined or possibly-undefined result falls back to `__getattribute__` and
    /// then `__getattr__` on the meta-type of `self`.
    fn fallback_to_getattr(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &Name,
        result: MemberLookupResult<'db>,
        policy: MemberLookupPolicy,
    ) -> MemberLookupResult<'db> {
        let custom_getattr_result = || {
            if policy.no_getattr_lookup() {
                return MemberLookupResult::from(Place::Undefined);
            }

            // `django.conf.settings` answers every name through `__getattr__`, but a
            // project that names its settings module says there what each of them
            // is. that reading comes first, and anything it cannot answer falls
            // through to the `Any` the stubs declare
            if django_settings::is_settings_instance(db, env, self)
                && let Some(setting) = django_settings::settings_member(db, env, name)
            {
                return Place::bound(setting).into();
            }

            if matches!(
                self,
                Type::KnownInstance(KnownInstanceType::TypeGenericAlias(_))
            ) {
                // `GenericAlias.__getattr__` delegates to `__origin__`. For `type[T]`, the
                // origin is always `type`, not `T`, even when `T` is `Any`.
                return KnownClass::Type
                    .to_class_literal(db, env)
                    .member_lookup_with_policy_and_receiver(db, env, name, policy, None);
            }

            // basedpython: a `__getattr__` the stubs declare where django has none
            if dedicated::django::model_base_stub_getattr_answers(db, env, self, name)
                == Some(false)
            {
                return Place::Undefined.into();
            }

            let name_type = Type::string_literal(db, name);
            match self.try_call_dunder(
                db,
                env,
                "__getattr__",
                CallArguments::positional([name_type]),
                TypeContext::default(),
            ) {
                Ok(outcome) => Place::bound(outcome.return_type(db, env)).into(),
                Err(CallDunderError::CallError(_, bindings, _)) => member_lookup_result(
                    db,
                    Place::bound(bindings.return_type(db, env)).into(),
                    Some(MemberLookupErrorKind::GetAttr {
                        receiver: self,
                        name: name_type,
                    }),
                    None,
                ),
                Err(
                    CallDunderError::PossiblyUnbound { .. } | CallDunderError::MethodNotAvailable,
                ) => Place::Undefined.into(),
            }
        };

        let getattribute_policy = MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK
            | MemberLookupPolicy::META_CLASS_NO_TYPE_FALLBACK;
        if !self.custom_getattribute_may_affect_lookup(db, env, result)
            || self
                .class_member_with_policy(db, env, "__getattribute__", getattribute_policy)
                .place
                .is_undefined()
        {
            return member_lookup_or_fall_back_to(db, env, result, custom_getattr_result);
        }

        // A known instance's meta type is a class literal, so a receiver whose own
        // class is `object` roots the lookup below at `object` itself — where
        // `MRO_NO_OBJECT_FALLBACK` is deliberately ignored, so that `object()` still
        // finds `object.__init__`. That would let `object.__getattribute__` answer
        // every attribute with `Any`. Such a receiver has no custom
        // `__getattribute__` to find in the first place. (Instances of `object` are
        // unaffected: their meta type `type[object]` is normalized to `type`, which
        // does honor the policy.)
        if let Type::KnownInstance(known_instance) = self
            && known_instance.class(db) == KnownClass::Object
        {
            return member_lookup_or_fall_back_to(db, env, result, custom_getattr_result);
        }

        let name_type = Type::string_literal(db, name);
        let custom_getattribute = match self.try_call_dunder_with_policy(
            db,
            env,
            "__getattribute__",
            &mut CallArguments::positional([name_type]),
            TypeContext::default(),
            getattribute_policy,
        ) {
            Ok(bindings) => Place::bound(bindings.return_type(db, env)).into(),
            Err(CallDunderError::CallError(_, bindings, _)) => member_lookup_result(
                db,
                Place::bound(bindings.return_type(db, env)).into(),
                Some(MemberLookupErrorKind::GetAttribute {
                    receiver: self,
                    name: name_type,
                }),
                None,
            ),
            Err(CallDunderError::PossiblyUnbound { .. }) => Place::Undefined.into(),
            Err(CallDunderError::MethodNotAvailable) => {
                return member_lookup_or_fall_back_to(db, env, result, custom_getattr_result);
            }
        };

        if let Err(error) = custom_getattribute {
            let member = result.unwrap_or_else(|error| error.fallback_member(db));
            return member_lookup_result(
                db,
                member
                    .member(db)
                    .or_fall_back_to(db, env, || error.fallback_member(db).member(db)),
                Some(error.kind(db)),
                member.deprecated_properties(db),
            );
        }

        // A custom override runs before the descriptor and might return without invoking it.
        let result = if matches!(
            result.err().map(|error| error.kind(db)),
            Some(MemberLookupErrorKind::DescriptorGet(_))
        ) {
            Ok(result.unwrap_or_else(|error| error.fallback_member(db)))
        } else {
            result
        };

        let result = member_lookup_or_fall_back_to(db, env, result, || custom_getattribute);
        member_lookup_or_fall_back_to(db, env, result, custom_getattr_result)
    }

    /// Flatten typevars in a union or intersection by resolving them to their upper bounds
    /// or constraints.
    ///
    /// This function is used to properly handle iteration over intersections containing
    /// typevars with union bounds. For example, given `T & tuple[object, ...]` where
    /// `T: tuple[int, ...] | list[str]`, this will:
    /// 1. Replace `T` with `tuple[int, ...] | list[str]`.
    /// 2. Rebuild through the intersection builder, which distributes to get:
    ///    `(tuple[int, ...] & tuple[object, ...]) | (list[str] & tuple[object, ...])`.
    /// 3. The builder simplifies each part (e.g., list is disjoint from `tuple`, which
    ///    simplifies to `Never`).
    /// 4. Final result: `tuple[int, ...]`.
    ///
    /// This only flattens typevars directly in unions and intersections; it does not descend
    /// into generic types or other nested structures.
    fn flatten_typevars(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Type::TypeVar(tvar) => match tvar.require_bound_or_constraints(db, env) {
                TypeVarBoundOrConstraints::UpperBound(bound) => bound.flatten_typevars(db, env),
                TypeVarBoundOrConstraints::Constraints(constraints) => {
                    constraints.as_type(db, env).flatten_typevars(db, env)
                }
            },
            Type::Union(union) => {
                // Flatten each element and rebuild through the union builder.
                UnionType::from_elements(
                    db,
                    env,
                    union
                        .elements(db)
                        .iter()
                        .map(|e| e.flatten_typevars(db, env)),
                )
            }
            Type::Intersection(intersection) => {
                // Flatten each positive element and rebuild through the intersection builder.
                let mut builder = IntersectionBuilder::new(db, env);
                for pos in intersection.positive(db) {
                    builder.add_positive_in_place(pos.flatten_typevars(db, env));
                }
                for neg in intersection.negative(db) {
                    builder.add_negative_in_place(neg.flatten_typevars(db, env));
                }
                builder.build()
            }
            // Don't descend into other types; only flatten top-level typevars.
            _ => self,
        }
    }

    /// Resolve the type of an `await …` expression where `self` is the type of the awaitable.
    fn try_await(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Result<Type<'db>, AwaitError<'db>> {
        let await_result = self.try_call_dunder(
            db,
            env,
            "__await__",
            CallArguments::none(),
            TypeContext::default(),
        );
        match await_result {
            Ok(bindings) => {
                let return_type = bindings.return_type(db, env);
                Ok(return_type.generator_return_type(db, env).ok_or_else(|| {
                    AwaitError::InvalidReturnType(return_type, Box::new(bindings))
                })?)
            }
            Err(call_error) => Err(AwaitError::Call(call_error)),
        }
    }

    /// Extract the yield, send, and return types of a generator.
    fn generator_types(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        mode: GeneratorTypeMode,
    ) -> Option<GeneratorTypes<'db>> {
        // TODO: Ideally, we would first try to upcast `self` to an instance of `Generator` and *then*
        // match on the protocol instance to get the `ReturnType` type parameter. For now, implement
        // an ad-hoc solution that works for protocols and instances of classes that explicitly inherit
        // from the `Generator` protocol, such as `types.GeneratorType`.

        let from_class_base = |base: ClassBase<'db>| {
            let class = base.into_class()?;
            let specialization = class.specialization(db)?;

            if class.is_known(db, KnownClass::Generator)
                && let [yield_ty, send_ty, return_ty] = specialization.types(db)
            {
                Some(GeneratorTypes {
                    yield_ty: Some(*yield_ty),
                    send_ty: Some(*send_ty),
                    return_ty: Some(*return_ty),
                })
            } else if class.is_known(db, KnownClass::AsyncGenerator)
                && let [yield_ty, send_ty] = specialization.types(db)
            {
                Some(GeneratorTypes {
                    yield_ty: Some(*yield_ty),
                    send_ty: Some(*send_ty),
                    return_ty: None,
                })
            } else if matches!(mode, GeneratorTypeMode::IteratorDefaults)
                && (class.is_known(db, KnownClass::Iterator)
                    || class.is_known(db, KnownClass::AsyncIterator))
                && let [yield_ty] = specialization.types(db)
            {
                let none = Type::none(db, env);
                Some(GeneratorTypes {
                    yield_ty: Some(*yield_ty),
                    send_ty: Some(none),
                    return_ty: Some(none),
                })
            } else {
                None
            }
        };

        match self {
            Type::NominalInstance(instance) => instance
                .class(db, env)
                .iter_mro(db)
                .find_map(from_class_base),
            Type::ProtocolInstance(protocol) => protocol
                .class_origin(db)
                .and_then(|class| class.iter_mro(db).find_map(from_class_base))
                .map(|types| {
                    protocol
                        .materialization_kind(db)
                        .map_or(types, |kind| types.materialize(db, env, kind))
                }),
            Type::TypeAlias(alias) => alias.value_type(db).generator_types(db, env, mode),
            // A provisional recursive body may unfold to itself without exposing a generator.
            Type::Recursive(recursive) => recursive
                .unfold(db, env)
                .into_unfolded()?
                .generator_types(db, env, mode),
            Type::Union(union) => {
                let mut yield_builder = Some(UnionBuilder::new(db, env));
                let mut send_builder = Some(UnionBuilder::new(db, env));
                let mut return_builder = Some(UnionBuilder::new(db, env));

                for ty in union.elements(db) {
                    let gt = ty.generator_types(db, env, mode)?;
                    match gt.yield_ty {
                        Some(ty) => yield_builder = yield_builder.map(|b| b.add(ty)),
                        None => yield_builder = None,
                    }
                    match gt.send_ty {
                        Some(ty) => send_builder = send_builder.map(|b| b.add(ty)),
                        None => send_builder = None,
                    }
                    match gt.return_ty {
                        Some(ty) => return_builder = return_builder.map(|b| b.add(ty)),
                        None => return_builder = None,
                    }
                }

                Some(GeneratorTypes {
                    yield_ty: yield_builder.map(UnionBuilder::build),
                    send_ty: send_builder.map(UnionBuilder::build),
                    return_ty: return_builder.map(UnionBuilder::build),
                })
            }
            Type::Intersection(intersection) => {
                // Using `positive()` rather than `positive_elements_or_object()` is safe
                // here because `object` is not a generator, so falling back to it would
                // still return `None`.
                let mut yield_builder = Some(IntersectionBuilder::new(db, env));
                let mut send_builder = Some(IntersectionBuilder::new(db, env));
                let mut return_builder = Some(IntersectionBuilder::new(db, env));
                let mut any_success = false;

                for ty in intersection.positive(db) {
                    let Some(gt) = ty.generator_types(db, env, mode) else {
                        continue;
                    };
                    any_success = true;
                    match gt.yield_ty {
                        Some(ty) => {
                            yield_builder = yield_builder.map(|b| b.add_positive(ty));
                        }
                        None => yield_builder = None,
                    }
                    match gt.send_ty {
                        Some(ty) => {
                            send_builder = send_builder.map(|b| b.add_positive(ty));
                        }
                        None => send_builder = None,
                    }
                    match gt.return_ty {
                        Some(ty) => {
                            return_builder = return_builder.map(|b| b.add_positive(ty));
                        }
                        None => return_builder = None,
                    }
                }

                if !any_success {
                    return None;
                }

                Some(GeneratorTypes {
                    yield_ty: yield_builder.map(IntersectionBuilder::build),
                    send_ty: send_builder.map(IntersectionBuilder::build),
                    return_ty: return_builder.map(IntersectionBuilder::build),
                })
            }
            ty @ (Type::Dynamic(_) | Type::Divergent(_) | Type::Never) => Some(GeneratorTypes {
                yield_ty: Some(ty),
                send_ty: Some(ty),
                return_ty: Some(ty),
            }),
            _ => None,
        }
    }

    /// Extract explicit send constraints from a generator function's return annotation.
    ///
    /// An iterator annotation does not expose `send`, but its presence in a union must not
    /// discard the send constraints from other generator alternatives.
    fn generator_annotation_send_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        if let Some(union) = self.as_union_like(db) {
            let mut send_types = union
                .elements(db)
                .iter()
                .filter_map(|ty| ty.generator_annotation_send_type(db, env));
            let first = send_types.next()?;
            return Some(
                send_types
                    .fold(UnionBuilder::new(db, env).add(first), UnionBuilder::add)
                    .build(),
            );
        }

        self.generator_types(db, env, GeneratorTypeMode::GeneratorOnly)
            .and_then(|types| types.send_ty)
    }

    fn generator_return_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        self.generator_types(db, env, GeneratorTypeMode::IteratorDefaults)
            .and_then(|generator_types| generator_types.return_ty)
    }

    /// Find a delegated generator's send type that cannot accept `send_ty`.
    ///
    /// Check union members independently to preserve gradual assignability. Intersecting
    /// `list[int]` and `list[str]` would give `Never`, incorrectly rejecting `list[Any]`.
    fn incompatible_yield_from_send_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        send_ty: Type<'db>,
    ) -> Option<Type<'db>> {
        if let Some(union) = self.as_union_like(db) {
            return union
                .elements(db)
                .iter()
                .find_map(|ty| ty.incompatible_yield_from_send_type(db, env, send_ty));
        }

        let inner_send_ty = self
            .generator_types(db, env, GeneratorTypeMode::GeneratorOnly)
            .and_then(|generator_types| generator_types.send_ty)
            .unwrap_or_else(|| Type::none(db, env));
        (!send_ty.is_assignable_to(db, env, inner_send_ty)).then_some(inner_send_ty)
    }

    /// Return the instance approximation, discarding whether the projection is exact.
    ///
    /// Use this only when an over-approximation is sound, such as constructor inference or a
    /// source-side relation. Target-side subtype checks must use [`Self::to_instance`].
    #[must_use]
    pub(crate) fn to_instance_approximation(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        self.to_instance(db, env)
            .map(InstanceProjection::into_inner)
    }

    /// Project this class-object type into its instance type while preserving projection quality.
    #[must_use]
    fn to_instance(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<InstanceProjection<Type<'db>>> {
        match self {
            Type::Overlapping(overlapping) => overlapping.value_type(db, env).to_instance(db, env),
            Type::Restricted(restricted) => restricted.value_type(db).to_instance(db, env),
            Type::Deferred(deferred) => deferred.reduced(db, env).to_instance(db, env),
            Type::Recursive(recursive) => recursive
                .unfold(db, env)
                .map(|unfolded| unfolded.to_instance(db, env))
                .unwrap_or(Some(InstanceProjection::Exact(self))),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::Dynamic(_) | Type::Divergent(_) | Type::Never => {
                Some(InstanceProjection::Exact(self))
            }
            Type::ClassLiteral(class) => {
                let instance = Type::instance(db, env, class.default_specialization(db));
                Some(InstanceProjection::new(
                    instance,
                    instance.is_nominal_instance()
                        && class.is_final(db)
                        && class.generic_context(db).is_none(),
                ))
            }
            Type::GenericAlias(alias) => {
                let instance = Type::instance(db, env, ClassType::from(alias));
                Some(InstanceProjection::new(
                    instance,
                    instance.is_nominal_instance() && alias.origin(db).is_final(db),
                ))
            }
            Type::SubclassOf(subclass_of_ty) => Some(InstanceProjection::Exact(
                subclass_of_ty.to_instance(db, env),
            )),
            Type::KnownInstance(KnownInstanceType::NewType(newtype)) => Some(
                InstanceProjection::OverApproximation(Type::NewTypeInstance(newtype)),
            ),
            Type::Union(union) => union.to_instance(db, env),
            Type::UnsafeUnion(unsafe_union) => unsafe_union.to_instance(db, env),
            // If there is no bound or constraints on a typevar `T`, `T: object` implicitly, which
            // has no instance type. Otherwise, synthesize a typevar with bound or constraints
            // mapped through `to_instance`.
            Type::TypeVar(bound_typevar) => bound_typevar
                .to_instance(db, env)
                .map(|projection| projection.map(Type::TypeVar)),
            Type::TypeAlias(alias) => alias.value_type(db).to_instance(db, env),
            Type::Intersection(intersection) => intersection.to_instance(db, env),
            // An instance of class `C` may itself have instances if `C` is a subclass of `type`.
            Type::NominalInstance(instance) => KnownClass::Type
                .to_class_literal(db, env)
                .to_class_type(db)
                .is_some_and(|type_class| {
                    instance.class(db, env).is_subclass_of(db, env, type_class)
                })
                .then_some(InstanceProjection::OverApproximation(Type::object())),
            Type::FunctionLiteral(_)
            | Type::Callable(..)
            | Type::KnownBoundMethod(_)
            | Type::BoundMethod(_)
            | Type::WrapperDescriptor(_)
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::ProtocolInstance(_)
            | Type::SpecialForm(_)
            | Type::KnownInstance(_)
            | Type::PropertyInstance(_)
            | Type::SlotDescriptor(_)
            | Type::ModuleLiteral(_)
            | Type::LiteralValue(_)
            | Type::BoundSuper(_)
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::TypeIs(_)
            | Type::TypeGuard(_)
            | Type::TypeForm(_)
            | Type::TypedDict(_)
            | Type::EnumComplement(_)
            | Type::NewTypeInstance(_) => None,
        }
    }

    /// If we see a value of this type used as a type expression, what type does it name?
    ///
    /// For example, the builtin `int` as a value expression is of type
    /// `Type::ClassLiteral(builtins.int)`, that is, it is the `int` class itself. As a type
    /// expression, it names the type `Type::NominalInstance(builtins.int)`, that is, all objects whose
    /// `__class__` is `int`.
    ///
    /// The `scope_id` and `typevar_binding_context` arguments must always come from the file we are currently inferring, so
    /// as to avoid cross-module AST dependency.
    fn in_type_expression(
        &self,
        db: &'db dyn Db,
        scope_id: ScopeId<'db>,
        typevar_binding_context: Option<Definition<'db>>,
        inference_flags: InferenceFlags,
    ) -> Result<Type<'db>, InvalidTypeExpressionError<'db>> {
        self.in_type_expression_impl(db, scope_id, typevar_binding_context, inference_flags)
    }

    fn in_type_expression_impl(
        &self,
        db: &'db dyn Db,
        scope_id: ScopeId<'db>,
        typevar_binding_context: Option<Definition<'db>>,
        inference_flags: InferenceFlags,
    ) -> Result<Type<'db>, InvalidTypeExpressionError<'db>> {
        let env = &ProgramEnvironment::from_scope(scope_id);
        match self {
            Type::Overlapping(overlapping) => overlapping.value_type(db, env).in_type_expression(
                db,
                scope_id,
                typevar_binding_context,
                inference_flags,
            ),
            Type::Restricted(restricted) => restricted.value_type(db).in_type_expression(
                db,
                scope_id,
                typevar_binding_context,
                inference_flags,
            ),
            Type::Deferred(deferred) => deferred.reduced(db, env).in_type_expression(
                db,
                scope_id,
                typevar_binding_context,
                inference_flags,
            ),
            Type::Recursive(recursive) => recursive
                .unfold(db, env)
                .map(|unfolded| {
                    unfolded.in_type_expression_impl(
                        db,
                        scope_id,
                        typevar_binding_context,
                        inference_flags,
                    )
                })
                .unwrap_or(Ok(*self)),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            // Special cases for `float` and `complex`
            // https://typing.python.org/en/latest/spec/special-types.html#special-cases-for-float-and-complex
            //
            // basedpython opts out: in `.by` files, `float` means `float` and
            // `complex` means `complex` — the typing-spec promotion is not
            // applied. when a .by file is transpiled, these annotations
            // rewrite to `JustFloat` / `JustComplex`, which preserves the
            // strict meaning for .py consumers
            Type::ClassLiteral(class) => {
                // a based-enum sum type (`enum Shape:`) denotes the union of its
                // variants' instance types (`Circle | Square | Empty`) when used
                // as a type, so annotations, assignability, and match
                // exhaustiveness all see the closed set of variants
                if let ClassLiteral::Static(static_class) = class
                    && let Some(union) =
                        crate::types::class::based_enum_variant_union(db, *static_class)
                {
                    return Ok(union);
                }
                let file = scope_id.file(db);
                // the vendored typeshed is `.byi`, so it lands here with every
                // other basedpython source: the promotion does not apply to it.
                // the stubs say what they mean instead — the `numeric-promotion`
                // typeshed patch writes `int | float` into every parameter that
                // was relying on the spec to supply the `int`, and leaves the
                // positions that only ever *produce* a number alone
                //
                // `strict-float` asks a `.py` module for the same numeric model a
                // `.by` file has: `float` means float. it is not only a checking
                // question — the wider annotation is why a `.py` `list[float]` cannot
                // be an unboxed buffer, so this is what the compiler reads too
                let is_by = file.source_type(db).is_basedpython()
                    || db.analysis_settings(file).strict_float;
                let ty = match class.known(db) {
                    Some(KnownClass::Complex) if !is_by => KnownUnion::Complex.to_type(db, env),
                    Some(KnownClass::Float)
                        if !is_by
                            && !inference_flags
                                .contains(InferenceFlags::DISABLE_INT_FLOAT_SPECIAL_CASE) =>
                    {
                        KnownUnion::Float.to_type(db, env)
                    }
                    _ => Type::instance(db, env, class.default_specialization(db)),
                };
                Ok(ty)
            }
            Type::GenericAlias(alias) => {
                Ok(specialized_class_instance(db, env, ClassType::from(*alias)))
            }

            Type::SubclassOf(_)
            | Type::EnumComplement(_)
            | Type::LiteralValue(_)
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::ModuleLiteral(_)
            | Type::TypeVar(_)
            | Type::Callable(_)
            | Type::BoundMethod(_)
            | Type::WrapperDescriptor(_)
            | Type::KnownBoundMethod(_)
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::Never
            | Type::FunctionLiteral(_)
            | Type::BoundSuper(_)
            | Type::ProtocolInstance(_)
            | Type::PropertyInstance(_)
            | Type::SlotDescriptor(_)
            | Type::TypeIs(_)
            | Type::TypeGuard(_)
            | Type::TypeForm(_)
            | Type::TypedDict(_) => Err(InvalidTypeExpressionError {
                invalid_expressions: smallvec_inline![InvalidTypeExpression::InvalidType(
                    *self, scope_id
                )],
                fallback_type: Type::unknown(),
            }),

            Type::KnownInstance(known_instance) => match known_instance {
                // basedpython: a match type is a function from its arguments to a type, not
                // a name for one, so an application is a deferred operation rather than a
                // `Type::TypeAlias`. That is what lets it survive being resolved somewhere
                // its arguments are still type parameters, and reduce once they are known
                KnownInstanceType::TypeAliasType(alias) => {
                    Ok(type_alias_application(db, env, *alias))
                }
                KnownInstanceType::NewType(newtype) => Ok(Type::NewTypeInstance(*newtype)),
                KnownInstanceType::TypeVar(typevar) => {
                    if !inference_flags.contains(InferenceFlags::ALLOW_PARAMSPEC_TYPE_EXPR)
                        && typevar.is_parameter_pack(db)
                    {
                        let invalid = if typevar.is_keyword_variadic(db) {
                            InvalidTypeExpression::InvalidBareKeywordVariadic(*typevar)
                        } else {
                            InvalidTypeExpression::InvalidBareParamSpec(*typevar)
                        };
                        return Err(InvalidTypeExpressionError {
                            invalid_expressions: smallvec_inline![invalid],
                            fallback_type: Type::unknown(),
                        });
                    }
                    if !inference_flags.contains(InferenceFlags::IN_UNPACK_TYPE_ARGUMENT)
                        && typevar.is_typevartuple(db)
                    {
                        return Err(InvalidTypeExpressionError {
                            invalid_expressions: smallvec_inline![
                                InvalidTypeExpression::InvalidBareTypeVarTuple(*typevar)
                            ],
                            fallback_type: Type::unknown(),
                        });
                    }
                    let index = semantic_index(db, scope_id.program_file(db));
                    Ok(bind_typevar(
                        db,
                        index,
                        scope_id.file_scope_id(db),
                        typevar_binding_context,
                        *typevar,
                    )
                    .map(Type::TypeVar)
                    .unwrap_or(*self))
                }
                KnownInstanceType::Deprecated(_) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::Deprecated],
                    fallback_type: Type::unknown(),
                }),
                KnownInstanceType::Field(__call__) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::Field],
                    fallback_type: Type::unknown(),
                }),
                KnownInstanceType::ConstraintSet(__call__) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::ConstraintSet],
                    fallback_type: Type::unknown(),
                }),
                KnownInstanceType::ConstraintSetSolution(__call__) => {
                    Err(InvalidTypeExpressionError {
                        invalid_expressions: smallvec_inline![
                            InvalidTypeExpression::ConstraintSetSolution
                        ],
                        fallback_type: Type::unknown(),
                    })
                }
                KnownInstanceType::GenericContext(__call__) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::GenericContext],
                    fallback_type: Type::unknown(),
                }),
                KnownInstanceType::Specialization(__call__) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::Specialization],
                    fallback_type: Type::unknown(),
                }),
                KnownInstanceType::SubscriptedProtocol(_) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::Protocol],
                    fallback_type: Type::unknown(),
                }),
                KnownInstanceType::SubscriptedGeneric(_) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::Generic],
                    fallback_type: Type::unknown(),
                }),
                KnownInstanceType::NamedTupleSpec(_) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::NamedTupleSpec],
                    fallback_type: Type::unknown(),
                }),
                KnownInstanceType::UnionType(instance) => instance.union_type(db, env),
                KnownInstanceType::Literal(ty) => Ok(ty.inner(db)),
                KnownInstanceType::Annotated(ty) => Ok(ty.inner(db)),
                // a wrapped optional is already an instance type; it denotes itself
                KnownInstanceType::WrappedOptional(ty) => {
                    Ok(Type::KnownInstance(KnownInstanceType::WrappedOptional(*ty)))
                }
                KnownInstanceType::WrappedOptionalClass(ty) => Ok(ty.inner(db)),
                KnownInstanceType::TypeGenericAlias(instance) => {
                    // When `type[…]` appears in a value position (e.g. in an implicit type alias),
                    // we infer its argument as a type expression. This ensures that we can emit
                    // diagnostics for invalid type expressions, and more importantly, that we can
                    // make use of stringified annotations. The drawback is that we need to turn
                    // instances back into the corresponding subclass-of types here. This process
                    // (`int` -> instance of `int` -> subclass of `int`) can be lossy, but it is
                    // okay for all valid arguments to `type[…]`.

                    Ok(instance.inner(db).to_meta_type(db, env))
                }
                KnownInstanceType::Callable(callable) => Ok(Type::Callable(*callable)),
                KnownInstanceType::LiteralStringAlias(ty) => Ok(ty.inner(db)),
                KnownInstanceType::Sentinel(sentinel) => {
                    Ok(Type::KnownInstance(KnownInstanceType::Sentinel(*sentinel)))
                }
                KnownInstanceType::FunctoolsPartial(_)
                | KnownInstanceType::FunctoolsPartialCall(_)
                | KnownInstanceType::MethodWrapper(_)
                | KnownInstanceType::Range(_) => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::InvalidType(
                        *self, scope_id
                    )],
                    fallback_type: Type::unknown(),
                }),
            },

            Type::SpecialForm(special_form) => special_form
                .in_type_expression(db, scope_id, typevar_binding_context, inference_flags)
                .map_err(|err| {
                    let fallback_type = match err {
                        InvalidTypeExpression::Concatenate
                        | InvalidTypeExpression::RequiresTwoArguments(
                            SpecialFormType::Concatenate,
                        ) => Type::Dynamic(DynamicType::InvalidConcatenateUnknown),
                        InvalidTypeExpression::TypingSelfWithIncompatibleReceiver(typing_self) => {
                            Type::TypeVar(typing_self)
                        }
                        _ => Type::unknown(),
                    };

                    InvalidTypeExpressionError {
                        fallback_type,
                        invalid_expressions: smallvec_inline![err],
                    }
                }),

            Type::Union(union) => {
                let mut builder = UnionBuilder::new(db, env);
                let mut invalid_expressions = smallvec::SmallVec::default();
                for element in union.elements(db) {
                    match element.in_type_expression_impl(
                        db,
                        scope_id,
                        typevar_binding_context,
                        inference_flags,
                    ) {
                        Ok(type_expr) => builder = builder.add(type_expr),
                        Err(InvalidTypeExpressionError {
                            fallback_type,
                            invalid_expressions: new_invalid_expressions,
                        }) => {
                            invalid_expressions.extend(new_invalid_expressions);
                            builder = builder.add(fallback_type);
                        }
                    }
                }
                if invalid_expressions.is_empty() {
                    Ok(builder.build())
                } else {
                    Err(InvalidTypeExpressionError {
                        fallback_type: builder.build(),
                        invalid_expressions,
                    })
                }
            }

            Type::Dynamic(_) | Type::Divergent(_) => Ok(*self),

            Type::NominalInstance(instance) => match instance.known_class(db) {
                Some(KnownClass::NoneType) => Ok(Type::none(db, env)),
                // TODO: Emit an invalid-type-form diagnostic and recover to `Unknown` for
                // unrecognized `TypeVar` and `TypeVarTuple` instances.
                Some(KnownClass::TypeVar) => Ok(todo_type!(
                    "unrecognized `typing.TypeVar` instances should be invalid type expressions"
                )),
                Some(KnownClass::TypeVarTuple | KnownClass::ExtensionsTypeVarTuple) => {
                    Ok(todo_type!(
                        "unrecognized `typing.TypeVarTuple` instances \
                        should be invalid type expressions"
                    ))
                }
                // basedpython: a value that stands for a type, given to a function that the body
                // of a `type def` calls
                Some(KnownClass::TypeInfo) => {
                    Ok(type_fn::type_of_type_info(db, env, *self).unwrap_or_else(Type::unknown))
                }
                _ => Err(InvalidTypeExpressionError {
                    invalid_expressions: smallvec_inline![InvalidTypeExpression::InvalidType(
                        *self, scope_id
                    )],
                    fallback_type: Type::unknown(),
                }),
            },

            Type::Intersection(_) => Ok(todo_type!("Type::Intersection.in_type_expression")),

            Type::UnsafeUnion(unsafe_union) => {
                let mut invalid_expressions = smallvec::SmallVec::default();
                let ty = unsafe_union.map_elements(db, env, |element| {
                    match element.in_type_expression(
                        db,
                        scope_id,
                        typevar_binding_context,
                        inference_flags,
                    ) {
                        Ok(type_expr) => type_expr,
                        Err(InvalidTypeExpressionError {
                            fallback_type,
                            invalid_expressions: new_invalid_expressions,
                        }) => {
                            invalid_expressions.extend(new_invalid_expressions);
                            fallback_type
                        }
                    }
                });
                if invalid_expressions.is_empty() {
                    Ok(ty)
                } else {
                    Err(InvalidTypeExpressionError {
                        fallback_type: ty,
                        invalid_expressions,
                    })
                }
            }

            Type::TypeAlias(alias) => alias.value_type(db).in_type_expression_impl(
                db,
                scope_id,
                typevar_binding_context,
                inference_flags,
            ),

            Type::NewTypeInstance(_) => Err(InvalidTypeExpressionError {
                invalid_expressions: smallvec_inline![InvalidTypeExpression::InvalidType(
                    *self, scope_id
                )],
                fallback_type: Type::unknown(),
            }),
        }
    }

    /// basedpython: the name of the class this type is an instance of, when it is
    /// a nominal instance of exactly one class.
    ///
    /// The native compiler needs it to decide whether a value has a class whose
    /// layout it emitted, and so whether an attribute read can be a field read at
    /// a compile-time offset rather than a `PyObject_GetAttr`.
    pub fn nominal_class_name(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<&'db str> {
        match self {
            Type::NominalInstance(instance) => Some(instance.class(db, env).name(db).as_str()),
            _ => None,
        }
    }

    /// basedpython: the file the class [`Type::nominal_class_name`] names is written
    /// in.
    ///
    /// The name alone is not an identity, and the native compiler keys the layouts it
    /// emitted by name. `csv` declares a `Dialect` of its own and imports
    /// `_csv.Dialect` beside it, so the name matched a class from another module
    /// entirely and a value of it was narrowed to a struct it is not. This is what
    /// settles which of the two a type is.
    pub fn nominal_class_file(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<File> {
        match self {
            Type::NominalInstance(instance) => {
                Some(instance.class(db, env).class_literal(db).file(db))
            }
            _ => None,
        }
    }

    /// basedpython: the element type of a `list[T]`, when this is one
    ///
    /// a consumer that compiles container operations needs the element to decide a
    /// representation for the buffer, which the class name alone does not give
    pub fn list_element_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        let Type::NominalInstance(instance) = self else {
            return None;
        };
        let class = instance.class(db, env);
        if class.name(db).as_str() != "list" {
            return None;
        }
        let alias = class.into_generic_alias()?;
        match alias.specialization(db).types(db) {
            [element] => Some(*element),
            _ => None,
        }
    }

    /// basedpython: the element types of an *exact* `tuple` whose length is
    /// statically known, when this is one
    ///
    /// a consumer that compiles a pair into registers rather than onto the heap
    /// needs both the length and each element's type, and it needs the tuple to be
    /// exactly a `tuple`: a `NamedTuple` or any other subclass carries attributes
    /// and methods a plain one does not, so rebuilding it from its elements would
    /// hand back a different object
    pub fn fixed_tuple_element_types(self, db: &'db dyn Db) -> Option<Box<[Type<'db>]>> {
        let spec = self.exact_tuple_instance_spec(db)?;
        let fixed = spec.as_fixed_length()?;
        Some(fixed.all_elements().into())
    }

    /// whether nothing can be a subclass of this instance's nominal class
    ///
    /// only `@final`. **not** `sealed`, which closes the world *outside* the
    /// workspace and says nothing about a subclass inside it — a consumer
    /// that compiles a method call needs to know no override exists anywhere, and
    /// sealing licenses a switch over the known subclasses rather than a direct call
    pub fn nominal_class_is_exact(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        match self {
            Type::NominalInstance(instance) => instance.class(db, env).is_final(db),
            _ => false,
        }
    }

    /// basedpython: the instance type of the class this type is a literal of.
    ///
    /// The native compiler holds the `class` statements a module writes and needs to
    /// ask what a value of one could stand in for: an emitted instance is its layout,
    /// so a place one could be standing in is a place a `weakref.ref` cannot be taken
    /// from. The answer is deliberately an over-approximation — the question is
    /// whether such a value could be there at all, not whether it must be.
    pub fn basedpython_instance_of(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        self.to_instance_approximation(db, env)
    }

    /// The type `NoneType` / `None`
    pub fn none(db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        KnownClass::NoneType.to_instance(db, env)
    }

    /// Given a type that is assumed to represent an instance of a class,
    /// return a type that represents that class itself.
    ///
    /// Note: the return type of `type(obj)` is subtly different from this.
    /// See `Self::dunder_class` for more details.
    #[must_use]
    fn to_meta_type(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        self.to_meta_type_with_recursion(db, env, &TypeRecursionContext::default())
    }

    fn to_meta_type_with_recursion(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        context: &TypeRecursionContext<'db>,
    ) -> Type<'db> {
        fn to_meta_type_inner<'db>(
            db: &'db dyn Db,
            env: &ProgramEnvironment<'db>,
            ty: Type<'db>,
            context: &TypeRecursionContext<'db>,
            visitor: &ActiveRecursionDetector<TypeAliasType<'db>>,
        ) -> Type<'db> {
            match ty {
                Type::Overlapping(overlapping) => {
                    to_meta_type_inner(db, env, overlapping.value_type(db, env), context, visitor)
                }
                Type::Restricted(restricted) => {
                    to_meta_type_inner(db, env, restricted.value_type(db), context, visitor)
                }
                Type::Deferred(deferred) => {
                    to_meta_type_inner(db, env, deferred.reduced(db, env), context, visitor)
                }
                Type::Recursive(recursive) => recursive
                    .unfold(db, env)
                    .map(|unfolded| to_meta_type_inner(db, env, unfolded, context, visitor))
                    .into_type(),
                Type::RecursiveVar(_) => {
                    unreachable!("semantic operation on an unbound recursive variable")
                }
                Type::Never => Type::Never,
                Type::NominalInstance(instance) => instance.to_meta_type(db, env),
                Type::KnownInstance(known_instance) => known_instance.to_meta_type(db, env),
                Type::SpecialForm(special_form) => special_form.to_meta_type(db, env),
                Type::PropertyInstance(property) => {
                    property.instance_class(db).to_class_literal(db, env)
                }
                Type::SlotDescriptor(_) => {
                    KnownClass::MemberDescriptorType.to_class_literal(db, env)
                }
                Type::Union(union) => union.map(db, env, |ty| {
                    to_meta_type_inner(db, env, *ty, context, visitor)
                }),
                Type::UnsafeUnion(unsafe_union) => unsafe_union.map_elements(db, env, |element| {
                    to_meta_type_inner(db, env, element, context, visitor)
                }),
                Type::TypeIs(_) | Type::TypeGuard(_) => KnownClass::Bool.to_class_literal(db, env),
                Type::TypeForm(_) => to_meta_type_inner(db, env, Type::object(), context, visitor),
                Type::LiteralValue(literal) => match literal.kind() {
                    LiteralValueTypeKind::Bool(_) => KnownClass::Bool.to_class_literal(db, env),
                    LiteralValueTypeKind::Bytes(_) => KnownClass::Bytes.to_class_literal(db, env),
                    LiteralValueTypeKind::Int(_) | LiteralValueTypeKind::IntRange(_) => {
                        KnownClass::Int.to_class_literal(db, env)
                    }
                    LiteralValueTypeKind::Enum(enum_literal) => {
                        // a based enum's unit variant is a singleton instance of its
                        // own subclass, not of the enum — only the all-unit `Enum`
                        // shape makes a member's class the enum itself
                        let variant_class =
                            enum_literal.enum_class(db).as_static().and_then(|class| {
                                crate::types::class::based_enum_unit_variant_class(
                                    db,
                                    class,
                                    enum_literal.name(db),
                                )
                            });
                        Type::ClassLiteral(
                            variant_class.unwrap_or_else(|| enum_literal.enum_class(db)),
                        )
                    }
                    LiteralValueTypeKind::String(_)
                    | LiteralValueTypeKind::LiteralString
                    | LiteralValueTypeKind::Template(_) => {
                        KnownClass::Str.to_class_literal(db, env)
                    }
                    LiteralValueTypeKind::Float(_) => KnownClass::Float.to_class_literal(db, env),
                    LiteralValueTypeKind::Complex(_) => {
                        KnownClass::Complex.to_class_literal(db, env)
                    }
                },
                Type::FunctionLiteral(function) => {
                    function.runtime_class(db).to_class_literal(db, env)
                }
                Type::BoundMethod(_) => KnownClass::MethodType.to_class_literal(db, env),
                Type::KnownBoundMethod(method) => method.class().to_class_literal(db, env),
                Type::WrapperDescriptor(_) => {
                    KnownClass::WrapperDescriptorType.to_class_literal(db, env)
                }
                Type::DataclassDecorator(_) => KnownClass::FunctionType.to_class_literal(db, env),
                Type::Callable(callable) if let Some(class) = callable.runtime_class(db) => {
                    class.to_class_literal(db, env)
                }
                Type::Callable(_) | Type::DataclassTransformer(_) => {
                    KnownClass::Type.to_instance(db, env)
                }
                Type::ModuleLiteral(_) => KnownClass::ModuleType.to_class_literal(db, env),
                Type::TypeVar(bound_typevar) => {
                    SubclassOfType::from(db, env, SubclassOfInner::TypeVar(bound_typevar))
                }
                Type::ClassLiteral(class) => class.metaclass(db),
                Type::GenericAlias(alias) => ClassType::from(alias).metaclass(db),
                Type::SubclassOf(subclass_of_ty)
                    if let SubclassOfInner::TypeVar(typevar) = subclass_of_ty.subclass_of() =>
                {
                    // Transposition changes a type variable's bounds but preserves its bound
                    // identity. Guard by that identity so newly transposed instances still match.
                    context.meta_type.typevars.visit(
                        &(env.program(db), typevar.identity(db)),
                        || KnownClass::Type.to_instance(db, env),
                        || subclass_of_ty.to_meta_type_with_recursion(db, env, context),
                    )
                }
                Type::SubclassOf(subclass_of_ty) => {
                    subclass_of_ty.to_meta_type_with_recursion(db, env, context)
                }
                Type::Dynamic(dynamic) => {
                    SubclassOfType::from(db, env, SubclassOfInner::Dynamic(dynamic))
                }
                Type::Divergent(_) => ty,
                Type::Intersection(intersection) => {
                    if let Some(alternatives) = intersection.finite_alternative_union(db, env) {
                        to_meta_type_inner(db, env, alternatives, context, visitor)
                    } else {
                        // Negative constraints do not generally constrain classes: `int & ~Literal[0]`
                        // still has meta-type `type[int]`. Pure negations are bounded by `object`.
                        let mut builder = IntersectionBuilder::new(db, env);
                        for positive in intersection.positive_elements_or_object(db) {
                            builder.add_positive_in_place(to_meta_type_inner(
                                db, env, positive, context, visitor,
                            ));
                        }

                        // An exclusion can narrow a type variable's union bound to a definite class:
                        // `(T: C | None) & ~None` has meta-type `type[T] & type[C]`.
                        // If the remaining bound is a class object, retain its metaclass instead.
                        // Structural bounds need separate runtime-class handling (see `dunder_class`).
                        if !intersection.negative(db).is_empty()
                            && intersection
                                .iter_positive(db)
                                .any(|positive| matches!(positive, Type::TypeVar(_)))
                            && let Some(narrowed_bound) =
                                match intersection.with_expanded_typevars_and_newtypes(db, env) {
                                    bound @ (Type::NominalInstance(_)
                                    | Type::ClassLiteral(_)
                                    | Type::GenericAlias(_)) => Some(bound),
                                    bound @ Type::SubclassOf(subclass_of)
                                        if let SubclassOfInner::Class(_) =
                                            subclass_of.subclass_of() =>
                                    {
                                        Some(bound)
                                    }
                                    _ => None,
                                }
                        {
                            builder.add_positive_in_place(to_meta_type_inner(
                                db,
                                env,
                                narrowed_bound,
                                context,
                                visitor,
                            ));
                        }

                        builder.build()
                    }
                }
                Type::EnumComplement(complement) => to_meta_type_inner(
                    db,
                    env,
                    complement.remaining_literal_union(db, env),
                    context,
                    visitor,
                ),
                Type::AlwaysTruthy | Type::AlwaysFalsy => KnownClass::Type.to_instance(db, env),
                Type::BoundSuper(_) => KnownClass::Super.to_class_literal(db, env),
                // Class-member lookup on a protocol instance must use the protocol's nominal class.
                // The structural `type[Protocol]` view is exposed by `dunder_class` and explicit
                // `type[Protocol]` annotations instead.
                Type::ProtocolInstance(protocol) => protocol.to_nominal_meta_type(db, env),
                // `TypedDict` instances are instances of `dict` at runtime, but its important that we
                // understand a more specific meta type in order to correctly handle `__getitem__`.
                Type::TypedDict(typed_dict) => match typed_dict {
                    TypedDictType::Class(class) => SubclassOfType::from(db, env, class),
                    TypedDictType::Synthesized(_) => SubclassOfType::from(
                        db,
                        env,
                        todo_type!("TypedDict synthesized meta-type").expect_dynamic(),
                    ),
                },
                Type::TypeAlias(alias) => {
                    // A repeated specialization adds no new classes to a recursive union. Changing
                    // type arguments can introduce other classes, so use an unconstrained metatype.
                    // Do not cache results: a projection made while another alias is active can omit
                    // classes that are only encountered later in that alias's union.
                    visitor.visit(
                        &alias,
                        || Type::Never,
                        || {
                            context.meta_type.aliases.visit(
                                &(env.program(db), alias),
                                || KnownClass::Type.to_instance(db, env),
                                || {
                                    let project_alias = || {
                                        to_meta_type_inner(
                                            db,
                                            env,
                                            alias.value_type_with_recursion(db, Some(context)),
                                            context,
                                            visitor,
                                        )
                                    };
                                    // Identity analysis can itself expand aliases, so establish the
                                    // exact-alias guard before checking for growing specializations.
                                    if let TypeIdentity::GrowingTypeAlias(definition) =
                                        Type::TypeAlias(alias).to_type_identity(db)
                                    {
                                        context.meta_type.growing_aliases.visit(
                                            &(env.program(db), definition),
                                            || KnownClass::Type.to_instance(db, env),
                                            project_alias,
                                        )
                                    } else {
                                        project_alias()
                                    }
                                },
                            )
                        },
                    )
                }
                Type::NewTypeInstance(newtype) => {
                    to_meta_type_inner(db, env, newtype.concrete_base_type(db), context, visitor)
                }
            }
        }

        to_meta_type_inner(db, env, self, context, &ActiveRecursionDetector::default())
    }

    /// Get the type of the `__class__` attribute of this type.
    ///
    /// For most types, this is equivalent to the meta type of this type. `TypedDict` types return
    /// `type[dict[str, object]]`, because their inhabitants are instances of `dict` at runtime.
    /// Class-backed protocols return their structural `type[Protocol]` view.
    #[must_use]
    fn dunder_class(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        fn dunder_class_inner<'db>(
            db: &'db dyn Db,
            env: &ProgramEnvironment<'db>,
            ty: Type<'db>,
            visitor: &ActiveRecursionDetector<TypeAliasType<'db>>,
        ) -> Type<'db> {
            match ty {
                Type::Union(union) => union.map(db, env, |element| {
                    dunder_class_inner(db, env, *element, visitor)
                }),
                Type::UnsafeUnion(unsafe_union) => unsafe_union.map_elements(db, env, |element| {
                    dunder_class_inner(db, env, element, visitor)
                }),
                Type::Intersection(intersection) => intersection
                    .try_dunder_class(db, env)
                    .unwrap_or_else(|| ty.to_meta_type(db, env)),
                Type::ProtocolInstance(protocol) => protocol.to_meta_type(db, env),
                Type::TypedDict(_) => KnownClass::Dict
                    .to_specialized_class_type(
                        db,
                        env,
                        &[KnownClass::Str.to_instance(db, env), Type::object()],
                    )
                    .map(Type::from)
                    // Guard against user-customized typesheds with a broken `dict` class
                    .unwrap_or_else(Type::unknown),
                // An alias is only a name for its value, so `__class__` has to be
                // answered by the value — otherwise the fallback below gives the
                // *meta* type, which for a `TypedDict` is the class it is modelled
                // by rather than the `dict` its inhabitants really are.
                //
                // An alias whose value names it again — `type R[T, U] = T | R[U, T]` — would
                // expand forever, so each one is entered once. It is invalid either way, and
                // the class of what it does hold is answered from the members that terminate.
                //
                // One whose arguments *grow* — `type R[T] = T | R[list[T]]` — is never the same
                // alias twice, so entering each once is no bound at all. The meta type handles
                // that shape already, and reaching it here means giving up the `TypedDict`
                // reading above, which such an alias does not have anyway.
                Type::TypeAlias(alias)
                    if !matches!(ty.to_type_identity(db), TypeIdentity::GrowingTypeAlias(_)) =>
                {
                    visitor.visit(
                        &alias,
                        || Type::Never,
                        || dunder_class_inner(db, env, alias.value_type(db), visitor),
                    )
                }
                _ => ty.to_meta_type(db, env),
            }
        }

        dunder_class_inner(db, env, self, &ActiveRecursionDetector::default())
    }

    #[must_use]
    fn apply_optional_specialization(
        self,
        db: &'db dyn Db,
        specialization: Option<Specialization<'db>>,
    ) -> Type<'db> {
        if let Some(specialization) = specialization {
            self.apply_specialization(db, specialization)
        } else {
            self
        }
    }

    /// basedpython: applies `specialization` at a member-projection boundary.
    ///
    /// This is the projecting counterpart of
    /// [`Type::apply_optional_owner_specialization_to_member`], and carries the same extra duty:
    /// the domain of a retained synthetic `Self` is rewritten along with everything else. Without
    /// it a method reached through `Box[int]` keeps `Box[T@Box]` as its `Self` bound, and the
    /// receiver then fails to satisfy a bound naming a variable the receiver has already fixed.
    #[must_use]
    fn apply_projected_owner_specialization_to_member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        specialization: Specialization<'db>,
    ) -> Type<'db> {
        self.apply_projected_specialization_impl(db, env, specialization, true)
    }

    /// basedpython: applies `specialization` to a member type, honoring any use-site variance
    /// projections it carries. with no projections this is exactly
    /// [`Type::apply_specialization`]; with projections, projected typevars are substituted
    /// directionally by position — see [`TypeMapping::ProjectUseSiteVariance`]. this is how
    /// `Container[out T]` rejects writes (and `Container[in T]` rejects reads) through
    /// *methods*, not just subscripts and attributes
    ///
    /// `specialize_self_domain` additionally rewrites the domain of a retained synthetic `Self`,
    /// which is what a projection boundary needs and what ordinary specialization must not do
    fn apply_projected_specialization_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        specialization: Specialization<'db>,
        specialize_self_domain: bool,
    ) -> Type<'db> {
        if specialization.projections(db).iter().any(Option::is_some) {
            let specialization = if specialize_self_domain {
                ApplySpecialization::specialization_for_member(specialization)
            } else {
                ApplySpecialization::specialization(specialization)
            };
            self.apply_type_mapping(
                db,
                env,
                &TypeMapping::ProjectUseSiteVariance {
                    specialization,
                    position: TypeVarVariance::Covariant,
                },
                TypeContext::default(),
            )
        } else {
            self.apply_specialization_impl(db, specialization, specialize_self_domain)
        }
    }

    /// basedpython: the `Option` analogue of
    /// [`Type::apply_projected_owner_specialization_to_member`]
    #[must_use]
    fn apply_projected_optional_owner_specialization_to_member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        specialization: Option<Specialization<'db>>,
    ) -> Type<'db> {
        if let Some(specialization) = specialization {
            self.apply_projected_owner_specialization_to_member(db, env, specialization)
        } else {
            self
        }
    }

    /// Freshens a member's method binders to avoid capturing typevars in incoming class arguments.
    /// Constructor lookup must do this before adding the inherited class generic context.
    fn freshen_member_for_owner_specialization(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        specialization: Option<Specialization<'db>>,
    ) -> Self {
        let Some(specialization) = specialization else {
            return self;
        };
        let freshen = |signatures: &CallableSignature<'db>| {
            signatures.freshen_for_owner_specialization(db, env, specialization)
        };
        match self {
            Type::FunctionLiteral(function) => {
                Type::FunctionLiteral(function.map_signatures(db, freshen))
            }
            Type::Callable(callable) => {
                Type::Callable(callable.with_signatures(db, freshen(callable.signatures(db))))
            }
            Type::BoundMethod(method) => Type::BoundMethod(method.with_func(
                db,
                method.func(db).freshen_member_for_owner_specialization(
                    db,
                    env,
                    Some(specialization),
                ),
            )),
            Type::PropertyInstance(property) => {
                let freshen = |ty: Type<'db>| {
                    ty.freshen_member_for_owner_specialization(db, env, Some(specialization))
                };
                Type::PropertyInstance(PropertyInstanceType::new_internal(
                    db,
                    property.getter(db).map(freshen),
                    property.setter(db).map(freshen),
                    property.deleter(db).map(freshen),
                    property.instance_class(db),
                    property.accessor_definitions(db),
                ))
            }
            Type::Union(union) => union.map(db, env, |ty| {
                ty.freshen_member_for_owner_specialization(db, env, Some(specialization))
            }),
            Type::Intersection(intersection) => {
                let mut builder = IntersectionBuilder::new(db, env).preserve_positive_aliases(true);
                for ty in intersection.positive(db) {
                    builder.add_positive_in_place(ty.freshen_member_for_owner_specialization(
                        db,
                        env,
                        Some(specialization),
                    ));
                }
                for ty in intersection.negative(db) {
                    builder.add_negative_in_place(ty.freshen_member_for_owner_specialization(
                        db,
                        env,
                        Some(specialization),
                    ));
                }
                builder.build()
            }
            _ => self,
        }
    }

    /// Projects a member from its generic owner, applying the owner's specialization to both
    /// ordinary occurrences and the domain of any retained synthetic `Self` variable.
    ///
    /// Rewriting the `Self` domain is specific to this projection boundary. Inference and other
    /// ordinary specializations must preserve that domain as fixed evidence.
    fn apply_optional_owner_specialization_to_member(
        self,
        db: &'db dyn Db,
        specialization: Option<Specialization<'db>>,
    ) -> Type<'db> {
        if let Some(specialization) = specialization {
            self.apply_specialization_impl(db, specialization, true)
        } else {
            self
        }
    }

    /// Returns whether the result of [`Self::apply_specialization`] can depend on the supplied
    /// type arguments, assuming ordinary substitution without materialization.
    /// Even when this returns `false`, applying the specialization can still normalize the type.
    ///
    /// [`any_over_type`] recursively visits union members, tuple elements, and type arguments.
    /// For `list[T]`, the visitor follows the instance's generic alias to its argument `T`.
    /// Finding a type variable anywhere in the type suffices to return `true`, even if it
    /// belongs to a different generic context. A false positive only prevents us from sharing
    /// a specialization across expected return types.
    ///
    /// Dynamic types and class literals are leaves. We conservatively return `true` for other
    /// forms, such as function literals whose lazily computed signatures can hide type variables.
    fn may_depend_on_specialization(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> bool {
        any_over_type(db, env, self, false, |ty| {
            !matches!(
                ty,
                Type::Dynamic(_)
                    | Type::ClassLiteral(_)
                    | Type::Union(_)
                    | Type::NominalInstance(_)
                    | Type::GenericAlias(_)
            )
        })
    }

    /// Applies a specialization to this type, replacing any typevars with the types that they are
    /// specialized to.
    ///
    /// Note that this does not specialize generic classes, functions, or type aliases! That is a
    /// different operation that is performed explicitly (via a subscript operation), or implicitly
    /// via a call to the generic object.
    fn apply_specialization(
        self,
        db: &'db dyn Db,
        specialization: Specialization<'db>,
    ) -> Type<'db> {
        self.apply_specialization_impl(db, specialization, false)
    }

    /// Applies either an ordinary specialization or an enclosing-owner specialization.
    ///
    /// Both modes share the same leaf fast paths. They differ only in whether a retained synthetic
    /// `Self` domain is part of the substitution.
    fn apply_specialization_impl(
        self,
        db: &'db dyn Db,
        specialization: Specialization<'db>,
        specialize_self_domain: bool,
    ) -> Type<'db> {
        if let Type::NominalInstance(instance) = self
            && !instance.is_definition_generic(db)
        {
            return self;
        }

        if let Type::TypeVar(typevar) = self
            && !typevar.is_paramspec(db)
        {
            match specialization.get(db, typevar) {
                Some(mapped) if specialization.materialization_kind(db).is_none() => return mapped,
                None if !specialize_self_domain || !typevar.typevar(db).is_self(db) => return self,
                _ => {}
            }
        }

        if matches!(
            self,
            Type::Dynamic(_)
                | Type::Divergent(_)
                | Type::Never
                | Type::WrapperDescriptor(_)
                | Type::DataclassDecorator(_)
                | Type::DataclassTransformer(_)
                | Type::ModuleLiteral(_)
                | Type::ClassLiteral(_)
                | Type::SpecialForm(_)
                | Type::AlwaysTruthy
                | Type::AlwaysFalsy
                | Type::BoundSuper(_)
                | Type::KnownInstance(
                    KnownInstanceType::SubscriptedProtocol(_)
                        | KnownInstanceType::SubscriptedGeneric(_)
                        | KnownInstanceType::TypeAliasType(_)
                        | KnownInstanceType::Deprecated(_)
                        | KnownInstanceType::ConstraintSet(_)
                        | KnownInstanceType::ConstraintSetSolution(_)
                        | KnownInstanceType::GenericContext(_)
                        | KnownInstanceType::Specialization(_)
                        | KnownInstanceType::Literal(_)
                        | KnownInstanceType::NewType(_)
                        | KnownInstanceType::Sentinel(_)
                        | KnownInstanceType::NamedTupleSpec(_),
                )
                | Type::KnownBoundMethod(
                    KnownBoundMethodType::StrStartswith(_)
                        | KnownBoundMethodType::RangeContains(_)
                        | KnownBoundMethodType::ConstraintSetLowerBound
                        | KnownBoundMethodType::ConstraintSetUpperBound
                        | KnownBoundMethodType::ConstraintSetEquality
                        | KnownBoundMethodType::ConstraintSetRange
                        | KnownBoundMethodType::ConstraintSetAlways
                        | KnownBoundMethodType::ConstraintSetNever
                        | KnownBoundMethodType::ConstraintSetImpliesSubtypeOf(_)
                        | KnownBoundMethodType::ConstraintSetSatisfies(_)
                        | KnownBoundMethodType::ConstraintSetExists(_)
                        | KnownBoundMethodType::ConstraintSetForAll(_)
                        | KnownBoundMethodType::ConstraintSetSolutionsFor(_)
                        | KnownBoundMethodType::ConstraintSetSolutions(_)
                        | KnownBoundMethodType::ConstraintSetIsAlwaysSatisfied(_)
                        | KnownBoundMethodType::ConstraintSetIsNeverSatisfied(_)
                        | KnownBoundMethodType::ConstraintSetIsTriviallyAlwaysSatisfied(_)
                        | KnownBoundMethodType::ConstraintSetIsTriviallyNeverSatisfied(_)
                        | KnownBoundMethodType::ConstraintSetWithDetailedDisplay(_)
                )
        ) {
            return self;
        }

        // basedpython: a template is the one literal value whose payload is
        // types, so it is the one that a specialization has to reach into
        if let Type::LiteralValue(literal) = self
            && literal.as_template().is_none()
        {
            return self;
        }

        self.apply_specialization_inner(db, specialization, specialize_self_domain)
    }

    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, id, _, _, _, _| Type::divergent(id),
        cycle_fn=|db, cycle, previous: &Type<'db>, value: Type<'db>, _, specialization: Specialization<'db>, _| {
            let env = ProgramEnvironment::from_program(
                specialization.generic_context(db).program(db),
            );
            value.cycle_normalized_impl(db, &env, *previous, cycle)
        },
        heap_size=ruff_memory_usage::heap_size
    )]
    fn apply_specialization_inner(
        self,
        db: &'db dyn Db,
        specialization: Specialization<'db>,
        specialize_self_domain: bool,
    ) -> Type<'db> {
        let env = &ProgramEnvironment::from_program(specialization.generic_context(db).program(db));
        let apply_specialization = ApplySpecialization::Specialization {
            specialization,
            specialize_self_domain,
        };
        let type_mapping = match specialization.materialization_kind(db) {
            None => TypeMapping::ApplySpecialization(apply_specialization),
            Some(materialization_kind) => TypeMapping::ApplySpecializationWithMaterialization {
                specialization: apply_specialization,
                materialization_kind,
            },
        };

        self.apply_type_mapping(db, env, &type_mapping, TypeContext::default())
    }

    fn apply_type_mapping<'a>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
    ) -> Type<'db> {
        self.apply_type_mapping_impl(
            db,
            env,
            type_mapping,
            tcx,
            &ApplyTypeMappingVisitor::new(env),
        )
    }

    /// basedpython: this type with every class and function `scope` defines generalized — see
    /// [`TypeMapping::GeneralizeLocalTypes`]
    ///
    /// a type that mentions none of them comes back as it is rather than rebuilt: rebuilding a
    /// type reaches for the classes it is made of, and a return type recovered inside a cycle is
    /// often in the very cycle that is still deciding what those classes are
    fn generalize_local_types(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        scope: ScopeId<'db>,
    ) -> Type<'db> {
        if !any_over_type(db, env, self, false, |ty| {
            ty.local_definition(db, scope).is_some()
        }) {
            return self;
        }
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::GeneralizeLocalTypes(scope),
            TypeContext::default(),
        )
    }

    /// What [`TypeMapping::GeneralizeLocalTypes`] replaces with a more general type: a class
    /// object or a function that `scope` defines
    ///
    /// basedpython: an instance of a class the scope defines, and a `type[C]` of one, are left as
    /// they are. they name no single object, so every call's value is one, and generalizing only
    /// the objects whose identity a call renews means applying the mapping twice changes nothing
    fn local_definition(
        self,
        db: &'db dyn Db,
        scope: ScopeId<'db>,
    ) -> Option<LocalDefinition<'db>> {
        // basedpython: the file is compared before the definition is looked up. looking up the
        // definition of a function or class another module defines reads that module's semantic
        // index, which would tie a caller that recovers a return type naming it to how that
        // module numbers its bindings
        let defined_here = |file: ProgramFile<'db>| file == scope.program_file(db);
        let is_local = |definition: Definition<'db>| {
            semantic_index(db, scope.program_file(db))
                .ancestor_scopes(definition.file_scope(db))
                .any(|(id, _)| id == scope.file_scope_id(db))
        };
        match self {
            Type::ClassLiteral(class)
                if defined_here(class.program_file(db))
                    && class.definition(db).is_some_and(is_local) =>
            {
                Some(LocalDefinition::ClassObject(
                    class.default_specialization(db),
                ))
            }
            Type::GenericAlias(alias)
                if let ClassLiteral::Static(origin) = alias.origin(db)
                    && defined_here(origin.program_file(db))
                    && is_local(origin.definition(db)) =>
            {
                Some(LocalDefinition::ClassObject(ClassType::Generic(alias)))
            }
            Type::FunctionLiteral(function)
                if defined_here(function.program_file(db)) && is_local(function.definition(db)) =>
            {
                Some(LocalDefinition::Function(function))
            }
            _ => None,
        }
    }

    fn apply_type_mapping_impl<'a>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Type<'db> {
        if let TypeMapping::StubToRuntime(mapping) = type_mapping
            && let Some(mapped) = mapping.map_type(db, env, self, |ty| {
                ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
            })
        {
            return mapped;
        }

        if let TypeMapping::WidenRecursiveInference(widening) = type_mapping {
            return widening.project(db, self, visitor);
        }
        // Each nested type is specialized independently of the parameter lists selected for
        // the enclosing callable (e.g., the return type of `Callable[P, Callable[P, None]]`).
        let underlying = type_mapping.without_bindings();
        let type_mapping = underlying.as_ref().unwrap_or(type_mapping);
        if let TypeMapping::GeneralizeLocalTypes(scope) = type_mapping {
            match self.local_definition(db, *scope) {
                // basedpython: every call makes a new class object, so a class the scope defines
                // cannot be handed back as the singleton `<class 'C'>` — but each of them is a
                // `C`, and `type[C]` keeps the members that `Unknown` would lose. a class
                // decorator that returns a subclass it defines is the common case
                Some(LocalDefinition::ClassObject(class)) => {
                    return SubclassOfType::from(db, env, class);
                }
                // Preserve the signature, but not the identity of a function object.
                Some(LocalDefinition::Function(function)) => {
                    return visitor.visit(db, self, type_mapping, || {
                        Type::Callable(CallableType::new(
                            db,
                            function
                                .signature_with_inferred_return_type(db)
                                .into_owned(),
                            function.callable_type_kind(db),
                        ))
                        .apply_type_mapping_impl(
                            db,
                            env,
                            type_mapping,
                            tcx,
                            visitor,
                        )
                    });
                }
                None => {}
            }
        }

        // If we are binding `typing.Self`, and this type is what we are binding `Self` to, return
        // early. This is not just an optimization, it also prevents us from infinitely expanding
        // the type, if it's something that can contain a `Self` reference.
        match type_mapping {
            TypeMapping::BindSelf(binding) if self == binding.self_type() => return self,
            _ => {}
        }

        // Recursive singleton promotion only recurses into `NominalInstance` types (tuples
        // and specialized generics). For all other types, return early.
        if matches!(
            type_mapping,
            TypeMapping::Promote(_, PromotionKind::SingletonsOnly)
        ) && !matches!(self, Type::NominalInstance(_))
        {
            return self;
        }

        if let Type::ClassLiteral(class) = self
            && matches!(
                type_mapping,
                TypeMapping::Promote(PromotionMode::On, PromotionKind::ClassLiteralsOnly)
            )
        {
            return SubclassOfType::from(db, visitor.env, class.default_specialization(db));
        }

        // Expand intersection-valued `ParamSpec`s before specializing a given callable.
        if let TypeMapping::ApplySpecialization(specialization)
        | TypeMapping::ApplySpecializationWithMaterialization { specialization, .. } =
            type_mapping
        {
            let Some(choices) = self.paramspec_choices(db, visitor.env, specialization) else {
                return Type::Callable(CallableType::unknown(db));
            };

            if !choices.is_empty() {
                // All branches specialize the same input type, so cache the finished intersection.
                return visitor.visit(db, self, type_mapping, || {
                    let callables = choices
                        .into_iter()
                        .multi_cartesian_product()
                        .map(|bindings| {
                            let specialization = ApplySpecialization::WithBindings {
                                specialization,
                                bindings: &bindings,
                            };
                            let mapping = match type_mapping {
                                TypeMapping::ApplySpecializationWithMaterialization {
                                    materialization_kind,
                                    ..
                                } => TypeMapping::ApplySpecializationWithMaterialization {
                                    specialization,
                                    materialization_kind: *materialization_kind,
                                },
                                _ => TypeMapping::ApplySpecialization(specialization),
                            };
                            self.map_type(db, env, &mapping, tcx, visitor)
                        })
                        .collect::<Vec<_>>();
                    IntersectionType::bounded_from_elements(db, visitor.env, callables)
                        .unwrap_or_else(|| Type::Callable(CallableType::unknown(db)))
                });
            }
        }

        let map = || self.map_type(db, env, type_mapping, tcx, visitor);
        // Inferred types can share entire unions across multiple alternatives.
        // Materialize each shared union once per direction.
        //
        // basedpython: a function literal is visited by `FunctionType::apply_type_mapping_impl`
        // itself, under this same key; visiting it here as well would make that inner visit
        // see its own type in progress and hand the function back unmapped
        if matches!(self, Type::Callable(_))
            || (self.is_union() && matches!(type_mapping, TypeMapping::Materialize(_)))
        {
            visitor.visit(db, self, type_mapping, map)
        } else {
            map()
        }
    }

    /// Collect one set of alternatives per distinct intersection-valued parameter list.
    /// An empty collection means ordinary substitution is enough. Return `None` if the
    /// Cartesian product would exceed the expansion limit.
    ///
    /// Finish collecting before descending into nested callables, so that each level
    /// can release the temporary iterators and set of parameter identities.
    fn paramspec_choices(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        specialization: &ApplySpecialization<'_, 'db>,
    ) -> Option<ParamSpecChoices<'db>> {
        const MAX_PARAMSPEC_EXPANSION: usize = 64;

        let function_signatures = |function: FunctionType<'db>| {
            if specialization.preserves_lazy_signatures() {
                function.updated_signature(db)
            } else {
                Some(function.signature(db))
            }
        };

        let signatures = match self {
            Type::FunctionLiteral(function) => function_signatures(function),
            Type::BoundMethod(method)
            | Type::KnownBoundMethod(KnownBoundMethodType::MethodTypeDunderGet(method)) => {
                match method.function(db) {
                    Some(function) => function_signatures(function),
                    None => method
                        .func(db)
                        .as_callable()
                        .map(|callable| callable.signatures(db)),
                }
            }
            Type::Callable(callable) => Some(callable.signatures(db)),
            _ => return Some(Vec::new()),
        };

        let mut seen = FxHashSet::default();
        let intersection_paramspecs = signatures
            .into_iter()
            .flat_map(|signatures| signatures.iter())
            .filter_map(|signature| {
                let (_, typevar) = signature.parameters().as_paramspec_with_prefix()?;
                let value = specialization.get(db, typevar)?.as_paramspec_value(db)?;
                if matches!(value, ParamSpecValue::Intersection(_)) {
                    Some((typevar, value))
                } else {
                    None
                }
            })
            .filter(|(typevar, _)| seen.insert(typevar.identity(db)));

        // Independent parameter lists produce a Cartesian product. Bound the number of
        // combinations before specializing any of the callable's signatures.
        let mut choices = Vec::new();
        let mut expansion_size = 1usize;
        for (paramspec, value) in intersection_paramspecs {
            let mut members = Vec::new();
            let collected = value.try_map(db, env, &mut |member| {
                let member = Type::from(member);
                members.push((paramspec, member));
                (members.len() <= MAX_PARAMSPEC_EXPANSION).then_some(member)
            });
            expansion_size = expansion_size.saturating_mul(members.len());
            if collected.is_none() || expansion_size > MAX_PARAMSPEC_EXPANSION {
                return None;
            }
            choices.push(members);
        }
        Some(choices)
    }

    /// Maps the current node. The caller handles expansion and caching, so each branch of an
    /// expanded callable can supply its own bindings while sharing the visitor for nested types.
    fn map_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        type_mapping: &TypeMapping<'_, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        match self {
            Type::TypeVar(bound_typevar) => {
                bound_typevar.apply_type_mapping_impl(db, env, type_mapping, visitor)
            }
            Type::KnownInstance(known_instance) => {
                known_instance.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
            }

            Type::Recursive(recursive) => {
                recursive.apply_type_mapping_impl(db, type_mapping, tcx, visitor)
            }
            Type::RecursiveVar(reference) => {
                reference.apply_type_mapping_impl(db, type_mapping, visitor)
            }

            // the value of a symbolic expression widens where a literal does, to the type it
            // reduces to: `[f(x)]` with `f: F` and `F: (int) -> str` is a `list[str]`, as `[1]`
            // is a `list[int]`. it is the value of one particular call, and a list made from it
            // could be given any other `str` later. a written one, `x: F(int)` or `-> I + 1`,
            // stays, as a written `Literal[1]` does
            Type::Deferred(deferred)
                if *deferred.promotable(db)
                    && matches!(
                        type_mapping,
                        TypeMapping::Promote(
                            PromotionMode::On,
                            PromotionKind::Regular {
                                literals: LiteralPromotion::Widen,
                                ..
                            },
                        )
                    ) =>
            {
                deferred.reduced(db, env).apply_type_mapping_impl(
                    db,
                    env,
                    type_mapping,
                    tcx,
                    visitor,
                )
            }

            // Re-evaluate the deferred operation against the mapped operands: once a
            // specialization substitutes the type parameter, `Dim + 1` with `Dim = 5`
            // folds to `Literal[6]` (and stays symbolic while still unresolved).
            Type::Deferred(deferred) => {
                if let Some(mapped) = deferred.map_call_through_receiver(db, env, |ty| {
                    ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                }) {
                    return mapped;
                }
                let is_call = matches!(deferred.operation(db), DeferredOperation::Call);
                let operands = deferred
                    .operands(db)
                    .iter()
                    .enumerate()
                    .map(|(position, operand)| {
                        let is_callee = is_call && position == 0;
                        // basedpython: a call's callee that is a method whose callable mentions
                        // no type parameter of its own is the same callable bound to the mapped
                        // receiver: mapping would change nothing in it but would still walk its
                        // signature, and the return type there can hold this same call, `k`
                        // returning `t.m(t)` and `m` returning `t.k(t)`. a callable that does
                        // mention one, a method of a class specialized with a type parameter, is
                        // mapped
                        if is_callee
                            && let Type::BoundMethod(method) = operand
                            && matches!(method.func(db).free_typevars(db, env).0, TypeVarSet::None)
                        {
                            return Type::BoundMethod(method.map_receiver(db, |receiver| {
                                receiver.apply_type_mapping_impl(
                                    db,
                                    env,
                                    type_mapping,
                                    tcx,
                                    visitor,
                                )
                            }));
                        }
                        operand.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                    })
                    .collect();
                deferred.re_evaluate(db, env, operands)
            }

            Type::FunctionLiteral(function) => {
                let mapped = Type::FunctionLiteral(function.apply_type_mapping_impl(
                    db,
                    type_mapping,
                    tcx,
                    visitor,
                ));
                match type_mapping {
                    // Promote the types within the signature before promoting the signature to its
                    // callable form.
                    TypeMapping::Promote(
                        PromotionMode::On,
                        PromotionKind::Regular {
                            functions: FunctionPromotion::ToCallable,
                            ..
                        },
                    ) => mapped.promote_impl(db, visitor.env),
                    _ => mapped,
                }
            }

            Type::BoundMethod(method) => {
                Type::BoundMethod(method.apply_type_mapping_impl(db, type_mapping, tcx, visitor))
            }

            Type::NominalInstance(instance)
                if matches!(
                    type_mapping,
                    TypeMapping::Promote(
                        PromotionMode::On,
                        PromotionKind::Regular {
                            numeric: NumericPromotion::SpecialCase,
                            ..
                        }
                    )
                ) =>
            {
                match instance.known_class(db) {
                    Some(KnownClass::Complex) => KnownUnion::Complex.to_type(db, visitor.env),
                    Some(KnownClass::Float) => KnownUnion::Float.to_type(db, visitor.env),
                    _ => instance.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
                }
            }

            Type::NominalInstance(instance)
                if matches!(
                    type_mapping,
                    TypeMapping::Promote(PromotionMode::On, PromotionKind::SingletonsOnly)
                ) =>
            {
                if instance.is_singleton(db) {
                    self.promote_singletons_impl(db, visitor.env)
                } else {
                    instance.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                }
            }

            Type::NominalInstance(instance) => {
                instance.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
            }

            Type::NewTypeInstance(newtype) => visitor.visit(db, self, type_mapping, || {
                Type::NewTypeInstance(newtype.map_base_class_type(db, |class_type| {
                    class_type.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                }))
            }),

            Type::ProtocolInstance(instance) => Type::ProtocolInstance(
                instance.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
            ),

            Type::KnownBoundMethod(KnownBoundMethodType::FunctionTypeDunderGet(function)) => {
                Type::KnownBoundMethod(KnownBoundMethodType::FunctionTypeDunderGet(
                    InternedType::new(
                        db,
                        function.inner(db).apply_type_mapping_impl(
                            db,
                            env,
                            type_mapping,
                            tcx,
                            visitor,
                        ),
                    ),
                ))
            }

            Type::KnownBoundMethod(KnownBoundMethodType::DunderCall(callable)) => {
                let callable = match callable.inner(db) {
                    // Materialization needs the function's recursion guard because its
                    // signature can refer back to this `__call__` method.
                    Type::FunctionLiteral(function)
                        if !matches!(type_mapping, TypeMapping::Materialize(_)) =>
                    {
                        Type::FunctionLiteral(function.apply_type_mapping_impl(
                            db,
                            type_mapping,
                            tcx,
                            visitor,
                        ))
                    }
                    callable => {
                        callable.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                    }
                };
                Type::KnownBoundMethod(KnownBoundMethodType::DunderCall(InternedType::new(
                    db, callable,
                )))
            }

            Type::KnownBoundMethod(KnownBoundMethodType::MethodTypeDunderGet(method)) => {
                Type::KnownBoundMethod(KnownBoundMethodType::MethodTypeDunderGet(
                    method.apply_type_mapping_impl(db, type_mapping, tcx, visitor),
                ))
            }

            Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderGet(property)) => {
                Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderGet(
                    property.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
                ))
            }

            Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderSet(property)) => {
                Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderSet(
                    property.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
                ))
            }
            Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderDelete(property)) => {
                Type::KnownBoundMethod(KnownBoundMethodType::PropertyDunderDelete(
                    property.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
                ))
            }

            Type::Callable(callable) => {
                Type::Callable(callable.apply_type_mapping_impl(db, type_mapping, tcx, visitor))
            }

            Type::GenericAlias(generic) => Type::GenericAlias(generic.apply_type_mapping_impl(
                db,
                env,
                type_mapping,
                tcx,
                visitor,
            )),

            Type::TypedDict(typed_dict) => Type::TypedDict(typed_dict.apply_type_mapping_impl(
                db,
                env,
                type_mapping,
                tcx,
                visitor,
            )),

            Type::SubclassOf(subclass_of) => {
                subclass_of.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
            }

            Type::PropertyInstance(property) => Type::PropertyInstance(
                property.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
            ),

            Type::SlotDescriptor(descriptor) => Type::SlotDescriptor(SlotDescriptorType::new(
                db,
                descriptor.value_type(db).apply_type_mapping_impl(
                    db,
                    env,
                    type_mapping,
                    tcx,
                    visitor,
                ),
            )),

            Type::Union(union) => union.apply_type_mapping_impl(db, type_mapping, tcx, visitor),

            // Materializing an unsafe union picks *one* of its materializations, so the top
            // materialization is the union of the elements' tops and the bottom materialization
            // is the intersection of their bottoms.
            Type::UnsafeUnion(unsafe_union) => match type_mapping {
                TypeMapping::Materialize(MaterializationKind::Top) => UnionType::from_elements(
                    db,
                    env,
                    unsafe_union.elements(db).iter().map(|element| {
                        element.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                    }),
                ),
                TypeMapping::Materialize(MaterializationKind::Bottom) => unsafe_union
                    .elements(db)
                    .iter()
                    .fold(IntersectionBuilder::new(db, env), |builder, element| {
                        builder.add_positive(element.apply_type_mapping_impl(
                            db,
                            env,
                            type_mapping,
                            tcx,
                            visitor,
                        ))
                    })
                    .build(),
                _ => unsafe_union.map_elements(db, env, |element| {
                    element.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                }),
            },
            Type::Intersection(intersection) => {
                intersection.apply_type_mapping_impl(db, type_mapping, tcx, visitor)
            }
            Type::EnumComplement(complement) => {
                complement.apply_type_mapping_impl(db, type_mapping, tcx, visitor)
            }

            Type::TypeIs(type_is) => visitor.visit(db, self, type_mapping, || {
                type_is.apply_type_mapping_impl(db, type_mapping, tcx, visitor)
            }),

            Type::TypeGuard(type_guard) => visitor.visit(db, self, type_mapping, || {
                type_guard.with_type(
                    db,
                    type_guard.return_type(db).apply_type_mapping_impl(
                        db,
                        env,
                        type_mapping,
                        tcx,
                        visitor,
                    ),
                )
            }),

            Type::Overlapping(overlapping) => visitor.visit(db, self, type_mapping, || {
                overlapping.map(db, env, |ty| {
                    ty.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                })
            }),
            Type::Restricted(restricted) => visitor.visit(db, self, type_mapping, || {
                let inner = restricted.type_argument(db).apply_type_mapping_impl(
                    db,
                    env,
                    type_mapping,
                    tcx,
                    visitor,
                );
                // basedpython: `final A` inferred for a constructor call is extra
                // precision about one value, exactly like `Literal[1]` for `1`.
                // Promotion is where such precision is traded for a type a
                // declaration can be widened to, so the restriction drops here too
                if restricted.modifier(db) == TypeModifier::Final
                    && matches!(
                        type_mapping,
                        TypeMapping::Promote(
                            PromotionMode::On,
                            PromotionKind::Regular {
                                literals: LiteralPromotion::Widen,
                                ..
                            }
                        )
                    )
                {
                    return inner;
                }
                RestrictedType::from_type_expression(db, env, restricted.modifier(db), inner)
            }),

            Type::TypeForm(typeform) => visitor.visit(db, self, type_mapping, || {
                TypeFormType::from_type_expression(
                    db,
                    typeform.type_argument(db).apply_type_mapping_impl(
                        db,
                        env,
                        type_mapping,
                        tcx,
                        visitor,
                    ),
                )
            }),

            Type::TypeAlias(alias) => alias.apply_type_mapping_impl(db, type_mapping, tcx, visitor),

            // basedpython: a template's holes are types of their own, so a
            // mapping has to reach them — specializing `f"a{T}"` with
            // `T = Literal[1]` collapses the whole pattern to `Literal["a1"]`.
            // promotion is the exception: a template is always written down, never
            // inferred from a value, so there is no literal here to widen
            Type::LiteralValue(literal)
                if !matches!(type_mapping, TypeMapping::Promote(..))
                    && let Some(template) = literal.as_template() =>
            {
                let promotable = if literal.is_promotable() {
                    crate::types::template::Promotable::Yes
                } else {
                    crate::types::template::Promotable::No
                };
                template.map_holes(db, env, promotable, |hole| {
                    hole.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor)
                })
            }

            Type::LiteralValue(literal) => match type_mapping {
                TypeMapping::WidenGrowingRanges(widening) => widening.widen_literal(db, literal),
                TypeMapping::ApplySpecialization(_)
                | TypeMapping::ApplySpecializationWithMaterialization { .. }
                | TypeMapping::ProjectUseSiteVariance { .. }
                | TypeMapping::ApplyRecursiveSubstitution(_)
                | TypeMapping::WidenRecursiveInference(_)
                | TypeMapping::BindLegacyTypevars(_)
                | TypeMapping::FreshenBoundTypeVars { .. }
                | TypeMapping::BindSelf { .. }
                | TypeMapping::ReplaceSelf { .. }
                | TypeMapping::Materialize(_)
                | TypeMapping::ReplaceParameterDefaults
                | TypeMapping::EagerExpansion
                | TypeMapping::GeneralizeLocalTypes(_)
                | TypeMapping::StubToRuntime(_)
                | TypeMapping::RescopeReturnCallables(_)
                | TypeMapping::AttachRegexGroups(_)
                | TypeMapping::ForgetGeneratorItems
                | TypeMapping::SolveUnspecialized(_)
                | TypeMapping::Promote(PromotionMode::Off, _)
                | TypeMapping::Promote(
                    PromotionMode::On,
                    PromotionKind::ClassLiteralsOnly | PromotionKind::SingletonsOnly,
                ) => self,
                TypeMapping::Promote(
                    PromotionMode::On,
                    PromotionKind::Regular {
                        literals: LiteralPromotion::Widen,
                        numeric,
                        ..
                    },
                ) => match self {
                    Type::LiteralValue(literal)
                        if *numeric == NumericPromotion::SpecialCase
                            && literal.is_promotable()
                            && let Some(widened) =
                                literal.numeric_special_case_instance(db, env) =>
                    {
                        widened
                    }
                    _ => self.promote_impl(db, env),
                },
                TypeMapping::Promote(
                    PromotionMode::On,
                    PromotionKind::Regular {
                        literals: LiteralPromotion::Keep,
                        ..
                    },
                ) => self.promote_impl_keeping_literals(db, env),
            },

            Type::Dynamic(dynamic) => match type_mapping {
                TypeMapping::SolveUnspecialized(solution)
                    if dynamic == DynamicType::UnspecializedTypeVar =>
                {
                    *solution
                }
                TypeMapping::SolveUnspecialized(_)
                | TypeMapping::ApplySpecialization(_)
                | TypeMapping::ApplySpecializationWithMaterialization { .. }
                | TypeMapping::ProjectUseSiteVariance { .. }
                | TypeMapping::ApplyRecursiveSubstitution(_)
                | TypeMapping::WidenRecursiveInference(_)
                | TypeMapping::WidenGrowingRanges(_)
                | TypeMapping::BindLegacyTypevars(_)
                | TypeMapping::FreshenBoundTypeVars { .. }
                | TypeMapping::BindSelf(..)
                | TypeMapping::ReplaceSelf { .. }
                | TypeMapping::Promote(..)
                | TypeMapping::ReplaceParameterDefaults
                | TypeMapping::EagerExpansion
                | TypeMapping::GeneralizeLocalTypes(_)
                | TypeMapping::StubToRuntime(_)
                | TypeMapping::RescopeReturnCallables(_)
                | TypeMapping::AttachRegexGroups(_)
                | TypeMapping::ForgetGeneratorItems => self,
                TypeMapping::Materialize(materialization_kind) => match materialization_kind {
                    MaterializationKind::Top => Type::object(),
                    MaterializationKind::Bottom => Type::Never,
                },
            },
            // `Divergent` is an internal cycle marker rather than a gradual type like `Any` or
            // `Unknown`. Preserve the marker across materialization, while recording whether this
            // occurrence should behave like the top (`object`) or bottom (`Never`) bound.
            Type::Divergent(divergent) => match type_mapping {
                TypeMapping::Materialize(materialization_kind) => {
                    Type::Divergent(divergent.materialized(*materialization_kind))
                }
                _ => self,
            },

            Type::Never
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::WrapperDescriptor(_)
            | Type::ModuleLiteral(_)
            | Type::KnownBoundMethod(
                KnownBoundMethodType::StrStartswith(_)
                | KnownBoundMethodType::RangeContains(_)
                | KnownBoundMethodType::ConstraintSetLowerBound
                | KnownBoundMethodType::ConstraintSetUpperBound
                | KnownBoundMethodType::ConstraintSetEquality
                | KnownBoundMethodType::ConstraintSetRange
                | KnownBoundMethodType::ConstraintSetAlways
                | KnownBoundMethodType::ConstraintSetNever
                | KnownBoundMethodType::ConstraintSetImpliesSubtypeOf(_)
                | KnownBoundMethodType::ConstraintSetSatisfies(_)
                | KnownBoundMethodType::ConstraintSetExists(_)
                | KnownBoundMethodType::ConstraintSetForAll(_)
                | KnownBoundMethodType::ConstraintSetSolutionsFor(_)
                | KnownBoundMethodType::ConstraintSetSolutions(_)
                | KnownBoundMethodType::ConstraintSetIsAlwaysSatisfied(_)
                | KnownBoundMethodType::ConstraintSetIsNeverSatisfied(_)
                | KnownBoundMethodType::ConstraintSetIsTriviallyAlwaysSatisfied(_)
                | KnownBoundMethodType::ConstraintSetIsTriviallyNeverSatisfied(_)
                | KnownBoundMethodType::ConstraintSetWithDetailedDisplay(_),
            )
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::BoundSuper(_)
            | Type::SpecialForm(_) => self,

            // A non-generic class never needs to be specialized. A generic class is specialized
            // explicitly (via a subscript expression) or implicitly (via a call), and not because
            // some other generic context's specialization is applied to it.
            Type::ClassLiteral(_) => self,
        }
    }

    /// Locates any legacy `TypeVar`s in this type, and adds them to a set. This is used to build
    /// up a generic context from any legacy `TypeVar`s that appear in a function parameter list or
    /// `Generic` specialization.
    fn find_legacy_typevars(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        binding_context: Option<Definition<'db>>,
        typevars: &mut FxOrderSet<BoundTypeVarInstance<'db>>,
    ) {
        self.find_legacy_typevars_impl(
            db,
            env,
            binding_context,
            typevars,
            &FindLegacyTypeVarsVisitor::default(),
        );
    }

    fn find_legacy_typevars_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        binding_context: Option<Definition<'db>>,
        typevars: &mut FxOrderSet<BoundTypeVarInstance<'db>>,
        visitor: &FindLegacyTypeVarsVisitor<'db>,
    ) {
        let matching_typevar = |bound_typevar: &BoundTypeVarInstance<'db>| {
            match bound_typevar.typevar(db).kind(db) {
                TypeVarKind::LegacyTypeVar
                | TypeVarKind::Pep613Alias
                | TypeVarKind::TypingSelf { .. }
                    if binding_context.is_none_or(|binding_context| {
                        bound_typevar.binding_context(db)
                            == BindingContext::Definition(binding_context)
                    }) =>
                {
                    Some(*bound_typevar)
                }
                TypeVarKind::LegacyTypeVarTuple
                    if binding_context.is_none_or(|binding_context| {
                        bound_typevar.binding_context(db)
                            == BindingContext::Definition(binding_context)
                    }) =>
                {
                    Some(*bound_typevar)
                }
                TypeVarKind::LegacyParamSpec
                    if binding_context.is_none_or(|binding_context| {
                        bound_typevar.binding_context(db)
                            == BindingContext::Definition(binding_context)
                    }) =>
                {
                    // For `ParamSpec`, we're only interested in `P` itself, not `P.args` or
                    // `P.kwargs`.
                    Some(bound_typevar.without_paramspec_attr(db))
                }
                _ => None,
            }
        };

        match self {
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::TypeVar(bound_typevar) => {
                if let Some(bound_typevar) = matching_typevar(&bound_typevar) {
                    typevars.insert(bound_typevar);
                }
            }
            Type::Divergent(_) => {}

            Type::Recursive(recursive) => visitor.visit(db, self, || {
                // A parameter can occur only in recursive arguments, so unfolding the body
                // alone may never reach it before the cycle detector stops the traversal.
                if let Some(arguments) = recursive.arguments(db) {
                    arguments.find_legacy_typevars_impl(
                        db,
                        env,
                        binding_context,
                        typevars,
                        visitor,
                    );
                }
                if let UnfoldResult::Unfolded(unfolded) = recursive.unfold(db, env) {
                    unfolded.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                }
            }),

            Type::FunctionLiteral(function) => {
                visitor.visit(db, self, || {
                    function.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                });
            }

            Type::BoundMethod(method) => visitor.visit(db, self, || {
                method.self_instance(db).find_legacy_typevars_impl(
                    db,
                    env,
                    binding_context,
                    typevars,
                    visitor,
                );
                method.func(db).find_legacy_typevars_impl(
                    db,
                    env,
                    binding_context,
                    typevars,
                    visitor,
                );
            }),

            Type::KnownBoundMethod(
                KnownBoundMethodType::FunctionTypeDunderGet(function)
                | KnownBoundMethodType::DunderCall(function),
            ) => {
                visitor.visit(db, self, || {
                    function.inner(db).find_legacy_typevars_impl(
                        db,
                        env,
                        binding_context,
                        typevars,
                        visitor,
                    );
                });
            }
            Type::KnownBoundMethod(KnownBoundMethodType::MethodTypeDunderGet(method)) => visitor
                .visit(db, self, || {
                    Type::BoundMethod(method).find_legacy_typevars_impl(
                        db,
                        env,
                        binding_context,
                        typevars,
                        visitor,
                    );
                }),

            Type::KnownBoundMethod(
                KnownBoundMethodType::PropertyDunderGet(property)
                | KnownBoundMethodType::PropertyDunderSet(property)
                | KnownBoundMethodType::PropertyDunderDelete(property),
            ) => visitor.visit(db, self, || {
                property.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }),

            Type::Callable(callable) => {
                callable.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }

            Type::PropertyInstance(property) => visitor.visit(db, self, || {
                property.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }),

            Type::SlotDescriptor(descriptor) => visitor.visit(db, self, || {
                descriptor.value_type(db).find_legacy_typevars_impl(
                    db,
                    env,
                    binding_context,
                    typevars,
                    visitor,
                );
            }),

            Type::Union(union) => {
                for element in union.elements(db) {
                    element.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                }
            }
            Type::UnsafeUnion(unsafe_union) => {
                for element in unsafe_union.elements(db) {
                    element.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                }
            }
            Type::Intersection(intersection) => {
                for positive in intersection.positive(db) {
                    positive.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                }
                for negative in intersection.negative(db) {
                    negative.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                }
            }
            Type::EnumComplement(complement) => {
                for rest in complement.rest(db) {
                    rest.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                }
            }

            Type::GenericAlias(alias) => {
                alias.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }

            Type::Deferred(deferred) => {
                for operand in deferred.operands(db) {
                    operand.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                }
            }

            Type::NominalInstance(instance) => {
                instance.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }

            Type::ProtocolInstance(instance) => {
                instance.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }

            Type::TypedDict(TypedDictType::Class(class)) => {
                class.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }

            // Synthesized schemas can contain type variables, but their internal narrowing and
            // update constraints inherit those variables from an existing generic context.
            Type::TypedDict(TypedDictType::Synthesized(_)) => {}

            Type::NewTypeInstance(_) => {
                // A newtype can never be constructed from an unspecialized generic class, so it is
                // impossible that we could ever find any legacy typevars in a newtype instance or
                // its underlying class.
            }

            Type::SubclassOf(subclass_of) => {
                subclass_of.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
            }

            Type::TypeIs(type_is) => {
                type_is.type_argument(db).find_legacy_typevars_impl(
                    db,
                    env,
                    binding_context,
                    typevars,
                    visitor,
                );
            }

            Type::TypeGuard(type_guard) => {
                type_guard.return_type(db).find_legacy_typevars_impl(
                    db,
                    env,
                    binding_context,
                    typevars,
                    visitor,
                );
            }

            Type::TypeForm(typeform) => {
                typeform.type_argument(db).find_legacy_typevars_impl(
                    db,
                    env,
                    binding_context,
                    typevars,
                    visitor,
                );
            }

            Type::Overlapping(overlapping) => {
                overlapping.type_argument(db).find_legacy_typevars_impl(
                    db,
                    env,
                    binding_context,
                    typevars,
                    visitor,
                );
            }
            Type::Restricted(restricted) => {
                restricted.type_argument(db).find_legacy_typevars_impl(
                    db,
                    env,
                    binding_context,
                    typevars,
                    visitor,
                );
            }

            Type::TypeAlias(alias) => {
                visitor.visit(db, self, || {
                    alias.value_type(db).find_legacy_typevars_impl(
                        db,
                        env,
                        binding_context,
                        typevars,
                        visitor,
                    );
                });
            }

            Type::KnownInstance(known_instance) => match known_instance {
                KnownInstanceType::UnionType(instance) => {
                    if let Ok(union_type) = instance.union_type(db, env) {
                        union_type.find_legacy_typevars_impl(
                            db,
                            env,
                            binding_context,
                            typevars,
                            visitor,
                        );
                    }
                }
                KnownInstanceType::Annotated(ty)
                | KnownInstanceType::WrappedOptional(ty)
                | KnownInstanceType::WrappedOptionalClass(ty) => {
                    ty.inner(db).find_legacy_typevars_impl(
                        db,
                        env,
                        binding_context,
                        typevars,
                        visitor,
                    );
                }
                KnownInstanceType::Callable(callable_type) => {
                    callable_type.find_legacy_typevars_impl(
                        db,
                        env,
                        binding_context,
                        typevars,
                        visitor,
                    );
                }
                KnownInstanceType::TypeGenericAlias(ty)
                | KnownInstanceType::LiteralStringAlias(ty) => {
                    ty.inner(db).find_legacy_typevars_impl(
                        db,
                        env,
                        binding_context,
                        typevars,
                        visitor,
                    );
                }
                KnownInstanceType::MethodWrapper(wrapper) => {
                    wrapper.wrapped(db).find_legacy_typevars_impl(
                        db,
                        env,
                        binding_context,
                        typevars,
                        visitor,
                    );
                }
                KnownInstanceType::SubscriptedProtocol(_)
                | KnownInstanceType::SubscriptedGeneric(_)
                | KnownInstanceType::TypeVar(_)
                | KnownInstanceType::TypeAliasType(_)
                | KnownInstanceType::Deprecated(_)
                | KnownInstanceType::Field(_)
                | KnownInstanceType::ConstraintSet(_)
                | KnownInstanceType::ConstraintSetSolution(_)
                | KnownInstanceType::GenericContext(_)
                | KnownInstanceType::Specialization(_)
                | KnownInstanceType::Literal(_)
                | KnownInstanceType::NamedTupleSpec(_)
                | KnownInstanceType::NewType(_)
                | KnownInstanceType::Sentinel(_)
                | KnownInstanceType::Range(_)
                | KnownInstanceType::FunctoolsPartial(_)
                | KnownInstanceType::FunctoolsPartialCall(_) => {
                    // TODO: For some of these, we may need to try to find legacy typevars in inner types.
                }
            },

            Type::Dynamic(DynamicType::UnknownGeneric(generic_context)) => {
                for variable in generic_context.variables(db) {
                    if let Some(variable) = matching_typevar(&variable) {
                        typevars.insert(variable);
                    }
                }
            }

            Type::Dynamic(_)
            | Type::Never
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy
            | Type::WrapperDescriptor(_)
            | Type::KnownBoundMethod(
                KnownBoundMethodType::StrStartswith(_)
                | KnownBoundMethodType::RangeContains(_)
                | KnownBoundMethodType::ConstraintSetLowerBound
                | KnownBoundMethodType::ConstraintSetUpperBound
                | KnownBoundMethodType::ConstraintSetEquality
                | KnownBoundMethodType::ConstraintSetRange
                | KnownBoundMethodType::ConstraintSetAlways
                | KnownBoundMethodType::ConstraintSetNever
                | KnownBoundMethodType::ConstraintSetImpliesSubtypeOf(_)
                | KnownBoundMethodType::ConstraintSetSatisfies(_)
                | KnownBoundMethodType::ConstraintSetExists(_)
                | KnownBoundMethodType::ConstraintSetForAll(_)
                | KnownBoundMethodType::ConstraintSetSolutionsFor(_)
                | KnownBoundMethodType::ConstraintSetSolutions(_)
                | KnownBoundMethodType::ConstraintSetIsAlwaysSatisfied(_)
                | KnownBoundMethodType::ConstraintSetIsNeverSatisfied(_)
                | KnownBoundMethodType::ConstraintSetIsTriviallyAlwaysSatisfied(_)
                | KnownBoundMethodType::ConstraintSetIsTriviallyNeverSatisfied(_)
                | KnownBoundMethodType::ConstraintSetWithDetailedDisplay(_),
            )
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::ModuleLiteral(_)
            | Type::ClassLiteral(_)
            | Type::BoundSuper(_)
            | Type::SpecialForm(_) => {}

            // basedpython: a template's holes are types, and a legacy typevar
            // can be spelled in one
            Type::LiteralValue(literal) => {
                if let Some(template) = literal.as_template() {
                    for hole in template.holes(db) {
                        hole.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
                    }
                }
            }
        }
    }

    /// Bind all unbound legacy type variables to the given context and then
    /// add all legacy typevars to the provided set.
    fn bind_and_find_all_legacy_typevars(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        binding_context: Option<Definition<'db>>,
        variables: &mut FxOrderSet<BoundTypeVarInstance<'db>>,
    ) {
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::BindLegacyTypevars(
                binding_context
                    .map(BindingContext::Definition)
                    .unwrap_or(BindingContext::Synthetic(env.program(db))),
            ),
            TypeContext::default(),
        )
        .find_legacy_typevars(db, env, None, variables);
    }

    /// Replace default types in parameters of callables with `Unknown`.
    fn replace_parameter_defaults(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::ReplaceParameterDefaults,
            TypeContext::default(),
        )
    }

    /// Returns the eagerly expanded type.
    /// In the case of recursive type aliases, this will diverge, so that part will be replaced with `Divergent`.
    fn expand_eagerly(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        self.expand_eagerly_(db, env.program(db))
    }

    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, id, _, _, _| Type::divergent(id),
        cycle_fn=|db, cycle, previous: &Type<'db>, value: Type<'db>, _, program| {
            value.cycle_normalized_impl(db, &ProgramEnvironment::from_program(program), *previous, cycle)
        },
        heap_size=ruff_memory_usage::heap_size
    )]
    fn expand_eagerly_(self, db: &'db dyn Db, program: Program<'db>) -> Type<'db> {
        let env = &ProgramEnvironment::from_program(program);
        self.apply_type_mapping(
            db,
            env,
            &TypeMapping::EagerExpansion,
            TypeContext::default(),
        )
    }

    /// Return the string representation of this type when converted to string as it would be
    /// provided by the `__str__` method.
    ///
    /// When not available, this should fall back to the value of `[Type::repr]`.
    /// Note: this method is used in the builtins `format`, `print`, `str.format` and `f-strings`.
    #[must_use]
    fn str(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Type::LiteralValue(literal) => match literal.kind() {
                LiteralValueTypeKind::Int(_)
                | LiteralValueTypeKind::IntRange(_)
                | LiteralValueTypeKind::Bool(_) => self.repr(db, env),
                LiteralValueTypeKind::String(_)
                | LiteralValueTypeKind::LiteralString
                | LiteralValueTypeKind::Template(_) => *self,
                LiteralValueTypeKind::Enum(enum_literal) => Type::string_literal(
                    db,
                    compact_str::format_compact!(
                        "{enum_class}.{name}",
                        enum_class = enum_literal.enum_class(db).name(db),
                        name = enum_literal.name(db)
                    ),
                ),
                LiteralValueTypeKind::Bytes(_) => KnownClass::Str.to_instance(db, env),
                LiteralValueTypeKind::Float(_) | LiteralValueTypeKind::Complex(_) => {
                    self.repr(db, env)
                }
            },
            Type::SpecialForm(special_form) => {
                Type::string_literal(db, special_form.to_compact_string())
            }
            // the runtime wrapper spells what it holds, as `repr` does (see there)
            Type::KnownInstance(KnownInstanceType::WrappedOptional(_)) => {
                KnownClass::Str.to_instance(db, env)
            }
            Type::KnownInstance(known_instance) => {
                Type::string_literal(db, known_instance.repr(db, env).to_compact_string())
            }
            ty if ty.is_subtype_of(db, env, Type::literal_string()) => Type::literal_string(),
            Type::Intersection(intersection) => {
                if let Some(alternatives) = intersection.finite_alternative_union(db, env) {
                    alternatives.str(db, env)
                } else {
                    KnownClass::Str.to_instance(db, env)
                }
            }
            Type::EnumComplement(complement) => {
                complement.remaining_literal_union(db, env).str(db, env)
            }
            // TODO: handle more complex types
            _ => KnownClass::Str.to_instance(db, env),
        }
    }

    /// Return the string representation of this type as it would be provided by the  `__repr__`
    /// method at runtime.
    #[must_use]
    fn repr(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Type::LiteralValue(literal) => match literal.kind() {
                LiteralValueTypeKind::Int(number) => {
                    Type::string_literal(db, number.to_compact_string())
                }
                LiteralValueTypeKind::Bool(true) => Type::string_literal(db, "True"),
                LiteralValueTypeKind::Bool(false) => Type::string_literal(db, "False"),
                LiteralValueTypeKind::String(literal) => {
                    let value = literal.value(db);
                    // How `repr` escapes non-ASCII characters depends on the Python version's
                    // Unicode database, so we only infer the exact value for ASCII strings.
                    if value.is_ascii() {
                        let escape = UnicodeEscape::new_repr(value);
                        Type::string_literal(
                            db,
                            escape.str_repr(TripleQuotes::No).to_compact_string(),
                        )
                    } else {
                        Type::literal_string()
                    }
                }
                LiteralValueTypeKind::LiteralString => Type::literal_string(),
                LiteralValueTypeKind::IntRange(_)
                | LiteralValueTypeKind::Enum(_)
                | LiteralValueTypeKind::Bytes(_)
                | LiteralValueTypeKind::Float(_)
                | LiteralValueTypeKind::Complex(_)
                | LiteralValueTypeKind::Template(_) => KnownClass::Str.to_instance(db, env),
            },
            Type::SpecialForm(special_form) => Type::string_literal(db, &*special_form.to_string()),
            // a wrapped optional's present case is a value of the runtime wrapper, which spells
            // what it holds (`Some(1)`), rather than a type form the program evaluates, as the
            // other known instances are, whose spelling is their display
            Type::KnownInstance(KnownInstanceType::WrappedOptional(_)) => {
                KnownClass::Str.to_instance(db, env)
            }
            Type::KnownInstance(known_instance) => {
                Type::string_literal(db, known_instance.repr(db, env).to_compact_string())
            }
            // TODO: handle more complex types
            _ => KnownClass::Str.to_instance(db, env),
        }
    }

    /// Returns where this type is defined.
    ///
    /// It's the foundation for the editor's "Go to type definition" feature
    /// where the user clicks on a value and it takes them to where the value's type is defined.
    ///
    /// This method returns `None` for unions and most intersections because how these
    /// should be handled, especially when some variants don't have definitions, is
    /// specific to the call site. Exact singleton finite intersections delegate to
    /// their only alternative, since there is no ambiguity to preserve there.
    pub fn definition(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<TypeDefinition<'db>> {
        match self {
            Self::Overlapping(overlapping) => overlapping.value_type(db, env).definition(db, env),
            Self::Restricted(restricted) => restricted.value_type(db).definition(db, env),
            Self::Deferred(deferred) => deferred.reduced(db, env).definition(db, env),
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Self::BoundMethod(method) => method.func(db).definition(db, env),
            Self::FunctionLiteral(function) => {
                Some(TypeDefinition::Function(function.definition(db)))
            }
            Self::ModuleLiteral(module) => Some(TypeDefinition::Module(module.module(db))),
            Self::ClassLiteral(class_literal) => class_literal.type_definition(db),
            Self::GenericAlias(alias) => alias.origin(db).type_definition(db),
            Self::NominalInstance(instance) => instance.class(db, env).type_definition(db),
            Self::KnownInstance(instance) => match instance {
                KnownInstanceType::TypeVar(var) => {
                    Some(TypeDefinition::TypeVar(var.definition(db)?))
                }
                KnownInstanceType::TypeAliasType(type_alias) => {
                    Some(TypeDefinition::TypeAlias(type_alias.definition(db)))
                }
                KnownInstanceType::NewType(newtype) => {
                    Some(TypeDefinition::NewType(newtype.definition(db)))
                }
                _ => None,
            },

            Self::SubclassOf(subclass_of_type) => match subclass_of_type.subclass_of() {
                SubclassOfInner::Dynamic(_) => None,
                SubclassOfInner::Class(class) => class.type_definition(db),
                SubclassOfInner::Protocol(protocol) => {
                    protocol.class_origin(db)?.type_definition(db)
                }
                SubclassOfInner::TypeVar(bound_typevar) => Some(TypeDefinition::TypeVar(
                    bound_typevar.typevar(db).definition(db)?,
                )),
            },

            Self::TypeAlias(alias) => alias.value_type(db).definition(db, env),
            Self::Recursive(recursive) => recursive
                .unfold(db, env)
                .into_unfolded()?
                .definition(db, env),
            Self::NewTypeInstance(newtype) => Some(TypeDefinition::NewType(newtype.definition(db))),

            Self::PropertyInstance(property) => property
                .getter(db)
                .and_then(|getter| getter.definition(db, env))
                .or_else(|| {
                    property
                        .setter(db)
                        .and_then(|setter| setter.definition(db, env))
                })
                .or_else(|| {
                    property
                        .deleter(db)
                        .and_then(|deleter| deleter.definition(db, env))
                }),

            // Navigating to the type of `Slotted.value` should open the `MemberDescriptorType`
            // class in typeshed, rather than the slot's instance-value annotation.
            Self::SlotDescriptor(_) => KnownClass::MemberDescriptorType
                .to_instance(db, env)
                .definition(db, env),

            Self::LiteralValue(literal) => literal
                .as_enum()
                .and_then(|enum_lit| enum_lit.definition(db))
                .map(TypeDefinition::EnumMember)
                .or_else(|| self.to_meta_type(db, env).definition(db, env)),

            Self::KnownBoundMethod(_)
            | Self::WrapperDescriptor(_)
            | Self::DataclassDecorator(_)
            | Self::DataclassTransformer(_)
            | Self::BoundSuper(_) => self.to_meta_type(db, env).definition(db, env),

            Self::TypeVar(bound_typevar) => Some(TypeDefinition::TypeVar(
                bound_typevar.typevar(db).definition(db)?,
            )),

            Self::ProtocolInstance(protocol) => protocol
                .class_origin(db)
                .and_then(|class| class.type_definition(db)),

            Self::TypedDict(typed_dict) => typed_dict.type_definition(db),

            Self::Union(_) | Self::UnsafeUnion(_) => None,
            Self::Intersection(intersection) => {
                let alternatives = intersection.finite_alternatives(db, env)?;
                let [alternative] = alternatives.as_slice() else {
                    return None;
                };
                alternative.definition(db, env)
            }
            Self::EnumComplement(complement) => {
                let alternatives = complement.remaining_literal_types(db, env);
                let [alternative] = alternatives.as_slice() else {
                    return None;
                };
                alternative.definition(db, env)
            }

            Self::SpecialForm(special_form) => special_form.definition(db, env),
            Self::Never => Type::SpecialForm(SpecialFormType::Never).definition(db, env),
            Self::Dynamic(DynamicType::Any) => {
                Type::SpecialForm(SpecialFormType::Any).definition(db, env)
            }
            Self::Dynamic(
                DynamicType::Unknown
                | DynamicType::Widened(_)
                | DynamicType::UnknownGeneric(_)
                | DynamicType::UnknownLambdaParameter
                | DynamicType::OpenElement
                | DynamicType::AmbiguousOverload,
            ) => Type::SpecialForm(SpecialFormType::Unknown).definition(db, env),
            Self::Divergent(_) => Type::SpecialForm(SpecialFormType::Divergent).definition(db, env),
            Self::Dynamic(DynamicType::Todo(_)) => {
                Type::SpecialForm(SpecialFormType::Todo).definition(db, env)
            }
            Self::AlwaysTruthy => {
                Type::SpecialForm(SpecialFormType::AlwaysTruthy).definition(db, env)
            }
            Self::AlwaysFalsy => {
                Type::SpecialForm(SpecialFormType::AlwaysFalsy).definition(db, env)
            }

            // These types have no definition
            Self::Dynamic(
                DynamicType::InvalidConcatenateUnknown
                | DynamicType::UnspecializedTypeVar
                | DynamicType::PendingTypeVar,
            )
            | Self::Callable(_)
            | Self::TypeIs(_)
            | Self::TypeGuard(_)
            | Self::TypeForm(_) => None,
        }
    }

    /// Returns a tuple of two spans. The first is
    /// the span for the identifier of the function
    /// definition for `self`. The second is
    /// the span for the parameter in the function
    /// definition for `self`.
    ///
    /// If there are no meaningful spans, then this
    /// returns `None`. For example, when this type
    /// isn't callable.
    ///
    /// When `parameter_index` is `None`, then the
    /// second span returned covers the entire parameter
    /// list.
    ///
    /// # Performance
    ///
    /// Note that this may introduce cross-module
    /// dependencies. This can have an impact on
    /// the effectiveness of incremental caching
    /// and should therefore be used judiciously.
    ///
    /// An example of a good use case is to improve
    /// a diagnostic.
    fn parameter_span(
        &self,
        db: &'db dyn Db,
        parameter_index: Option<usize>,
    ) -> Option<(Span, Span)> {
        match self {
            Type::FunctionLiteral(function) => Some(function.parameter_span(db, parameter_index)),
            Type::BoundMethod(bound_method) => Some(
                bound_method
                    .function(db)?
                    .parameter_span(db, parameter_index),
            ),
            _ => None,
        }
    }

    /// Returns a collection of useful spans for a
    /// function signature. These are useful for
    /// creating annotations on diagnostics.
    ///
    /// If there are no meaningful spans, then this
    /// returns `None`. For example, when this type
    /// isn't callable.
    ///
    /// # Performance
    ///
    /// Note that this may introduce cross-module
    /// dependencies. This can have an impact on
    /// the effectiveness of incremental caching
    /// and should therefore be used judiciously.
    ///
    /// An example of a good use case is to improve
    /// a diagnostic.
    fn function_spans(&self, db: &'db dyn Db) -> Option<FunctionSpans> {
        match self {
            Type::FunctionLiteral(function) => Some(function.spans(db)),
            Type::BoundMethod(bound_method) => Some(bound_method.function(db)?.spans(db)),
            _ => None,
        }
    }

    fn generic_origin(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<StaticClassLiteral<'db>> {
        match self {
            Type::GenericAlias(generic) => generic.origin(db).as_static(),
            Type::NominalInstance(instance)
                if let ClassType::Generic(generic) = instance.class(db, env) =>
            {
                generic.origin(db).as_static()
            }
            _ => None,
        }
    }

    /// Apply defaults to free legacy type variables before converting a referenced value to a type.
    fn default_specialize(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        let mut variables = FxOrderSet::default();
        self.find_legacy_typevars(db, env, None, &mut variables);
        let Some(generic_context) = GenericContext::try_from_typevar_instances(db, env, variables)
        else {
            return self;
        };
        self.apply_specialization(db, generic_context.default_specialization(db, None))
    }

    fn from_truthiness(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        truthiness: Truthiness,
    ) -> Self {
        match truthiness {
            Truthiness::AlwaysTrue => Type::bool_literal(true),
            Truthiness::AlwaysFalse => Type::bool_literal(false),
            Truthiness::Ambiguous => KnownClass::Bool.to_instance(db, env),
            Truthiness::Uninhabited => Type::Never,
        }
    }

    /// Return whether the negation of this type is a subtype of `target`, reusing `negated_cache`
    /// for type shapes whose negation must still be materialized.
    fn negation_is_subtype_of_cached(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        target: Type<'db>,
        negated_cache: &mut Option<Type<'db>>,
    ) -> bool {
        if negated_cache.is_none()
            && let (Type::NominalInstance(source), Type::NominalInstance(target)) = (self, target)
        {
            // `~object` is `Never`. Every other nominal negation has only the implicit
            // positive element `object`, which is a subtype of no other nominal type.
            return source.is_object() || target.is_object();
        }

        match self {
            // basedpython: a union keeps an `Overlapping` marker as a member of its own, as the
            // redundancy relation does, so neither the marker nor its complement makes it `object`
            _ if matches!(self, Type::Overlapping(_)) || matches!(target, Type::Overlapping(_)) => {
                false
            }
            // The complement contains non-callable objects, which no callable can cover.
            Type::Callable(_) if matches!(target, Type::Callable(_)) => false,
            Type::Intersection(intersection) => {
                intersection.negation_is_subtype_of(db, env, target)
            }
            _ => {
                let negated = negated_cache.get_or_insert_with(|| self.negate(db, env));
                negated.is_subtype_of(db, env, target)
            }
        }
    }
}

/// Checked dunder calls, retaining union alternatives within each intersection component.
enum DunderBindings<'db> {
    /// A complete call result, including finite alternatives or an `object` fallback.
    Single(Box<Bindings<'db>>),
    /// Successful calls on positive intersection components.
    Intersection(Vec<Bindings<'db>>),
}

impl<'db> DunderBindings<'db> {
    fn operator_result(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> OperatorResult<'db> {
        let components = match self {
            Self::Single(bindings) => return OperatorResult::from_bindings(db, env, bindings),
            Self::Intersection(components) => components,
        };
        let mut deprecated_functions = Vec::new();
        // One non-deprecated component can supply the implementation for the whole intersection.
        for component in components {
            let start = deprecated_functions.len();
            deprecated_functions.extend(
                component
                    .deprecated_functions(db)
                    .map(|(_, function)| function),
            );
            if deprecated_functions.len() == start {
                deprecated_functions.clear();
                break;
            }
        }
        OperatorResult {
            return_type: self.return_type(db, env),
            deprecated_functions: deprecated_functions.into_boxed_slice(),
        }
    }

    fn into_bindings(self, db: &'db dyn Db, receiver: Type<'db>) -> Bindings<'db> {
        match self {
            Self::Single(bindings) => *bindings,
            Self::Intersection(bindings) => Bindings::from_intersection(db, receiver, bindings),
        }
    }

    /// basedpython: see [`Bindings::may_reject_by_value`]
    fn may_reject_by_value(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        operand: Type<'db>,
    ) -> bool {
        match self {
            Self::Single(bindings) => bindings.may_reject_by_value(db, env, operand),
            Self::Intersection(bindings) => bindings
                .iter()
                .any(|bindings| bindings.may_reject_by_value(db, env, operand)),
        }
    }

    fn return_type(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self {
            Self::Single(bindings) => bindings.return_type(db, env),
            Self::Intersection(bindings) => {
                let return_types: SmallVec<[Type<'db>; 1]> = bindings
                    .iter()
                    .map(|bindings| bindings.return_type(db, env))
                    .collect();
                IntersectionType::bounded_from_elements(db, env, return_types.iter().copied())
                    .unwrap_or_else(|| {
                        // If exact distribution exceeds the type budget, preserve every possible
                        // return type in a conservative union instead.
                        UnionType::from_elements(db, env, return_types)
                    })
            }
        }
    }
}

impl<'db> IntersectionType<'db> {
    /// Return whether the negation of this intersection is a subtype of `target`.
    ///
    /// Applying De Morgan's law to an intersection produces a union. Checking each branch
    /// directly avoids constructing and simplifying that temporary union, which can be costly
    /// for the large intersections produced by repeated narrowing.
    fn negation_is_subtype_of(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        target: Type<'db>,
    ) -> bool {
        self.positive(db)
            .iter()
            .all(|positive| positive.negate(db, env).is_subtype_of(db, env, target))
            && self
                .negative(db)
                .iter()
                .all(|negative| negative.is_subtype_of(db, env, target))
    }

    // Calls the dunder on each element separately before combining the results.
    // This avoids intersecting bound methods (which often collapses to Never)
    // and lets callers intersect return types without expanding complete call bindings.
    //
    // TODO: we might be able to remove this after fixing
    // https://github.com/astral-sh/ty/issues/2428.
    #[expect(clippy::too_many_arguments)]
    fn try_call_dunder_with_policy(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        receiver: Type<'db>,
        name: &str,
        argument_types: &mut CallArguments<'_, 'db>,
        tcx: TypeContext<'db>,
        policy: MemberLookupPolicy,
    ) -> Result<DunderBindings<'db>, CallDunderError<'db>> {
        if let Some(alternatives) = self.finite_alternative_union(db, env) {
            return alternatives
                .try_call_dunder_with_policy(db, env, name, argument_types, tcx, policy)
                .map(|bindings| DunderBindings::Single(Box::new(bindings)));
        }

        // Search components separately, but bind descriptors and `Self` to the full receiver.
        // An inherited `object` method on an otherwise undefined component is only a fallback
        // for the whole intersection: `object.__eq__` must not restrict another component's
        // custom comparison result to `bool`.
        let policy = policy | MemberLookupPolicy::NO_INSTANCE_FALLBACK;
        let component_policy = policy | MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK;
        let lookup = |element: Type<'db>, policy| {
            element
                .member_lookup_with_policy_and_receiver(db, env, name, policy, Some(receiver))
                .unwrap_or_else(|error| error.fallback_member(db))
        };
        let positive = self.positive(db);
        let mut successful_bindings = Vec::with_capacity(positive.len());
        let mut last_error = None;
        let mut error_provenance = Provenance::Unknown;
        let mut any_defined = false;

        for element in positive {
            let mut member = lookup(*element, component_policy);
            if let Place::Defined(defined) = member.member(db).place
                && !defined.is_definitely_defined()
                && !policy.mro_no_object_fallback()
            {
                // A conditional override can still fall back to `object`; include both
                // possibilities instead of discarding a possibly undefined call.
                member = lookup(*element, policy);
            }
            any_defined |= !member.member(db).place.is_undefined();
            match Type::try_call_dunder_member_impl(db, env, Ok(member), argument_types, tcx) {
                Ok(bindings) => successful_bindings.push(bindings),
                Err(err) => {
                    error_provenance = error_provenance.or(err.provenance());
                    last_error = Some(err);
                }
            }
        }

        if !any_defined && !policy.mro_no_object_fallback() {
            let member = lookup(Type::object(), policy);
            return Type::try_call_dunder_member_impl(db, env, Ok(member), argument_types, tcx)
                .map(|bindings| DunderBindings::Single(Box::new(bindings)));
        }

        if successful_bindings.is_empty() {
            // TODO we are only showing one of the errors here; should we aggregate
            // them somehow or show all of them?
            return Err(last_error
                .unwrap_or(CallDunderError::MethodNotAvailable)
                .with_provenance(error_provenance));
        }

        Ok(DunderBindings::Intersection(successful_bindings))
    }
}

impl<'db> UnionType<'db> {
    // Performs a lookup for the dunder on each union member separately, then
    // aggregates the results.
    //
    // This alternative to aggregating the dunder lookups with
    // `UnionType.map_with_boundness_and_qualifiers` preserves the information
    // necessary to emit more precise diagnostics for "possibly unbound" errors.
    fn try_call_dunder(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        argument_types: &mut CallArguments<'_, 'db>,
        tcx: TypeContext<'db>,
        lookup: impl Fn(Type<'db>) -> MemberLookupResult<'db>,
    ) -> Result<Bindings<'db>, CallDunderError<'db>> {
        let elements = self.elements(db);
        let mut builder = UnionBuilder::new(db, env);
        let mut unbound_on: Vec<Type<'db>> = Vec::new();
        let mut any_defined = false;
        let mut possibly_undefined = false;
        let mut provenance = Provenance::Unknown;

        for element in elements {
            match lookup(*element)
                .unwrap_or_else(|error| error.fallback_member(db))
                .member(db)
                .place
            {
                Place::Defined(DefinedPlace {
                    ty,
                    definedness: Definedness::PossiblyUndefined,
                    provenance: member_provenance,
                    ..
                }) => {
                    builder = builder.add(ty);
                    any_defined = true;
                    possibly_undefined = true;
                    provenance = provenance.or(member_provenance);
                }
                Place::Defined(DefinedPlace {
                    ty,
                    provenance: member_provenance,
                    ..
                }) => {
                    builder = builder.add(ty);
                    any_defined = true;
                    provenance = provenance.or(member_provenance);
                }
                Place::Undefined => {
                    unbound_on.push(*element);
                    possibly_undefined = true;
                }
            }
        }

        if !any_defined {
            return Err(CallDunderError::MethodNotAvailable);
        }

        let dunder_callable = builder.build();
        let constraints = ConstraintSetBuilder::new();
        let bindings = match dunder_callable
            .bindings(db, env)
            .match_parameters(db, env, argument_types)
            .check_types(db, env, &constraints, argument_types, tcx, &[])
        {
            Ok(bindings) => bindings,
            Err(CallError(kind, bindings)) => {
                return Err(CallDunderError::CallError(kind, bindings, provenance));
            }
        };

        if possibly_undefined {
            return Err(CallDunderError::PossiblyUnbound {
                bindings: Box::new(bindings),
                unbound_on: (!unbound_on.is_empty()).then(|| unbound_on.into_boxed_slice()),
            });
        }

        Ok(bindings)
    }
}

impl<'db> From<&Type<'db>> for Type<'db> {
    fn from(value: &Type<'db>) -> Self {
        *value
    }
}

impl<'db> VarianceInferable<'db> for Type<'db> {
    fn build_variance_term(self, context: &VarianceContext<'_, 'db>) -> VarianceTerm<'db> {
        let VarianceContext {
            db, env, typevar, ..
        } = *context;
        tracing::trace!(
            "Checking variance of '{tvar}' in `{ty:?}`",
            tvar = typevar.identity.name(db),
            ty = self.display(db, env),
        );

        let v = match self {
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            Type::ClassLiteral(class_literal) => class_literal.build_variance_term(context),
            Type::Recursive(recursive) => recursive.build_variance_term(context),

            Type::FunctionLiteral(function_type) => {
                // TODO: do we need to replace self?
                function_type.variance_of(db, typevar)
            }

            Type::BoundMethod(method_type) => {
                // Function-backed methods contribute their bound signatures. Callable instances
                // also expose attributes through `__func__`, so preserve their full variance.
                if matches!(method_type.func(db), Type::FunctionLiteral(_))
                    && method_type.bound_signatures(db).is_some()
                {
                    method_type.signature_variance_of(db, typevar)
                } else if matches!(method_type.func(db), Type::Callable(_))
                    && let Some(signatures) = method_type.bound_signatures(db)
                {
                    signatures.build_variance_term(context)
                } else {
                    // A callable object's type does not include the additional receiver bound
                    // by classmethod, which is also exposed through `__self__`.
                    VarianceTerm::join(
                        db,
                        [
                            method_type.func(db).build_variance_term(context),
                            method_type.self_instance(db).build_variance_term(context),
                        ],
                    )
                }
            }

            Type::NominalInstance(nominal_instance_type) => {
                nominal_instance_type.build_variance_term(context)
            }
            Type::GenericAlias(generic_alias) => generic_alias.build_variance_term(context),
            Type::Callable(callable_type) => {
                callable_type.signatures(db).build_variance_term(context)
            }
            // A type variable is always covariant in itself.
            Type::TypeVar(other_typevar) if other_typevar.identity(db) == typevar => {
                // type variables are covariant in themselves
                TypeVarVariance::Covariant.into()
            }
            Type::ProtocolInstance(protocol_instance_type) => {
                protocol_instance_type.build_variance_term(context)
            }
            Type::TypedDict(typed_dict) => typed_dict.build_variance_term(context),
            // unions are covariant in their disjuncts
            Type::Union(union_type) => context.union_term(union_type),

            Type::UnsafeUnion(unsafe_union) => unsafe_union.build_variance_term(context),

            // basedpython: a template's holes each render through `str()`, which
            // reads its argument and produces a fresh string — a covariant use
            Type::LiteralValue(literal) if let Some(template) = literal.as_template() => {
                VarianceTerm::join(
                    db,
                    template
                        .holes(db)
                        .map(|hole| hole.build_variance_term(context)),
                )
            }

            // Products are covariant in their conjuncts. For negative
            // conjuncts, they're contravariant. To see this, suppose we have
            // `B` a subtype of `A`. A value of type `~B` could be some non-`B`
            // `A`, and so is not assignable to `~A`. On the other hand, a value
            // of type `~A` excludes all `A`s, and thus all `B`s, and so _is_
            // assignable to `~B`.
            Type::Intersection(intersection_type) => VarianceTerm::join(
                db,
                intersection_type
                    .positive(db)
                    .iter()
                    .map(|ty| ty.build_variance_term(context))
                    .chain(intersection_type.negative(db).iter().map(|ty| {
                        ty.with_polarity(TypeVarVariance::Contravariant)
                            .build_variance_term(context)
                    })),
            ),
            Type::EnumComplement(complement) => complement
                .to_intersection(db, env)
                .build_variance_term(context),
            Type::PropertyInstance(property_instance_type) => VarianceTerm::join(
                db,
                [
                    Some(property_instance_type.instance_fallback(db, env)),
                    property_instance_type.getter(db),
                    property_instance_type.setter(db),
                    property_instance_type.deleter(db),
                ]
                .into_iter()
                .flatten()
                .map(|ty| ty.build_variance_term(context)),
            ),
            // A generic class can store another class's slot descriptor directly:
            //
            //     class Owner[T]:
            //         descriptor = Slotted[T].value
            //
            // The descriptor's value can be both read and written, so `Owner` is invariant in T.
            Type::SlotDescriptor(descriptor) => descriptor
                .value_type(db)
                .with_polarity(TypeVarVariance::Invariant)
                .build_variance_term(context),
            Type::SubclassOf(subclass_of_type) => subclass_of_type.build_variance_term(context),
            Type::TypeIs(type_is_type) => type_is_type.build_variance_term(context),
            Type::TypeGuard(type_guard_type) => type_guard_type.build_variance_term(context),
            Type::TypeForm(typeform_type) => typeform_type.build_variance_term(context),
            Type::Overlapping(overlapping_type) => overlapping_type.build_variance_term(context),
            Type::Restricted(restricted_type) => restricted_type.build_variance_term(context),
            // what a `type def` makes of its arguments follows no rule, so `F[A]` and `F[B]` are
            // only known to be related where `A` and `B` are the same
            Type::Deferred(deferred)
                if matches!(deferred.operation(db), DeferredOperation::TypeFn) =>
            {
                VarianceTerm::join(
                    db,
                    deferred.operands(db).iter().map(|operand| {
                        operand
                            .with_polarity(TypeVarVariance::Invariant)
                            .build_variance_term(context)
                    }),
                )
            }
            Type::Deferred(deferred) => deferred.reduced(db, env).build_variance_term(context),
            Type::KnownInstance(known_instance) => known_instance.build_variance_term(context),
            Type::TypeAlias(alias) => alias.build_variance_term(context),
            Type::Dynamic(_)
            | Type::Divergent(_)
            | Type::Never
            | Type::WrapperDescriptor(_)
            | Type::KnownBoundMethod(_)
            | Type::DataclassDecorator(_)
            | Type::DataclassTransformer(_)
            | Type::ModuleLiteral(_)
            | Type::LiteralValue(_)
            | Type::SpecialForm(_)
            | Type::AlwaysFalsy
            | Type::AlwaysTruthy
            | Type::BoundSuper(_)
            | Type::TypeVar(_)
            | Type::NewTypeInstance(_) => VarianceTerm::BIVARIANT,
        };

        tracing::trace!(
            "Result of variance of '{tvar}' in `{ty:?}` is `{v:?}`",
            tvar = typevar.identity.name(db),
            ty = self.display(db, env),
        );
        v
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, get_size2::GetSize)]
pub enum PromotionMode {
    On,
    Off,
}

impl PromotionMode {
    const fn flip(self) -> Self {
        match self {
            PromotionMode::On => PromotionMode::Off,
            PromotionMode::Off => PromotionMode::On,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum PromotionKind {
    /// Default promotion behaviour: recurse into nested types. what it does with a literal
    /// and with `float` / `complex` are two independent choices
    Regular {
        literals: LiteralPromotion,
        numeric: NumericPromotion,
        functions: FunctionPromotion,
    },
    /// Promote class literals recursively without promoting other literal types.
    ClassLiteralsOnly,
    /// Singleton-only promotion recursively descends through nominal instances
    /// without recursing into unions or non-nominal types.
    SingletonsOnly,
}

impl PromotionKind {
    /// regular promotion that widens literals, under the given numeric model and treatment of
    /// functions
    const fn regular(numeric: NumericPromotion, functions: FunctionPromotion) -> Self {
        Self::Regular {
            literals: LiteralPromotion::Widen,
            numeric,
            functions,
        }
    }
}

/// what regular promotion does with a literal value
#[derive(Debug, Copy, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum LiteralPromotion {
    /// widen it to the class it is an instance of (`Literal[1]` → `int`), and drop the exactness
    /// a constructor call infers (`final A` → `A`), which is the same kind of precision
    Widen,
    /// leave it as it is. this is what a covariant type argument gets: widening it is sound,
    /// but nothing reads a different type back out of that position, so the literal it was
    /// inferred from stands
    Keep,
}

/// what regular promotion does with `float` and `complex`
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
pub enum NumericPromotion {
    /// the typing spec's numeric special case: `float` and a float literal widen to
    /// `int | float`, and `complex` and a complex literal to `int | float | complex`
    SpecialCase,
    /// `float` and `complex` are left exact. a `.by` module has this model by definition, and
    /// a module that set `strict-float` has opted into it
    Exact,
}

impl NumericPromotion {
    /// the numeric model of `file`
    fn of_file(db: &dyn Db, file: ruff_db::files::File) -> Self {
        if file.source_type(db).is_basedpython() || db.analysis_settings(file).strict_float {
            Self::Exact
        } else {
            Self::SpecialCase
        }
    }

    /// the numeric model a call's inferred type arguments widen under: that of the file the
    /// call is written in, and the typing spec's special case for a call ty makes itself
    fn of_call(db: &dyn Db, call_file: Option<ruff_db::files::File>) -> Self {
        call_file.map_or(Self::SpecialCase, |file| Self::of_file(db, file))
    }
}

/// what regular promotion does with a function
#[derive(Debug, Copy, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum FunctionPromotion {
    /// widen it to its callable type (`def f() -> int` → `() -> int`)
    ToCallable,
    /// leave it as it is. a function declared in a `.by` module can carry what no callable
    /// type expresses — reified type parameters a call specializes by subscript, `context`
    /// parameters a call fills, `local` / `once` parameters, a `raises` clause — and a call
    /// through the stored value relies on them, so a `.by` module keeps the function's own
    /// type
    Keep,
}

/// Returns the class recorded in a `Self` typevar's origin.
fn self_typevar_origin_class_literal<'db>(
    db: &'db dyn Db,
    bound_typevar: BoundTypeVarInstance<'db>,
) -> Option<ClassLiteral<'db>> {
    match bound_typevar.kind(db) {
        TypeVarKind::TypingSelf {
            origin: SelfTypeVarOrigin::Class(class),
        } => Some(class),
        _ => None,
    }
}

#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn class_mro_literals<'db>(
    db: &'db dyn Db,
    class_literal: ClassLiteral<'db>,
) -> Box<[ClassLiteral<'db>]> {
    class_literal
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .map(|class| class.class_literal(db))
        .collect()
}

/// Information needed to bind `Self` typevars to a concrete type.
///
/// Uses the binding context and MRO-based matching against the class recorded in a `Self`
/// typevar's origin.
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize)]
pub struct SelfBinding<'db> {
    ty: Type<'db>,
    class_literal: Option<ClassLiteral<'db>>,
    binding_context: Option<BindingContext<'db>>,
    /// basedpython: replace only a `Self` that a class binds, such as a class type parameter's
    /// `Self` default, and leave a `Self` that some method's signature binds
    class_bound_only: bool,
}

impl<'db> SelfBinding<'db> {
    fn self_type(&self) -> Type<'db> {
        self.ty
    }

    fn binding_context(&self) -> Option<BindingContext<'db>> {
        self.binding_context
    }
}

impl<'db> SelfBinding<'db> {
    fn new(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        self_type: Type<'db>,
        binding_context: Option<BindingContext<'db>>,
    ) -> Self {
        let class_literal = match self_type {
            Type::TypeVar(typevar) if typevar.typevar(db).is_self(db) => {
                self_typevar_origin_class_literal(db, typevar)
            }
            _ => self_type
                .nominal_class(db, env)
                .map(|class| class.class_literal(db)),
        };

        Self {
            ty: self_type,
            class_literal,
            binding_context,
            class_bound_only: false,
        }
    }

    /// basedpython: binds only a `Self` that a class binds, by the receiver's MRO.
    ///
    /// Specializing a class type parameter whose default is `Self` (`class C[T = Self]`) brings in
    /// the class's own `Self`, which the receiver has to replace. A `Self` that a method binds is
    /// not this receiver's: in `other.method(value)` inside `P.method`, the `Self` in `P[Self]` is
    /// the enclosing method's, and stays as it is
    fn class_bound(db: &'db dyn Db, env: &ProgramEnvironment<'db>, self_type: Type<'db>) -> Self {
        Self {
            class_bound_only: true,
            ..Self::new(db, env, self_type, None)
        }
    }

    /// Returns whether `bound_typevar` should be replaced by this binding's concrete self type.
    fn should_bind(&self, db: &'db dyn Db, bound_typevar: BoundTypeVarInstance<'db>) -> bool {
        if !bound_typevar.typevar(db).is_self(db) {
            return false;
        }

        if self.class_bound_only
            && !bound_typevar
                .binding_context(db)
                .definition()
                .is_some_and(|definition| matches!(definition.kind(db), DefinitionKind::Class(_)))
        {
            return false;
        }

        // Fast path for the common method-signature case where the bound `Self`
        // carries the same binding context as this mapping.
        if self.binding_context == Some(bound_typevar.binding_context(db)) {
            return true;
        }

        // Check that Self's originating class is in the lookup class's MRO. Receiver placeholders
        // and synthesized TypedDict schemas have no class to restrict matching.
        self.class_literal.is_some_and(|class_literal| {
            let class_mro = class_mro_literals(db, class_literal);
            self_typevar_origin_class_literal(db, bound_typevar)
                .is_none_or(|origin_class| class_mro.contains(&origin_class))
        })
    }
}

/// basedpython: what a type is, when [`TypeMapping::GeneralizeLocalTypes`] generalizes it
#[derive(Debug, Clone, Copy)]
enum LocalDefinition<'db> {
    /// a class object the scope defines, which becomes `type[C]`
    ClassObject(ClassType<'db>),
    /// a function the scope defines, which becomes a callable with its signature
    Function(FunctionType<'db>),
}

/// A mapping that can be applied to a type, producing another type. This is applied inductively to
/// the components of complex types.
///
/// This is represented as an enum (with some variants using `Cow`), and not an `FnMut` trait,
/// since we sometimes have to apply type mappings lazily (e.g., to the signature of a function
/// literal).
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize)]
pub enum TypeMapping<'a, 'db> {
    /// Applies a specialization to the type
    ApplySpecialization(ApplySpecialization<'a, 'db>),
    /// Applies a specialization and materializes only substituted typevars.
    ///
    /// The `materialization_kind` is flipped in contravariant positions.
    ApplySpecializationWithMaterialization {
        specialization: ApplySpecialization<'a, 'db>,
        materialization_kind: MaterializationKind,
    },
    /// basedpython use-site variance projection: applies `specialization` but
    /// substitutes use-site-projected typevars directionally by `position`.
    /// `position` is composed through the surrounding type as we recurse (a
    /// method parameter flips it, an invariant argument seals it). under an `out`
    /// projection a typevar reads (covariant) as its value and writes
    /// (contravariant) as `Never`; under `in` it reads as `object` and writes as
    /// its value; an invariant occurrence takes the value unchanged. non-projected
    /// typevars substitute normally in every position
    ProjectUseSiteVariance {
        specialization: ApplySpecialization<'a, 'db>,
        position: TypeVarVariance,
    },
    /// A structural substitution constructed only by the recursive-type binder.
    ApplyRecursiveSubstitution(RecursiveMapping<'a, 'db>),
    /// Bound the nesting of eagerly stored types during recursive inference.
    WidenRecursiveInference(cycle_widen::CycleWidening<'a, 'db>),
    /// basedpython: widen the ranges a fixed-point iteration is growing. see
    /// `int_range::RangeWidening`
    WidenGrowingRanges(int_range::RangeWidening<'a>),
    /// Replaces any literal types with their corresponding promoted type form (e.g. `Literal["string"]`
    /// to `str`, or `def _() -> int` to `Callable[[], int]`).
    Promote(PromotionMode, PromotionKind),
    /// Binds a legacy typevar with the generic context (class, function, type alias) that it is
    /// being used in.
    BindLegacyTypevars(BindingContext<'db>),
    /// Freshens typevars bound by a generic context occurrence.
    FreshenBoundTypeVars {
        generic_context: GenericContext<'db>,
        freshening: TypeVarFreshening<'db>,
    },
    /// Binds any `typing.Self` typevar with a particular `self` class.
    BindSelf(SelfBinding<'db>),
    /// Replaces `typing.Self` when adapting a synthesized method to another class or schema.
    ReplaceSelf {
        new_origin: SelfTypeVarOrigin<'db>,
        new_upper_bound: Type<'db>,
    },
    /// Create the top or bottom materialization of a type.
    Materialize(MaterializationKind),
    /// Replace default types in parameters of callables with `Unknown`. This is used to avoid infinite
    /// recursion when the type of the default value of a parameter depends on the callable itself.
    ReplaceParameterDefaults,
    /// Apply eager expansion to the type.
    /// In the case of recursive type aliases, this will diverge, so that part will be replaced with `Divergent`.
    EagerExpansion,

    /// Updates any `Callable` types in a function signature return type to be generic if possible.
    RescopeReturnCallables(&'a FxHashMap<CallableType<'db>, CallableType<'db>>),

    /// Attaches the statically-known capture groups of a regular expression to
    /// every `re.Match` / `re.Pattern` instance in the type, wherever the `re`
    /// stubs happen to put it (`Match[str] | None`, `Iterator[Match[str]]`, …).
    AttachRegexGroups(RegexGroups<'db>),

    /// basedpython: replaces each type variable that a call has yet to solve, which
    /// [`DynamicType::UnspecializedTypeVar`] marks. see `TypeContext::for_empty_value`
    SolveUnspecialized(Type<'db>),

    /// basedpython: drops the items of every fresh generator in the type, leaving
    /// the plain generator instance, for a value that can be reached again after
    /// something may have advanced it. see `Type::forget_generator_items`
    ForgetGeneratorItems,

    /// This type mapping is used in return type inference. It "promotes" certain types to supertypes
    /// or to dynamic types in order to prevent nested definitions from leaking into the inferred
    /// return type.
    ///
    /// For example, consider this unannotated decorator:
    /// ```python
    ///  def register(event: str):
    ///      def wrapper(func):
    ///          # ...
    ///          return func
    ///
    ///      return wrapper
    /// ```
    ///
    /// We do not want to infer `def wrapper(func) -> Unknown` as the return type of `register`. This would
    /// not just expose internal details, it would also incorrectly suggest that each call to `register`
    /// returns the same function object. Instead, we generalize to an anonymous `(func) -> Unknown` callable.
    ///
    /// basedpython: a nested class object becomes `type[C]`, which keeps its members without claiming
    /// every call returns the same class. an instance of it is left alone: it is not one object either
    GeneralizeLocalTypes(ScopeId<'db>),

    /// basedpython: reads a type a stub writes as the runtime module it describes reads it: each
    /// class the stub defines as the runtime module's class of the same name, and each type
    /// variable the stub binds as the runtime declaration's own. see `stub_implementation`
    StubToRuntime(&'a crate::types::stub_implementation::StubTypeMapping<'db>),
}

impl<'db> TypeMapping<'_, 'db> {
    /// Returns the mapping for nested types when a callable has selected outer parameter lists.
    fn without_bindings(&self) -> Option<Self> {
        match self {
            Self::ApplySpecialization(ApplySpecialization::WithBindings {
                specialization, ..
            }) => Some(Self::ApplySpecialization(**specialization)),
            Self::ApplySpecializationWithMaterialization {
                specialization: ApplySpecialization::WithBindings { specialization, .. },
                materialization_kind,
            } => Some(Self::ApplySpecializationWithMaterialization {
                specialization: **specialization,
                materialization_kind: *materialization_kind,
            }),
            _ => None,
        }
    }

    /// Updates the generic context of a [`Signature`] according to the current type mapping.
    ///
    /// Returns `None` if the mapping removes all type variables from the context.
    fn update_signature_generic_context(
        &self,
        db: &'db dyn Db,
        context: GenericContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Option<GenericContext<'db>> {
        let env = visitor.env;
        match self {
            TypeMapping::FreshenBoundTypeVars { .. } => {
                // A default can refer back to this signature, so keep the enclosing
                // traversal's recursion guard when mapping its generic context.
                Some(GenericContext::from_typevar_instances(
                    db,
                    env,
                    context.variables(db).map(|bound_typevar| {
                        Type::TypeVar(bound_typevar)
                            .apply_type_mapping_impl(db, env, self, TypeContext::default(), visitor)
                            .as_typevar()
                            .unwrap_or(bound_typevar)
                    }),
                ))
            }
            TypeMapping::ApplySpecialization(specialization)
            | TypeMapping::ApplySpecializationWithMaterialization { specialization, .. }
            | TypeMapping::ProjectUseSiteVariance { specialization, .. } => {
                // Filter out type variables that are already specialized
                // (i.e., mapped to a non-TypeVar type)
                let kept = context.variables(db).filter(|bound_typevar| {
                    // Keep the type variable if it's not in the specialization
                    // or if it's mapped to itself (still a TypeVar)
                    match specialization.get(db, *bound_typevar) {
                        None => true,
                        Some(Type::TypeVar(mapped_typevar)) => {
                            // Still a TypeVar, keep it if it's mapping to itself
                            mapped_typevar.identity(db) == bound_typevar.identity(db)
                        }
                        Some(_) => false, // Specialized to a concrete type, filter out
                    }
                });
                // a retained variable is rewritten when the mapping reaches inside it — a
                // `Self` domain, or a bound naming a type parameter the specialization names.
                // the list has to carry the same variable the parameters and return type do, or
                // the two halves of the signature disagree about what it is bounded by
                if specialization.specialize_self_domain()
                    || kept
                        .clone()
                        .any(|bound_typevar| bound_typevar.typevar(db).bound_mentions_typevars(db))
                {
                    let kept = kept.filter_map(|bound_typevar| {
                        Type::TypeVar(bound_typevar)
                            .apply_type_mapping_impl(
                                db,
                                env,
                                &TypeMapping::ApplySpecialization(*specialization),
                                TypeContext::default(),
                                visitor,
                            )
                            .as_typevar()
                    });
                    GenericContext::try_from_typevar_instances(db, env, kept)
                } else {
                    GenericContext::try_from_typevar_instances(db, env, kept)
                }
            }
            TypeMapping::Promote(..)
            | TypeMapping::ApplyRecursiveSubstitution(_)
            | TypeMapping::WidenRecursiveInference(_)
            | TypeMapping::WidenGrowingRanges(_)
            | TypeMapping::BindLegacyTypevars(_)
            | TypeMapping::Materialize(_)
            | TypeMapping::ReplaceParameterDefaults
            | TypeMapping::EagerExpansion
            | TypeMapping::GeneralizeLocalTypes(_)
            | TypeMapping::StubToRuntime(_)
            | TypeMapping::RescopeReturnCallables(_)
            | TypeMapping::AttachRegexGroups(_)
            | TypeMapping::SolveUnspecialized(_)
            | TypeMapping::ForgetGeneratorItems => Some(context),
            TypeMapping::BindSelf(binding) => {
                if binding.binding_context().is_some() {
                    context.remove_self(db, binding.binding_context())
                } else {
                    Some(context)
                }
            }
            TypeMapping::ReplaceSelf {
                new_origin,
                new_upper_bound,
            } => Some(GenericContext::from_typevar_instances(
                db,
                env,
                context.variables(db).map(|typevar| {
                    if typevar.typevar(db).is_self(db) {
                        BoundTypeVarInstance::synthetic_self(
                            db,
                            *new_origin,
                            *new_upper_bound,
                            typevar.binding_context(db),
                        )
                    } else {
                        typevar
                    }
                }),
            )),
        }
    }

    /// Returns a new `TypeMapping` that should be applied in contravariant positions.
    fn flip(&self) -> Self {
        match self {
            TypeMapping::Materialize(materialization_kind) => {
                TypeMapping::Materialize(materialization_kind.flip())
            }
            TypeMapping::ApplySpecializationWithMaterialization {
                specialization,
                materialization_kind,
            } => TypeMapping::ApplySpecializationWithMaterialization {
                specialization: *specialization,
                materialization_kind: materialization_kind.flip(),
            },
            TypeMapping::ProjectUseSiteVariance {
                specialization,
                position,
            } => TypeMapping::ProjectUseSiteVariance {
                specialization: *specialization,
                position: position.flip(),
            },
            TypeMapping::ApplySpecialization(hint) => {
                let mut hint = *hint;
                if let ApplySpecialization::ArgumentHint { flipped, .. } = &mut hint {
                    *flipped = !*flipped;
                }
                TypeMapping::ApplySpecialization(hint)
            }
            TypeMapping::Promote(mode, kind) => TypeMapping::Promote(mode.flip(), *kind),
            TypeMapping::WidenGrowingRanges(widening) => {
                TypeMapping::WidenGrowingRanges(widening.flipped())
            }
            TypeMapping::ApplyRecursiveSubstitution(_)
            | TypeMapping::WidenRecursiveInference(_)
            | TypeMapping::BindLegacyTypevars(_)
            | TypeMapping::FreshenBoundTypeVars { .. }
            | TypeMapping::BindSelf(..)
            | TypeMapping::ReplaceSelf { .. }
            | TypeMapping::ReplaceParameterDefaults
            | TypeMapping::EagerExpansion
            | TypeMapping::GeneralizeLocalTypes(_)
            | TypeMapping::StubToRuntime(_)
            | TypeMapping::RescopeReturnCallables(_)
            | TypeMapping::AttachRegexGroups(_)
            | TypeMapping::SolveUnspecialized(_)
            | TypeMapping::ForgetGeneratorItems => self.clone(),
        }
    }

    /// Whether this mapping rewrites type structure without semantic normalization.
    ///
    /// Binding and unfolding may traverse open recursive bodies, so neither inference queries
    /// nor semantic operations may run on the intermediate types.
    const fn is_structural(&self) -> bool {
        matches!(
            self,
            TypeMapping::ApplyRecursiveSubstitution(_) | TypeMapping::WidenRecursiveInference(_)
        )
    }

    /// Renaming bound type variables preserves the relationships among union and intersection
    /// elements. Rechecking them can re-enter the signature comparison that is freshening them.
    const fn can_preserve_set_structure(&self) -> bool {
        self.is_structural() || matches!(self, TypeMapping::FreshenBoundTypeVars { .. })
    }
}

bitflags! {
    /// Metadata retained when recursive inference recovers to a divergent marker.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    struct DivergentFlags: u8 {
        /// The cycle comes from type alias inference. Value inference can also diverge,
        /// for example when an assignment feeds into the next iteration of a loop.
        const FROM_TYPE_ALIAS = 1 << 0;
    }
}

impl get_size2::GetSize for DivergentFlags {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DivergentOrigin {
    /// A back-reference to the query that caused a recursive inference cycle.
    Recursive(salsa::Id),
    /// A predicate's narrowing is not yet known. This carries no recursive type identity.
    PendingNarrowing,
}

/// An internal marker used while resolving cyclic type inference.
///
/// Recursive markers identify a query whose result is needed to infer its own inputs. Pending
/// narrowing instead records that a predicate's constraints are not yet available; it does not
/// reference a recursive type. Both must survive dynamic type reduction
/// (e.g. `Divergent` is assignable to `@Todo`, but `@Todo | Divergent` must not be reduced to `@Todo`).
/// Otherwise, type inference cannot converge properly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DivergentType {
    origin: DivergentOrigin,
    flags: DivergentFlags,
    /// If this divergent marker has been materialized, preserve whether it should behave like the
    /// top (`object`) or bottom (`Never`) bound while still remaining recognizable as divergent.
    materialization: Option<MaterializationKind>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for DivergentType {}

impl DivergentType {
    const fn new(id: salsa::Id) -> Self {
        Self {
            origin: DivergentOrigin::Recursive(id),
            flags: DivergentFlags::empty(),
            materialization: None,
        }
    }

    fn same_marker(self, other: Self) -> bool {
        self.origin == other.origin
    }

    const fn materialized(self, kind: MaterializationKind) -> Self {
        Self {
            materialization: Some(kind),
            ..self
        }
    }

    const fn materialization_kind(self) -> Option<MaterializationKind> {
        self.materialization
    }
}

/// The structural limit reached while widening a recursively inferred type.
#[derive(
    Copy, Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, get_size2::GetSize, salsa::SalsaValue,
)]
pub enum WideningLimit {
    /// Remember when several growing union elements required a tighter depth
    /// bound. Projecting them can merge them into a single type.
    Depth { branching_union: bool },
    /// Absorbs further alternatives at this position, including an unknown from a depth cutoff.
    UnionWidth,
}

#[derive(Copy, Clone, Debug, Eq, Hash, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub enum DynamicType<'db> {
    /// An explicitly annotated `typing.Any`
    Any,
    /// An unannotated value, or a dynamic type resulting from an error
    Unknown,
    /// An inferred type that exceeded a structural limit during recursive inference.
    Widened(WideningLimit),
    /// Similar to `Unknown`, this represents a dynamic type that has been explicitly specialized
    /// with legacy typevars, e.g. `UnknownClass[T]`, where `T` is a legacy typevar. We keep track
    /// of the type variables in the generic context in case this type is later specialized again.
    ///
    /// TODO: Once we implement <https://github.com/astral-sh/ty/issues/1711>, this variant might
    /// not be needed anymore.
    UnknownGeneric(GenericContext<'db>),
    /// An unspecialized type variable during generic call inference.
    ///
    /// TODO: This variant should be removed once type variables are unified across nested generic
    /// calls. For now, we replace unspecialized type variables with this marker type, and ignore them
    /// during generic inference.
    UnspecializedTypeVar,
    /// basedpython: a type variable of a call inferred under a pending context
    /// (`TypeContext::is_pending`) that nothing solved. the
    /// enclosing generic call infers the call again once its own type variable is solved, so like
    /// [`Self::UnspecializedTypeVar`] this is a placeholder that generic inference ignores, never
    /// a solution. it stands where the call would otherwise read the unsolved type variable as
    /// `Never`, which says that nothing will ever reach it
    PendingTypeVar,
    /// A provisional marker inferred for a lambda parameter before access to its declared type.
    UnknownLambdaParameter,
    /// basedpython: that a collection which the body of a `type def` makes of types may hold other
    /// ones than those it is seen to hold
    OpenElement,
    /// A special variant that represents that `Unknown` was inferred due to an invalid use of
    /// `Concatenate` in a type expression.
    ///
    /// TODO: this is a bit of a hack. `infer_type_expression` should really return a `Result`;
    /// if it did, this variant wouldn't be necessary.
    InvalidConcatenateUnknown,
    /// A special variant that indicates the result of overload matching is ambiguous.
    /// Ref: <https://typing.python.org/en/latest/spec/overload.html#step-5>
    AmbiguousOverload,
    /// Temporary type for symbols that can't be inferred yet because of missing implementations.
    ///
    /// This variant should eventually be removed once ty is spec-compliant.
    ///
    /// General rule: `Todo` should only propagate when the presence of the input `Todo` caused the
    /// output to be unknown. An output should only be `Todo` if fixing all `Todo` inputs to be not
    /// `Todo` would change the output type.
    ///
    /// This variant should be created with the `todo_type!` macro.
    Todo(TodoType),
}

impl DynamicType<'_> {
    /// Retain the strongest widening marker when combining two unknowns.
    fn merge_widened(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Widened(left), Self::Widened(right)) => Some(Self::Widened(left.max(right))),
            (widened @ Self::Widened(_), Self::Unknown)
            | (Self::Unknown, widened @ Self::Widened(_)) => Some(widened),
            // what is not known at all says more than that there may be something else
            (Self::OpenElement, other) | (other, Self::OpenElement) => Some(other),
            _ => None,
        }
    }

    fn recursive_type_normalized(self) -> Self {
        self
    }

    fn is_todo(&self) -> bool {
        matches!(self, Self::Todo(_))
    }
}

impl std::fmt::Display for DynamicType<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DynamicType::Any => f.write_str("Any"),
            DynamicType::Unknown
            | DynamicType::Widened(_)
            | DynamicType::UnknownGeneric(_)
            | DynamicType::UnknownLambdaParameter
            | DynamicType::OpenElement
            | DynamicType::InvalidConcatenateUnknown
            | DynamicType::AmbiguousOverload => f.write_str("Unknown"),
            DynamicType::UnspecializedTypeVar => f.write_str("UnspecializedTypeVar"),
            DynamicType::PendingTypeVar => f.write_str("PendingTypeVar"),
            // `DynamicType::Todo`'s display should be explicit that is not a valid display of
            // any other type
            DynamicType::Todo(todo) => write!(f, "@Todo{todo}"),
        }
    }
}

bitflags! {
    /// Type qualifiers from annotations or synthesized member metadata.
    #[derive(Copy, Clone, Debug, Eq, PartialEq, Default, Hash)]
    pub struct TypeQualifiers: u16 {
        /// `typing.ClassVar`
        const CLASS_VAR = 1 << 0;
        /// `typing.Final`
        const FINAL     = 1 << 1;
        /// `dataclasses.InitVar`
        const INIT_VAR  = 1 << 2;
        /// `typing_extensions.Required`
        const REQUIRED = 1 << 3;
        /// `typing_extensions.NotRequired`
        const NOT_REQUIRED = 1 << 4;
        /// `typing_extensions.ReadOnly`, or a synthesized read-only class attribute.
        const READ_ONLY = 1 << 5;
        /// A non-standard type qualifier that marks implicit instance attributes, i.e.
        /// instance attributes that are only implicitly defined via `self.x = …` in
        /// the body of a class method.
        const IMPLICIT_INSTANCE_ATTRIBUTE = 1 << 6;
        /// A non-standard type qualifier that marks a type returned from a module-level
        /// `__getattr__` function. We need this in order to implement precedence of submodules
        /// over module-level `__getattr__`, for compatibility with other type checkers.
        const FROM_MODULE_GETATTR = 1 << 7;
        /// A non-standard type qualifier for the basedpython `private` member keyword.
        /// A private member is invisible to a widened view of its class, which is what
        /// makes a mutable field under a covariant type parameter sound.
        const PRIVATE = 1 << 8;
        /// A non-standard type qualifier for the basedpython `protected` member keyword.
        /// A protected member is reachable from the declaring class's body and from a
        /// subclass's, and from nowhere else.
        const PROTECTED = 1 << 9;
        /// a non-standard type qualifier for a class-body declaration whose value lives on the
        /// instance, where python's attribute lookup does not apply the descriptor protocol to
        /// it: an attribute declared with a type parameter, which only a value on the instance
        /// can satisfy, and a dataclass field the `__init__` an instance runs stores in its
        /// `__dict__`, which shadows a non-data descriptor on the class
        const STORED_ON_INSTANCE = 1 << 10;
        /// A read-only attribute introduced by a nested `class` statement. Subclasses can override
        /// it covariantly. The class object has type `<class 'C'>` when read through the defining
        /// class and `type[C]` when read through a receiver that includes subclasses and could see
        /// an override.
        const NESTED_CLASS = 1 << 11;
    }
}

impl get_size2::GetSize for TypeQualifiers {}

impl TypeQualifiers {
    /// Get the name of a type qualifier.
    ///
    /// Note that this function can only be called on sets with a single member.
    /// Panics if more than a single bit is set.
    pub fn name(self) -> &'static str {
        match self {
            Self::CLASS_VAR => "ClassVar",
            Self::FINAL => "Final",
            Self::INIT_VAR => "InitVar",
            Self::REQUIRED => "Required",
            Self::NOT_REQUIRED => "NotRequired",
            Self::READ_ONLY => "ReadOnly",
            _ => {
                unreachable!(
                    "Only a single bit should be set \
                    when calling `TypeQualifiers::name` (got {self:?})"
                )
            }
        }
    }

    /// Returns `true` if this is a non-standard qualifier.
    ///
    /// Non-standard qualifiers are internal implementation details like
    /// `IMPLICIT_INSTANCE_ATTRIBUTE` and `FROM_MODULE_GETATTR`.
    pub fn is_non_standard(self) -> bool {
        const NON_STANDARD: TypeQualifiers = TypeQualifiers::IMPLICIT_INSTANCE_ATTRIBUTE
            .union(TypeQualifiers::FROM_MODULE_GETATTR)
            .union(TypeQualifiers::PRIVATE)
            .union(TypeQualifiers::PROTECTED)
            .union(TypeQualifiers::NESTED_CLASS);
        self.intersects(NON_STANDARD)
    }
}

/// basedpython: the visibility a member's declaration states outright, `None` when it
/// states none and the member's name is all there is to go on.
///
/// This is the question a *rename* asks. A member whose name already says how visible it
/// is keeps the name its author wrote; only a modifier keyword asks for a new one.
fn declared_visibility<'db>(
    db: &'db dyn Db,
    qualifiers: TypeQualifiers,
    ty: Type<'db>,
) -> Option<MemberVisibility> {
    if qualifiers.contains(TypeQualifiers::PRIVATE) {
        return Some(MemberVisibility::Private);
    }
    if qualifiers.contains(TypeQualifiers::PROTECTED) {
        return Some(MemberVisibility::Protected);
    }
    // a `private def` carries no qualifier: the keyword parses as a synthetic decorator,
    // so its visibility is recorded on the function rather than on the declaration. reached
    // off an instance the member is already bound, so unwrap that too
    let function = match ty {
        Type::FunctionLiteral(function) => Some(function),
        Type::BoundMethod(method) => method.function(db),
        _ => None,
    }?;
    if function.has_known_decorator(db, FunctionDecorators::PRIVATE) {
        Some(MemberVisibility::Private)
    } else if function.has_known_decorator(db, FunctionDecorators::PROTECTED) {
        Some(MemberVisibility::Protected)
    } else {
        None
    }
}

/// basedpython: the visibility a member's name states, which is all python itself has.
///
/// A dunder is *not* private: it is part of the public protocol surface, and python does
/// not mangle it either.
fn visibility_from_name(name: &str) -> MemberVisibility {
    match NameKind::classify(name) {
        NameKind::Dunder | NameKind::Normal => MemberVisibility::Public,
        // `__name` is the spelling python itself mangles, so it is private in
        // every dialect; a single underscore is the convention for the rest
        NameKind::Sunder if name.starts_with("__") => MemberVisibility::Private,
        NameKind::Sunder => MemberVisibility::Protected,
    }
}

/// basedpython: whether the class member `name` is invisible to a *widened view* of its
/// class, which is what makes variance safe: such a member cannot be used to tell two
/// specializations of its class apart, so it neither constrains the class's variance nor may
/// be reached through a widened view of it
///
/// a `private` member qualifies, however it is spelled. a `protected` one does not: it is
/// reachable from a subclass's body, where the receiver can be any specialization of the class
/// rather than only `Self`. a name spelled with a leading underscore and no keyword keeps the
/// treatment python's convention always had here
pub(crate) fn is_private_member<'db>(
    db: &'db dyn Db,
    name: &str,
    qualifiers: TypeQualifiers,
    ty: Type<'db>,
) -> bool {
    match declared_visibility(db, qualifiers, ty) {
        Some(MemberVisibility::Private) => true,
        Some(MemberVisibility::Protected) => false,
        Some(MemberVisibility::Public) | None => {
            visibility_from_name(name) != MemberVisibility::Public
        }
    }
}

/// When inferring the type of an annotation expression, we can also encounter type qualifiers
/// such as `ClassVar` or `Final`. These do not affect the inferred type itself, but rather
/// control how a particular place can be accessed or modified. This struct holds a type and
/// a set of type qualifiers.
///
/// Example: `Annotated[ClassVar[tuple[int]], "metadata"]` would have type `tuple[int]` and the
/// qualifier `ClassVar`.
#[derive(Clone, Debug, Copy, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct TypeAndQualifiers<'db, T = Type<'db>> {
    inner: T,
    origin: TypeOrigin,
    qualifiers: TypeQualifiers,
    provenance: Provenance<'db>,
}

/// A bare qualifier such as `Final` can declare a name without specifying its type.
pub(crate) type DeclaredType<'db> = TypeAndQualifiers<'db, Option<Type<'db>>>;

impl<'db, T: Copy> TypeAndQualifiers<'db, T> {
    pub(crate) fn new(inner: T, origin: TypeOrigin, qualifiers: TypeQualifiers) -> Self {
        Self {
            inner,
            origin,
            qualifiers,
            provenance: Provenance::Unknown,
        }
    }

    pub(crate) fn with_provenance(mut self, provenance: Provenance<'db>) -> Self {
        self.provenance = provenance;
        self
    }

    pub(crate) fn provenance(&self) -> Provenance<'db> {
        self.provenance
    }

    pub(crate) fn inner_type(&self) -> T {
        self.inner
    }

    pub(crate) fn origin(&self) -> TypeOrigin {
        self.origin
    }

    /// Return `self` with an additional qualifier added to the set of qualifiers.
    fn with_qualifier(mut self, qualifier: TypeQualifiers) -> Self {
        self.qualifiers |= qualifier;
        self
    }

    /// Return the set of type qualifiers.
    pub(crate) fn qualifiers(&self) -> TypeQualifiers {
        self.qualifiers
    }
}

impl<'db> TypeAndQualifiers<'db> {
    fn map_type(mut self, f: impl FnOnce(Type<'db>) -> Type<'db>) -> Self {
        self.inner = f(self.inner);
        self
    }
}

impl<'db> DeclaredType<'db> {
    fn from_type(ty: Type<'db>) -> Self {
        Self::new(Some(ty), TypeOrigin::Declared, TypeQualifiers::empty())
    }

    fn inner_type_or_unknown(self) -> Type<'db> {
        self.inner.unwrap_or_else(Type::unknown)
    }

    fn is_bare_final(self) -> bool {
        self.inner.is_none() && self.qualifiers.contains(TypeQualifiers::FINAL)
    }

    fn map_type(mut self, f: impl FnOnce(Type<'db>) -> Type<'db>) -> Self {
        self.inner = self.inner.map(f);
        self
    }
}

/// Error struct providing information on type(s) that were deemed to be invalid
/// in a type expression context, and the type we should therefore fallback to
/// for the problematic type expression.
#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub struct InvalidTypeExpressionError<'db> {
    fallback_type: Type<'db>,
    invalid_expressions: smallvec::SmallVec<[InvalidTypeExpression<'db>; 1]>,
}

/// Enumeration of various types that are invalid in type-expression contexts
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
enum InvalidTypeExpression<'db> {
    /// Some types always require exactly one argument when used in a type expression
    RequiresOneArgument(SpecialFormType),
    /// Some types always require at least one argument when used in a type expression
    RequiresArguments(SpecialFormType),
    /// Some types always require at least two arguments when used in a type expression
    RequiresTwoArguments(SpecialFormType),
    /// The `Protocol` class is invalid in type expressions
    Protocol,
    /// Same for `Generic`
    Generic,
    /// Same for `@deprecated`
    Deprecated,
    /// Same for `dataclasses.Field`
    Field,
    /// Same for `ty_extensions._internal.ConstraintSet`
    ConstraintSet,
    /// Same for `ty_extensions._internal.ConstraintSetSolution`
    ConstraintSetSolution,
    /// Same for `ty_extensions._internal.GenericContext`
    GenericContext,
    /// Same for `ty_extensions._internal.Specialization`
    Specialization,
    /// Same for `NamedTupleSpec`
    NamedTupleSpec,
    /// Same for `typing.TypedDict`
    TypedDict,
    /// Same for `typing.TypeAlias`, anywhere except for as the sole annotation on an annotated
    /// assignment
    TypeAlias,
    /// Same for `typing.Concatenate`, anywhere except for as the first parameter of a `Callable`
    /// type expression
    Concatenate,
    /// Type qualifiers are always invalid in type expressions
    TypeQualifier(TypeQualifier),
    /// `typing.Self` cannot be used in `@staticmethod` definitions.
    TypingSelfInStaticMethod,
    /// `typing.Self` cannot be used in type aliases.
    TypingSelfInTypeAlias,
    /// `typing.Self` cannot be used in metaclass definitions.
    TypingSelfInMetaclass,
    /// `typing.Self` cannot bound a type parameter of the class it belongs to.
    TypingSelfInClassTypeParameterBound,
    /// `typing.Self` cannot be used with an incompatible explicit method receiver.
    TypingSelfWithIncompatibleReceiver(BoundTypeVarInstance<'db>),
    /// Some types are always invalid in type expressions
    InvalidType(Type<'db>, ScopeId<'db>),
    InvalidBareParamSpec(TypeVarInstance<'db>),
    /// basedpython: a keyword-variadic pack (`**Kwargs`) named on its own in a type expression
    InvalidBareKeywordVariadic(TypeVarInstance<'db>),
    InvalidBareTypeVarTuple(TypeVarInstance<'db>),
}

impl<'db> InvalidTypeExpression<'db> {
    fn reason(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        flags: InferenceFlags,
    ) -> impl std::fmt::Display + 'db {
        struct Display<'db> {
            error: InvalidTypeExpression<'db>,
            db: &'db dyn Db,
            env: ProgramEnvironment<'db>,
            flags: InferenceFlags,
        }

        impl std::fmt::Display for Display<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let db = self.db;
                let location = self.flags.type_expression_context();

                match self.error {
                    InvalidTypeExpression::RequiresOneArgument(special_form) => write!(
                        f,
                        "`{special_form}` requires exactly one argument \
                        when used in a {location}",
                    ),
                    InvalidTypeExpression::RequiresArguments(special_form) => write!(
                        f,
                        "`{special_form}` requires at least one argument \
                        when used in a {location}",
                    ),
                    InvalidTypeExpression::RequiresTwoArguments(special_form) => write!(
                        f,
                        "`{special_form}` requires at least two arguments \
                        when used in a {location}",
                    ),
                    InvalidTypeExpression::Protocol => {
                        write!(f, "`typing.Protocol` is not allowed in {location}s")
                    }
                    InvalidTypeExpression::Generic => {
                        write!(f, "`typing.Generic` is not allowed in {location}s")
                    }
                    InvalidTypeExpression::Deprecated => {
                        write!(f, "`warnings.deprecated` is not allowed in {location}s")
                    }
                    InvalidTypeExpression::Field => {
                        write!(f, "`dataclasses.Field` is not allowed in {location}s")
                    }
                    InvalidTypeExpression::ConstraintSet => write!(
                        f,
                        "`ty_extensions._internal.ConstraintSet` \
                        is not allowed in {location}s",
                    ),
                    InvalidTypeExpression::ConstraintSetSolution => write!(
                        f,
                        "`ty_extensions._internal.ConstraintSetSolution` is not allowed \
                        in {location}s",
                    ),
                    InvalidTypeExpression::GenericContext => {
                        write!(
                            f,
                            "`ty_extensions._internal.GenericContext` is not allowed \
                            in {location}s"
                        )
                    }
                    InvalidTypeExpression::Specialization => write!(
                        f,
                        "`ty_extensions._internal.Specialization` \
                        is not allowed in {location}s",
                    ),
                    InvalidTypeExpression::NamedTupleSpec => {
                        write!(f, "`NamedTupleSpec` is not allowed in {location}s")
                    }
                    InvalidTypeExpression::TypedDict => write!(
                        f,
                        "The special form `typing.TypedDict` \
                            is not allowed in {location}s",
                    ),
                    InvalidTypeExpression::TypeAlias => f.write_str(
                        "`typing.TypeAlias` is only allowed \
                            as the sole annotation on an annotated assignment",
                    ),
                    InvalidTypeExpression::TypeQualifier(qualifier) => {
                        if self.flags.intersects(
                            InferenceFlags::IN_PARAMETER_ANNOTATION
                                | InferenceFlags::IN_RETURN_TYPE
                                | InferenceFlags::IN_TYPE_ALIAS,
                        ) {
                            write!(
                                f,
                                "Type qualifier `{qualifier}` is not allowed in {location}s",
                            )
                        } else if qualifier.requires_one_argument() {
                            write!(
                                f,
                                "Type qualifier `{qualifier}` is not allowed \
                                in type expressions (only in annotation expressions, \
                                and only with exactly one argument)",
                            )
                        } else {
                            write!(
                                f,
                                "Type qualifier `{qualifier}` is not allowed in type expressions \
                                (only in annotation expressions)"
                            )
                        }
                    }
                    InvalidTypeExpression::TypingSelfInStaticMethod => {
                        f.write_str("`Self` cannot be used in a static method")
                    }
                    InvalidTypeExpression::TypingSelfInTypeAlias => {
                        f.write_str("`Self` cannot be used in a type alias")
                    }
                    InvalidTypeExpression::TypingSelfInMetaclass => {
                        f.write_str("`Self` cannot be used in a metaclass")
                    }
                    InvalidTypeExpression::TypingSelfInClassTypeParameterBound => f.write_str(
                        "`Self` cannot bound a type parameter of the class it belongs to",
                    ),
                    InvalidTypeExpression::TypingSelfWithIncompatibleReceiver(_) => f.write_str(
                        "`Self` requires `self: Self` \
                        or `cls: type[Self]` for annotated receivers",
                    ),
                    InvalidTypeExpression::InvalidType(Type::FunctionLiteral(function), _) => {
                        write!(
                            f,
                            "Function `{function}` is not valid in a {location}",
                            function = function.name(db)
                        )
                    }
                    InvalidTypeExpression::InvalidType(Type::ModuleLiteral(module), _) => write!(
                        f,
                        "Module `{module}` is not valid in a {location}",
                        module = module.module(db).name(db)
                    ),
                    InvalidTypeExpression::InvalidType(ty, _) => write!(
                        f,
                        "Variable of type `{ty}` is not allowed in a {location}",
                        ty = ty.display(db, &self.env)
                    ),
                    InvalidTypeExpression::InvalidBareParamSpec(paramspec) => write!(
                        f,
                        "Bare ParamSpec `{}` is not valid \
                        in this context in a {location}",
                        paramspec.name(db)
                    ),
                    InvalidTypeExpression::InvalidBareKeywordVariadic(pack) => write!(
                        f,
                        "Bare keyword-variadic pack `{}` is not valid in this context in a {location}",
                        pack.name(self.db)
                    ),
                    InvalidTypeExpression::InvalidBareTypeVarTuple(typevartuple) => write!(
                        f,
                        "Bare TypeVarTuple `{}` is not valid \
                        in this context in a {location}",
                        typevartuple.name(db)
                    ),
                    InvalidTypeExpression::Concatenate => write!(
                        f,
                        "`typing.Concatenate` is not allowed \
                        in this context in a {location}",
                    ),
                }
            }
        }

        Display {
            error: self,
            db,
            env: env.clone(),
            flags,
        }
    }

    fn add_subdiagnostics(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        flags: InferenceFlags,
        mut diagnostic: LintDiagnosticGuard,
        node: &impl Ranged,
    ) {
        if let InvalidTypeExpression::InvalidType(Type::Never, _) = self {
            diagnostic.help(
                "The variable may have been inferred as `Never` because \
                its definition was inferred as being unreachable",
            );
        } else if let InvalidTypeExpression::InvalidType(ty @ Type::ModuleLiteral(module), scope) =
            self
        {
            let module = module.module(db);
            let module_name_final_part = module.name(db).last_component();
            let Some(module_member_with_same_name) = ty
                .member(db, env, module_name_final_part)
                .place
                .ignore_possibly_undefined()
            else {
                return;
            };
            if module_member_with_same_name
                .in_type_expression(db, scope, None, InferenceFlags::empty())
                .is_err()
            {
                return;
            }
            diagnostic.set_primary_annotation_message(format_args!(
                "Did you mean to use the module's member \
                `{module_name_final_part}.{module_name_final_part}`?"
            ));
            diagnostic.help(format_args!(
                "Replace with `{module_name_final_part}.{module_name_final_part}`"
            ));
            diagnostic.set_fix(Fix::unsafe_edit(Edit::insertion(
                format!(".{module_name_final_part}"),
                node.end(),
            )));
        } else if let InvalidTypeExpression::TypedDict = self {
            diagnostic.help(
                "You might have meant to use a concrete TypedDict \
                or `collections.abc.Mapping[str, object]`",
            );
        } else if let InvalidTypeExpression::InvalidType(Type::FunctionLiteral(function), _) = self
        {
            // It would be nice if we could register `builtins.callable` as a known function,
            // but currently doing this would require reimplementing the signature "manually"
            // in `Type::bindings()`, which isn't worth it given that we have no other special
            // casing for this function.
            if function.name(db) == "callable"
                && let function_body_scope = function.literal(db).last_definition.body_scope(db)
                && function_body_scope
                    .scope(db)
                    .parent()
                    .map(|parent| parent.to_scope_id(db, function_body_scope.program_file(db)))
                    == builtins_module_scope(db, env)
            {
                diagnostic
                    .set_primary_annotation_message("Did you mean `collections.abc.Callable`?");
            } else {
                diagnostic.set_concise_message(self.reason(db, env, flags));
                diagnostic.set_primary_annotation_message("Not valid as a type");
                diagnostic.annotate(
                    Annotation::secondary(function.spans(db).name).message("Function defined here"),
                );
            }
        } else if matches!(self, InvalidTypeExpression::InvalidBareParamSpec(_)) {
            diagnostic.info("A bare ParamSpec is only valid:");
            diagnostic.info(" - as the first argument to `Callable`");
            diagnostic.info(" - as the last argument to `Concatenate`");
            diagnostic.info(" - as the default type for another ParamSpec");
            diagnostic.info(" - as part of a type parameter list when defining a generic class");
            diagnostic.info(" - or as part of an argument list when specializing a generic class");
        } else if matches!(self, InvalidTypeExpression::InvalidBareKeywordVariadic(_)) {
            diagnostic.info("A keyword-variadic pack is only valid:");
            diagnostic.info(" - unpacked with `**` in a callable parameter list");
            diagnostic.info(" - as the default for another keyword-variadic pack");
            diagnostic.info(" - as part of a type parameter list when defining a generic class");
            diagnostic.info(" - or as part of an argument list when specializing a generic class");
        } else if matches!(self, InvalidTypeExpression::InvalidBareTypeVarTuple(_)) {
            diagnostic.info("A TypeVarTuple must be unpacked with `*` or `Unpack[]`.");
        } else if matches!(self, InvalidTypeExpression::Concatenate) {
            diagnostic.info("`typing.Concatenate` is only valid:");
            diagnostic.info(" - as the first argument to `Callable`");
            diagnostic.info(" - as a type argument for a `ParamSpec` parameter");
        }
    }
}

/// Error returned if a type is not awaitable.
#[derive(Debug)]
enum AwaitError<'db> {
    /// `__await__` is either missing, potentially unbound or cannot be called with provided
    /// arguments.
    Call(CallDunderError<'db>),
    /// `__await__` resolved successfully, but its return type is known not to be a generator.
    InvalidReturnType(Type<'db>, Box<Bindings<'db>>),
}

impl<'db> AwaitError<'db> {
    fn report_diagnostic(
        &self,
        context: &InferContext<'db, '_>,
        context_expression_type: Type<'db>,
        context_expression_node: ast::AnyNodeRef,
    ) {
        let Some(builder) = context.report_lint(&INVALID_AWAIT, context_expression_node) else {
            return;
        };

        let db = context.db();
        let env = context.program_environment();

        let mut diag = builder.into_diagnostic(
            format_args!("`{type}` is not awaitable", type = context_expression_type.display(db, env)),
        );
        match self {
            Self::Call(CallDunderError::CallError(CallErrorKind::BindingError, bindings, _)) => {
                diag.info("`__await__` requires arguments and cannot be called implicitly");
                if let Some(definition_spans) = bindings.callable_type().function_spans(db) {
                    diag.annotate(
                        Annotation::secondary(definition_spans.parameters)
                            .message("parameters here"),
                    );
                }
            }
            Self::Call(CallDunderError::CallError(
                kind @ (CallErrorKind::NotCallable | CallErrorKind::PossiblyNotCallable),
                _,
                attribute_provenance,
            )) => {
                let possibly = if matches!(kind, CallErrorKind::PossiblyNotCallable) {
                    " possibly"
                } else {
                    ""
                };
                diag.info(format_args!("`__await__` is{possibly} not callable"));
                if let Some(definition) = attribute_provenance.definition() {
                    let module = parsed_module(db, definition.python_file(db)).load(db);
                    diag.annotate(
                        Annotation::secondary(definition.focus_range(db, &module).into())
                            .message("attribute defined here"),
                    );
                }
            }
            Self::Call(CallDunderError::PossiblyUnbound {
                bindings,
                unbound_on,
            }) => {
                diag.info("`__await__` may be missing");
                if let Some(unbound_on) = unbound_on {
                    for ty in unbound_on {
                        diag.info(format_args!(
                            "`{}` does not implement `__await__`",
                            ty.display(db, env)
                        ));
                    }
                }
                if let Some(definition_spans) = bindings.callable_type().function_spans(db) {
                    diag.annotate(
                        Annotation::secondary(definition_spans.signature)
                            .message("method defined here"),
                    );
                }
            }
            Self::Call(CallDunderError::MethodNotAvailable) => {
                diag.info("`__await__` is missing");
                if let Some(type_definition) = context_expression_type.definition(db, env)
                    && let Some(definition_range) = type_definition.focus_range(db)
                {
                    diag.annotate(
                        Annotation::secondary(definition_range.into()).message("type defined here"),
                    );
                }
            }
            Self::InvalidReturnType(return_type, bindings) => {
                diag.info(format_args!(
                    "`__await__` returns `{return_type}`, which is not a valid iterator",
                    return_type = return_type.display(db, env)
                ));
                if let Some(definition_spans) = bindings.callable_type().function_spans(db) {
                    diag.annotate(
                        Annotation::secondary(definition_spans.signature)
                            .message("method defined here"),
                    );
                }
            }
        }
    }
}

#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct ModuleLiteralType<'db> {
    /// The imported module.
    #[returns(copy)]
    pub module: Module<'db>,

    /// The file in which this module was imported.
    ///
    /// If the module is a module that could have submodules (a package),
    /// we need this in order to know which submodules should be attached to it as attributes
    /// (because the submodules were also imported in this file). For a package, this should
    /// therefore always be `Some()`. If the module is not a package, however, this should
    /// always be `None`: this helps reduce memory usage (the information is redundant for
    /// single-file modules), and ensures that two module-literal types that both refer to
    /// the same underlying single-file module are understood by ty as being equivalent types
    /// in all situations.
    #[returns(copy)]
    _importing_file: Option<ProgramFile<'db>>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for ModuleLiteralType<'_> {}

impl<'db> ModuleLiteralType<'db> {
    fn importing_file(self, db: &'db dyn Db) -> Option<ProgramFile<'db>> {
        debug_assert_eq!(
            self._importing_file(db).is_some(),
            self.module(db).kind(db).is_package()
        );
        self._importing_file(db)
    }

    /// Get the submodule attributes we believe to be defined on this module.
    ///
    /// Note that `ModuleLiteralType` is per-importing-file, so this analysis
    /// includes "imports the importing file has performed".
    ///
    ///
    /// # Danger! Powerful Hammer!
    ///
    /// These results immediately make the attribute always defined in the importing file,
    /// shadowing any other attribute in the module with the same name, even if the
    /// non-submodule-attribute is in fact always the one defined in practice.
    ///
    /// Intuitively this means `available_submodule_attributes` "win all tie-breaks",
    /// with the idea that if we're ever confused about complicated code then usually
    /// the import is the thing people want in scope.
    ///
    /// However this "always defined, always shadows" rule if applied too aggressively
    /// creates VERY confusing conclusions that break perfectly reasonable code.
    ///
    /// For instance, consider a package which has a `myfunc` submodule which defines a
    /// `myfunc` function (a common idiom). If the package "re-exports" this function
    /// (`from .myfunc import myfunc`), then at runtime in python
    /// `from mypackage import myfunc` should import the function and not the submodule.
    ///
    /// However, if we were to consider `from mypackage import myfunc` as introducing
    /// the attribute `mypackage.myfunc` in `available_submodule_attributes`, we would
    /// fail to ever resolve the function. This is because `available_submodule_attributes`
    /// is *so early* and *so powerful* in our analysis that **this conclusion would be
    /// used when actually resolving `from mypackage import myfunc`**!
    ///
    /// This currently cannot be fixed by considering the actual symbols defined in `mypackage`,
    /// because `available_submodule_attributes` is an *input* to that analysis.
    ///
    /// We should therefore avoid marking something as an `available_submodule_attribute`
    /// when the import could be importing a non-submodule (a function, class, or value).
    ///
    ///
    /// # Rules
    ///
    /// Because of the excessive power and danger of this method, we currently have only one rule:
    ///
    /// * If the importing file includes `import x.y` then `x.y` is defined in the importing file.
    ///   This is an easy rule to justify because `import` can only ever import a module, and the
    ///   only reason to do it is to explicitly introduce those submodules and attributes, so it
    ///   *should* shadow any non-submodule of the same name.
    ///
    /// `from x.y import z` instances are currently ignored because the `x.y` part may not be a
    /// side-effect the user actually cares about, and the `z` component may not be a submodule.
    ///
    /// We instead prefer handling most other import effects as definitions in the scope of
    /// the current file (i.e. `ty_python_core::definition::ImportFromDefinitionNodeRef`).
    fn available_submodule_attributes(&self, db: &'db dyn Db) -> impl Iterator<Item = Name> {
        self.importing_file(db)
            .into_iter()
            .flat_map(|file| semantic_index(db, file).imported_modules())
            .filter_map(|submodule_name| submodule_name.relative_to(self.module(db).name(db)))
            .filter_map(|relative_submodule| relative_submodule.components().next().map(Name::from))
    }

    fn static_member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> MemberLookupResult<'db> {
        self.member_lookup(db).static_member(db, env, name)
    }

    fn member_lookup(self, db: &'db dyn Db) -> ModuleMemberLookup<'db> {
        ModuleMemberLookup {
            module: self.module(db),
            importing_file: self.importing_file(db),
        }
    }
}

/// The context for looking up a member without interning a module literal.
///
/// `importing_file` is only needed when an explicit submodule import can
/// shadow a package attribute.
#[derive(Clone, Copy)]
struct ModuleMemberLookup<'db> {
    module: Module<'db>,
    importing_file: Option<ProgramFile<'db>>,
}

impl<'db> ModuleMemberLookup<'db> {
    fn resolve_submodule(self, db: &'db dyn Db, name: &str) -> Option<Type<'db>> {
        let importing_file = self.importing_file?;
        let relative_submodule_name = ModuleName::from_components([name])?;
        let absolute_submodule_name = self.module.name(db).join(&relative_submodule_name);
        if !semantic_index(db, importing_file)
            .imported_modules()
            .contains(&absolute_submodule_name)
        {
            return None;
        }
        let submodule = resolve_module(
            db,
            importing_file.as_importing_file(db),
            &absolute_submodule_name,
        )?;
        Some(Type::module_literal(db, importing_file, submodule))
    }

    /// Resolves a missing member through the module's `__getattr__` function.
    ///
    /// Invalid calls retain their declared return type for recovery while deferring the diagnostic
    /// until the caller determines whether the fallback actually takes precedence.
    ///
    /// ```python
    /// # example.py
    /// def __getattr__() -> str: ...
    ///
    /// # Another module:
    /// import example
    /// example.missing  # Invalid call; the recovery type is str.
    /// ```
    fn try_module_getattr(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> MemberLookupResult<'db> {
        if let Some(file) = self
            .module
            .file(db)
            .map(|file| ProgramFile::new(db, file, env.program(db)))
            && let Place::Defined(place) =
                imported_symbol(db, env, ModuleGlobals::File(file), "__getattr__", None).place
        {
            let name_type = Type::string_literal(db, name);
            let (return_type, error) =
                match place
                    .ty
                    .try_call(db, env, &CallArguments::positional([name_type]))
                {
                    Ok(outcome) => (outcome.return_type(db, env), None),
                    Err(CallError(_, bindings)) => (
                        bindings.return_type(db, env),
                        Some(MemberLookupErrorKind::ModuleGetAttr {
                            callable: place.ty,
                            name: name_type,
                        }),
                    ),
                };

            return member_lookup_result(
                db,
                PlaceAndQualifiers {
                    place: Place::Defined(DefinedPlace {
                        ty: return_type,
                        provenance: Provenance::Unknown,
                        ..place
                    }),
                    qualifiers: TypeQualifiers::FROM_MODULE_GETATTR,
                },
                error,
                None,
            );
        }

        Place::Undefined.into()
    }

    /// Looks up a module member while preserving failed module-level `__getattr__` calls.
    ///
    /// The failed call and its recovery type are retained so direct attribute access and `from`
    /// imports can report the error after resolving lookup precedence.
    fn static_member(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> MemberLookupResult<'db> {
        let module = self.module;
        // `__dict__` is a very special member that is never overridden by module globals;
        // we should always look it up directly as an attribute on `types.ModuleType`,
        // never in the global scope of the module.
        if name == "__dict__" {
            return KnownClass::ModuleType
                .to_instance(db, env)
                .member(db, env, "__dict__")
                .into();
        }

        // If the file that originally imported the module has also imported a submodule
        // named `name`, then the result is (usually) that submodule, even if the module
        // also defines a (non-module) symbol with that name.
        //
        // Note that technically, either the submodule or the non-module symbol could take
        // priority, depending on the ordering of when the submodule is loaded relative to
        // the parent module's `__init__.py` file being evaluated. That said, we have
        // chosen to always have the submodule take priority. (This matches pyright's
        // current behavior, but is the opposite of mypy's current behavior.)
        if let Some(submodule) = self.resolve_submodule(db, name) {
            return Place::bound(submodule).into();
        }

        let place_and_qualifiers =
            imported_symbol(db, env, ModuleGlobals::of(db, env, module), name, None);

        // If the normal lookup failed, try to call the module's `__getattr__` function
        if place_and_qualifiers.place.is_undefined() {
            return self.try_module_getattr(db, env, name);
        }

        // typeshed re-exports some special forms across modules (e.g. `collections.abc.Callable`
        // is `from typing import Callable as Callable`). The resolved type still carries the
        // definition-site variant (`SpecialFormType::TypingCallable`), so we recover the
        // import-path identity here while it's still observable.
        if let Place::Defined(defined) = place_and_qualifiers.place
            && let Type::SpecialForm(special) = defined.ty
            && let Some(import_module) = module.known(db)
        {
            let rewrapped = special.rewrap_for_import_module(name, import_module);
            if rewrapped != special {
                return PlaceAndQualifiers {
                    place: Place::Defined(DefinedPlace {
                        ty: Type::SpecialForm(rewrapped),
                        ..defined
                    }),
                    qualifiers: place_and_qualifiers.qualifiers,
                }
                .into();
            }
        }

        place_and_qualifiers.into()
    }
}

/// Either the explicit `metaclass=` keyword of the class, or the inferred metaclass of one of its base classes.
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct MetaclassCandidate<'db> {
    metaclass: ClassType<'db>,
    /// The base that supplied this candidate, including the `Protocol` pseudo-base,
    /// or `None` for the class's own metaclass.
    base: Option<ClassBase<'db>>,
}

/// Information about a `@dataclass_transform`-decorated metaclass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct MetaclassTransformInfo<'db> {
    params: DataclassTransformerParams<'db>,

    /// Whether the metaclass providing these parameters was declared on the class itself
    /// (via an explicit `metaclass=` keyword) rather than inherited from a base class.
    from_explicit_metaclass: bool,
}

#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct TypeIsType<'db> {
    #[returns(copy)]
    type_argument: Type<'db>,

    #[returns(copy)]
    materialization_kind: Option<MaterializationKind>,

    /// The ID of the scope to which the place belongs
    /// and the ID of the place itself within that scope.
    #[returns(copy)]
    place_info: Option<(ScopeId<'db>, ScopedPlaceId)>,
}

fn walk_typeis_type<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    typeis_type: TypeIsType<'db>,
    visitor: &V,
) {
    visitor.visit_type(db, typeis_type.type_argument(db));
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for TypeIsType<'_> {}

impl<'db> TypeIsType<'db> {
    fn place_name(self, db: &'db dyn Db) -> Option<String> {
        let (scope, place) = self.place_info(db)?;
        let table = place_table(db, scope);

        Some(format!("{}", table.place(place)))
    }

    /// Construct an unbound `TypeIs` return type from the user-written type expression.
    ///
    /// ```python
    /// from typing import TypeIs
    ///
    /// def is_tuple(value: object) -> TypeIs[tuple[int, ...]]:
    ///     return isinstance(value, tuple)
    /// ```
    fn from_type_expression(db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
        Type::TypeIs(Self::new(db, ty, None, None))
    }

    fn return_type(self, db: &'db dyn Db) -> Type<'db> {
        self.type_argument(db)
    }

    #[must_use]
    fn bind(self, db: &'db dyn Db, scope: ScopeId<'db>, place: ScopedPlaceId) -> Type<'db> {
        Type::TypeIs(Self::new(
            db,
            self.type_argument(db),
            self.materialization_kind(db),
            Some((scope, place)),
        ))
    }

    #[must_use]
    fn with_type(self, db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
        Type::TypeIs(Self::new(
            db,
            ty,
            self.materialization_kind(db),
            self.place_info(db),
        ))
    }

    fn apply_type_mapping_impl(
        self,
        db: &'db dyn Db,
        type_mapping: &TypeMapping<'_, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Type<'db> {
        let env = visitor.env;
        let argument = self.type_argument(db);
        let mut materialization = self.materialization_kind(db);
        let argument = match type_mapping {
            TypeMapping::Materialize(kind) => {
                // The top and bottom materializations are already fully static types, so
                // materializing them further does nothing.
                if materialization.is_some() {
                    return Type::TypeIs(self);
                }

                // `TypeIs` with a static argument is equivalent to its top and bottom materializations.
                let top = argument.materialize(db, env, MaterializationKind::Top, visitor);
                if visitor.is_equivalent_to_materialization(db, argument, top) {
                    return Type::TypeIs(self);
                }

                materialization = Some(*kind);
                argument
            }
            TypeMapping::ApplySpecializationWithMaterialization {
                specialization,
                materialization_kind,
            } => {
                let specialized = argument.apply_type_mapping_impl(
                    db,
                    env,
                    &TypeMapping::ApplySpecialization(*specialization),
                    tcx,
                    visitor,
                );

                // Avoid materializing unrelated gradual types already present in the argument.
                if materialization.is_none() {
                    let materialized =
                        argument.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor);
                    if specialized != materialized {
                        materialization = Some(*materialization_kind);
                    }
                }

                specialized
            }
            _ => argument.apply_type_mapping_impl(db, env, type_mapping, tcx, visitor),
        };

        Type::TypeIs(Self::new(
            db,
            argument,
            materialization,
            self.place_info(db),
        ))
    }

    fn is_bound(self, db: &'db dyn Db) -> bool {
        self.place_info(db).is_some()
    }
}

impl<'db> VarianceInferable<'db> for TypeIsType<'db> {
    // See the [typing spec] on why `TypeIs` is invariant in its type.
    // [typing spec]: https://typing.python.org/en/latest/spec/narrowing.html#typeis
    fn build_variance_term(self, context: &VarianceContext<'_, 'db>) -> VarianceTerm<'db> {
        self.type_argument(context.db)
            .with_polarity(TypeVarVariance::Invariant)
            .build_variance_term(context)
    }
}

#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct TypeGuardType<'db> {
    #[returns(copy)]
    return_type: Type<'db>,
    /// The ID of the scope to which the place belongs
    /// and the ID of the place itself within that scope.
    #[returns(copy)]
    place_info: Option<(ScopeId<'db>, ScopedPlaceId)>,
}

fn walk_typeguard_type<'db, V: visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    typeguard_type: TypeGuardType<'db>,
    visitor: &V,
) {
    visitor.visit_type(db, typeguard_type.return_type(db));
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for TypeGuardType<'_> {}

impl<'db> TypeGuardType<'db> {
    fn place_name(self, db: &'db dyn Db) -> Option<String> {
        let (scope, place) = self.place_info(db)?;
        let table = place_table(db, scope);

        Some(format!("{}", table.place(place)))
    }

    fn unbound(db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
        Type::TypeGuard(Self::new(db, ty, None))
    }

    fn bound(
        db: &'db dyn Db,
        return_type: Type<'db>,
        scope: ScopeId<'db>,
        place: ScopedPlaceId,
    ) -> Type<'db> {
        Type::TypeGuard(Self::new(db, return_type, Some((scope, place))))
    }

    #[must_use]
    fn bind(self, db: &'db dyn Db, scope: ScopeId<'db>, place: ScopedPlaceId) -> Type<'db> {
        Self::bound(db, self.return_type(db), scope, place)
    }

    #[must_use]
    fn with_type(self, db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
        Type::TypeGuard(Self::new(db, ty, self.place_info(db)))
    }

    fn is_bound(self, db: &'db dyn Db) -> bool {
        self.place_info(db).is_some()
    }
}

impl<'db> VarianceInferable<'db> for TypeGuardType<'db> {
    // `TypeGuard` is covariant in its type parameter. See the `TypeGuard`
    // section of mdtest/generics/pep695/variance.md for details.
    fn build_variance_term(self, context: &VarianceContext<'_, 'db>) -> VarianceTerm<'db> {
        self.return_type(context.db).build_variance_term(context)
    }
}

/// Common trait for `TypeIs` and `TypeGuard` types that share similar structure
/// but have different semantic behaviors.
pub(crate) trait TypeGuardLike<'db>: Copy {
    /// The name of this type guard form (for error messages and display)
    const FORM_NAME: &'static str;

    /// Get the annotation argument stored in the type guard form.
    fn type_argument(self, db: &'db dyn Db) -> Type<'db>;

    /// Get the human-readable place name if bound
    fn place_name(self, db: &'db dyn Db) -> Option<String>;

    /// Create a new instance with a different type argument, wrapped in Type.
    fn with_type(self, db: &'db dyn Db, ty: Type<'db>) -> Type<'db>;

    /// The `SpecialFormType` for display purposes
    fn special_form() -> SpecialFormType;
}

impl<'db> TypeGuardLike<'db> for TypeIsType<'db> {
    const FORM_NAME: &'static str = "TypeIs";

    fn type_argument(self, db: &'db dyn Db) -> Type<'db> {
        TypeIsType::type_argument(self, db)
    }

    fn place_name(self, db: &'db dyn Db) -> Option<String> {
        TypeIsType::place_name(self, db)
    }

    fn with_type(self, db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
        TypeIsType::with_type(self, db, ty)
    }

    fn special_form() -> SpecialFormType {
        SpecialFormType::TypeIs
    }
}

impl<'db> TypeGuardLike<'db> for TypeGuardType<'db> {
    const FORM_NAME: &'static str = "TypeGuard";

    fn type_argument(self, db: &'db dyn Db) -> Type<'db> {
        TypeGuardType::return_type(self, db)
    }

    fn place_name(self, db: &'db dyn Db) -> Option<String> {
        TypeGuardType::place_name(self, db)
    }

    fn with_type(self, db: &'db dyn Db, ty: Type<'db>) -> Type<'db> {
        TypeGuardType::with_type(self, db, ty)
    }

    fn special_form() -> SpecialFormType {
        SpecialFormType::TypeGuard
    }
}

/// Walk the MRO of this class and return the last class just before the specified known base.
/// This determines the owner and upper bound of `Self` on synthesized fallback methods.
///
/// Preserve the class's specialization so that a method on `Child[int]` has a bound such as
/// `Base[int]`, rather than retaining the type variable in `Base[T@Child]`.
pub(super) fn determine_self_class<'db>(
    db: &'db dyn Db,
    class: ClassType<'db>,
    is_known_base: impl Fn(ClassBase<'db>) -> bool,
) -> ClassType<'db> {
    class
        .iter_mro(db)
        .take_while(|base| !is_known_base(*base))
        .filter_map(ClassBase::into_class)
        .last()
        .unwrap_or(class)
}

// Make sure that the `Type` enum does not grow unexpectedly.
#[cfg(not(debug_assertions))]
#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(Type, [u8; 16]);

// Make sure that `LiteralValueTypeInner` stays at 12 bytes.
// The `LiteralFlags` byte must fit in the discriminant's padding.
#[cfg(not(debug_assertions))]
#[cfg(target_pointer_width = "64")]
static_assertions::assert_eq_size!(literal::LiteralValueType, [u8; 12]);

/// whether an MRO passes through a gradual base — see [`Type::has_gradual_member`]
fn inherits_gradually<'db>(mut mro: impl Iterator<Item = ClassBase<'db>>) -> bool {
    mro.any(|base| {
        matches!(
            base,
            ClassBase::Any | ClassBase::Dynamic(_) | ClassBase::Divergent(_)
        )
    })
}
