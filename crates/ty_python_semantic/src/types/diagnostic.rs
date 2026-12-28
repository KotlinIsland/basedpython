// The doc-comments for structs in this file are user-facing rule documentation,
// not intended for rustdoc to render.
#![expect(clippy::doc_link_with_quotes, clippy::doc_overindented_list_items)]

use super::call::CallErrorKind;
use super::context::InferContext;
use super::mro::DuplicateBaseError;
use super::subscript::SubscriptedType;
use super::{
    CallArguments, CallDunderError, ClassBase, ClassLiteral, GenericAlias, KnownClass,
    ModuleLiteralType, StaticClassLiteral, add_inferred_python_version_hint_to_diagnostic,
};
use crate::dependency::is_direct_dependency;
use crate::diagnostic::{did_you_mean, format_enumeration};
use crate::importer::{ImportAction, ImportRequest, MembersInScope};
use crate::lint::{Level, LintId, LintMetadata, LintRegistryBuilder, LintStatus, TyCompat};
use crate::place::{DefinedPlace, ModuleGlobals, Place, imported_symbol, place_from_bindings};
use crate::suppression::FileSuppressionId;
use crate::types::UntestableOperand;
use crate::types::abstract_methods::AbstractMethods;
use crate::types::call::bind::CallableDescription;
use crate::types::call::{Bindings, CallDiagnosticOverride, CallError};
use crate::types::class::{
    CodeGeneratorKind, DisjointBase, DisjointBaseKind, ExpandedClassBaseEntry, MethodDecorator,
};
use crate::types::context_sensitive;
use crate::types::function::{FunctionDecorators, FunctionType, KnownFunction, OverloadLiteral};
use crate::types::infer::UnsupportedComparisonError;
use crate::types::overrides::{MethodKind, MethodOverrideViolation};
use crate::types::protocol_class::ProtocolMember;
use crate::types::reified_infer::{ErasedTargetReason, ReifiedInferenceError};
use crate::types::repeated_underscore::{RepeatedUnderscoreRead, UnderscoreRefusal};
use crate::types::runtime_reads::{ReifiedGeneric, RuntimeReadCheck};
use crate::types::special_form::TypeQualifier;
use crate::types::string_annotation::{
    ESCAPE_CHARACTER_IN_FORWARD_ANNOTATION, IMPLICIT_STRING_CONCATENATION_IN_ANNOTATION,
    INVALID_SYNTAX_IN_FORWARD_ANNOTATION, RAW_STRING_TYPE_ANNOTATION,
};
use crate::types::template::WrittenType;
use crate::types::tuple::TupleSpec;
use crate::types::typevar::TypeVarInstance;
use crate::types::unpacker::{starred_assignment_values, unpacked_assignment_value};
use crate::types::{
    BoundTypeVarInstance, ClassType, DynamicType, ErrorContextTree, LintDiagnosticGuard,
    SpecialFormType, SubclassOfInner, Type, TypeContext, TypeVarVariance, binding_type,
    protocol_class::ProtocolClass,
};
use crate::types::{
    KnownInstanceType, LiteralValueTypeKind, MemberLookupPolicy, TypeVarKind, TypedDictType,
    UnionType,
};
use crate::{
    Db, DisplaySettings, FxIndexMap, ProgramEnvironment, SemanticModel, declare_lint, stylist,
};
use itertools::Itertools;
use ruff_db::source::source_text;
use ruff_db::{
    diagnostic::{Annotation, Diagnostic, LintName, Span, SubDiagnostic, SubDiagnosticSeverity},
    files::File,
    parsed::parsed_module,
};
use ruff_diagnostics::{Applicability, Edit, Fix, IsolationLevel};
use ruff_python_ast::helpers::MemberVisibility;
use ruff_python_ast::name::Name;
use ruff_python_ast::token::parentheses_iterator;
use ruff_python_ast::{
    self as ast, AnyNodeRef, HasNodeIndex, NodeIndex, PythonVersion, StringFlags,
};
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};
use std::borrow::Cow;
use std::fmt::{self, Formatter};
use ty_module_resolver::{
    KnownModule, Module, ModuleName, SearchPath, file_to_module, resolve_real_shadowable_module,
};
use ty_python_core::definition::{Definition, DefinitionKind, ParameterDefinitionNodeKind};
use ty_python_core::place::{PlaceTable, ScopedPlaceId};
use ty_python_core::predicate::CaseNamePredicateKind;
use ty_python_core::scope::FileScopeId;
use ty_python_core::symbol::ScopedSymbolId;
use ty_python_core::{ProgramFile, global_scope, place_table, use_def_map};

pub(super) mod branch_insertion;

const RUNTIME_CHECKABLE_DOCS_URL: &str =
    "https://docs.python.org/3/library/typing.html#typing.runtime_checkable";

/// Registers all known type check lints.
pub(crate) fn register_lints(registry: &mut LintRegistryBuilder) {
    registry.register_lint(&AMBIGUOUS_PROTOCOL_MEMBER);
    registry.register_lint(&CALL_TO_FUNCTION_WITH_UNKNOWN_SIGNATURE);
    registry.register_alias(
        LintName::of("call-top-callable"),
        &CALL_TO_FUNCTION_WITH_UNKNOWN_SIGNATURE,
    );
    registry.register_lint(&POSSIBLY_MISSING_IMPLICIT_CALL);
    registry.register_lint(&INVALID_DATACLASS_OVERRIDE);
    registry.register_lint(&INVALID_DATACLASS);
    registry.register_lint(&INVALID_DATACLASS_POST_INIT);
    registry.register_lint(&CONFLICTING_DECLARATIONS);
    registry.register_lint(&CONFLICTING_METACLASS);
    registry.register_lint(&CYCLIC_CLASS_DEFINITION);
    registry.register_lint(&CYCLIC_TYPE_ALIAS_DEFINITION);
    registry.register_lint(&DEPRECATED);
    registry.register_lint(&DIVISION_BY_ZERO);
    registry.register_lint(&DYNAMIC_FUNCTION_DECORATOR_RETURN);
    registry.register_lint(&DUPLICATE_BASE);
    registry.register_lint(&DUPLICATE_KW_ONLY);
    registry.register_lint(&NON_EXHAUSTIVE_MATCH);
    registry.register_lint(&INVALID_DATACLASS_FIELD_ORDER);
    registry.register_alias(
        LintName::of("dataclass-field-order"),
        &INVALID_DATACLASS_FIELD_ORDER,
    );
    registry.register_lint(&INVALID_IMPLICIT_RETURN_IN_FUNCTION_WITH_STUB_BODY);
    registry.register_alias(
        LintName::of("empty-body"),
        &INVALID_IMPLICIT_RETURN_IN_FUNCTION_WITH_STUB_BODY,
    );
    registry.register_lint(&EXPERIMENTAL_SYNTAX);
    registry.register_lint(&INSTANCE_LAYOUT_CONFLICT);
    registry.register_lint(&INCONSISTENT_MRO);
    registry.register_lint(&INDEX_OUT_OF_BOUNDS);
    registry.register_lint(&INVALID_TYPED_DICT_KEY);
    registry.register_lint(&NON_LITERAL_TYPED_DICT_KEY);
    registry.register_lint(&UNKNOWN_TYPED_DICT_CONSTRUCTOR_KEY);
    registry.register_alias(LintName::of("invalid-key"), &INVALID_TYPED_DICT_KEY);
    registry.register_lint(&ISINSTANCE_AGAINST_PROTOCOL);
    registry.register_lint(&ISINSTANCE_AGAINST_TYPED_DICT);
    registry.register_lint(&INVALID_ARGUMENT_TYPE);
    registry.register_lint(&INVALID_GENERATOR_RETURN_TYPE);
    registry.register_lint(&INVALID_EXPLICIT_RETURN);
    registry.register_alias(
        LintName::of("invalid-return-type"),
        &INVALID_EXPLICIT_RETURN,
    );
    registry.register_lint(&INVALID_IMPLICIT_RETURN);
    registry.register_lint(&UNSOUND_RETURN);
    registry.register_alias(LintName::of("unsound-return-statement"), &UNSOUND_RETURN);
    registry.register_lint(&INVALID_YIELD);
    registry.register_lint(&UNSOUND_YIELD);
    registry.register_lint(&INVALID_ASSIGNMENT);
    registry.register_lint(&REFUTABLE_DESTRUCTURING);
    registry.register_lint(&IMPLICIT_DECLARATION);
    registry.register_lint(&REFUTABLE_UNPACKING);
    registry.register_lint(&ITERATION_OVER_CHARACTER);
    registry.register_lint(&UNSOUND_ASSIGNMENT);
    registry.register_lint(&INVALID_AWAIT);
    registry.register_lint(&INVALID_BASE);
    registry.register_lint(&INVALID_CONTEXT_MANAGER);
    registry.register_lint(&INVALID_DECLARATION);
    registry.register_lint(&INVALID_DECORATOR_DEF);
    registry.register_lint(&INVALID_REPEATED_UNDERSCORE);
    registry.register_lint(&INVALID_EXCEPTION_CAUGHT);
    registry.register_lint(&INVALID_ENUM_MEMBER_ANNOTATION);
    registry.register_lint(&INVALID_GENERIC_ENUM);
    registry.register_lint(&INVALID_GENERIC_CLASS);
    registry.register_lint(&INVALID_INIT_TYPE_VARIABLE);
    registry.register_lint(&INVALID_MODULE_GETATTR_CALL);
    registry.register_lint(&INVALID_LEGACY_TYPE_VARIABLE);
    registry.register_lint(&INVALID_PARAMSPEC);
    registry.register_lint(&INVALID_TYPE_ALIAS_TYPE);
    registry.register_lint(&INVALID_NEWTYPE);
    registry.register_lint(&MISMATCHED_TYPE_NAME);
    registry.register_lint(&MISMATCHED_ENUM_NAME);
    registry.register_lint(&MISMATCHED_NAMEDTUPLE_NAME);
    registry.register_lint(&MISMATCHED_NEWTYPE_NAME);
    registry.register_lint(&MISMATCHED_PARAMSPEC_NAME);
    registry.register_lint(&MISMATCHED_TYPE_ALIAS_NAME);
    registry.register_lint(&MISMATCHED_TYPEDDICT_NAME);
    registry.register_lint(&MISMATCHED_TYPEVAR_NAME);
    registry.register_lint(&MISMATCHED_TYPEVARTUPLE_NAME);
    registry.register_lint(&MISMATCHED_SENTINEL_NAME);
    registry.register_lint(&INVALID_METACLASS);
    registry.register_lint(&INVALID_OVERLOAD);
    registry.register_lint(&SINGLE_OVERLOAD);
    registry.register_lint(&INCONSISTENT_OVERLOAD_DECORATOR);
    registry.register_lint(&MISPLACED_OVERLOAD_DECORATOR);
    registry.register_lint(&MISSING_OVERLOAD_IMPLEMENTATION);
    registry.register_lint(&INCONSISTENT_OVERLOAD_IMPLEMENTATION);
    registry.register_lint(&USELESS_OVERLOAD_BODY);
    registry.register_lint(&INVALID_PARAMETER_DEFAULT);
    registry.register_lint(&INVALID_PROTOCOL);
    registry.register_lint(&INVALID_NAMED_TUPLE);
    registry.register_lint(&INVALID_NAMED_TUPLE_OVERRIDE);
    registry.register_lint(&INVALID_RAISE);
    registry.register_lint(&INVALID_STATIC_RESOURCE);
    registry.register_lint(&INVALID_SUPER_ARGUMENT);
    registry.register_lint(&INVALID_TYPE_ARGUMENTS);
    registry.register_lint(&INVALID_TYPE_CHECKING_CONSTANT);
    registry.register_lint(&INVALID_TYPE_FORM);
    registry.register_lint(&INVALID_MATCH_PATTERN);
    registry.register_lint(&INVALID_TYPE_GUARD_DEFINITION);
    registry.register_lint(&INVALID_TYPE_GUARD_CALL);
    registry.register_lint(&DISJOINT_TYPE_IS_NARROWING);
    registry.register_lint(&SUSPICIOUS_TYPE_IS_NARROWING);
    registry.register_lint(&INVALID_TYPE_VARIABLE_CONSTRAINTS);
    registry.register_lint(&INVALID_TYPE_VARIABLE_BOUND);
    registry.register_lint(&INVALID_TYPE_VARIABLE_DEFAULT);
    registry.register_lint(&UNBOUND_TYPE_VARIABLE);
    registry.register_lint(&MISSING_ARGUMENT);
    registry.register_lint(&MISSING_DIRECT_DEPENDENCY);
    registry.register_lint(&MISSING_FUNCTION_BODY);
    registry.register_lint(&MISSING_TYPE_ARGUMENT);
    registry.register_lint(&NO_MATCHING_OVERLOAD);
    registry.register_lint(&NON_CALLABLE_INIT_SUBCLASS);
    registry.register_lint(&NOT_CALLABLE);
    registry.register_alias(LintName::of("call-non-callable"), &NOT_CALLABLE);
    registry.register_lint(&NOT_SUBSCRIPTABLE);
    registry.register_lint(&NOT_ITERABLE);
    registry.register_lint(&UNSUPPORTED_BOOL_CONVERSION);
    registry.register_lint(&PARAMETER_ALREADY_ASSIGNED);
    registry.register_lint(&POSSIBLY_MISSING_ATTRIBUTE);
    registry.register_lint(&POSSIBLY_MISSING_SUBMODULE);
    registry.register_lint(&POSSIBLY_MISSING_IMPORT);
    registry.register_lint(&POSSIBLY_UNRESOLVED_REFERENCE);
    registry.register_lint(&SHADOWED_TYPE_VARIABLE);
    registry.register_lint(&SUBCLASS_OF_FINAL_CLASS);
    registry.register_lint(&SUBCLASS_OF_SEALED_CLASS);
    registry.register_lint(&INCOMPATIBLE_CONSTRUCTOR_OVERRIDE);
    registry.register_lint(&INVALID_REQUIRED_INIT);
    registry.register_lint(&PRIVATE_CONSTRUCTOR);
    registry.register_lint(&INEFFECTIVE_PRIVATE);
    registry.register_lint(&RUNTIME_CHECKABLE);
    registry.register_lint(&PRIVATE_IMPORT);
    registry.register_lint(&INACCESSIBLE_MEMBER);
    registry.register_lint(&INVALID_OVERRIDE_VISIBILITY);
    registry.register_lint(&INVALID_VISIBILITY);
    registry.register_lint(&PRIVATE_EXPORT);
    registry.register_lint(&USED_UNDERSCORE_NAME);
    registry.register_lint(&INVALID_EXTENSION);
    registry.register_lint(&AMBIGUOUS_EXTENSION_MEMBER);
    registry.register_lint(&INVALID_CONFORMANCE);
    registry.register_lint(&INVALID_MODULE_API);
    registry.register_lint(&UNMET_MODULE_API);
    registry.register_lint(&INVALID_BUILD_STAMPS);
    registry.register_lint(&INVALID_CONVERSION);
    registry.register_lint(&AMBIGUOUS_CONVERSION);
    registry.register_lint(&MISSING_FRAMEWORK_STUBS);
    registry.register_lint(&NON_RETRYING_ASSERTION);
    registry.register_lint(&UNCALLED_ASSERTION);
    registry.register_lint(&INVALID_PLAYWRIGHT_SELECTOR);
    registry.register_lint(&PLAYWRIGHT_SYNC_API_IN_ASYNC);
    registry.register_lint(&CONFLICTING_PLAYWRIGHT_PLUGINS);
    registry.register_lint(&INVALID_FIELD_LOOKUP);
    registry.register_lint(&NEGATIVE_QUERYSET_INDEX);
    registry.register_lint(&SLICED_QUERYSET_CHANGE);
    registry.register_lint(&UNNAMED_AGGREGATE);
    registry.register_lint(&INVALID_MODEL_DEFINITION);
    registry.register_lint(&INVALID_SETTING_VALUE);
    registry.register_lint(&INVALID_SERIALIZER_FIELD);
    registry.register_lint(&INVALID_SIGNAL_RECEIVER);
    registry.register_lint(&SHARED_FIELD_DEFAULT);
    registry.register_lint(&INVALID_FIXTURE_TYPE);
    registry.register_lint(&INCONSISTENT_FIXTURE_TYPE);
    registry.register_lint(&UNVERIFIABLE_FIXTURE_TYPE);
    registry.register_lint(&UNTYPED_FIXTURE_REQUEST);
    registry.register_lint(&UNREADABLE_NAMING_PATTERN);
    registry.register_lint(&INVALID_REGEX);
    registry.register_lint(&UNKNOWN_FIXTURE);
    registry.register_lint(&INVALID_PARAMETRIZE);
    registry.register_lint(&MARKED_FIXTURE);
    registry.register_lint(&UNKNOWN_MARK);
    registry.register_lint(&FIXTURE_SCOPE_MISMATCH);
    registry.register_lint(&CYCLIC_FIXTURE_DEPENDENCY);
    registry.register_lint(&MISSING_REQUEST_PARAM);
    registry.register_lint(&DIRECT_FIXTURE_CALL);
    registry.register_lint(&UNANNOTATED_MODEL_FIELD);
    registry.register_lint(&ESCAPING_LOCAL);
    registry.register_lint(&UNDECLARED_RAISE);
    registry.register_lint(&NON_EXHAUSTIVE_STATEMENT_EXPRESSION);
    registry.register_lint(&OVERRIDE_RAISE);
    registry.register_lint(&UNHANDLED_EXCEPTION);
    registry.register_lint(&INVALID_RAISES_CLAUSE);
    registry.register_lint(&ONCE_NOT_CALLED);
    registry.register_lint(&ONCE_CALLED_TWICE);
    registry.register_lint(&TRAILING_LAMBDA_CONTROL_FLOW);
    registry.register_lint(&TRAILING_LAMBDA_PARAMETERS);
    registry.register_lint(&TRAILING_LAMBDA_RETURN_TYPE);
    registry.register_lint(&UNRESOLVED_NARROWING_GUARD);
    registry.register_lint(&NARROWING_GUARD_AS_VALUE);
    registry.register_lint(&UNESTABLISHED_ASSERTION_GUARD);
    registry.register_lint(&UNGUARDED_OPERAND);
    registry.register_lint(&MISSING_RUNTIME_MEMBER);
    registry.register_lint(&MISSING_STUB_MEMBER);
    registry.register_lint(&INCOMPATIBLE_STUB_SIGNATURE);
    registry.register_lint(&INCOMPATIBLE_STUB_ATTRIBUTE);
    registry.register_lint(&INCOMPATIBLE_STUB_BASES);
    registry.register_lint(&INVALID_OPERATOR_OVERRIDE);
    registry.register_lint(&INVALID_DESCRIPTOR_OVERRIDE);
    registry.register_lint(&ESCAPING_LOOP_VARIABLE);
    registry.register_lint(&MUTABLE_STATE_VALUE);
    registry.register_lint(&SILENT_MUTATION);
    registry.register_lint(&STATE_WRITE_IN_COMPOSITION);
    registry.register_lint(&CONDITIONAL_SLOT);
    registry.register_lint(&CONTENT_BLOCK_CONTROL_FLOW);
    registry.register_lint(&UNSTABLE_PARAMETER);
    registry.register_lint(&COMPOSABLE_OUTSIDE_COMPOSITION);
    registry.register_lint(&UNOBSERVABLE_DEPENDENCY);
    registry.register_lint(&ERASED_CAST_ARGUMENT);
    registry.register_lint(&UNSOUND_CAST);
    registry.register_lint(&NON_OVERLAPPING_CAST);
    registry.register_lint(&NON_OVERLAPPING_TYPE_TEST);
    registry.register_lint(&REDUNDANT_TYPE_TEST);
    registry.register_lint(&OPTIONAL_OBJECT_CONVERSION);
    registry.register_lint(&BOOL_AS_INT);
    registry.register_lint(&UNUSED_RETURN_VALUE);
    registry.register_lint(&REDUNDANT_FORCE_UNWRAP);
    registry.register_lint(&UNUSED_IMPORT);
    registry.register_lint(&MISSING_CONTEXT_ARGUMENT);
    registry.register_lint(&AMBIGUOUS_CONTEXT_ARGUMENT);
    registry.register_lint(&INVALID_CONTEXT_DECLARATION);
    registry.register_lint(&REIFIED_WITHOUT_RECEIVER);
    registry.register_lint(&MISSING_METHOD_RECEIVER);
    registry.register_lint(&UNSPECIALIZED_REIFIED_GENERIC);
    registry.register_lint(&REIFIED_CLASSMETHOD);
    registry.register_lint(&INVALID_REIFIED_TYPE_PARAM);
    registry.register_lint(&INVALID_VARIANCE_DECLARATION);
    registry.register_lint(&ERASED_TYPE_CHECK);
    registry.register_lint(&OVERRIDE_OF_FINAL_METHOD);
    registry.register_lint(&OVERRIDE_OF_FINAL_VARIABLE);
    registry.register_lint(&INEFFECTIVE_FINAL);
    registry.register_lint(&FINAL_ON_NON_METHOD);
    registry.register_lint(&FINAL_ON_VARIABLE);
    registry.register_lint(&FINAL_WITHOUT_VALUE);
    registry.register_lint(&ABSTRACT_AND_FINAL_METHOD);
    registry.register_lint(&ABSTRACT_METHOD_IN_FINAL_CLASS);
    registry.register_lint(&ABSTRACT_METHOD_CALL);
    registry.register_alias(LintName::of("call-abstract-method"), &ABSTRACT_METHOD_CALL);
    registry.register_lint(&ABSTRACT_CLASS_INSTANTIATION);
    registry.register_lint(&TYPE_ASSERTION_FAILURE);
    registry.register_lint(&ASSERT_TYPE_UNSPELLABLE_SUBTYPE);
    registry.register_lint(&TOO_MANY_POSITIONAL_ARGUMENTS);
    registry.register_lint(&UNAVAILABLE_IMPLICIT_SUPER_ARGUMENTS);
    registry.register_lint(&UNDEFINED_REVEAL);
    registry.register_lint(&UNKNOWN_ARGUMENT);
    registry.register_lint(&PYDANTIC_DISCARDED_EXTRA_ARGUMENT);
    registry.register_lint(&POSITIONAL_ONLY_PARAMETER_AS_KWARG);
    registry.register_lint(&UNDECLARED_DEPENDENCY);
    registry.register_lint(&MISPLACED_DEPENDENCY);
    registry.register_lint(&MISSING_ATTRIBUTE);
    registry.register_lint(&MISSING_UNION_ATTRIBUTE);
    registry.register_alias(LintName::of("unresolved-attribute"), &MISSING_ATTRIBUTE);
    registry.register_lint(&MISSING_SLOT);
    registry.register_lint(&IMPORT_NOT_FOUND);
    registry.register_alias(LintName::of("unresolved-import"), &IMPORT_NOT_FOUND);
    registry.register_lint(&MISSING_MODULE_MEMBER);
    registry.register_lint(&UNRESOLVED_REFERENCE);
    registry.register_lint(&UNSUPPORTED_BASE);
    registry.register_lint(&UNSUPPORTED_DYNAMIC_BASE);
    registry.register_lint(&UNSUPPORTED_OPERATOR);
    registry.register_lint(&UNUSABLE_RESOURCE_KEY);
    registry.register_lint(&UNUSED_COROUTINE);
    registry.register_alias(LintName::of("unused-awaitable"), &UNUSED_COROUTINE);
    registry.register_lint(&ZERO_STEPSIZE_IN_SLICE);
    registry.register_lint(&STATIC_ASSERT_ERROR);
    registry.register_lint(&INVALID_ATTRIBUTE_ACCESS);
    registry.register_lint(&DISJOINT_CAST);
    registry.register_lint(&REDUNDANT_CAST);
    registry.register_lint(&REDUNDANT_FINAL_CLASSVAR);
    registry.register_lint(&UNRESOLVED_GLOBAL);
    registry.register_lint(&MISSING_TYPED_DICT_KEY);
    registry.register_lint(&INVALID_TYPED_DICT_STATEMENT);
    registry.register_lint(&INVALID_TYPED_DICT_FIELD);
    registry.register_lint(&INVALID_TYPED_DICT_HEADER);
    registry.register_lint(&INCOMPATIBLE_ATTRIBUTE_OVERRIDE);
    registry.register_alias(
        LintName::of("invalid-attribute-override"),
        &INCOMPATIBLE_ATTRIBUTE_OVERRIDE,
    );
    registry.register_lint(&INCOMPATIBLE_PROPERTY_OVERRIDE);
    registry.register_alias(
        LintName::of("invalid-property-type-override"),
        &INCOMPATIBLE_PROPERTY_OVERRIDE,
    );
    registry.register_lint(&INCOMPATIBLE_MUTABLE_OVERRIDE);
    registry.register_alias(
        LintName::of("invalid-mutable-override"),
        &INCOMPATIBLE_MUTABLE_OVERRIDE,
    );
    registry.register_lint(&INCOMPATIBLE_METHOD_OVERRIDE);
    registry.register_alias(
        LintName::of("invalid-method-override"),
        &INCOMPATIBLE_METHOD_OVERRIDE,
    );
    registry.register_lint(&LOST_KEYWORD_FOR_REGULAR_PARAMETER);
    registry.register_lint(&INVALID_EXPLICIT_OVERRIDE);
    registry.register_lint(&MISSING_OVERRIDE_DECORATOR);
    registry.register_lint(&SUPER_CALL_IN_NAMED_TUPLE_METHOD);
    registry.register_lint(&SUBCLASS_OF_DATACLASS_WITH_ORDER);
    registry.register_lint(&INVALID_FROZEN_DATACLASS_SUBCLASS);
    registry.register_lint(&INVALID_TOTAL_ORDERING);
    registry.register_lint(&INVALID_LEGACY_POSITIONAL_PARAMETER);
    registry.register_lint(&OVERLAPPING_CONDITION);
    registry.register_lint(&REDUNDANT_CONDITION);
    registry.register_lint(&REDUNDANT_BOOLEAN_COMPARISON);
    registry.register_lint(&INVALID_FORMAT_SPEC);
    registry.register_lint(&IMPLICIT_OBJECT_REPR);
    registry.register_lint(&REDUNDANT_RETURN_ANNOTATION);
    registry.register_lint(&NON_TERMINATING_FUNCTION);
    registry.register_lint(&SHADOWED_RECEIVER_MEMBER);
    registry.register_lint(&SHADOWED_FIRST_PARTY_MODULE);
    registry.register_lint(&UNSHIPPABLE_FIRST_PARTY_MODULE);
    registry.register_lint(&TRUTHINESS_TEST_OF_NONE_UNION);
    registry.register_lint(&REDUNDANT_CONDITION_STRICT);
    registry.register_lint(&TRUTHINESS_TEST_OF_CALLABLE);
    registry.register_lint(&TRUTHINESS_TEST_OF_ITERABLE);

    // String annotations
    registry.register_lint(&ESCAPE_CHARACTER_IN_FORWARD_ANNOTATION);
    registry.register_lint(&IMPLICIT_STRING_CONCATENATION_IN_ANNOTATION);
    registry.register_alias(
        LintName::of("implicit-concatenated-string-type-annotation"),
        &IMPLICIT_STRING_CONCATENATION_IN_ANNOTATION,
    );
    registry.register_lint(&INVALID_SYNTAX_IN_FORWARD_ANNOTATION);
    registry.register_lint(&RAW_STRING_TYPE_ANNOTATION);
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/experimental-syntax.md")]
    pub(crate) static EXPERIMENTAL_SYNTAX = {
        summary: "detects experimental syntax",
        status: LintStatus::stable("0.0.50"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/not-callable.md")]
    pub(crate) static NOT_CALLABLE = {
        summary: "detects calls to non-callable objects",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/call-to-function-with-unknown-signature.md")]
    pub(crate) static CALL_TO_FUNCTION_WITH_UNKNOWN_SIGNATURE = {
        summary: "detects calls to the top callable type",
        status: LintStatus::stable("0.0.7"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/possibly-missing-implicit-call.md")]
    pub(crate) static POSSIBLY_MISSING_IMPLICIT_CALL = {
        summary: "detects implicit calls to possibly missing methods",
        status: LintStatus::stable("0.0.1-alpha.22"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/conflicting-declarations.md")]
    pub(crate) static CONFLICTING_DECLARATIONS = {
        summary: "detects conflicting declarations",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/conflicting-metaclass.md")]
    pub(crate) static CONFLICTING_METACLASS = {
        summary: "detects conflicting metaclasses",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/cyclic-class-definition.md")]
    pub(crate) static CYCLIC_CLASS_DEFINITION = {
        summary: "detects cyclic class definitions",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/cyclic-type-alias-definition.md")]
    pub(crate) static CYCLIC_TYPE_ALIAS_DEFINITION = {
        summary: "detects cyclic type alias definitions",
        status: LintStatus::stable("0.0.1-alpha.29"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/division-by-zero.md")]
    pub(crate) static DIVISION_BY_ZERO = {
        summary: "detects division by zero",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::Level(Level::Ignore),
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/deprecated.md")]
    pub(crate) static DEPRECATED = {
        summary: "detects uses of deprecated items",
        status: LintStatus::stable("0.0.1-alpha.16"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/duplicate-base.md")]
    pub(crate) static DUPLICATE_BASE = {
        summary: "detects class definitions with duplicate bases",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/duplicate-kw-only.md")]
    pub(crate) static DUPLICATE_KW_ONLY = {
        summary: "detects dataclass definitions with more than one usage of `KW_ONLY`",
        status: LintStatus::stable("0.0.1-alpha.12"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-dataclass-field-order.md")]
    pub(crate) static INVALID_DATACLASS_FIELD_ORDER = {
        summary: "detects dataclass definitions with required fields after fields with default values",
        status: LintStatus::stable("0.0.15"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-dataclass-override.md")]
    pub(crate) static INVALID_DATACLASS_OVERRIDE = {
        summary: "detects dataclasses with `frozen=True` that have a custom `__setattr__` or `__delattr__` implementation",
        status: LintStatus::stable("0.0.13"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-dataclass.md")]
    pub(crate) static INVALID_DATACLASS = {
        summary: "detects invalid `@dataclass` applications",
        status: LintStatus::stable("0.0.13"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-dataclass-post-init.md")]
    pub(crate) static INVALID_DATACLASS_POST_INIT = {
        summary: "detects incompatible dataclass `__post_init__` signatures",
        status: LintStatus::stable("0.0.105"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/instance-layout-conflict.md")]
    pub(crate) static INSTANCE_LAYOUT_CONFLICT = {
        summary: "detects class definitions that raise `TypeError` due to instance layout conflict",
        status: LintStatus::stable("0.0.1-alpha.12"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-protocol.md")]
    pub(crate) static INVALID_PROTOCOL = {
        summary: "detects invalid protocol class definitions",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

// Added in #17750.
declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/ambiguous-protocol-member.md")]
    pub(crate) static AMBIGUOUS_PROTOCOL_MEMBER = {
        summary: "detects protocol classes with ambiguous interfaces",
        status: LintStatus::stable("0.0.1-alpha.20"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-named-tuple.md")]
    pub(crate) static INVALID_NAMED_TUPLE = {
        summary: "detects invalid `NamedTuple` class definitions",
        status: LintStatus::stable("0.0.1-alpha.19"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-named-tuple-override.md")]
    pub(crate) static INVALID_NAMED_TUPLE_OVERRIDE = {
        summary: "detects subclass members that override inherited `NamedTuple` fields",
        status: LintStatus::stable("0.0.31"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/inconsistent-mro.md")]
    pub(crate) static INCONSISTENT_MRO = {
        summary: "detects class definitions with an inconsistent MRO",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/index-out-of-bounds.md")]
    pub(crate) static INDEX_OUT_OF_BOUNDS = {
        summary: "detects index out of bounds errors",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-typed-dict-key.md")]
    pub(crate) static INVALID_TYPED_DICT_KEY = {
        summary: "detects invalid keys when accessing TypedDict items",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/isinstance-against-protocol.md")]
    pub(crate) static ISINSTANCE_AGAINST_PROTOCOL = {
        summary: "reports invalid runtime checks against protocol classes",
        status: LintStatus::stable("0.0.14"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/isinstance-against-typed-dict.md")]
    pub(crate) static ISINSTANCE_AGAINST_TYPED_DICT = {
        summary: "reports runtime checks against `TypedDict` classes",
        status: LintStatus::stable("0.0.15"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-argument-type.md")]
    pub(crate) static INVALID_ARGUMENT_TYPE = {
        summary: "detects call arguments whose type is not assignable to the corresponding typed parameter",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-generator-return-type.md")]
    pub(crate) static INVALID_GENERATOR_RETURN_TYPE = {
        summary: "detects generator functions with incompatible return annotations",
        status: LintStatus::stable("0.0.102"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-explicit-return.md")]
    pub(crate) static INVALID_EXPLICIT_RETURN = {
        summary: "detects return statements whose value is incompatible with the expected return type",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-implicit-return.md")]
    pub(crate) static INVALID_IMPLICIT_RETURN = {
        summary: "detects nonempty functions that can implicitly return an incompatible `None`",
        status: LintStatus::stable("0.0.102"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/dynamic-function-decorator-return.md")]
    pub(crate) static DYNAMIC_FUNCTION_DECORATOR_RETURN = {
        summary: "detects decorators that replace a function with a dynamic type such as `Any`",
        status: LintStatus::stable("0.0.73"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unsound-return.md")]
    pub(crate) static UNSOUND_RETURN = {
        summary: "detects return statements that unsoundly return a type that is not a subtype of the function's annotated return type",
        status: LintStatus::stable("0.0.70"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-yield.md")]
    pub(crate) static INVALID_YIELD = {
        summary: "detects yield expressions where the \"yield\" or \"send\" type is incompatible with the annotated return type",
        status: LintStatus::stable("0.0.25"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unsound-yield.md")]
    pub(crate) static UNSOUND_YIELD = {
        summary: "detects yield expressions that unsoundly yield a type that is not a subtype of the generator's annotated yield type",
        status: LintStatus::stable("0.0.70"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-implicit-return-in-function-with-stub-body.md")]
    pub(crate) static INVALID_IMPLICIT_RETURN_IN_FUNCTION_WITH_STUB_BODY = {
        summary: "detects functions with stub-like bodies whose return type excludes `None`",
        status: LintStatus::stable("0.0.14"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-function-body.md")]
    pub(crate) static MISSING_FUNCTION_BODY = {
        summary: "detects a `def` written with no body in a position that needs an implementation",
        status: LintStatus::stable("0.0.81"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-decorator-def.md")]
    pub(crate) static INVALID_DECORATOR_DEF = {
        summary: "detects a `decorator def` whose shape has no decorator to expand into",
        status: LintStatus::stable("0.0.82"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-repeated-underscore.md")]
    pub(crate) static INVALID_REPEATED_UNDERSCORE = {
        summary: "detects a repeated `_` parameter the lowering has no python spelling for, or a read of one",
        status: LintStatus::stable("0.0.83"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/implicit-declaration.md")]
    pub(crate) static IMPLICIT_DECLARATION = {
        summary: "detects a variable that is assigned without being declared with `let` or `var`",
        status: LintStatus::stable("0.0.72"),
        default_level: Level::Ignore,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/refutable-destructuring.md")]
    pub(crate) static REFUTABLE_DESTRUCTURING = {
        summary: "detects a destructuring binder whose pattern may not match, with nothing to handle the failure",
        status: LintStatus::stable("0.0.62"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/refutable-unpacking.md")]
    pub(crate) static REFUTABLE_UNPACKING = {
        summary: "detects an unpacking whose value is not known to have the number of elements the targets require",
        status: LintStatus::stable("0.0.71"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-assignment.md")]
    pub(crate) static INVALID_ASSIGNMENT = {
        summary: "detects invalid assignments",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unsound-assignment.md")]
    pub(crate) static UNSOUND_ASSIGNMENT = {
        summary: "detects assignments that unsoundly assign a type that is not a subtype of the declared type",
        status: LintStatus::stable("0.0.74"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-await.md")]
    pub(crate) static INVALID_AWAIT = {
        summary: "detects awaiting on types that don't support it",
        status: LintStatus::stable("0.0.1-alpha.19"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-base.md")]
    pub(crate) static INVALID_BASE = {
        summary: "detects class bases that will cause the class definition to raise an exception at runtime",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unsupported-base.md")]
    pub(crate) static UNSUPPORTED_BASE = {
        summary: "detects class bases that are unsupported as ty could not feasibly calculate the class's MRO",
        status: LintStatus::stable("0.0.1-alpha.7"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unsupported-dynamic-base.md")]
    pub(crate) static UNSUPPORTED_DYNAMIC_BASE = {
        summary: "detects dynamic class bases that are unsupported as ty could not feasibly calculate the class's MRO",
        status: LintStatus::stable("0.0.12"),
        default_level: Level::Warn,
        ty_compat: TyCompat::Level(Level::Ignore),
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-context-manager.md")]
    pub(crate) static INVALID_CONTEXT_MANAGER = {
        summary: "detects expressions used in with statements that don't implement the context manager protocol",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-declaration.md")]
    pub(crate) static INVALID_DECLARATION = {
        summary: "detects invalid declarations",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-exception-caught.md")]
    pub(crate) static INVALID_EXCEPTION_CAUGHT = {
        summary: "detects exception handlers that catch classes that do not inherit from `BaseException`",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-enum-member-annotation.md")]
    pub(crate) static INVALID_ENUM_MEMBER_ANNOTATION = {
        summary: "detects type annotations on enum members",
        status: LintStatus::stable("0.0.21"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-generic-enum.md")]
    pub(crate) static INVALID_GENERIC_ENUM = {
        summary: "detects generic enum classes",
        status: LintStatus::stable("0.0.12"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-generic-class.md")]
    pub(crate) static INVALID_GENERIC_CLASS = {
        summary: "detects invalid generic classes",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-module-getattr-call.md")]
    pub(crate) static INVALID_MODULE_GETATTR_CALL = {
        summary: "detects imports that fail while calling module-level `__getattr__`",
        status: LintStatus::stable("0.0.72"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/non-callable-init-subclass.md")]
    pub(crate) static NON_CALLABLE_INIT_SUBCLASS = {
        summary: "detects class definitions that will fail due to non-callable `__init_subclass__`",
        status: LintStatus::stable("0.0.30"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-legacy-type-variable.md")]
    pub(crate) static INVALID_LEGACY_TYPE_VARIABLE = {
        summary: "detects invalid legacy type variables",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-paramspec.md")]
    pub(crate) static INVALID_PARAMSPEC = {
        summary: "detects invalid ParamSpec usage",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-type-alias-type.md")]
    pub(crate) static INVALID_TYPE_ALIAS_TYPE = {
        summary: "detects invalid TypeAliasType definitions",
        status: LintStatus::stable("0.0.1-alpha.6"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-newtype.md")]
    pub(crate) static INVALID_NEWTYPE = {
        summary: "detects invalid NewType definitions",
        status: LintStatus::stable("0.0.1-alpha.27"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// Use `mismatched-enum-name`, `mismatched-namedtuple-name`, `mismatched-newtype-name`,
    /// `mismatched-paramspec-name`, `mismatched-type-alias-name`, `mismatched-typeddict-name`,
    /// `mismatched-typevar-name`, and/or `mismatched-typevartuple-name` instead.
    static MISMATCHED_TYPE_NAME = {
        summary: "detects functional typing definitions whose declared name does not match the assigned variable",
        status: LintStatus::removed(
            "0.0.108",
            "This rule has been split into a separate rule for each kind of type.",
        ),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-enum-name.md")]
    pub(crate) static MISMATCHED_ENUM_NAME = {
        summary: "detects mismatched names in enum classes",
        status: LintStatus::stable("0.0.108"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-namedtuple-name.md")]
    pub(crate) static MISMATCHED_NAMEDTUPLE_NAME = {
        summary: "detects mismatched names in named tuples",
        status: LintStatus::stable("0.0.108"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-newtype-name.md")]
    pub(crate) static MISMATCHED_NEWTYPE_NAME = {
        summary: "detects mismatched names in `NewType` definitions",
        status: LintStatus::stable("0.0.108"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-paramspec-name.md")]
    pub(crate) static MISMATCHED_PARAMSPEC_NAME = {
        summary: "detects mismatched names in `ParamSpec` definitions",
        status: LintStatus::stable("0.0.108"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-type-alias-name.md")]
    pub(crate) static MISMATCHED_TYPE_ALIAS_NAME = {
        summary: "detects mismatched names in `TypeAliasType` definitions",
        status: LintStatus::stable("0.0.108"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-typeddict-name.md")]
    pub(crate) static MISMATCHED_TYPEDDICT_NAME = {
        summary: "detects mismatched names in typed dictionaries",
        status: LintStatus::stable("0.0.108"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-typevar-name.md")]
    pub(crate) static MISMATCHED_TYPEVAR_NAME = {
        summary: "detects mismatched names in `TypeVar` definitions",
        status: LintStatus::stable("0.0.108"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-typevartuple-name.md")]
    pub(crate) static MISMATCHED_TYPEVARTUPLE_NAME = {
        summary: "detects mismatched names in `TypeVarTuple` definitions",
        status: LintStatus::stable("0.0.108"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/mismatched-sentinel-name.md")]
    pub(crate) static MISMATCHED_SENTINEL_NAME = {
        summary: "detects sentinel definitions whose declared name does not match the assigned variable",
        status: LintStatus::stable("0.0.87"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-metaclass.md")]
    pub(crate) static INVALID_METACLASS = {
        summary: "detects invalid `metaclass=` arguments",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/single-overload.md")]
    pub(crate) static SINGLE_OVERLOAD = {
        summary: "detects functions with only one overload declaration",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/useless-overload-body.md")]
    pub(crate) static USELESS_OVERLOAD_BODY = {
        summary: "detects `@overload`-decorated functions with non-stub bodies",
        status: LintStatus::stable("0.0.1-alpha.22"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-parameter-default.md")]
    pub(crate) static INVALID_PARAMETER_DEFAULT = {
        summary: "detects default values that can't be assigned to the parameter's annotated type",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-raise.md")]
    pub(crate) static INVALID_RAISE = {
        summary: "detects `raise` statements that raise invalid exceptions or use invalid causes",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-static-resource.md")]
    pub(crate) static INVALID_STATIC_RESOURCE = {
        summary: "detects a static resource import that cannot be read",
        status: LintStatus::stable("0.0.79"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unusable-resource-key.md")]
    pub(crate) static UNUSABLE_RESOURCE_KEY = {
        summary: "detects a key in a static resource that python cannot name",
        status: LintStatus::stable("0.0.79"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-super-argument.md")]
    pub(crate) static INVALID_SUPER_ARGUMENT = {
        summary: "detects invalid arguments for `super()`",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-type-checking-constant.md")]
    pub(crate) static INVALID_TYPE_CHECKING_CONSTANT = {
        summary: "detects invalid `TYPE_CHECKING` constant assignments",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-init-type-variable.md")]
    pub(crate) static INVALID_INIT_TYPE_VARIABLE = {
        summary: "detects type variables from outer scopes in `__init__` receiver annotations",
        status: LintStatus::stable("0.0.83"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-type-form.md")]
    pub(crate) static INVALID_TYPE_FORM = {
        summary: "detects invalid type forms",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-match-pattern.md")]
    pub(crate) static INVALID_MATCH_PATTERN = {
        summary: "detect invalid match patterns",
        status: LintStatus::stable("0.0.18"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-type-guard-definition.md")]
    pub(crate) static INVALID_TYPE_GUARD_DEFINITION = {
        summary: "detects type guard functions without a positional parameter to narrow",
        status: LintStatus::stable("0.0.1-alpha.11"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/removed_lint_docs/invalid-type-guard-call.md")]
    pub(crate) static INVALID_TYPE_GUARD_CALL = {
        summary: "detects type guard function calls that have no narrowing effect",
        status: LintStatus::removed(
            "0.0.60",
            "Type guard calls without a narrowing target are valid and have no narrowing effect.",
        ),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/disjoint-type-is-narrowing.md")]
    pub(crate) static DISJOINT_TYPE_IS_NARROWING = {
        summary: "detects incompatible `TypeIs` narrowings to disjoint types",
        status: LintStatus::stable("0.0.106"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/suspicious-type-is-narrowing.md")]
    pub(crate) static SUSPICIOUS_TYPE_IS_NARROWING = {
        summary: "detects incompatible `TypeIs` narrowings to overlapping types",
        status: LintStatus::stable("0.0.106"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-type-variable-constraints.md")]
    pub(crate) static INVALID_TYPE_VARIABLE_CONSTRAINTS = {
        summary: "detects invalid type variable constraints",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-type-variable-bound.md")]
    pub(crate) static INVALID_TYPE_VARIABLE_BOUND = {
        summary: "detects invalid type variable bounds",
        status: LintStatus::stable("0.0.15"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-type-variable-default.md")]
    pub(crate) static INVALID_TYPE_VARIABLE_DEFAULT = {
        summary: "detects invalid type variable defaults",
        status: LintStatus::stable("0.0.17"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unbound-type-variable.md")]
    pub(crate) static UNBOUND_TYPE_VARIABLE = {
        summary: "detects type variables used outside of their bound scope",
        status: LintStatus::stable("0.0.21"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-argument.md")]
    pub(crate) static MISSING_ARGUMENT = {
        summary: "detects missing required arguments in a call",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-type-argument.md")]
    pub(crate) static MISSING_TYPE_ARGUMENT = {
        summary: "detects cases where omitting a type argument causes ty to implicitly specialize \
                  a generic type with `Unknown`",
        status: LintStatus::stable("0.0.45"),
        default_level: Level::Error,
        ty_compat: TyCompat::Level(Level::Ignore),
    }
}

pub(super) fn report_missing_type_arguments<'db>(
    context: &InferContext<'db, '_>,
    ty: Type<'db>,
    annotation: &ast::Expr,
) {
    match ty {
        Type::ClassLiteral(class) => {
            let db = context.db();

            let Some(generic_context) = class.generic_context(db) else {
                return;
            };

            // Don't warn if all type parameters have defaults (PEP 696).
            if generic_context
                .variables(db)
                .all(|tv| tv.default_type(db).is_some())
            {
                return;
            }

            let required_count = generic_context
                .variables(db)
                .filter(|tv| tv.default_type(db).is_none())
                .count();

            if let Some(builder) = context.report_lint(&MISSING_TYPE_ARGUMENT, annotation) {
                let class_name = class.name(db);
                if required_count == 1 {
                    builder.into_diagnostic(format_args!(
                        "Missing type argument for generic class `{class_name}` \
                         (expected 1 type argument)"
                    ));
                } else {
                    builder.into_diagnostic(format_args!(
                        "Missing type arguments for generic class `{class_name}` \
                         (expected {required_count} type arguments)"
                    ));
                }
            }
        }
        Type::SpecialForm(
            SpecialFormType::TypingCallable | SpecialFormType::CollectionsAbcCallable,
        ) => {
            if let Some(builder) = context.report_lint(&MISSING_TYPE_ARGUMENT, annotation) {
                builder.into_diagnostic(format_args!(
                    "Missing type arguments for generic type `Callable` \
                     (expected 2 type arguments)"
                ));
            }
        }
        _ => {}
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/no-matching-overload.md")]
    pub(crate) static NO_MATCHING_OVERLOAD = {
        summary: "detects calls that do not match any overload",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/not-subscriptable.md")]
    pub(crate) static NOT_SUBSCRIPTABLE = {
        summary: "detects subscripting objects that do not support subscripting",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-type-arguments.md")]
    pub(crate) static INVALID_TYPE_ARGUMENTS = {
        summary: "detects invalid type arguments in generic specialization",
        status: LintStatus::stable("0.0.1-alpha.29"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/not-iterable.md")]
    pub(crate) static NOT_ITERABLE = {
        summary: "detects iteration over an object that is not iterable",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unsupported-bool-conversion.md")]
    pub(crate) static UNSUPPORTED_BOOL_CONVERSION = {
        summary: "detects boolean conversion where the object incorrectly implements `__bool__`",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/parameter-already-assigned.md")]
    pub(crate) static PARAMETER_ALREADY_ASSIGNED = {
        summary: "detects multiple arguments for the same parameter",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/possibly-missing-attribute.md")]
    pub(crate) static POSSIBLY_MISSING_ATTRIBUTE = {
        summary: "detects references to possibly missing attributes",
        status: LintStatus::stable("0.0.1-alpha.22"),
        default_level: Level::Error,
        ty_compat: TyCompat::Level(Level::Ignore),
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/possibly-missing-submodule.md")]
    pub(crate) static POSSIBLY_MISSING_SUBMODULE = {
        summary: "detects accesses of submodules that may not be available as attributes on their parent module",
        status: LintStatus::stable("0.0.23"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/possibly-missing-import.md")]
    pub(crate) static POSSIBLY_MISSING_IMPORT = {
        summary: "detects possibly missing imports",
        status: LintStatus::stable("0.0.1-alpha.22"),
        default_level: Level::Error,
        ty_compat: TyCompat::Level(Level::Ignore),
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/possibly-unresolved-reference.md")]
    pub(crate) static POSSIBLY_UNRESOLVED_REFERENCE = {
        summary: "detects references to possibly undefined names",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::Level(Level::Ignore),
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/subclass-of-final-class.md")]
    pub(crate) static SUBCLASS_OF_FINAL_CLASS = {
        summary: "detects subclasses of final classes",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for classes that subclass a basedpython `sealed` class from outside
    /// the workspace in which the sealed class is defined.
    ///
    /// ## Why is this bad?
    /// A `sealed` class declares a closed set of subclasses. It may be subclassed
    /// freely from anywhere within its own workspace, but not from a dependency,
    /// so that the set of subclasses is fully known.
    ///
    /// ## Example
    ///
    /// ```by
    /// # in a dependency:
    /// sealed class Shape
    ///
    /// # in your workspace:
    /// class Circle(Shape): ...  # error: `Shape` is sealed in another workspace
    /// ```
    pub(crate) static SUBCLASS_OF_SEALED_CLASS = {
        summary: "detects subclasses of sealed classes from outside their workspace",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for constructing a class whose `init` is declared `private`, from
    /// outside that class's own body.
    ///
    /// ## Why is this bad?
    /// A `private` constructor says the class decides how its instances are
    /// made: callers go through a factory the class provides, which can pick a
    /// subclass, return a cached instance, or reject the arguments. Calling the
    /// constructor directly bypasses that.
    ///
    /// A subclass is outside the class's body too, so it cannot construct the
    /// base either.
    ///
    /// ## Example
    ///
    /// ```by
    /// class Id:
    ///     private init(let raw: str)
    ///
    ///     @classmethod
    ///     def parse(cls, text: str) -> Id:
    ///         return Id(text.strip())  # ok: inside the class
    ///
    /// Id("x")  # error: `Id`'s constructor is private
    /// ```
    pub(crate) static PRIVATE_CONSTRUCTOR = {
        summary: "detects construction of a class with a `private` constructor",
        status: LintStatus::stable("0.0.79"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for the `private` modifier on a class member whose name it cannot
    /// hide.
    ///
    /// ## Why is this bad?
    /// `private` hides a class member by renaming it so python's name-mangling
    /// applies, and python mangles only a name with at most one trailing
    /// underscore. A dunder is therefore left with the name it was written
    /// with, and the modifier does nothing — which is worse than an error,
    /// because the declaration reads as though the member were hidden.
    ///
    /// `init` is the exception. It is the one dunder `private` says something
    /// about, and it is enforced at the construction site rather than by hiding
    /// a name: see [`private-constructor`](private-constructor.md).
    ///
    /// ## Example
    ///
    /// ```by
    /// class Point:
    ///     private def __repr__(self) -> str:  # error: `private` does nothing here
    ///         return "Point()"
    /// ```
    pub(crate) static INEFFECTIVE_PRIVATE = {
        summary: "detects a visibility keyword on a name it cannot act on",
        status: LintStatus::stable("0.0.79"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a visibility keyword written where it cannot do what it says.
    ///
    /// ## Why is this bad?
    /// A visibility keyword renames the member or symbol it is written on, since
    /// that is the only enforcement python offers. Some names cannot be renamed
    /// without changing what they mean: a dataclass field's name is its
    /// constructor's keyword, an enum member's name is how the enum is looked up,
    /// a `private` abstract method can never be overridden, and a dotted import
    /// binds a package no rename can keep. The declaration would read as
    /// restricted while doing something else.
    ///
    /// The rename can also land on a name the class, a base class or a subclass
    /// already stores another member under: `protected def m` is stored as `_m`,
    /// so beside a `def _m` one of the two replaces the other at runtime while
    /// the checker still sees both.
    ///
    /// ## Example
    ///
    /// ```by
    /// from dataclasses import dataclass
    ///
    /// @dataclass
    /// class Point:
    ///     private x: int  # error: a dataclass field's name is its constructor's keyword
    /// ```
    pub(crate) static INVALID_VISIBILITY = {
        summary: "detects a visibility keyword where it cannot do what it says",
        status: LintStatus::stable("0.0.80"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a use of a name that a `.by` file spelled with a leading
    /// underscore: a variable, a parameter, a function, a class, an import, or a
    /// member of a class declared in a `.by` file.
    ///
    /// ## Why is this bad?
    /// basedpython spells privacy with `private` and `protected`, so a leading
    /// underscore says one thing only: the name is unused. A use contradicts it,
    /// and a reader who trusts the underscore skips over code that matters.
    ///
    /// A name spelled by python or a stub is not reported — a library's
    /// `_internal`, `_asdict`, an override of a python base class's `_hook` — and
    /// neither is `_` or a dunder, which python gives meanings of their own.
    ///
    /// ## Example
    ///
    /// ```by
    /// def _parse(text: str) -> int:
    ///     return int(text)
    ///
    /// _parse("1")  # warning: `_parse` is used
    /// ```
    ///
    /// Drop the underscore, or declare the name `private`:
    ///
    /// ```by
    /// private def parse(text: str) -> int:
    ///     return int(text)
    ///
    /// parse("1")
    /// ```
    pub(crate) static USED_UNDERSCORE_NAME = {
        summary: "detects a use of a name a leading underscore marks as unused",
        status: LintStatus::stable("0.0.81"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a `private` symbol listed in the module's `__all__`.
    ///
    /// ## Why is this bad?
    /// `__all__` lists the module's interface, and a `private` symbol is declared
    /// not to be part of it. The lowering renames the symbol with a leading
    /// underscore, so `from m import *` would look up a name the module does not
    /// have, and raise.
    ///
    /// ## Example
    ///
    /// ```by
    /// private def helper() -> int:
    ///     return 1
    ///
    /// __all__ = ["helper"]  # error: `helper` is private
    /// ```
    pub(crate) static PRIVATE_EXPORT = {
        summary: "detects a `private` symbol listed in `__all__`",
        status: LintStatus::stable("0.0.80"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for reads and writes of a `private` or `protected` class member
    /// from outside the code allowed to reach it, and for a module's `private`
    /// symbol reached as an attribute of the module from another one.
    ///
    /// ## Why is this bad?
    /// A visibility keyword draws a boundary around a member: `private` says only
    /// the declaring class's own body may use it, and `protected` extends that to
    /// a subclass's body. Reaching past the boundary defeats the point of drawing
    /// it, and the member may be renamed or removed without notice.
    ///
    /// It is also very likely to fail at runtime. The lowering spells the
    /// visibility in the member's name, and for `private` that name is one python
    /// mangles: an access written outside the class names a different attribute,
    /// or none at all.
    ///
    /// ## Example
    ///
    /// ```by
    /// class Account:
    ///     init(private let balance: int)
    ///
    /// def audit(account: Account) -> int:
    ///     return account.balance  # error: `balance` is private to `Account`
    /// ```
    pub(crate) static INACCESSIBLE_MEMBER = {
        summary: "detects access to a `private` or `protected` member from outside where it may be reached",
        status: LintStatus::stable("0.0.80"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a class member declared less visible than the one it inherits
    /// under the same name.
    ///
    /// ## Why is this bad?
    /// A visibility keyword decides the name the member is emitted under, so a
    /// member declared less visible than the one it inherits does not override
    /// it. It sits beside it under a different name, and the inherited member is
    /// still what a call finds — which is never what the declaration looks like
    /// it does.
    ///
    /// ## Example
    ///
    /// ```by
    /// class A:
    ///     def f(self) -> int:
    ///         return 1
    ///
    /// class B(A):
    ///     private def f(self) -> int:  # error: `f` is public on `A`
    ///         return 2
    ///
    /// B().f()  # 1, not 2
    /// ```
    pub(crate) static INVALID_OVERRIDE_VISIBILITY = {
        summary: "detects a member declared less visible than the one it overrides",
        status: LintStatus::stable("0.0.80"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for imports of a symbol another module declared `private`.
    ///
    /// ## Why is this bad?
    /// A `private` declaration is part of its module's implementation, not its
    /// interface. It is renamed with a leading underscore by the lowering, so an
    /// importing module is reaching past a boundary the author drew explicitly,
    /// and the symbol may be renamed or removed without notice.
    ///
    /// ## Example
    ///
    /// ```by
    /// # helpers.by
    /// private type Key = str | int
    ///
    /// # main.by
    /// from helpers import Key  # error: `Key` is private to `helpers`
    /// ```
    pub(crate) static PRIVATE_IMPORT = {
        summary: "detects imports of another module's `private` symbols",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for invalid basedpython `extension` declarations: an extended
    /// name that does not resolve to a class, a bracket type parameter the
    /// extended type does not declare, or a member that would add stored state.
    ///
    /// ## Why is this bad?
    /// An extension adds behaviour to an existing type. Its name must reference
    /// a class declaration, its bracket parameters reuse (and constrain) that
    /// class's own type parameters by name, and its members are resolved at
    /// transpile time with nowhere to store new fields on already-constructed
    /// instances.
    ///
    /// ## Example
    ///
    /// ```by
    /// extension list[T: int]:  # error: `list` declares no type parameter `T`
    ///     def total(self) -> int:
    ///         return sum(self)
    /// ```
    pub(crate) static INVALID_EXTENSION = {
        summary: "detects invalid basedpython extension declarations",
        status: LintStatus::stable("0.0.1-alpha.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for imports of frameworks that ship no inline type annotations
    /// when their external PEP 561 stubs package is not installed.
    ///
    /// ## Why is this bad?
    /// Without the stubs package the framework's types resolve from its untyped
    /// runtime source, so most framework-aware checking silently degrades to
    /// `Unknown`. Installing the stubs package restores precise types.
    ///
    /// ## Example
    ///
    /// ```py
    /// from django.db import models  # warning: install `django-stubs` for precise types
    /// ```
    pub(crate) static MISSING_FRAMEWORK_STUBS = {
        summary: "detects framework imports whose external stubs package is not installed",
        status: LintStatus::stable("0.0.1-alpha.4"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an `assert` of what a Playwright locator or page shows at that moment, as
    /// `assert locator.is_visible()`.
    ///
    /// ## Why is this bad?
    /// A page changes after the action that changes it returns. `is_visible()`, `text_content()`,
    /// `count()` and their like read it once, so the test passes or fails by how fast the page
    /// was. An assertion of `expect` reads it again until it holds or its timeout passes.
    ///
    /// ## Example
    ///
    /// ```py
    /// from playwright.sync_api import Page
    ///
    /// def test_save(page: Page):
    ///     page.get_by_role("button", name="Save").click()
    ///     assert page.get_by_text("Saved").is_visible()  # error
    /// ```
    ///
    /// Use instead:
    ///
    /// ```py
    /// from playwright.sync_api import Page, expect
    ///
    /// def test_save(page: Page):
    ///     page.get_by_role("button", name="Save").click()
    ///     expect(page.get_by_text("Saved")).to_be_visible()
    /// ```
    pub(crate) static NON_RETRYING_ASSERTION = {
        summary: "detects an `assert` that reads a Playwright page once instead of waiting for it",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an assertion of Playwright's `expect` that is a statement of its own and is
    /// not called.
    ///
    /// ## Why is this bad?
    /// Nothing is checked, and the test passes whatever the page shows.
    ///
    /// ## Example
    ///
    /// ```py
    /// from playwright.sync_api import Page, expect
    ///
    /// def test_title(page: Page):
    ///     expect(page.get_by_role("heading")).to_be_visible  # error
    /// ```
    pub(crate) static UNCALLED_ASSERTION = {
        summary: "detects an assertion of Playwright's `expect` that is never called",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a literal selector passed to Playwright that Playwright can't parse.
    ///
    /// ## Why is this bad?
    /// A selector is typed as a `str`, so one that is not valid only fails once the line runs.
    ///
    /// The parts `>>` separates and the CSS in them are checked. The body of another engine, as
    /// in `xpath=...`, is not, and neither is the name of an engine, as a project can register
    /// its own.
    ///
    /// ## Example
    ///
    /// ```py
    /// from playwright.sync_api import Page
    ///
    /// def test_save(page: Page):
    ///     page.locator("button[name=save").click()  # error
    /// ```
    pub(crate) static INVALID_PLAYWRIGHT_SELECTOR = {
        summary: "detects a selector Playwright can't parse",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for `sync_playwright()` entered or started in the body of an `async def`.
    ///
    /// ## Why is this bad?
    /// The sync API runs an event loop of its own, and raises an error where asyncio is already
    /// running one, as it is in a coroutine it runs.
    ///
    /// ## Example
    ///
    /// ```py
    /// from playwright.sync_api import sync_playwright
    ///
    /// async def main():
    ///     with sync_playwright() as playwright:  # error
    ///         playwright.chromium.launch()
    /// ```
    ///
    /// Use instead:
    ///
    /// ```py
    /// from playwright.async_api import async_playwright
    ///
    /// async def main():
    ///     async with async_playwright() as playwright:
    ///         await playwright.chromium.launch()
    /// ```
    pub(crate) static PLAYWRIGHT_SYNC_API_IN_ASYNC = {
        summary: "detects Playwright's sync API started in an `async def`",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an import of Playwright in an environment that has both `pytest-playwright` and
    /// `pytest-playwright-asyncio` installed.
    ///
    /// ## Why is this bad?
    /// Each refuses to run beside the other, so pytest does not start unless one is turned off, as
    /// `-p no:playwright` does.
    ///
    /// ## Example
    ///
    /// ```console
    /// $ uv add --dev pytest-playwright pytest-playwright-asyncio
    /// ```
    ///
    /// ```py
    /// from playwright.sync_api import Page  # error
    /// ```
    ///
    /// Keep the plugin of the API the tests use.
    pub(crate) static CONFLICTING_PLAYWRIGHT_PLUGINS = {
        summary: "detects both of Playwright's pytest plugins installed together",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for attribute accesses that resolve to a member supplied by more
    /// than one applicable basedpython extension.
    ///
    /// ## Why is this bad?
    /// When two extensions in scope both add the same member to the receiver's
    /// type, the access is ambiguous — which implementation runs would depend
    /// on arbitrary ordering. Constrain one of the extensions (or drop the
    /// import that brings the second into scope) so exactly one applies.
    ///
    /// ## Example
    ///
    /// ```by
    /// extension list:
    ///     def second(self) -> Element: ...
    ///
    /// extension list:
    ///     def second(self) -> Element: ...
    ///
    /// [1, 2].second()  # error: ambiguous extension member
    /// ```
    pub(crate) static AMBIGUOUS_EXTENSION_MEMBER = {
        summary: "detects attribute accesses supplied by more than one extension",
        status: LintStatus::stable("0.0.1-alpha.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for invalid basedpython conformance declarations
    /// (`extension str(A):`): an interface that is neither a protocol nor an
    /// abstract class, or a requirement nothing answers.
    ///
    /// ## Why is this bad?
    /// A conformance states that an existing type satisfies an existing
    /// interface, and registers a witness table so that a call through an
    /// interface-typed receiver reaches it. Conforming to a concrete class would
    /// mean promising its fields, which a conformance has nowhere to store; and a
    /// requirement neither the block, a default on the interface's own extension,
    /// nor the type itself answers is an `AttributeError` the first time anything
    /// dispatches through the conformance.
    ///
    /// ## Example
    ///
    /// ```by
    /// protocol A:
    ///     def bar(self)
    ///
    /// extension str(A):  # error: `str` does not answer every member of `A`
    ///     ...
    /// ```
    pub(crate) static INVALID_CONFORMANCE = {
        summary: "detects invalid basedpython conformance declarations",
        status: LintStatus::stable("0.0.1-alpha.5"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that an `implements` declaration is one a module can be held to:
    /// that it names a protocol, that a `for` clause is written in a package's
    /// `__init__` with patterns relative to that package and reaching something,
    /// and that the module it obliges can actually be checked.
    ///
    /// ## Why is this bad?
    /// An obligation nothing can check is worse than no obligation: it reads, in
    /// review and in the editor, as a promise that is being enforced. A rule
    /// whose patterns match no module, or one written where no module will look
    /// for it, enforces nothing at all.
    ///
    /// This also covers a declaration written while the feature is off. `implements`
    /// is experimental, so a project opts in by name:
    ///
    /// ```toml
    /// # basedpython.toml
    /// [experimental]
    /// module-api = true
    /// ```
    ///
    /// ## Example
    ///
    /// ```by
    /// class Backend:
    ///     def connect(self) -> None: ...
    ///
    /// implements Backend  # error: `Backend` is not a protocol
    /// ```
    pub(crate) static INVALID_MODULE_API = {
        summary: "detects invalid basedpython `implements` declarations",
        status: LintStatus::stable("0.0.72"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks a module against the interfaces it is obliged to answer, whether it
    /// declared one itself with `implements` or a package it lives in imposed one
    /// with `implements ... for`.
    ///
    /// ## Why is this bad?
    /// A module that is meant to be used through an interface — a plugin, a
    /// backend, a settings module — is otherwise only checked where something
    /// assigns it to an interface-typed place. A plugin loaded by name is never
    /// checked at all, and an error that does surface lands on the consumer
    /// rather than on the module that broke.
    ///
    /// ## Example
    ///
    /// ```by
    /// protocol Backend:
    ///     static def connect(url: str) -> None
    ///
    /// implements Backend  # error: this module does not answer `Backend`
    /// ```
    pub(crate) static UNMET_MODULE_API = {
        summary: "detects a module that does not answer an interface it is obliged to",
        status: LintStatus::stable("0.0.72"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that a `build:` block is one the project has asked for. Build
    /// stamps are experimental, so a project opts in by name:
    ///
    /// ```toml
    /// # basedpython.toml
    /// [experimental]
    /// build-stamps = true
    /// ```
    ///
    /// ## Why is this bad?
    /// The block parses and lowers whether or not the project opted in, because a
    /// program that reads `build.GIT_SHA` has to keep working when the feature is
    /// turned off — so nothing at the point of use says the value was never
    /// settled. A stamp declared without a default fails the transpile, and one
    /// with a default quietly stands for that default in an artifact that claims
    /// to know what commit it came from.
    ///
    /// ## Example
    ///
    /// ```by
    /// build:  # error: `build` is an experimental feature, and is off
    ///     GIT_SHA: str
    /// ```
    pub(crate) static INVALID_BUILD_STAMPS = {
        summary: "detects a basedpython `build:` block the project has not opted in to",
        status: LintStatus::stable("0.0.79"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that the basedpython conversion dunders have the shape their
    /// lowered call needs: `__from__` and `__of__` are classmethods on the target
    /// taking one value and returning it, and `__into__` is a plain instance
    /// method on the source taking nothing.
    ///
    /// ## Why is this bad?
    /// A conversion site lowers to `Target.__from__(value)` or `value.__into__()`.
    /// A `__from__` that is not a classmethod would bind the value to its first
    /// parameter, and an overloaded `__into__` would have nothing to dispatch on —
    /// so a malformed dunder converts nothing, silently, wherever it was meant to.
    ///
    /// ## Example
    ///
    /// ```by
    /// class Fahrenheit:
    ///     def __from__(cls, value: Celsius) -> Self:  # error: not a classmethod
    ///         ...
    /// ```
    pub(crate) static INVALID_CONVERSION = {
        summary: "detects malformed basedpython conversion dunders",
        status: LintStatus::stable("0.0.1-alpha.39"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for conversion sites where more than one conversion applies — two
    /// dunders, a dunder and an in-scope conformance, or two applicable
    /// `implementation`s of the same interface and type. A plain tuple literal
    /// that more than one expected anonymous named tuple accepts is one too:
    /// `(1,)` where `(a: int) | (b: int)` is expected.
    ///
    /// ## Why is this bad?
    /// `__from__` and `__into__` are hand-written bodies that can disagree, so
    /// which one runs must not depend on arbitrary ordering. Remove one of them,
    /// or write the conversion you want explicitly. A plain tuple literal is
    /// constructed as the anonymous named tuple it stands for, which decides the
    /// field names the value has, and nothing in the literal says which one was
    /// meant: name the fields, as in `(a=1)`.
    ///
    /// ## Example
    ///
    /// ```by
    /// class Celsius:
    ///     def __into__(self) -> Fahrenheit: ...
    ///
    /// class Fahrenheit:
    ///     @classmethod
    ///     def __from__(cls, value: Celsius) -> Self: ...
    ///
    /// report(Celsius())  # error: two conversions apply
    /// ```
    pub(crate) static AMBIGUOUS_CONVERSION = {
        summary: "detects conversion sites served by more than one conversion",
        status: LintStatus::stable("0.0.1-alpha.39"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks django ORM lookups, `create()` keywords, and field-name string
    /// arguments (`order_by`, `only`, …) against the model's fields.
    ///
    /// ## Why is this bad?
    /// The queryset API accepts `**kwargs`, so a mistyped field name or an
    /// operand of the wrong type for a lookup is silently accepted by the
    /// stubs and only fails at runtime.
    ///
    /// ## Example
    ///
    /// ```py
    /// Author.objects.filter(nam="x")            # error: no field `name`
    /// Author.objects.filter(name__startswith=1) # error: lookup wants `str`
    /// ```
    pub(crate) static INVALID_FIELD_LOOKUP = {
        summary: "detects invalid django model field lookups and field-name arguments",
        status: LintStatus::stable("0.0.1-alpha.4"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a negative index, or a slice with a negative start or stop, given to a
    /// django queryset.
    ///
    /// ## Why is this bad?
    /// A queryset is read from the database a slice at a time, and django's
    /// `QuerySet.__getitem__` raises `ValueError` for a negative index or bound, which the
    /// database can't count from.
    ///
    /// ## Example
    ///
    /// ```py
    /// Book.objects.all()[-1]   # error: negative indexing is not supported
    /// Book.objects.all()[:-1]  # error
    /// ```
    ///
    /// Use `last()` or a reversed ordering instead:
    ///
    /// ```py
    /// Book.objects.order_by("pk").last()
    /// Book.objects.order_by("-pk")[:1]
    /// ```
    pub(crate) static NEGATIVE_QUERYSET_INDEX = {
        summary: "detects a negative index or slice bound given to a django queryset",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a method that changes the query of a django queryset called once a slice with
    /// a limit or an offset was taken of it.
    ///
    /// ## Why is this bad?
    /// django raises `TypeError` for `filter()`, `exclude()` and `get()` given a lookup, and for
    /// `delete()`, `update()`, `order_by()`, `distinct()`, `extra()`, `earliest()`, `latest()`,
    /// `in_bulk()` and `last()`, on a sliced queryset.
    ///
    /// ## Example
    ///
    /// ```py
    /// Book.objects.all()[:5].filter(title="x")  # error: cannot filter a query once a slice has been taken
    /// ```
    ///
    /// Filter before taking the slice:
    ///
    /// ```py
    /// Book.objects.filter(title="x")[:5]
    /// ```
    pub(crate) static SLICED_QUERYSET_CHANGE = {
        summary: "detects a change to the query of a django queryset a slice was taken of",
        status: LintStatus::stable("0.0.7"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an aggregate given to django's `annotate()`, `alias()` or `aggregate()` as a
    /// positional argument that django can't name.
    ///
    /// ## Why is this bad?
    /// django names a positional aggregate by its `default_alias`, `"price__sum"` for
    /// `Sum("price")`, which it gives only an aggregate of one named source expression. for any
    /// other, as `Count("*")`, an aggregate given a `filter` or `Sum(F("price") + 1)`, it raises
    /// `TypeError`.
    /// `annotate()` and `alias()` raise `ValueError` for a keyword argument given the name a
    /// positional aggregate is given, as `annotate(Sum("price"), price__sum=...)`.
    ///
    /// ## Example
    ///
    /// ```py
    /// Book.objects.annotate(Count("*"))  # error: django can't name the aggregate
    /// ```
    ///
    /// Give it a name as a keyword argument instead:
    ///
    /// ```py
    /// Book.objects.annotate(rows=Count("*"))
    /// ```
    pub(crate) static UNNAMED_AGGREGATE = {
        summary: "detects a positional aggregate django can't name",
        status: LintStatus::stable("0.0.8"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks a django model's definition for what django refuses: where the
    /// model's class is created, or in the system checks `manage.py` runs before
    /// any command.
    ///
    /// ## Why is this bad?
    /// django raises at import for an error of the first kind, and stops
    /// `runserver`, `migrate` and every other command for one of the second.
    ///
    /// ## Example
    ///
    /// ```py
    /// from django.db import models
    ///
    /// class Book(models.Model):
    ///     # error: `SET_NULL` on a field that can't be null (`fields.E320`)
    ///     author = models.ForeignKey("Author", on_delete=models.SET_NULL)
    /// ```
    pub(crate) static INVALID_MODEL_DEFINITION = {
        summary: "detects a django model definition django refuses",
        status: LintStatus::stable("0.0.69"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks the project's django settings module for a setting it gives a value django
    /// refuses:
    ///
    /// - `ALLOWED_HOSTS`, `INSTALLED_APPS`, `LOCALE_PATHS`, `SECRET_KEY_FALLBACKS` and the rest
    ///   of the settings django's `Settings` requires to be a list or a tuple, given anything
    ///   else
    /// - `STATIC_URL` and `MEDIA_URL` given a url that doesn't end with a slash
    /// - `AUTH_USER_MODEL` given a name not of the form `app_label.model_name`, where
    ///   `django.contrib.auth` is installed
    /// - a dotted path django imports, in `MIDDLEWARE`, `INSTALLED_APPS`, `WSGI_APPLICATION`,
    ///   `TEMPLATES` and the other settings that name code by path, that names nothing python
    ///   can import
    ///
    /// ## Why is this bad?
    /// django raises `ImproperlyConfigured` as it loads the settings for the first, and as it
    /// sets up `django.contrib.auth` for the third, so no command, request or test runs. its
    /// system checks refuse the second as `urls.E006`, which stops `manage.py`'s commands,
    /// unless `SILENCED_SYSTEM_CHECKS` names the check. django raises as it imports a path that
    /// names nothing: as it is set up for `INSTALLED_APPS`, before it serves a request for
    /// `MIDDLEWARE`, and only as the feature that reads it runs for some, such as
    /// `EMAIL_BACKEND` as it sends mail.
    ///
    /// A path is resolved as python imports it in the project's environment, as
    /// `unresolved-import` resolves an import. A module that may bind a name no statement of it
    /// names, by a module `__getattr__` or by writing its globals by any name, is left alone, as
    /// are the `OPTIONS` of a template backend other than django's own.
    ///
    /// Only a value the settings module certainly holds once it has run is checked, at the
    /// assignment that gives it: in the settings module, or in a module it takes the setting
    /// from by `from .base import *`. A value read from the environment, given by a call that
    /// can't be followed, or changed by an augmented assignment, is left alone.
    ///
    /// ## Example
    ///
    /// ```py
    /// # settings.py
    /// ALLOWED_HOSTS = "*"  # error: django requires a list or a tuple
    /// MIDDLEWARE = ["django.middleware.common.CorsMiddleware"]  # error: names nothing
    /// ```
    ///
    /// Use a list, and a path that names the class:
    ///
    /// ```py
    /// ALLOWED_HOSTS = ["*"]
    /// MIDDLEWARE = ["corsheaders.middleware.CorsMiddleware"]
    /// ```
    pub(crate) static INVALID_SETTING_VALUE = {
        summary: "detects a django setting given a value django refuses",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks a field a drf serializer declares for what drf raises on as it serializes with it:
    /// a `SerializerMethodField` whose method the serializer doesn't have.
    ///
    /// ## Why is this bad?
    /// drf reads the method a `SerializerMethodField` names, `get_<field>` unless `method_name=`
    /// names another, off the serializer as it serializes an instance, and raises
    /// `AttributeError` where there is none.
    ///
    /// ## Example
    ///
    /// ```py
    /// from rest_framework import serializers
    ///
    /// class BookSerializer(serializers.Serializer):
    ///     shout = serializers.SerializerMethodField()  # error: no method `get_shout`
    /// ```
    ///
    /// Define the method:
    ///
    /// ```py
    /// class BookSerializer(serializers.Serializer):
    ///     shout = serializers.SerializerMethodField()
    ///
    ///     def get_shout(self, obj) -> str:
    ///         return str(obj).upper()
    /// ```
    pub(crate) static INVALID_SERIALIZER_FIELD = {
        summary: "detects a drf serializer field drf raises on as it serializes",
        status: LintStatus::stable("0.0.8"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks a receiver connected to a django signal, by the `receiver` decorator or the
    /// signal's `connect`, for a `**kwargs` parameter.
    ///
    /// ## Why is this bad?
    /// django's `Signal.connect` raises `ValueError` for a receiver that takes no `**kwargs`
    /// under `DEBUG`, and `send()` passes every receiver `signal=`, `sender=` and the signal's
    /// own arguments by keyword, so one that can't take them raises `TypeError` as the signal
    /// is sent.
    ///
    /// ## Example
    ///
    /// ```py
    /// from django.db.models.signals import post_save
    /// from django.dispatch import receiver
    ///
    /// @receiver(post_save)
    /// def on_save(sender, instance):  # error: takes no `**kwargs`
    ///     ...
    /// ```
    ///
    /// Take the rest of the arguments as `**kwargs`:
    ///
    /// ```py
    /// @receiver(post_save)
    /// def on_save(sender, instance, **kwargs):
    ///     ...
    /// ```
    pub(crate) static INVALID_SIGNAL_RECEIVER = {
        summary: "detects a django signal receiver that takes no `**kwargs`",
        status: LintStatus::stable("0.0.8"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks the default of a django `JSONField`, `ArrayField` or `HStoreField` for a value that
    /// is neither `None` nor callable, which django's system checks warn of as `fields.E010`.
    ///
    /// ## Why is this bad?
    /// django gives every instance of the model that one value as the field's default, so a
    /// change one instance makes to a mutable default is seen by all of them.
    ///
    /// ## Example
    ///
    /// ```py
    /// from django.db import models
    ///
    /// class Book(models.Model):
    ///     tags = models.JSONField(default=[])  # warning: shared between all field instances
    /// ```
    ///
    /// Pass a callable that makes a fresh value instead:
    ///
    /// ```py
    /// class Book(models.Model):
    ///     tags = models.JSONField(default=list)
    /// ```
    pub(crate) static SHARED_FIELD_DEFAULT = {
        summary: "detects a django field default shared between the model's instances",
        status: LintStatus::stable("0.0.8"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython `local` parameter whose value escapes the call it
    /// is bound in — returned to the caller, stored on a parameter-rooted object,
    /// assigned to a `global` / `nonlocal` binding, or passed on to a parameter
    /// that is not itself a borrow.
    ///
    /// A callable type may declare its own parameters `local` too
    /// (`(local int) -> None`), which puts the same constraint on the trailing
    /// lambda block filling it: the block's implicit `it` is borrowed from the
    /// call.
    ///
    /// ## Why is this bad?
    /// A `local` parameter is borrowed only for the duration of the call. Letting
    /// its value outlive the call defeats the borrow: the caller may release the
    /// underlying resource, leaving a dangling reference behind.
    ///
    /// ## Example
    ///
    /// ```by
    /// _saved: object
    ///
    /// def f(local fn: () -> None):
    ///     global _saved
    ///     _saved = fn  # error: `fn` is local and cannot escape the call
    /// ```
    pub(crate) static ESCAPING_LOCAL = {
        summary: "detects a `local` parameter whose value escapes its call",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a pydantic model field assigned a field specifier
    /// (`Field(...)`) without a type annotation.
    ///
    /// ## Why is this bad?
    /// Pydantic requires every field to be annotated. An unannotated
    /// `name = Field(...)` is not collected as a field and raises
    /// `PydanticUserError` when the model class is created.
    ///
    /// ## Example
    ///
    /// ```py
    /// from pydantic import BaseModel, Field
    ///
    /// class User(BaseModel):
    ///     name = Field(default="")  # error: needs a type annotation
    /// ```
    pub(crate) static UNANNOTATED_MODEL_FIELD = {
        summary: "detects a pydantic model field specifier without a type annotation",
        status: LintStatus::stable("0.0.1-alpha.4"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a method that can raise an exception the method it overrides
    /// cannot.
    ///
    /// ## Why is this bad?
    /// A call is checked against the type it can see. When a base-class method
    /// cannot raise, its callers are told nothing escapes — but a subclass
    /// substituted for the base can still raise from that call, and no caller
    /// on the base type has any reason to handle it.
    ///
    /// This is off by default: it is a strictness option, and honouring it means
    /// a base method's exception set bounds every override of it.
    ///
    /// ## Example
    ///
    /// ```by
    /// class A:
    ///     def foo(self): ...
    ///
    /// class B(A):
    ///     override def foo(self):
    ///         raise TypeError  # error: `A.foo` cannot raise
    ///
    /// def get() -> A:
    ///     return B()
    ///
    /// def main():
    ///     get().foo()  # nothing here says this can raise
    /// ```
    pub(crate) static OVERRIDE_RAISE = {
        summary: "detects an override that raises more than the method it overrides",
        status: LintStatus::stable("0.0.1-alpha.38"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython function that can raise an exception its
    /// `raises` clause does not include.
    ///
    /// ## Why is this bad?
    /// A `raises` clause is the function's contract about what can escape a
    /// call to it. Callers rely on that set to decide what they must handle, so
    /// an exception outside it escapes somewhere nobody expects it.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f() raises TypeError:
    ///     raise ValueError  # error: `ValueError` is not declared
    /// ```
    pub(crate) static UNDECLARED_RAISE = {
        summary: "detects an exception a `raises` clause does not include",
        status: LintStatus::stable("0.0.1-alpha.37"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython statement expression that can complete without
    /// producing a value.
    ///
    /// ## Why is this bad?
    /// A statement expression stands where a value is expected. If some path
    /// through it reaches the end of the statement without evaluating a tail
    /// expression or a `break <value>`, there is no value to stand in.
    ///
    /// ## Examples
    /// ```by
    /// def f(x: int | str) -> int:
    ///     # error: no value when `x` is a `str`
    ///     return match x:
    ///         case int():
    ///             1
    /// ```
    pub(crate) static NON_EXHAUSTIVE_STATEMENT_EXPRESSION = {
        summary: "detects a statement expression that can complete without a value",
        status: LintStatus::stable("0.0.1-alpha.39"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an exception that can escape a basedpython `main` function.
    ///
    /// ## Why is this bad?
    /// `main` is the program's entry point, so it has no caller to handle what
    /// it raises. An exception escaping it terminates the program with a
    /// traceback rather than an error the program chose to report.
    ///
    /// ## Example
    ///
    /// ```by
    /// def read() raises OSError: ...
    ///
    /// def main():
    ///     read()  # error: `OSError` can escape `main`
    /// ```
    pub(crate) static UNHANDLED_EXCEPTION = {
        summary: "detects an exception escaping the `main` entry point",
        status: LintStatus::stable("0.0.1-alpha.37"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython `raises` clause that does not describe a set of
    /// exceptions.
    ///
    /// ## Why is this bad?
    /// Only a `BaseException` subclass can be raised, so a clause with no
    /// exception in it can never be satisfied by anything the function does.
    ///
    /// A type parameter in a clause stands for one type the caller chooses, so
    /// it has to be declared an exception as well — a parameter with no bound
    /// can be `int` as easily as `OSError`.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f() raises int:  # error: `int` is not an exception
    ///     ...
    ///
    /// def g[T](value: T) raises T:  # error: `T@g` is not always an exception
    ///     ...
    /// ```
    pub(crate) static INVALID_RAISES_CLAUSE = {
        summary: "detects a `raises` clause that is not a set of exceptions",
        status: LintStatus::stable("0.0.1-alpha.37"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython `once` callback parameter that the function body
    /// never calls.
    ///
    /// ## Why is this bad?
    /// A `once` callback must be called exactly once. A body that never mentions
    /// it has forgotten to call it — a common completion-handler bug.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f(once done: () -> None):
    ///     do_work()  # error: `done` is never called
    /// ```
    pub(crate) static ONCE_NOT_CALLED = {
        summary: "detects a `once` callback that is never called",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that a pytest test or fixture parameter's type annotation is
    /// compatible with what pytest passes it: the type provided by the fixture
    /// of the same name, or each value a `parametrize` mark of the test passes
    /// it directly, which is reported where the value is written.
    ///
    /// A mark's values are checked where every value it may pass the parameter
    /// is read: written out where the mark is applied, each a value whose type
    /// does not depend on what the mark's call expects of it, such as a literal
    /// or a name, in every module that may collect the test. A value of a
    /// gradual type is not checked.
    ///
    /// ## Why is this bad?
    /// pytest fills the parameter by name from the fixture registry, or from the
    /// values of a `parametrize` mark. If the annotation drifts from what pytest
    /// passes, the test body is checked against a type the parameter never
    /// actually has, hiding real errors.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.fixture
    /// def user() -> str:
    ///     return "alice"
    ///
    /// def test_user(user: int) -> None:  # error: fixture provides `str`
    ///     ...
    ///
    /// @pytest.mark.parametrize("count", [1, "two"])  # error: `"two"` is not an `int`
    /// def test_count(count: int) -> None:
    ///     ...
    /// ```
    pub(crate) static INVALID_FIXTURE_TYPE = {
        summary: "detects a pytest parameter annotation incompatible with what pytest passes it",
        status: LintStatus::stable("0.0.1-alpha.36"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks what pytest passes the parameters of a test, and of every fixture it sets up for
    /// the test, wherever it runs the test, against the types the bodies were typed with.
    ///
    /// A test's or a fixture's body is typed with what the place it is written in gives it: its
    /// module, the classes it is defined in, the `conftest.py` files above it and the plugins.
    /// pytest runs the test again under every class that inherits it and in every module that
    /// imports it, and there a fixture of a subclass, of the importing module or of a
    /// `parametrize` mark there may pass a parameter something else. Each such test pytest runs
    /// is replayed as pytest sets it up, in the order it requests the fixtures, so a fixture
    /// asking for the name it overrides is passed the fixture it overrides, and a name a
    /// `parametrize` mark passes directly is passed its values in every fixture that asks for it.
    ///
    /// What the place a body is written in already gives it is checked by `invalid-fixture-type`.
    ///
    /// ## Why is this bad?
    /// The body was checked against a type the parameter does not have where pytest runs it, so
    /// errors in it are hidden there.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// class TestBase:
    ///     @pytest.fixture
    ///     def backend(self) -> int:
    ///         return 1
    ///
    ///     def test_roundtrip(self, backend):  # typed with `int`
    ///         ...
    ///
    /// class TestStr(TestBase):  # error: `test_roundtrip` is passed a `str` here
    ///     @pytest.fixture
    ///     def backend(self) -> str:
    ///         return ""
    /// ```
    pub(crate) static INCONSISTENT_FIXTURE_TYPE = {
        summary: "detects a pytest parameter passed a value its body was not typed with where pytest runs it",
        status: LintStatus::stable("0.0.7"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a parameter of a pytest test, or of a fixture pytest sets up for a test, whose
    /// value where pytest runs the test may come from something the checker cannot read, while
    /// its body was typed with a type that is not gradual.
    ///
    /// `inconsistent-fixture-type` checks what pytest passes each parameter wherever it runs the
    /// test. Where the value may come from a source that cannot be read, such as a `parametrize`
    /// mark whose names are not static, a `pytest_generate_tests` hook that may parametrize the
    /// name, whose values are not read, a fixture registered in a loop, a `mock.patch` of a subclass or a plugin the checker
    /// cannot read, that check cannot be made. This rule reports such a parameter, naming the
    /// source, unless its type is gradual: an unannotated parameter the place it is written in
    /// gives no type, or one whose type includes `Any`.
    ///
    /// ## Why is this bad?
    /// The body was checked against a type that nothing shows the parameter has where pytest
    /// runs it, so a value of another type would go unnoticed.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.fixture
    /// def backend() -> int:
    ///     return 1
    ///
    /// def pytest_generate_tests(metafunc):
    ///     metafunc.parametrize(metafunc.fixturenames[0], ["memory"])
    ///
    /// def test_roundtrip(backend: int):  # warning: the hook may parametrize `backend`
    ///     ...
    /// ```
    ///
    /// Annotate the parameter with the type every source gives it, or with `Any` where that is
    /// not known.
    pub(crate) static UNVERIFIABLE_FIXTURE_TYPE = {
        summary: "detects a pytest parameter whose value where pytest runs it comes from a source the checker cannot read",
        status: LintStatus::stable("0.0.7"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a parameter without an annotation of a pytest test that is not a test where it
    /// is written, but that pytest collects elsewhere: a method of a class pytest does not
    /// collect, run under a test class that inherits it, or a function of a module pytest does
    /// not collect, run in a test module that imports it.
    ///
    /// A test's body is typed with what the place it is written in gives it. There the function is
    /// not a test, so its parameters are given no fixture's type, and the body takes whatever
    /// pytest passes it. `inconsistent-fixture-type` checks what pytest passes a parameter
    /// against the type its body was typed with, which for such a parameter admits anything.
    ///
    /// ## Why is this bad?
    /// The body is not checked against what pytest passes the parameter, so a misuse of the value
    /// goes unnoticed.
    ///
    /// ## Example
    ///
    /// ```py
    /// # shared.py
    /// class SharedTests:
    ///     def test_roundtrip(self, backend):  # warning: `backend` is not typed
    ///         backend.missing()
    ///
    /// # test_memory.py
    /// import pytest
    ///
    /// from shared import SharedTests
    ///
    /// class TestMemory(SharedTests):
    ///     @pytest.fixture
    ///     def backend(self) -> str:
    ///         return "memory"
    /// ```
    ///
    /// Annotate the parameter with the type pytest passes it, which is then checked wherever
    /// pytest runs the test.
    pub(crate) static UNTYPED_FIXTURE_REQUEST = {
        summary: "detects an unannotated parameter of a pytest test collected only away from where it is written",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Ignore,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a write a pytest hook makes to one of the options pytest collects tests by,
    /// `python_files`, `python_classes` and `python_functions`, whose pattern the checker cannot
    /// read: a call of `config.addinivalue_line` whose option or line is not a literal, the list
    /// `config.getini` returns for one of these options handed to other code, either method read
    /// other than to call it, a hook that cannot be read, or a plugin registered at runtime
    /// that cannot be read. A write made only by a hook pytest may call after it collects the
    /// tests, such as `pytest_sessionfinish`, is reported too: only the hooks pytest calls as it
    /// registers a plugin, such as `pytest_configure`, are known to run before. So is a write
    /// some runs may not make: a call a hook may not make each time it runs, one on a value that
    /// may not be the configuration, one passing one of several literals, and one made through a
    /// hook, a function or a plugin a run may not read, as a hook defined under an `if` is.
    ///
    /// A pattern a hook adds that is read collects what it names, and what pytest passes the
    /// tests it collects is checked. A pattern that cannot be read adds nothing: no function or
    /// class is taken to be a test for it, and the tests it names are not checked.
    ///
    /// ## Why is this bad?
    /// pytest may collect tests by the pattern, and what it passes them is not checked against
    /// their bodies.
    ///
    /// ## Example
    ///
    /// ```py
    /// # conftest.py
    /// import os
    ///
    /// def pytest_configure(config):
    ///     config.addinivalue_line("python_functions", os.environ["PREFIX"])  # warning
    /// ```
    ///
    /// Write the pattern as a literal, or in the configuration file.
    pub(crate) static UNREADABLE_NAMING_PATTERN = {
        summary: "detects a pattern a pytest hook adds to the options tests are collected by that cannot be read",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks a literal regular expression passed to the `re` module: that it
    /// compiles at all, and that every group a match is asked for exists in it.
    ///
    /// ## Why is this bad?
    /// The stubs type every `re` pattern as a plain `str`, so a pattern that
    /// `re.compile` rejects, or a `m.group(3)` on a pattern with two groups,
    /// only fails once the line runs.
    ///
    /// ## Example
    ///
    /// ```py
    /// import re
    ///
    /// re.compile("(")  # error: missing ), unterminated subpattern at position 0
    ///
    /// if m := re.match("(a)(b)", "ab"):
    ///     m.group(3)  # error: No such group: 3
    /// ```
    pub(crate) static INVALID_REGEX = {
        summary: "detects an invalid regular expression or a reference to a group it has not got",
        status: LintStatus::stable("0.0.1-alpha.36"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks a pytest test or fixture parameter that resolves to no known
    /// fixture, and a fixture's name written as a string where pytest looks
    /// it up as it looks up a parameter of that name: an argument of a
    /// `usefixtures` mark, and the argument of `request.getfixturevalue`
    /// called on the `request` pytest gives a test or a fixture.
    ///
    /// ## Why is this bad?
    /// pytest fails such a request with a "fixture not found" error, as it
    /// sets the test up, or for `getfixturevalue`, as the call runs. A renamed
    /// or misspelled fixture leaves a request that no provider satisfies.
    ///
    /// `getfixturevalue` raises `FixtureLookupError`, which code may catch, so
    /// a call is reported only where that certainly fails the test: the call
    /// runs whenever the function runs on past what comes before it, in no
    /// `try` or `with`, and the test may not be marked `xfail`. A string is
    /// not reported for a test whose marks may come from something besides the
    /// marks written on it, such as a decorator or a module that applies a
    /// `parametrize` mark to it. A fixture declared with `params` that the test
    /// does not parametrize, as what the test asks for before it runs shows, is
    /// reported too, as pytest refuses to set it up.
    ///
    /// ## Plugins
    /// A fixture can come from a plugin rather than the project: pytest's own
    /// plugins, the `pytest11` entry points of the installed distributions,
    /// and the plugins `-p` in the configuration's `addopts` or a
    /// `pytest_plugins` names. Those are searched too, and a `-p no:<name>`
    /// or `--disable-plugin-autoload` in `addopts` is honored.
    ///
    /// Nothing is reported for an argument that something this check cannot
    /// read may supply: a plugin that does not resolve or computes its
    /// `pytest_plugins` or its fixtures, a `pytest_generate_tests` hook that
    /// may parametrize that name, an import or assignment of that name in the
    /// module or a `conftest.py`, a fixture declared inside a function of a
    /// plugin, the module or a `conftest.py` that may be bound under that
    /// name, or a decorator that is not a pytest mark.
    ///
    /// A hook parametrizes only the names its `metafunc.parametrize(...)`
    /// calls spell, unless it passes `metafunc` itself on or reads attributes
    /// of it other than `fixturenames`, `definition` and `config`. A name
    /// parametrized with `indirect=True` still needs a fixture.
    ///
    /// Reading `metafunc.definition` or `metafunc.config`, even to pass them
    /// on, is assumed to parametrize nothing. Through private API the test
    /// item and the configuration can add fixtures, but so can the ones every
    /// other hook receives, and those are not taken to add any either.
    ///
    /// A fixture declared inside a function may be bound under the name its
    /// decorator gives it, under a name its f-string name matches, or under
    /// any name when it is given none or a name that is not literal text.
    ///
    /// Fixtures a plugin registers while it runs cannot be seen, and neither
    /// can the environment or command line pytest is run with.
    ///
    /// ## Example
    ///
    /// ```py
    /// def test_thing(no_such_fixture) -> None:  # requests an unknown fixture
    ///     ...
    ///
    /// @pytest.mark.usefixtures("no_such_fixture")  # so does this mark
    /// def test_marked(request) -> None:
    ///     request.getfixturevalue("no_such_fixture")  # and this call
    /// ```
    pub(crate) static UNKNOWN_FIXTURE = {
        summary: "detects a pytest fixture request that resolves to no known fixture",
        status: LintStatus::stable("0.0.1-alpha.36"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks the `@pytest.mark.parametrize` marks of a test, its own and those of the classes and
    /// the module it is collected under, for what pytest refuses as it collects the test:
    ///
    /// - a name the test does not use
    /// - a value set of other than as many values as there are names, or one that is no sequence
    /// - a name given twice, by one mark or by two
    /// - `request`, the name of pytest's own fixture
    /// - an `ids` list of other than as many ids as there are value sets
    /// - `pytest.HIDDEN_PARAM` hiding the ids of more than one value set
    /// - an `indirect` list naming a name the mark does not pass
    /// - a `pytest.param` given a `usefixtures` mark
    /// - what the configuration refuses: two value sets given one id under
    ///   `strict_parametrization_ids`, a value too long for an id under
    ///   `parametrize_long_str_id_strategy = disallow`, and no value sets at all under
    ///   `empty_parameter_set_mark = fail_at_collect`
    ///
    /// A test uses the names it asks the fixtures for, those its `usefixtures`
    /// marks and the autouse fixtures that serve it give, those a
    /// `pytest_generate_tests` hook adds to `metafunc.fixturenames`, and those
    /// the fixtures of any of these ask for in turn. A name is reported only
    /// when every name the test may use can be read. Anything else is reported only when every
    /// value it is made of is written out, so that nothing that runs before pytest may change it.
    ///
    /// A mark is read only where nothing may change it before pytest applies it: its arguments are
    /// written where it is applied, rather than in a mark a variable holds, no
    /// `pytest_generate_tests` hook that may change the marks of `metafunc.definition` serves the
    /// test, and the module or class body that binds the test or its classes gives them no mark
    /// beyond their decorators, nor uses them in a way that may change their marks. Nothing is reported for a test pytest may not collect, or may collect in its own
    /// way: one only some paths bind, one of a module whose import may skip, one a falsy `__test__`
    /// may leave out, a generator test, or one of a module a collection hook, a
    /// `pytest_pycollect_makemodule` or `pytest_pycollect_makeitem` hook or `-p no:python` may
    /// collect otherwise. A mark's error is reported once, at the mark, whichever tests it is
    /// raised for.
    ///
    /// ## Why is this bad?
    /// pytest fails the collection of the module the test is in, or of the class it is collected
    /// under, and so runs none of its tests. This happens only when the tests are collected.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.mark.parametrize("a, b", [(1, 2), (3,)])  # error: row has 1 value, expected 2
    /// def test_add(a: int, b: int) -> None:
    ///     ...
    ///
    /// @pytest.mark.parametrize("x", [1, 2], ids=["one"])  # error: 1 id for 2 value sets
    /// def test_ids(x: int) -> None:
    ///     ...
    /// ```
    pub(crate) static INVALID_PARAMETRIZE = {
        summary: "detects a pytest `parametrize` mark that pytest fails to collect",
        status: LintStatus::stable("0.0.1-alpha.36"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a pytest mark applied to a fixture, above or below `@pytest.fixture`, where
    /// the installed pytest is 9.0 or later. A fixture is checked where importing its module
    /// certainly defines it: at the top of the module or of a class body in it, outside any other
    /// statement, in a module whose import may not skip.
    ///
    /// ## Why is this bad?
    /// A mark does nothing to a fixture, and pytest 9 refuses one as it is applied: importing the
    /// module fails, and pytest runs none of the tests that need it. pytest 8 warns instead.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.mark.usefixtures("database")  # error: [marked-fixture]
    /// @pytest.fixture
    /// def user(): ...
    /// ```
    pub(crate) static MARKED_FIXTURE = {
        summary: "detects a pytest mark applied to a fixture",
        status: LintStatus::stable("0.0.4"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a pytest mark that pytest refuses by its name as it imports a test module: one
    /// no marker is registered for under strict markers, which `--strict-markers` or `--strict`
    /// in `addopts` before pytest 9.0, and the `strict_markers` or `strict` option from 9.0,
    /// turn on, a misspelling of `parametrize`, which pytest refuses whatever its options say,
    /// and a name that starts with `_`. A mark is checked where importing the module certainly
    /// makes it from pytest's own `pytest.mark`: in a decorator, a parameter's default, a class's
    /// bases or an assignment at the top of the module or of a class body in it, outside any
    /// other statement, where nothing pytest imports before it is configured imports the module.
    ///
    /// The markers are those pytest registers, those the `markers` option of the configuration
    /// gives, and those the hooks of every plugin and `conftest.py` a run may load register with
    /// `config.addinivalue_line("markers", ...)`. Every use a hook makes of the configuration,
    /// the plugin manager or the parser is read, and where one cannot be read, or code writes the
    /// private state of `pytest.mark`, or `addopts` gives `--confcutdir`, no mark is reported for
    /// its name.
    ///
    /// ## Why is this bad?
    /// Importing the module fails, and pytest collects none of its tests. Without strict
    /// markers pytest only warns of an unregistered mark, which this rule leaves alone.
    ///
    /// ## Example
    ///
    /// ```toml
    /// [tool.pytest.ini_options]
    /// addopts = "--strict-markers"
    /// markers = ["slow: tests that take long"]
    /// ```
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.mark.slo  # error: [unknown-mark]
    /// def test_import() -> None: ...
    /// ```
    pub(crate) static UNKNOWN_MARK = {
        summary: "detects a pytest mark pytest refuses by its name",
        status: LintStatus::stable("0.0.4"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a pytest fixture that requests a fixture of a narrower scope than its own, such
    /// as a `session` fixture requesting a `function` one. The request is looked up as pytest
    /// looks it up for every test that may use the fixture, so a fixture that overrides the one
    /// the declaration sees counts for the tests that see the override, and every fixture the
    /// request may resolve to has to be narrower.
    ///
    /// A scope is read only where it is written as one string literal, or as a value whose type
    /// is one. A scope a callable decides is not known until pytest registers the fixture. A
    /// fixture that a `parametrize` mark passes a parameter indirectly is set up with the mark's
    /// scope instead, which may be narrower, and is not checked, and neither is a fixture of a
    /// module that is neither a test module nor a `conftest.py`, whose tests may be anywhere.
    ///
    /// A fixture no test uses is checked too, as a function nothing calls is: it fails whenever a
    /// test comes to use it.
    ///
    /// ## Why is this bad?
    /// A fixture is set up once for its whole scope, so it cannot use a value that pytest makes
    /// afresh for a narrower one. pytest fails every test that uses the fixture with a
    /// `ScopeMismatch` as it sets the fixture up.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.fixture
    /// def user() -> str:
    ///     return "alice"
    ///
    /// @pytest.fixture(scope="session")
    /// def database(user: str) -> None:  # error: [fixture-scope-mismatch]
    ///     ...
    /// ```
    pub(crate) static FIXTURE_SCOPE_MISMATCH = {
        summary: "detects a pytest fixture requesting a fixture of a narrower scope",
        status: LintStatus::stable("0.0.6"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for pytest fixtures that request each other in a cycle, and for a fixture that
    /// requests its own name with no fixture of that name further out for it to override.
    ///
    /// A fixture that requests its own name is given the fixture of that name it overrides: one
    /// in a `conftest.py` further out, or a plugin's. That is not a cycle. pytest counts the
    /// fixtures of a name that are being set up already, so a request of a name whose every
    /// fixture is being set up already is refused, however the fixtures in between are reached.
    ///
    /// Requests are looked up as pytest looks them up for every test that may use the fixture.
    /// pytest blames the request that leads back to the first fixture of the cycle a test asks
    /// for, which depends on the test, so every request on the cycle is reported. A request that
    /// leads into a cycle from outside it is not. A request that something other than a fixture
    /// may supply, such as a `parametrize` mark or a `pytest_generate_tests` hook, a plugin's
    /// fixture, and a fixture whose parameters are not known are never taken to be part of one.
    /// There is no fixture of a name further out only where a request of the name would be
    /// reported as `unknown-fixture`: a plugin that a `conftest.py` registers as pytest runs, or
    /// one that cannot be read, may provide one.
    ///
    /// A fixture no test uses is checked too, as a function nothing calls is: it fails whenever a
    /// test comes to use it.
    ///
    /// ## Why is this bad?
    /// None of the fixtures can be set up. pytest fails every test that uses one of them with a
    /// "recursive dependency" error as it sets the test up.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.fixture
    /// def ping(pong): ...  # error: [cyclic-fixture-dependency]
    ///
    /// @pytest.fixture
    /// def pong(ping): ...  # error: [cyclic-fixture-dependency]
    /// ```
    pub(crate) static CYCLIC_FIXTURE_DEPENDENCY = {
        summary: "detects pytest fixtures that request each other in a cycle",
        status: LintStatus::stable("0.0.6"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for `request.param` read off the `request` pytest gives a test, or a fixture that
    /// pytest never passes a parameter: one that declares no `params`, and that no `parametrize`
    /// mark of any test passes a parameter with `indirect`.
    ///
    /// A fixture is checked only where every test of the project that may parametrize it is read,
    /// as for the type of `request.param`, so a fixture of a module that is neither a test module
    /// nor a `conftest.py`, whose tests may be anywhere, is not. A read is reported only where it
    /// certainly fails the test: it runs whenever the function runs on past what comes before it,
    /// outside any `try` and any `with`, which a check such as `hasattr(request, "param")` would
    /// have it be in, and pytest may neither skip the test nor expect it to fail, as a `skip`,
    /// `skipif` or `xfail` mark has it do. A fixture is reported only where no test that may use
    /// it may be skipped or expected to fail.
    ///
    /// ## Why is this bad?
    /// pytest sets `request.param` only for a fixture it passes a parameter. The read raises
    /// `AttributeError: 'SubRequest' object has no attribute 'param'`, which fails every test
    /// that uses the fixture as pytest sets it up.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.fixture
    /// def number(request) -> int:
    ///     return request.param  # error: [missing-request-param]
    /// ```
    pub(crate) static MISSING_REQUEST_PARAM = {
        summary: "detects `request.param` read where pytest passes no parameter",
        status: LintStatus::stable("0.0.6"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for calls of a name that certainly holds a pytest fixture: every binding of it that
    /// may reach the call is a function `@pytest.fixture` decorates, or the result of applying the
    /// decorator by calling it.
    ///
    /// A call is reported only where it certainly fails a test: in the body of a test or a
    /// fixture, where it runs whenever the function runs on past what comes before it, outside any
    /// `try` and any `with`, whose handlers or context manager may catch what it raises, and where
    /// pytest may neither skip the test nor expect it to fail, as `missing-request-param` reads a
    /// `request.param`. A call in any other function, which may never be called, is not.
    ///
    /// ## Why is this bad?
    /// What `@pytest.fixture` gives back fails the test whenever it is called, with
    /// `Failed: Fixture "user" called directly`, an exception `except Exception` does not catch. A
    /// test or a fixture gets a fixture's value by requesting it as a parameter.
    ///
    /// ## Example
    ///
    /// ```py
    /// import pytest
    ///
    /// @pytest.fixture
    /// def user() -> str:
    ///     return "alice"
    ///
    /// def test_user():
    ///     name = user()  # error: [direct-fixture-call]
    ///     assert name == "alice"
    /// ```
    ///
    /// Use instead:
    ///
    /// ```py
    /// def test_user(user):
    ///     assert user == "alice"
    /// ```
    pub(crate) static DIRECT_FIXTURE_CALL = {
        summary: "detects calls of a pytest fixture",
        status: LintStatus::stable("0.0.6"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython `once` callback parameter that a function body may
    /// call more than once — two unconditional calls, or a call inside a loop.
    ///
    /// ## Why is this bad?
    /// A `once` callback must be called exactly once. Calling it again — or in a
    /// loop that may run more than once — breaks that contract.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f(once done: () -> None):
    ///     for _ in range(3):
    ///         done()  # error: `done` may be called more than once
    /// ```
    pub(crate) static ONCE_CALLED_TWICE = {
        summary: "detects a `once` callback that may be called more than once",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a `return` in a trailing-lambda block whose callback is **not**
    /// `once`.
    ///
    /// ## Why is this bad?
    /// A block bound to a `once` callback runs exactly once, like a `with` body,
    /// so its `return` may target the enclosing function. A non-`once` callback
    /// may run any number of times (or not at all), so the block is an ordinary
    /// closure — a `return` would leave the block, not the enclosing scope, which
    /// is almost never what the caller intends.
    ///
    /// A `break` / `continue` that would leave the block is already reported as
    /// being outside a loop (the block is a function scope), so this lint covers
    /// only `return`.
    ///
    /// ## Example
    ///
    /// ```by
    /// def each(items: list[int], fn: (int) -> None): ...
    ///
    /// def find(items: list[int]) -> int:
    ///     each(items):
    ///         return it  # error: `return` in a non-`once` block leaves the block
    ///     return -1
    /// ```
    pub(crate) static TRAILING_LAMBDA_CONTROL_FLOW = {
        summary: "detects non-local control flow in a non-`once` trailing-lambda block",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython narrowing return annotation whose place doesn't exist.
    ///
    /// ## Why is this bad?
    /// `-> asserts x` and `-> x is T` name the place a call narrows. The name is
    /// resolved against the function's parameters, and otherwise against the places
    /// visible where the guard is written. A name that is neither — a typo, or a
    /// parameter that was later renamed — silently narrows nothing at every call site.
    ///
    /// ## Example
    ///
    /// ```by
    /// def check(value: int | None) -> asserts values:  # error: `values` is nothing
    ///     assert value
    /// ```
    pub(crate) static UNRESOLVED_NARROWING_GUARD = {
        summary: "detects a narrowing return annotation that names no place",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a call to a basedpython assertion guard whose result is used as a value.
    ///
    /// ## Why is this bad?
    /// An assertion guard narrows once it *returns*, so it is written as a statement:
    /// `check(x)`. Its value is `None` — it raises when the assertion doesn't hold — so
    /// testing that value (`if check(x):`) or binding it (`ok = check(x)`) never gets the
    /// narrowing, and the test is always false.
    ///
    /// ## Example
    ///
    /// ```by
    /// def check(x: int | None) -> asserts x:
    ///     assert x
    ///
    /// def f(a: int | None):
    ///     if check(a):  # error: the guard narrows as a statement, not as a test
    ///         ...
    /// ```
    pub(crate) static NARROWING_GUARD_AS_VALUE = {
        summary: "detects an assertion guard whose result is used as a value",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that a function with a basedpython assertion guard establishes what it asserts
    /// wherever it returns.
    ///
    /// ## Why is this bad?
    /// `-> asserts x` tells every caller that `x` is truthy once the call has returned, and each
    /// call narrows its argument on the strength of that. A body that can return without having
    /// established it — by falling off its end, or through a `return` — narrows the caller's
    /// argument to something it may not be.
    ///
    /// ## Example
    ///
    /// ```by
    /// def check(x: int | None) -> asserts x:  # error: `x` can still be `0` here
    ///     if x is None:
    ///         raise ValueError
    /// ```
    ///
    /// Use instead:
    ///
    /// ```by
    /// def check(x: int | None) -> asserts x:
    ///     assert x
    /// ```
    pub(crate) static UNESTABLISHED_ASSERTION_GUARD = {
        summary: "detects an assertion guard its function can return without establishing",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that a module described by a stub defines every public member the stub declares,
    /// and that each class the stub declares has every member the stub gives it.
    ///
    /// ## Why is this bad?
    /// Importers of a module that has a stub are typed by the stub, so they are told the member
    /// exists. If the module never defines it, the import or the attribute access type-checks and
    /// then fails at runtime.
    ///
    /// What a stub declares only for a type checker is not expected of the module: private names,
    /// anything `@type_check_only`, type variables, type aliases, `__all__`, and a `__getattr__`
    /// saying there are attributes the stub does not list. Nor is anything a module- or
    /// class-level `__getattr__` could supply, or a class member the runtime class inherits.
    ///
    /// The runtime module's own definitions are read from its source, so a member it creates in
    /// a way its source does not show (through `globals()`, `setattr` or `exec`) is reported as
    /// missing.
    ///
    /// ## Example
    ///
    /// ```pyi
    /// # m.pyi
    /// def f() -> None: ...
    /// def g() -> None: ...
    /// ```
    ///
    /// ```python
    /// # m.py: error: `g` is declared by the stub but not defined here
    /// def f():
    ///     pass
    /// ```
    pub static MISSING_RUNTIME_MEMBER = {
        summary: "detects a member a stub declares that the module it describes does not define",
        status: LintStatus::stable("0.0.3"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that every public member of a module described by a stub, and of each class the
    /// stub declares, is declared by the stub.
    ///
    /// ## Why is this bad?
    /// Importers are typed by the stub, so a member the stub leaves out is one they are told does
    /// not exist, though the module defines it. That is often deliberate: a stub describes the
    /// supported interface, and a module's other public names are implementation details. So this
    /// rule is disabled by default; enable it for a module whose stub is meant to be complete.
    ///
    /// A member is public when its name has no leading underscore and it is not a dunder, and
    /// where the module defines `__all__`, when `__all__` lists it. An import counts only when
    /// `__all__` lists it, and a type variable or type alias does not count.
    ///
    /// ## Example
    ///
    /// ```pyi
    /// # m.pyi
    /// def f() -> None: ...
    /// ```
    ///
    /// ```python
    /// # m.py
    /// def f(): ...
    /// def g(): ...  # error: `g` is not declared by the stub
    /// ```
    pub(crate) static MISSING_STUB_MEMBER = {
        summary: "detects a public member of a module that its stub does not declare",
        status: LintStatus::stable("0.0.3"),
        default_level: Level::Ignore,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that a function a stub declares accepts every call the stub accepts and returns what
    /// the stub says it returns: each parameter the stub declares can be passed as the stub
    /// declares it (by position, by keyword, or left out where the stub gives it a default), every
    /// parameter the stub does not declare can be left out, a parameter annotation accepts what
    /// the stub's does, and a return annotation promises no more than the stub's.
    ///
    /// A function the stub overloads is held to every overload in the code that runs, as the
    /// implementation of overloads is.
    ///
    /// ## Why is this bad?
    /// Importers are typed by the stub, so a call the stub accepts is one they may make. A
    /// function that cannot take it fails at runtime, and a return value of another type reaches
    /// code that was checked against the stub's.
    ///
    /// A parameter or return type the function leaves unannotated takes the stub's, so only the
    /// annotations the function writes can disagree with it.
    ///
    /// ## Example
    ///
    /// ```pyi
    /// # m.pyi
    /// def f(a: int, b: str = ...) -> int: ...
    /// ```
    ///
    /// ```python
    /// # m.py
    /// def f(a: str, b) -> object:  # error: three times
    ///     ...
    /// ```
    pub(crate) static INCOMPATIBLE_STUB_SIGNATURE = {
        summary: "detects a function whose signature is incompatible with its stub's",
        status: LintStatus::stable("0.0.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that a module variable or class attribute annotated in a module described by a stub
    /// has the type the stub declares for it.
    ///
    /// ## Why is this bad?
    /// Importers are typed by the stub: they read the stub's type from the variable and may
    /// assign it values of that type. A variable declared with another type holds values the
    /// importers were not told about, or is handed values the module does not expect.
    ///
    /// A variable the module leaves unannotated is declared by the stub, so its assignments are
    /// checked as any declared variable's are.
    ///
    /// ## Example
    ///
    /// ```pyi
    /// # m.pyi
    /// x: int
    /// ```
    ///
    /// ```python
    /// # m.py
    /// x: str = ""  # error: `str` is not the stub's `int`
    /// ```
    pub(crate) static INCOMPATIBLE_STUB_ATTRIBUTE = {
        summary: "detects a variable annotated with a type incompatible with its stub's",
        status: LintStatus::stable("0.0.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that a class a stub declares inherits from every class the stub lists as a base.
    ///
    /// ## Why is this bad?
    /// Importers are typed by the stub, so an instance of the class is accepted wherever one of
    /// the stub's bases is, and `isinstance` against a base is taken to be true. A class that does
    /// not inherit from it fails both at runtime.
    ///
    /// Protocol bases are structural and are not checked, and nor is a base the stub defines for
    /// itself with no runtime class to compare against, or a class with a decorator, which may
    /// replace it with a class of other bases.
    ///
    /// ## Example
    ///
    /// ```pyi
    /// # m.pyi
    /// class E(ValueError): ...
    /// ```
    ///
    /// ```python
    /// # m.py
    /// class E(Exception): ...  # error: `E` does not inherit from `ValueError`
    /// ```
    pub(crate) static INCOMPATIBLE_STUB_BASES = {
        summary: "detects a class that does not inherit from the bases its stub declares",
        status: LintStatus::stable("0.0.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that an operator dunder of a `.py` class tests its operand before it returns a
    /// value with it, or raises.
    ///
    /// ## Why is this bad?
    /// Python calls `__add__`, `__eq__` and the other operator dunders with whatever the other
    /// operand is. An operand outside what the parameter's annotation can tell apart at runtime
    /// is read as handed back with `NotImplemented`, so that python asks the other operand next,
    /// and the type of `a + b` is worked out on the strength of that. A method that returns a
    /// value for such an operand answers an operation that was typed as answered somewhere else.
    ///
    /// A `.by` operator dunder is lowered with the test, so this only applies to a `.py` one, and
    /// only while `analysis.checked-operator-operands` is enabled.
    ///
    /// ## Example
    ///
    /// ```python
    /// class Money:
    ///     def __add__(self, other: "Money") -> "Money":
    ///         return Money()  # error: `other` may be outside `Money` here
    /// ```
    ///
    /// Use instead:
    ///
    /// ```python
    /// class Money:
    ///     def __add__(self, other: "Money") -> "Money":
    ///         if not isinstance(other, Money):
    ///             return NotImplemented
    ///         return Money()
    /// ```
    pub(crate) static UNGUARDED_OPERAND = {
        summary: "detects an operator dunder that returns a value for an operand it hasn't tested",
        status: LintStatus::stable("0.0.2"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks that an operator dunder a subclass has, which python asks where code typed against an
    /// ancestor expects another dunder, answers as that dunder does: a reflected dunder
    /// (`__radd__`, `__gt__`, ...) asked before the ancestor's own, an in-place dunder
    /// (`__iadd__`, ...) the ancestor doesn't have, and an override that takes operands the
    /// overridden dunder hands back.
    ///
    /// ## Why is this bad?
    /// When the right operand's class is a subclass of the left operand's, python asks the right
    /// operand first: for a binary operator where the subclass answers the reflected dunder
    /// differently, and for a comparison even where it inherits it. Code typed against the
    /// ancestor can't see that coming: `a1 + a2`, with both typed `A`, is what `A.__add__`
    /// returns, but a `B` in `a2` answers with `B.__radd__`. So the reflected dunder has to return
    /// what the ancestor's dunder returns, or hand the operand back with `NotImplemented`, after
    /// which python asks the ancestor's dunder.
    ///
    /// The check applies to a reflected dunder a class inherits too: in `class C(B, A)`,
    /// `B.__radd__` answers `A() + C()` before `A.__add__`. A class whose own `__lt__` and
    /// `__gt__` disagree is reported unless it is `@final`, since a subclass asks its inherited
    /// `__gt__` first.
    ///
    /// Likewise `x += y` asks `x`'s `__iadd__`, and only without one `x.__add__`. A class that adds
    /// an `__iadd__` to an ancestor without one has to take only what the ancestor's `__add__`
    /// takes, and answer as it does.
    ///
    /// And an operand an ancestor's dunder hands back is answered by what python asks next, so an
    /// operator dunder override may take only what the dunder it overrides takes, though the
    /// ordinary override check allows a wider parameter.
    ///
    /// ## Example
    ///
    /// ```python
    /// class A:
    ///     def __add__(self, other: object) -> int:
    ///         return 1
    ///
    /// class B(A):
    ///     def __radd__(self, other: object) -> str:  # error: `A.__add__` answers `int`
    ///         return "s"
    /// ```
    ///
    /// Use instead:
    ///
    /// ```python
    /// class A:
    ///     def __add__(self, other: object) -> int:
    ///         return 1
    ///
    /// class B(A):
    ///     def __radd__(self, other: object) -> int:
    ///         return 2
    /// ```
    pub(crate) static INVALID_OPERATOR_OVERRIDE = {
        summary: "detects an operator dunder of a subclass that python asks in place of an ancestor's, and that answers differently",
        status: LintStatus::stable("0.0.2"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a class with a `__get__` whose base has none, where reading a value of the class
    /// doesn't give a value of the base.
    ///
    /// ## Why is this bad?
    /// Python looks for a `__get__` on the class of a value stored in a class. Where it finds one,
    /// reading the attribute gives what `__get__` returns, and otherwise the value itself. So a
    /// subclass that adds a `__get__` changes what is read from an attribute typed as its base.
    ///
    /// A class that defines no `__get__` is treated as having one that returns the value itself. A
    /// subclass's `__get__` has to accept a read through any instance and through the class, and
    /// return a value of the base's type. A class with no base but `object` is not checked.
    ///
    /// The class itself is a value too, read through the `__get__` of its metaclass. So a class
    /// whose metaclass has one is checked against each base whose metaclass has none.
    ///
    /// ## Example
    ///
    /// ```python
    /// class A:
    ///     size: int = 1
    ///
    /// class B(A):
    ///     def __get__(self, instance: object, owner: type) -> int:  # error: not an `A`
    ///         return 1
    ///
    /// class C:
    ///     a: A = B()
    ///
    /// C().a.size  # AttributeError: 'int' object has no attribute 'size'
    /// ```
    ///
    /// Return a value of the base's type instead, or don't inherit from the base:
    ///
    /// ```python
    /// class A:
    ///     size: int = 1
    ///
    /// class B(A):
    ///     def __get__(self, instance: object, owner: type) -> A:
    ///         return A()
    /// ```
    pub(crate) static INVALID_DESCRIPTOR_OVERRIDE = {
        summary: "detects a `__get__` that changes what an attribute typed as a base reads as",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a trailing-lambda block whose callback's declared return type
    /// does not accept `None`.
    ///
    /// ## Why is this bad?
    /// A trailing-lambda block lowers to a function that returns `None` (in a
    /// `once` block a `return` targets the *enclosing* function, not the block).
    /// A callback whose return type does not accept `None` — `int`, `str`, … —
    /// can never be satisfied by the block. A return type that merely accepts
    /// `None` (`None` itself, `int | None`, `object`) is fine; other non-`None`
    /// return types are not yet supported.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f(a: (int) -> str):  # callback returns `str`
    ///     print(a(1))
    ///
    /// f:  # error: the block returns `None`, not `str`
    ///     print(it)
    /// ```
    pub(crate) static TRAILING_LAMBDA_RETURN_TYPE = {
        summary: "detects a trailing-lambda callback whose return type does not accept `None`",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a trailing-lambda block and its callback disagreeing about
    /// what the call passes: a callback that takes arguments the block has no
    /// parameter for, and a body that reads an `it` the callback never fills.
    ///
    /// ## Why is this bad?
    /// A block binds one argument, as `it` — plus its callback's implicit
    /// receiver, which the body spells `self` and reads members off
    /// unqualified. A callback that takes more than that, or takes a variadic
    /// parameter, passes arguments the block cannot name, and would be called
    /// with more arguments than it declares.
    ///
    /// The other direction is a callback that passes nothing. The block still
    /// has its `it` parameter — the lambda the lowering writes always declares
    /// one, so `it` inside the block always means that parameter and never an
    /// outer name — but a callback invoked as `fn()` leaves it at its `None`
    /// default, so reading it reads a value the call never sent.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f(a: (int, str) -> None):
    ///     a(1, "two")
    ///
    /// f:  # error: the block binds only `it`, so `"two"` has nowhere to go
    ///     print(it)
    ///
    /// def g(a: () -> None):
    ///     a()
    ///
    /// g:
    ///     print(it)  # error: `g`'s callback passes nothing for `it`
    /// ```
    pub(crate) static TRAILING_LAMBDA_PARAMETERS = {
        summary: "detects a trailing-lambda block and its callback disagreeing about what is passed",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a trailing-lambda block inside a loop that captures a loop
    /// variable while its callee's callback parameter is **not** a borrow
    /// (`local` / `once`).
    ///
    /// ## Why is this bad?
    /// A trailing-lambda block lowers to a closure that captures the loop variable
    /// by reference. If the callee is a borrow (`local` / `once`), it runs the
    /// block synchronously — the variable still holds this iteration's value. But
    /// a non-borrow callee may store the block and call it after the loop has
    /// advanced, at which point every deferred call sees the loop variable's final
    /// value — the classic late-binding trap.
    ///
    /// This is the type-aware complement to ruff's syntactic `B023`, which cannot
    /// resolve the callee's marker. An opaque callee (not a resolvable function or
    /// bound method) is left alone.
    ///
    /// ## Example
    ///
    /// ```by
    /// def defer(fn: () -> None):  # not a borrow — may keep `fn`
    ///     _saved.append(fn)
    ///
    /// for x in [1, 2, 3]:
    ///     defer:
    ///         print(x)  # error: captures loop variable `x`
    /// ```
    pub(crate) static ESCAPING_LOOP_VARIABLE = {
        summary: "detects a trailing-lambda block capturing a loop variable with a non-borrow callee",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for a value that is not deeply immutable being placed in `basedpython_ui` state: the
    /// initial value of `state(...)` / `State(...)`, the elements of `state_list(...)` / `StateList(...)`,
    /// the value computed by `derived(...)` / `remember(...)`, a value assigned to a `State`'s `.value`,
    /// appended to or inserted into a `StateList`, stored into a `StateDict`, or given to `provide(...)`.
    ///
    /// ## Why is this bad?
    ///
    /// A `State` notifies its readers when it is *assigned*. A change made *inside* the held value —
    /// `items.append(1)` on a held `list`, a field written on a held plain class — notifies nobody, so the
    /// ui keeps showing the old value until something unrelated recomposes it. The runtime refuses such a
    /// value with a `TypeError`; this check reports it at the source.
    ///
    /// A value is deeply immutable when nothing reachable from it can change: the scalars, enum members, a
    /// `tuple` or `frozenset` of immutable elements, a `frozen data class` or `NamedTuple` of immutable
    /// fields, a type object, a callable, or one of the framework's own observables (`State`, `StateList`,
    /// `StateDict`, `Derived`, `Ambient`).
    ///
    /// ## Examples
    ///
    /// ```by
    /// from basedpython_ui import composable, state, state_list
    ///
    /// frozen data class Todo:
    ///     title: str
    ///
    /// @composable
    /// def App():
    ///     let items = state([1, 2])           # error: `list[int]` cannot be held in state
    ///     let names = state((1, 2))           # ok: a tuple of immutables
    ///     let todos = state_list([Todo("a")]) # ok: an observable list of frozen records
    /// ```
    pub(crate) static MUTABLE_STATE_VALUE = {
        summary: "detects a mutable value held in basedpython-ui state",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for an in-place mutation written inside a `basedpython_ui` composable — in its body, in a
    /// `once` content block written in it, or in a handler block, lambda or nested `def` written in it: a
    /// mutating method call (`append`, `extend`, `insert`, `pop`, `remove`, `clear`, `sort`, `reverse`,
    /// `update`, `setdefault`, `popitem`, `add`, `discard`, …) on a builtin mutable container, an in-place
    /// operator (`+=`, `|=`, …) on one, a subscript store or delete on one, or an attribute store on an
    /// instance of a class that is not frozen and not an observable.
    ///
    /// A container the same body creates itself — bound to a display, a comprehension or a constructor
    /// call — is a fresh local, and mutating it is allowed.
    ///
    /// ## Why is this bad?
    ///
    /// A composition re-runs when an observable it read is written. A `list` or a plain object is not
    /// observable: mutating it in place changes what the ui *should* show without telling the runtime,
    /// so the change is not seen until something unrelated recomposes the scope. Mutate a `StateList` /
    /// `StateDict`, or rebuild an immutable value and assign it to a `State`, and the change notifies.
    ///
    /// ## Examples
    ///
    /// ```by
    /// from basedpython_ui import composable, state_list, Button
    ///
    /// @composable
    /// def TodoList(items: list[str]):
    ///     Button("add"):
    ///         items.append("x")     # error: mutates `list[str]` in place
    ///
    /// @composable
    /// def Observed():
    ///     let items = state_list(["a"])
    ///     Button("add"):
    ///         items.append("x")     # ok: a `StateList` write notifies its readers
    /// ```
    pub(crate) static SILENT_MUTATION = {
        summary: "detects an in-place mutation a basedpython-ui composition cannot observe",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for a write to `basedpython_ui` state made while a composition is running: in a composable's
    /// body or in a `once` content block written in it, an assignment to a `State`'s `.value` (plain or
    /// augmented), a call to `State.set` / `State.update`, or a mutating call, subscript store or delete
    /// on a `StateList` / `StateDict`.
    ///
    /// Writes made from a handler block, a lambda, a nested `def` or an effect block are not in
    /// composition: those run later, in response to an event, and are the right place for them.
    ///
    /// ## Why is this bad?
    ///
    /// Composition is a pure description of the ui for the current state. A write made while composing
    /// invalidates the very scope being composed (or one already composed this frame), which would loop
    /// or show a frame that is half old and half new. The runtime raises `CompositionError` before
    /// applying such a write; this check reports it at the source.
    ///
    /// ## Examples
    ///
    /// ```by
    /// from basedpython_ui import composable, state, Button, Text
    ///
    /// @composable
    /// def Counter():
    ///     let count = state(0)
    ///     count.value = 1           # error: written while `Counter` is composing
    ///     Text(f"{count.value}")
    ///     Button("+"):
    ///         count.value += 1      # ok: a handler runs after composition
    /// ```
    pub(crate) static STATE_WRITE_IN_COMPOSITION = {
        summary: "detects a basedpython-ui state write made while composing",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for a `basedpython_ui` slot — `state`, `state_list`, `state_dict`, `derived`, `remember`,
    /// `launched_effect`, `disposable_effect`, `side_effect` — created under a condition in a composable:
    /// inside an `if`, `for`, `while`, `try` or `match`, inside a comprehension, or inside a block that is
    /// not a `once` content block (a handler block, a lambda, a nested `def`).
    ///
    /// ## Why is this bad?
    ///
    /// A slot lives as long as its enclosing composition scope and is identified by its call site, so a
    /// conditional slot is created when the condition first holds and disposed — its state lost, its
    /// effect cancelled — as soon as it stops holding. That is rarely what the code means: state that
    /// should outlive a condition belongs above it, and a slot created from a handler has no scope to live
    /// in at all. The runtime keys slots by call site, so this is safe at runtime; the check makes the
    /// lifetime visible.
    ///
    /// ## Examples
    ///
    /// ```by
    /// from basedpython_ui import composable, state, Text
    ///
    /// @composable
    /// def Profile(show: bool):
    ///     if show:
    ///         let clicks = state(0)   # warning: created and disposed as `show` changes
    ///         Text(f"{clicks.value}")
    ///
    /// @composable
    /// def Fixed(show: bool):
    ///     let clicks = state(0)       # ok: lives as long as `Fixed`
    ///     if show:
    ///         Text(f"{clicks.value}")
    /// ```
    pub(crate) static CONDITIONAL_SLOT = {
        summary: "detects a basedpython-ui slot created under a condition",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/content-block-control-flow.md")]
    pub(crate) static CONTENT_BLOCK_CONTROL_FLOW = {
        summary: "detects a `return` inside a nested `once` content block",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for a parameter of a `basedpython_ui` composable whose declared type is not *stable*:
    /// not deeply immutable, and not a read-only view of immutable elements (`list[out int]`).
    ///
    /// ## Why is this bad?
    ///
    /// A composable is skipped on recomposition only when every argument is stable and equal to the last
    /// one. A `list`, `dict`, `set` or non-frozen class can be changed behind the composable's back, so the
    /// runtime cannot compare it and never skips the scope: the composable re-runs on every recomposition
    /// of its parent, however little changed. Prefer an immutable spelling (`tuple[int, ...]`, a
    /// `frozen data class`) or an observable (`state_list`, `state_dict`).
    ///
    /// This is a warning about skipping alone: a mutable parameter that only a handler touches never
    /// triggers a re-render, but does not make the composition stale on its own. Reading one while
    /// composing is what does that, and is reported as an `unobservable-dependency`. A read-only view
    /// (`list[out int]`) is stable for skipping — the runtime compares it structurally at recomposition —
    /// but is still unobservable when read, so it is not the spelling to reach for.
    ///
    /// ## Examples
    ///
    /// ```by
    /// from basedpython_ui import composable, StateList
    ///
    /// @composable
    /// def TodoList(items: list[int]): ...        # warning: never skipped
    ///
    /// @composable
    /// def Skippable(items: tuple[int, ...]): ...  # ok
    ///
    /// @composable
    /// def Observed(items: StateList[int]): ...   # ok: an observable handle
    /// ```
    pub(crate) static UNSTABLE_PARAMETER = {
        summary: "detects a composable parameter whose type is not stable",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for a call to a `basedpython_ui` composable (a function decorated `@composable`) or to one
    /// of the framework's widget builders (`Text`, `Button`, `Column`, …) from somewhere that is not a
    /// composition: a function that is not itself a composable, a handler block, a lambda or a nested
    /// `def`. A composable's body, the `once` content blocks and `local` blocks written in it, and the
    /// `root` of `run_app` / `open_window` / `compose_test`, written as a block, a lambda or a function,
    /// are compositions.
    ///
    /// ## Why is this bad?
    ///
    /// A composable opens a scope in the composition being built and a builder emits into it; neither has
    /// anything to build into outside of one. The runtime raises `CompositionError` at the call; this
    /// check reports it at the source.
    ///
    /// ## Examples
    ///
    /// ```by
    /// from basedpython_ui import composable, run_app, Button, Text
    ///
    /// @composable
    /// def Counter(): ...
    ///
    /// def helper():
    ///     Counter()                 # error: `helper` is not a composable
    ///
    /// @composable
    /// def App():
    ///     Button("x"):
    ///         Text("clicked")       # error: a handler runs after composition
    ///
    /// def main():
    ///     run_app("app"):
    ///         App()                 # ok: the root of the composition
    /// ```
    pub(crate) static COMPOSABLE_OUTSIDE_COMPOSITION = {
        summary: "detects a composable or builder called outside a composition",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for a read, made while a `basedpython_ui` composition runs, of a value it cannot observe:
    /// a load of a parameter of the composable (a `context` parameter included), of a module global, or
    /// of a local captured from an enclosing function, whose type is neither deeply immutable nor one of
    /// the framework's observables (`State`, `StateList`, `StateDict`, `Derived`, `Ambient`).
    ///
    /// What runs while composing is the composable's body, the `once` content blocks and `local` blocks
    /// written in it, and the lambda given to `derived(...)` / `remember(...)`. A handler block, a lambda,
    /// a nested `def` or an effect block runs later, so a read there is not a dependency of the
    /// composition. A name the composition binds itself — a local of the body or of a block, a `for`
    /// target, a comprehension variable — is this run's own value and is not reported, whatever its
    /// type; a `dynamic` value is exempt, as everywhere. A read-only view (`list[out str]`) is reported
    /// like a plain `list`: it restricts this reader, not the other holders of the list.
    ///
    /// ## Why is this bad?
    ///
    /// A mutation of non-observable data is never a trigger: an immutable value cannot change, an
    /// observable notifies its readers when it does, and a mutable value changes without telling anyone.
    /// A composition that reads a mutable parameter or global therefore shows a stale ui after any change
    /// to it — wherever that change is made: another module, a `.py` caller, a `dynamic` value, a
    /// callback. `silent-mutation` reports the writes it can see; this check is what makes the guarantee
    /// general, by keeping a composition from depending on such a value in the first place.
    ///
    /// Hold the value in state (`state_list`, `state_dict`), pass an immutable value (a `tuple`, a
    /// `frozen data class`), or read it only in a handler.
    ///
    /// ## Examples
    ///
    /// ```by
    /// from basedpython_ui import composable, state_list, Text
    ///
    /// @composable
    /// def Names(items: list[str]):
    ///     Text(str(len(items)))       # error: read while `Names` composes, but nothing observes it
    ///
    /// @composable
    /// def Frozen(items: tuple[str, ...]):
    ///     Text(str(len(items)))       # ok: a tuple cannot change
    ///
    /// @composable
    /// def Held():
    ///     let items = state_list(["a"])
    ///     Text(str(len(items)))       # ok: a `StateList` notifies its readers
    /// ```
    pub(crate) static UNOBSERVABLE_DEPENDENCY = {
        summary: "detects a basedpython-ui composition reading a value it cannot observe",
        status: LintStatus::stable("0.0.1-alpha.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython `cast` / `cast?` whose target type carries type
    /// arguments that are erased at runtime, or a template pattern no runtime
    /// check can test.
    ///
    /// ## Why is this bad?
    /// A checked cast validates its value with `isinstance`, which can only test
    /// a class — a builtin container erases its type arguments, so `list[int]`
    /// is checkable only as `list`. The cast still narrows the static type to
    /// `list[int]`, but nothing verifies the `int` claim at runtime, which is
    /// exactly the assumption a checked cast exists to rule out.
    ///
    /// This only fires where the claim really is assumed. A *user* generic
    /// carries `__orig_class__`, so `A[int]` is checked in full. A value typed by
    /// a *reified* type parameter carries the answer in a runtime cell, so
    /// casting `list[T]` to `list[int]` compares `T == int` exactly. A *protocol*
    /// is checked structurally against the value's reified annotations — data
    /// members against class annotations, method members against
    /// parameter/return annotations. Only a protocol member whose specialized
    /// type has no runtime spelling (a callable attribute) leaves the cast with
    /// no runtime residue, so the whole cast — not just its arguments — is left
    /// unchecked.
    ///
    /// A template literal type is checked with a regular expression. A hole that
    /// no regular expression spells, a `LiteralRange` or a `Character`, leaves
    /// only the `str` to check, and the pattern is assumed.
    ///
    /// ## Example
    ///
    /// ```by
    /// from typing import Protocol
    /// from collections.abc import Callable
    /// from basedpython_extensions import LiteralRange
    ///
    /// def f(x: object):
    ///     a = x cast! list[int]   # warning: only `list` is checked
    ///     b = x cast! list        # ok — no argument claimed
    ///
    /// class A[T]:
    ///     init(self, t: T)
    ///
    /// def g(x: object):
    ///     a = x cast! A[int]      # ok — checked in full via `__orig_class__`
    ///
    /// def r[T](data: list[T]):
    ///     a = data cast! list[int]  # ok — the reified `T` cell decides it
    ///
    /// class HasCb[T](Protocol):
    ///     cb: Callable[[T], T]
    ///
    /// def h(x: object):
    ///     a = x cast! HasCb[int]  # warning: a callable member has no runtime check
    ///
    /// def t(x: object):
    ///     a = x cast! f"id{int}"                  # ok — checked with a regular expression
    ///     b = x cast! f"id{LiteralRange[0, 10]}"  # warning: only `str` is checked
    /// ```
    pub(crate) static ERASED_CAST_ARGUMENT = {
        summary: "detects casts whose type arguments cannot be checked at runtime",
        status: LintStatus::stable("0.0.61"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a plain `cast` that is not a widening — one whose value is not
    /// already known to be the target type.
    ///
    /// ## Why is this bad?
    /// `cast` reinterprets a value without looking at it, so it is only ever
    /// truthful when the checker can already prove the value is the target.
    /// Casting *down* — `object` to `int` — makes a claim about the value that
    /// nothing verifies, and the program carries on with a type it may not have.
    ///
    /// The two suffixed forms make the claim honest by saying what happens when
    /// it turns out to be false: `cast!` raises a `TypeError`, and `cast?`
    /// yields `None`, so its type is `<target> | None`.
    ///
    /// A gradual `Any` or `Unknown` value is not "already the target" either —
    /// nothing is known about it, which is exactly when a check is worth having.
    ///
    /// ## Examples
    /// ```by
    /// def f(a: object, b: int, c: Any):
    ///     b cast object    # ok — `int` is already an `object`
    ///     a cast int       # error: `object` is not already an `int`
    ///     c cast int       # error: nothing is known about an `Any`
    ///
    ///     a cast! int      # raises unless `a` really is an `int`
    ///     a cast? int      # `int | None`
    /// ```
    pub(crate) static UNSOUND_CAST = {
        summary: "detects a plain `cast` that is not a widening",
        status: LintStatus::stable("0.0.71"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a `cast` whose value type is disjoint from the target type,
    /// so no value could ever belong to both.
    ///
    /// ## Why is this bad?
    /// A cast between non-overlapping types can never succeed: `cast!` always
    /// raises at runtime, and `cast?` always yields `None`. The cast is almost
    /// certainly a mistake.
    ///
    /// ## Examples
    /// ```by
    /// def f(a: object):
    ///     a cast! int      # ok — `object` overlaps `int`
    ///     "" cast! int     # warning: `str` and `int` are disjoint
    /// ```
    pub(crate) static NON_OVERLAPPING_CAST = {
        summary: "detects casts between non-overlapping types",
        status: LintStatus::stable("0.0.61"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an `is` / `is not` type test whose tested value is disjoint
    /// from the type it is tested against, so no value could ever belong to both.
    ///
    /// ## Why is this bad?
    /// The test has a constant answer: `is` is always `False` and `is not` is
    /// always `True`. Either the branch it guards is dead code, or the wrong type
    /// was named.
    ///
    /// The value's *narrowed* type is what is tested, which is often sharper
    /// than its declaration: a constructor call is a `final Shape`, a value whose
    /// runtime class is exactly `Shape`'s.
    ///
    /// ## Examples
    /// ```by
    /// class Shape
    ///
    /// def f(x: None):
    ///     if x is int:          # warning: `None` and `int` are disjoint
    ///         ...
    ///     s = Shape()
    ///     if s is str:          # warning: `final Shape` and `str` are disjoint
    ///         ...
    ///
    /// def g(o: object, shape: Shape):
    ///     if o is int:          # ok — `object` overlaps `int`
    ///         ...
    ///     if shape is str:      # ok — a `Shape` subclass could inherit `str`
    ///         ...
    /// ```
    pub(crate) static NON_OVERLAPPING_TYPE_TEST = {
        summary: "detects `is` type tests between non-overlapping types",
        status: LintStatus::stable("0.0.62"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an `is` / `is not` type test whose tested value always has the
    /// type it is tested against.
    ///
    /// ## Why is this bad?
    /// The test has a constant answer: `is` is always `True` and `is not` is
    /// always `False`. Either the branch it guards always runs, or the wrong type
    /// was named.
    ///
    /// The test still runs: the value's type is what the checker knows of it,
    /// and the test is what asks the value itself.
    ///
    /// A test answered by what a value records, such as `x is Box[int]`, is not
    /// reported: a `Box` made where nothing recorded its type argument answers
    /// `False`, so the test is not a constant.
    ///
    /// ## Examples
    /// ```by
    /// def f(x: int, o: object):
    ///     if x is int:          # warning: every `int` is an `int`
    ///         ...
    ///     if o is int:          # ok — an `object` need not be an `int`
    ///         ...
    /// ```
    pub(crate) static REDUNDANT_TYPE_TEST = {
        summary: "detects `is` type tests that always hold",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an optional value passed where `object` is expected, silently
    /// discarding a layer of optionality.
    ///
    /// ## Why is this bad?
    /// `object` swallows both the present value and `None`, so consuming an
    /// optional as `object` loses the information that the value could be
    /// absent. It is almost always unintended: either the value should be
    /// unwrapped first with `!`, or the widening should be made explicit with
    /// `cast object`.
    ///
    /// Assigning an optional to a declared `object` variable is *not* flagged —
    /// the target narrows back to the optional type, so nothing is lost there.
    /// The diagnostic surfaces at each use of the value as `object` instead.
    ///
    /// Nor is an argument whose type the call tests — the first argument of
    /// `isinstance`, or the one a `TypeIs` return narrows. The test reads the
    /// `None` rather than losing it.
    ///
    /// ## Examples
    /// ```by
    /// def sink(o: object): ...
    ///
    /// def f(x: int?):
    ///     sink(x)             # warning: `int | None` widened to `object`
    ///     sink(x!)            # ok — unwrapped first
    ///     sink(x cast object) # ok — explicit
    /// ```
    pub(crate) static OPTIONAL_OBJECT_CONVERSION = {
        summary: "detects an optional value implicitly widened to `object`",
        status: LintStatus::stable("0.0.61"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a `bool` value in a position that expects a number, where it is
    /// admitted only because `bool` is a subclass of `int`.
    ///
    /// ## Why is this bad?
    /// Nothing is converted here — `bool` really is a subclass of `int`, and `True`
    /// and `False` really are `1` and `0`. That is the problem: the value satisfies
    /// an `int` (or `float`, or `complex`) annotation silently, so a boolean that
    /// reached a numeric slot by mistake type-checks exactly like one that was meant
    /// to. Writing `int(...)` says the number is what you meant, and widening the
    /// annotation to `bool` says the flag is.
    ///
    /// The value has to be a boolean and the target a number for this to fire, so
    /// arithmetic on booleans, a `bool` annotation, and a container of booleans are
    /// all left alone. Note that `int | bool` is not an escape hatch: a union of a
    /// class and its subclass simplifies to the supertype, so that annotation *is*
    /// `int` and is reported as such.
    ///
    /// ## Examples
    /// ```python
    /// def take(n: int): ...
    ///
    /// a: int = True       # warning: `bool` used as `int`
    /// take(True)          # warning: `bool` used as `int`
    ///
    /// a2: int = int(True) # ok — explicit
    /// a3: bool = True     # ok
    /// a4 = True + 1       # ok — a boolean used as a boolean
    /// ```
    pub(crate) static BOOL_AS_INT = {
        summary: "detects a `bool` implicitly used as an `int`",
        status: LintStatus::stable("0.0.61"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks a basedpython file for an import that nothing uses: no name it binds
    /// is read, and no `extension` or conformance it brings into scope supplies
    /// anything the file relies on.
    ///
    /// ## Why is this bad?
    /// An unused import costs time when the module is imported, can create an
    /// import cycle, and tells a reader the module depends on something it does
    /// not.
    ///
    /// The extension members a module declares are only applicable in the files
    /// that import it, so an import can be used without its name ever being read.
    /// This rule counts that as a use, which a linter working one file at a time
    /// cannot — so in a `.by` file it takes the place of `by lint`'s `F401`, which
    /// leaves `.by` files alone.
    ///
    /// Otherwise the rule is `F401`'s:
    ///
    /// - a read of a binding counts for every later binding of that name in the
    ///   scope. An import nothing reads before another import rebinds the name
    ///   is reported too, as `F811` reports the redefinition, so one round of
    ///   fixes removes every one. An import inside a class body is never
    ///   reported
    /// - `import a as a`, `from a import b as b` and `from a export b` are
    ///   re-exports, a name listed in `__all__` is exported, and
    ///   `from __future__ import …` is a directive — none of them is reported
    /// - in a package's `__init__.by`, and inside a `try` that handles
    ///   `ImportError`, an unused import is reported without a fix: it may be a
    ///   re-export, or a test for whether the module is installed
    ///
    /// ## Examples
    /// ```by
    /// # colours.by
    /// from enum import Enum
    ///
    /// extension Enum:
    ///     let lower_name: str
    ///         get() = self.name.lower()
    /// ```
    ///
    /// ```by
    /// # main.by
    /// import json         # error: `json` imported but unused
    /// import colours      # ok — the extension it declares is used below
    /// from enum import Enum
    ///
    /// class Colour(Enum):
    ///     RED = 1
    ///
    /// def describe(colour: Colour) -> str:
    ///     return colour.lower_name
    /// ```
    ///
    /// Use instead:
    ///
    /// ```by
    /// import colours
    /// from enum import Enum
    /// ```
    ///
    /// ## Fix safety
    /// The fix removes the import, and is safe: nothing in the file reads it.
    /// Removing an import also stops the imported module from being run, which
    /// matters only if the module's import has a side effect the program relies
    /// on.
    pub(crate) static UNUSED_IMPORT = {
        summary: "detects an import that nothing uses",
        status: LintStatus::stable("0.0.1-beta.2"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a force-unwrap (`x!`, or the `!` of `x?!`) of a value that has nothing
    /// absent to unwrap: no `None`, no wrapped optional and no error.
    ///
    /// ## Why is this bad?
    /// The force-unwrap does nothing, and reads as if the value could be absent where it
    /// cannot. In `x?!`, the `?` already short-circuits on `None`, so on an `x: int?` the
    /// `!` has nothing left: write `x` there.
    ///
    /// ## Examples
    /// ```by
    /// def f(count: int, maybe: int?):
    ///     a = count!    # warning: `count` is never absent
    ///     b = maybe?!   # warning: the `?` took the only `None`
    ///     c = maybe!    # ok
    /// ```
    pub(crate) static REDUNDANT_FORCE_UNWRAP = {
        summary: "detects a force-unwrap of a value that is never absent",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a call, written as a statement of its own, whose result is
    /// thrown away.
    ///
    /// ## Why is this bad?
    /// A call on a line of its own keeps whatever the call did on the way to its
    /// answer, and discards the answer. For most functions that is a mistake:
    /// `text.strip()` on its own line reads as if it strips `text`, and strips
    /// nothing — `str` is immutable, and the stripped string was the result.
    ///
    /// A function whose result really is optional says so with
    /// `@ignorable_return_value`, and a member of a class that says so says
    /// otherwise with `@must_use_return_value`. A function returning `None` has
    /// no result to discard and is never reported.
    ///
    /// ## Examples
    /// ```python
    /// def parse(text: str) -> int: ...
    /// def log(message: str) -> None: ...
    ///
    /// parse("1")      # warning: the parsed number goes nowhere
    /// log("started")  # ok — nothing was returned
    /// ```
    ///
    /// ```by
    /// @ignorable_return_value
    /// def prime_cache(key: str) -> bytes: ...
    ///
    /// prime_cache("k")  # ok — the call was for the caching
    /// ```
    pub static UNUSED_RETURN_VALUE = {
        summary: "detects a call whose result is thrown away",
        status: LintStatus::stable("0.0.71"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for calls that leave a basedpython `context` parameter unfilled:
    /// no explicit argument matches it and no `context` declaration in scope
    /// has a type assignable to it. A decoration is also reported, because it
    /// is a call with no argument list to supply the value in.
    ///
    /// ## Why is this bad?
    /// A `context` parameter has no default — the call raises `TypeError` at
    /// runtime unless something supplies the argument. One that does have a
    /// default quietly takes it instead of the ambient value the declaration
    /// promised.
    ///
    /// ## Examples
    /// ```python
    /// def f(a: int, context b: str): ...
    ///
    /// f(1)                  # error: no context value in scope
    /// context s = "hello"
    /// f(1)                  # ok — `s` is passed implicitly
    ///
    /// def deco(fn: (...) -> object, context b: str = "d") -> object: ...
    ///
    /// @deco                 # error: `b` cannot be filled at a decoration
    /// def g(): ...
    /// ```
    pub(crate) static MISSING_CONTEXT_ARGUMENT = {
        summary: "detects calls whose `context` parameter has no matching context value",
        status: LintStatus::stable("0.0.61"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for calls where several `context` declarations in the same scope
    /// could fill one `context` parameter.
    ///
    /// ## Why is this bad?
    /// The implicit argument is chosen by assignability, not by name. When two
    /// declarations in the winning scope both match, either choice would be
    /// arbitrary — the call must pass the argument explicitly (or the extra
    /// declaration must move to another scope).
    ///
    /// ## Examples
    /// ```python
    /// def f(a: int, context b: str): ...
    ///
    /// context s1 = "hello"
    /// context s2 = "world"
    /// f(1)          # error: `s1` and `s2` both match
    /// f(1, b=s1)    # ok — explicit
    /// ```
    pub(crate) static AMBIGUOUS_CONTEXT_ARGUMENT = {
        summary: "detects calls whose `context` parameter matches several context values",
        status: LintStatus::stable("0.0.61"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for `context` declarations of a `CallSite`.
    ///
    /// ## Why is this bad?
    /// A `context` parameter of type `CallSite` is filled with the site of the
    /// call that passes it, never from a declaration in scope, so a declaration
    /// of one fills nothing. A site comes only from a call: one a framework
    /// saved is passed explicitly.
    ///
    /// ## Examples
    /// ```by
    /// def state(initial: int, context site: CallSite) -> int: ...
    ///
    /// def replay(saved: CallSite):
    ///     context let s: CallSite = saved  # error
    ///     state(0, site=saved)             # ok — explicit
    /// ```
    pub(crate) static INVALID_CONTEXT_DECLARATION = {
        summary: "detects `context` declarations that no call can be filled from",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for calls to a basedpython reified generic function whose
    /// specialization is neither written explicitly nor inferable from the
    /// arguments.
    ///
    /// ## Why is this bad?
    /// A function whose type parameter is referenced in a value position is
    /// *reified*: the type parameter behaves like a positional parameter that
    /// is filled by the `[...]` specialization step, and a reified generic
    /// *class* records its type arguments on the specialization its instances
    /// are built from. Either is legal without writing the step only when the
    /// transpiler can inject it — every type parameter must solve, from the
    /// arguments or its PEP 696 default, to a type with a runtime spelling
    /// there. Otherwise the parameter has no value at runtime.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f[T](t: object):
    ///     print(T)
    ///
    /// f[int](1)  # ok
    /// f(1)       # error: `T` appears nowhere in the signature
    ///
    /// def g[T](t: T):
    ///     print(T)
    ///
    /// g(1)       # ok — transpiles to g[int](1)
    ///
    /// class A[T]:
    ///     def kind(self) -> type[T]:
    ///         return T
    ///
    /// a: A[int] = A()  # ok — transpiles to A[int]()
    /// A()              # error: nothing says which specialization this is
    /// ```
    pub(crate) static UNSPECIALIZED_REIFIED_GENERIC = {
        summary: "detects reified generics used without their specialization",
        status: LintStatus::stable("0.0.1-alpha.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a read of a reified class type parameter where nothing can
    /// answer it.
    ///
    /// ## Why is this bad?
    /// A class's type argument belongs to the *instance* that carries it, so a
    /// read is answered through the receiver of the method it sits in. The class
    /// body itself, a method's decorators and parameter defaults, and the body of
    /// a class nested directly in the class all run while the class is being
    /// built, before any instance exists; a `staticmethod` runs later but is
    /// handed no receiver. A read in any of those has no type argument to name.
    ///
    /// ## Example
    ///
    /// ```by
    /// class C[T]:
    ///     kind = T  # error: the class body has no instance to read from
    ///
    ///     @staticmethod
    ///     def make():
    ///         return T()  # error: a static method is handed no receiver
    /// ```
    pub(crate) static REIFIED_WITHOUT_RECEIVER = {
        summary: "detects reads of a reified class type parameter with no receiver to read it from",
        status: LintStatus::stable("0.0.72"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a decorated method whose decorator returns a callable with no parameter
    /// for the instance.
    ///
    /// ## Why is this bad?
    /// A `def` in a class is read as a method, so a call through an instance passes the
    /// instance first. A callable that takes no positional argument raises a `TypeError`
    /// on every such call.
    ///
    /// ## Example
    ///
    /// ```by
    /// def constant(fn: object) -> () -> int:
    ///     return lambda: 1
    ///
    /// class A:
    ///     @constant  # error: `() -> int` can't take the instance
    ///     def value(self) -> int:
    ///         return 1
    /// ```
    ///
    /// Return a callable that takes the instance, or add `@staticmethod` above the decorator.
    pub(crate) static MISSING_METHOD_RECEIVER = {
        summary: "detects decorated methods that can't take the instance they are read through",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython `reified` type parameter declared somewhere
    /// reification cannot happen.
    ///
    /// ## Why is this bad?
    /// Reification is a property of a *function* or a *class*: a function
    /// rebuilds its closure at the call so the body sees the type argument as a
    /// runtime value, and a class records it on the specialization its instances
    /// are built from. A type alias and a `type def` have no such step — their
    /// type parameters are erased — and neither has a class's keyword-variadic
    /// pack, which a subscript has no way to supply. `reified` there promises a
    /// runtime value that never arrives.
    ///
    /// ## Example
    ///
    /// ```by
    /// type Alias[reified T] = list[T]  # error: an alias's parameters are erased
    /// ```
    pub(crate) static INVALID_REIFIED_TYPE_PARAM = {
        summary: "detects `reified` type parameters that cannot be reified",
        status: LintStatus::stable("0.0.62"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a basedpython variance keyword (`in`, `out`, `in out`) that
    /// the program does not honour: one on a type parameter that never
    /// specializes, and one on a type alias that names a variance its expansion
    /// does not have.
    ///
    /// ## Why is this bad?
    /// Variance says how two *specializations* relate. A function's type
    /// parameter is solved afresh at each call and never specializes, and a
    /// `type def` is erased before anything could observe one — so the keyword
    /// decides nothing in either position. Reported rather than dropped, because
    /// a keyword nothing checks reads as a promise that something does.
    ///
    /// A generic class and a generic type alias both specialize and both keep
    /// the keyword. An alias has no variance of its own — it relates exactly as
    /// the type it expands to does — so its keyword is a claim about that
    /// expansion, and a claim the expansion contradicts is reported too. A
    /// class's own keyword is checked against its members by
    /// `invalid-generic-class`.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f[out T](t: T) -> None: ...  # error: a function's `T` has no variance
    ///
    /// type Alias[out T] = list[T]      # error: `list` is invariant
    /// ```
    pub(crate) static INVALID_VARIANCE_DECLARATION = {
        summary: "detects a variance keyword the program does not honour",
        status: LintStatus::stable("0.0.62"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for classmethods whose type parameters are reified.
    ///
    /// ## Why is this bad?
    /// A type parameter referenced in a value position is *reified*: the
    /// specialization step (`f[int]`) becomes a runtime operation that
    /// rebuilds the function's closure with the type arguments. The
    /// classmethod binding hides the underlying function behind an opaque
    /// bound method, so a reified classmethod can be neither specialized
    /// nor called at runtime.
    ///
    /// ## Example
    ///
    /// ```by
    /// class C:
    ///     @classmethod
    ///     def make[T](cls) -> object:
    ///         return T()  # error: `T` is reified, but `make` is a classmethod
    /// ```
    pub(crate) static REIFIED_CLASSMETHOD = {
        summary: "detects classmethods with reified type parameters",
        status: LintStatus::stable("0.0.1-alpha.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for parametric type tests (`x is P[int]`) that have no sound
    /// runtime residue — against a protocol, or against a class the runtime
    /// refuses to subscript.
    ///
    /// ## Why is this bad?
    /// A parametric `is` test is answered from static types wherever possible
    /// (Rust-style). When it cannot be — the value's type is dynamic or a mixed
    /// union — the last resort is a runtime probe that unwinds the value's
    /// `__orig_class__` and its class's generic bases across the mro. A protocol
    /// has nothing to unwind: an instance's `__orig_class__` names its concrete
    /// class, never the protocol, and a structural `isinstance` check sees no
    /// type arguments (and raises outright unless the protocol is
    /// `@runtime_checkable`). So the test can never confirm the specialization.
    ///
    /// The probe also has to name the target specialization at runtime, and a
    /// class can be generic to a type checker well before the runtime lets you
    /// subscript it: `array.array` only grew a `__class_getitem__` in 3.12, and
    /// `memoryview` in 3.14. Below those versions, evaluating the probe's target
    /// raises `TypeError` instead of answering the test.
    ///
    /// ## Example
    ///
    /// ```by
    /// from typing import Protocol
    /// class P[T](Protocol):
    ///     def get(self) -> T: ...
    ///
    /// def f(x):
    ///     return x is P[int]  # error: a protocol records no specialization
    /// ```
    ///
    /// ```by
    /// # on a target below python 3.12
    /// import array
    ///
    /// def g(x):
    ///     return x is array.array[int]  # error: not subscriptable at runtime
    /// ```
    ///
    /// Reify the type parameter (so the test compares the reified cell), or test
    /// against a concrete class that fixes the arguments (a user generic, or a
    /// subclass whose `__orig_bases__` records the specialization):
    ///
    /// ```by
    /// def f[T](x: T):
    ///     return x is list[int]  # ok — compares the reified `T`
    ///
    /// class A[T]: ...
    /// def g(x):
    ///     return x is A[int]     # ok — unwinds `x`'s mro
    /// ```
    ///
    /// A target that isn't subscriptable at runtime still has a bare-class test:
    ///
    /// ```by
    /// import array
    ///
    /// def h(x):
    ///     return x is array.array  # ok — an ordinary `isinstance`
    /// ```
    pub(crate) static ERASED_TYPE_CHECK = {
        summary: "detects parametric type tests with no runtime residue",
        status: LintStatus::stable("0.0.1-alpha.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for iteration over a basedpython `Character` (a single-character string).
    ///
    /// ## Why is this bad?
    /// A `Character` always has a length of exactly 1, so iterating over it yields a
    /// single element — the `Character` itself. Code that does this almost always
    /// meant to iterate over the enclosing string instead, or believed the value
    /// was a longer string.
    ///
    /// ## Example
    ///
    /// ```by
    /// def f(s: str):
    ///     first = s[0]
    ///     for c in first:  # warning: iterating over a `Character`
    ///         ...
    /// ```
    pub(crate) static ITERATION_OVER_CHARACTER = {
        summary: "detects iteration over a single-character string (`Character`)",
        status: LintStatus::stable("0.0.1-alpha.36"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/subclass-of-dataclass-with-order.md")]
    pub(crate) static SUBCLASS_OF_DATACLASS_WITH_ORDER = {
        summary: "detects subclasses of dataclasses with `order=True`",
        status: LintStatus::stable("0.0.39"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/override-of-final-method.md")]
    pub(crate) static OVERRIDE_OF_FINAL_METHOD = {
        summary: "detects overrides of final methods",
        status: LintStatus::stable("0.0.1-alpha.29"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/override-of-final-variable.md")]
    pub(crate) static OVERRIDE_OF_FINAL_VARIABLE = {
        summary: "detects overrides of Final class variables",
        status: LintStatus::stable("0.0.17"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/ineffective-final.md")]
    pub(crate) static INEFFECTIVE_FINAL = {
        summary: "detects calls to `final()` that type checkers cannot interpret",
        status: LintStatus::stable("0.0.1-alpha.33"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/final-on-non-method.md")]
    pub(crate) static FINAL_ON_NON_METHOD = {
        summary: "detects `@final` applied to non-method functions",
        status: LintStatus::stable("0.0.20"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for the basedpython `final` modifier applied to a bare variable
    /// assignment outside of a class body, e.g. `final a = 1`.
    ///
    /// ## Why is this bad?
    /// `final` is a class/method modifier. On a bare assignment it lowers to a
    /// plain assignment and makes the variable no more final than before, so it
    /// is almost certainly a mistake. A final variable is declared with `let`,
    /// which lowers to `Final`.
    ///
    /// `final override` is a legitimate assignment marker and is not flagged.
    ///
    /// ## Example
    ///
    /// ```by
    /// # Error: `final` on a variable has no effect
    /// final a = 1
    ///
    /// # Correct: `let` declares a final variable
    /// let a = 1
    /// ```
    pub(crate) static FINAL_ON_VARIABLE = {
        summary: "detects the `final` modifier on a bare variable assignment",
        status: LintStatus::stable("0.0.40"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/final-without-value.md")]
    pub(crate) static FINAL_WITHOUT_VALUE = {
        summary: "detects `Final` declarations without a value",
        status: LintStatus::stable("0.0.15"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/abstract-and-final-method.md")]
    pub(crate) static ABSTRACT_AND_FINAL_METHOD = {
        summary: "detects methods that are both abstract and final",
        status: LintStatus::stable("0.0.64"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/abstract-method-in-final-class.md")]
    pub(crate) static ABSTRACT_METHOD_IN_FINAL_CLASS = {
        summary: "detects `@final` classes with unimplemented abstract methods",
        status: LintStatus::stable("0.0.14"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for `runtime_checkable` in basedpython source.
    ///
    /// ## Why is this bad?
    /// `runtime_checkable` makes `isinstance` test a value against a protocol by whether it
    /// has attributes with the protocol's member names, and nothing else: a value whose
    /// `size` is a string passes an `isinstance` test against a protocol whose `size` returns
    /// an `int`. so the test says a value is something it isn't. `is` tests a value against a
    /// protocol member by member, against the annotations the value's class has.
    ///
    /// `runtime_checkable` takes only a `typing` protocol, and a `protocol` lowers onto
    /// basedpython's own runtime base unless `lowering.compatibility` is set, so applying it
    /// to one is reported as an `invalid-argument-type` error besides.
    ///
    /// ## Example
    ///
    /// ```by
    /// from typing import Protocol, runtime_checkable
    ///
    /// @runtime_checkable  # warning: tests nothing but the member names
    /// class Sized(Protocol):
    ///     def size(self) -> int
    /// ```
    ///
    /// Use instead:
    ///
    /// ```by
    /// protocol Sized:
    ///     def size(self) -> int
    ///
    /// def f(x: object):
    ///     if x is Sized:
    ///         print(x.size())
    /// ```
    pub(crate) static RUNTIME_CHECKABLE = {
        summary: "detects `runtime_checkable`, which tests a protocol by its member names alone",
        status: LintStatus::stable("0.0.2"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/abstract-method-call.md")]
    pub(crate) static ABSTRACT_METHOD_CALL = {
        summary: "detects calls to abstract methods with trivial bodies on class objects",
        status: LintStatus::stable("0.0.16"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/abstract-class-instantiation.md")]
    pub(crate) static ABSTRACT_CLASS_INSTANTIATION = {
        summary: "detects direct instantiation of abstract classes and protocols",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-explicit-override.md")]
    pub(crate) static INVALID_EXPLICIT_OVERRIDE = {
        summary: "detects methods that are decorated with `@override` but do not override any method in a superclass",
        status: LintStatus::stable("0.0.1-alpha.28"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-override-decorator.md")]
    pub(crate) static MISSING_OVERRIDE_DECORATOR = {
        summary: "detects methods that override a superclass member without an `@override` annotation",
        status: LintStatus::stable("0.0.41"),
        default_level: Level::Error,
        ty_compat: TyCompat::Level(Level::Ignore),
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/type-assertion-failure.md")]
    pub(crate) static TYPE_ASSERTION_FAILURE = {
        summary: "detects failed type assertions",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/assert-type-unspellable-subtype.md")]
    pub(crate) static ASSERT_TYPE_UNSPELLABLE_SUBTYPE = {
        summary: "detects failed type assertions",
        status: LintStatus::stable("0.0.14"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/too-many-positional-arguments.md")]
    pub(crate) static TOO_MANY_POSITIONAL_ARGUMENTS = {
        summary: "detects calls passing too many positional arguments",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unavailable-implicit-super-arguments.md")]
    pub(crate) static UNAVAILABLE_IMPLICIT_SUPER_ARGUMENTS = {
        summary: "detects invalid `super()` calls where implicit arguments are unavailable.",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/super-call-in-named-tuple-method.md")]
    pub(crate) static SUPER_CALL_IN_NAMED_TUPLE_METHOD = {
        summary: "detects `super()` calls in methods of `NamedTuple` classes",
        status: LintStatus::stable("0.0.1-alpha.30"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/undefined-reveal.md")]
    pub static UNDEFINED_REVEAL = {
        summary: "detects usages of `reveal_type` without importing it",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unknown-argument.md")]
    pub(crate) static UNKNOWN_ARGUMENT = {
        summary: "detects unknown keyword arguments in calls",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[allow(
        rustdoc::invalid_codeblock_attributes,
        reason = "`data-mdtest` is an mdtest-specific code-block attribute"
    )]
    #[doc = include_str!("../../resources/lint_docs/pydantic-discarded-extra-argument.md")]
    pub(crate) static PYDANTIC_DISCARDED_EXTRA_ARGUMENT = {
        summary: "detects extra constructor arguments that Pydantic silently discards",
        status: LintStatus::stable("0.0.60"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/positional-only-parameter-as-kwarg.md")]
    pub(crate) static POSITIONAL_ONLY_PARAMETER_AS_KWARG = {
        summary: "detects positional-only parameters passed as keyword arguments",
        status: LintStatus::stable("0.0.1-alpha.22"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-attribute.md")]
    pub(crate) static MISSING_ATTRIBUTE = {
        summary: "detects references to missing attributes",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for imports of an installed distribution the project never declared
    /// a dependency on.
    ///
    /// ## Why is this bad?
    ///
    /// The import only works because something else the project depends on
    /// happened to pull the distribution in. Nothing keeps that true: the
    /// dependency that brought it can drop it, or move to a version that no longer
    /// needs it, and then the import fails for everyone installing the project
    /// fresh — while continuing to work in the environment it was written in.
    ///
    /// Depending on something means saying so.
    ///
    /// ## Examples
    ///
    /// `requests` installs `charset_normalizer`, but a project that only declares
    /// `requests` has not declared `charset_normalizer`:
    ///
    /// ```toml
    /// [project]
    /// name = "my-lib"
    /// dependencies = ["requests"]
    /// ```
    ///
    /// ```python
    /// import charset_normalizer  # error: [undeclared-dependency]
    /// ```
    ///
    /// Adding it to `[project].dependencies` fixes the import. In an editor this
    /// is offered as a quick fix.
    ///
    /// ## Configuration
    ///
    /// The check is only made when the project says what it depends on: a project
    /// with no `[project]` table, an environment with no install metadata, and a
    /// module ty cannot attribute to a distribution are all cases where nothing is
    /// reported.
    ///
    /// A dependency can also declare that part of what it hands out is another
    /// distribution, and then importing that one is not reported:
    ///
    /// ```toml
    /// # the dependency's own pyproject.toml
    /// [tool.basedpython.analysis]
    /// exported-dependencies = ["numpy"]
    /// ```
    ///
    /// A build writes this into the `by.typed` marker its package ships, which is
    /// what the projects depending on it read.
    pub static UNDECLARED_DEPENDENCY = {
        summary: "detects imports of a distribution the project does not depend on",
        status: LintStatus::stable("0.0.1-alpha.39"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    /// ## What it does
    ///
    /// Checks for imports, from code the project ships, of a distribution declared
    /// only in a dependency group.
    ///
    /// ## Why is this bad?
    ///
    /// A dependency group is for the people working on the project, not the people
    /// installing it. Nothing installs one alongside the project, so an import of
    /// one from shipped code raises `ModuleNotFoundError` for every user — and
    /// never for the person who wrote it, whose environment has the whole group.
    ///
    /// ## Examples
    ///
    /// ```toml
    /// [project]
    /// name = "my-lib"
    /// dependencies = ["requests"]
    ///
    /// [dependency-groups]
    /// dev = ["pytest"]
    /// ```
    ///
    /// ```python
    /// # src/my_lib/fixtures.py
    /// import pytest  # error: [misplaced-dependency]
    /// ```
    ///
    /// The same import from `tests/` is fine: tests are not shipped.
    ///
    /// ## Configuration
    ///
    /// Which files ship is derived from the name the project gives itself — a
    /// project named `my-lib` ships the module `my_lib` — and can be stated
    /// outright when that is not right:
    ///
    /// ```toml
    /// [tool.ty.analysis]
    /// shipped-modules = ["my_lib", "my_lib_plugins"]
    /// ```
    ///
    /// A file's groups can also be set directly, which overrides the derivation:
    ///
    /// ```toml
    /// [[tool.ty.overrides]]
    /// include = ["src/my_lib/_dev_only/**"]
    ///
    /// [tool.ty.overrides.analysis]
    /// dependency-groups = ["*"]
    /// ```
    ///
    /// A project that does not name itself ships nothing this check can identify,
    /// and nothing is reported.
    pub static MISPLACED_DEPENDENCY = {
        summary: "detects shipped code importing a dependency group",
        status: LintStatus::stable("0.0.1-alpha.39"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-slot.md")]
    pub(crate) static MISSING_SLOT = {
        summary: "detects assignments to declared attributes without instance storage",
        status: LintStatus::stable("0.0.75"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/import-not-found.md")]
    pub static IMPORT_NOT_FOUND = {
        summary: "detects imports of unresolved modules",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-module-member.md")]
    pub(crate) static MISSING_MODULE_MEMBER = {
        summary: "detects imports of missing names from resolved modules",
        status: LintStatus::stable("0.0.105"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[allow(
        rustdoc::invalid_codeblock_attributes,
        reason = "`data-mdtest` is an mdtest-specific code-block attribute"
    )]
    #[doc = include_str!("../../resources/lint_docs/missing-direct-dependency.md")]
    pub(crate) static MISSING_DIRECT_DEPENDENCY = {
        summary: "detects imports of dependencies that are not declared directly",
        status: LintStatus::preview("0.0.76"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unresolved-reference.md")]
    pub static UNRESOLVED_REFERENCE = {
        summary: "detects references to names that are not defined",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unsupported-operator.md")]
    pub(crate) static UNSUPPORTED_OPERATOR = {
        summary: "detects binary, unary, or comparison expressions where the operands don't support the operator",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unused-coroutine.md")]
    pub(crate) static UNUSED_COROUTINE = {
        summary: "detects coroutines that are used as expression statements without being awaited",
        status: LintStatus::stable("0.0.21"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/zero-stepsize-in-slice.md")]
    pub(crate) static ZERO_STEPSIZE_IN_SLICE = {
        summary: "detects a slice step size of zero",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/static-assert-error.md")]
    pub(crate) static STATIC_ASSERT_ERROR = {
        summary: "Failed static assertion",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-attribute-access.md")]
    pub(crate) static INVALID_ATTRIBUTE_ACCESS = {
        summary: "Invalid attribute access",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/disjoint-cast.md")]
    pub(crate) static DISJOINT_CAST = {
        summary: "detects `cast` calls between disjoint types",
        status: LintStatus::stable("0.0.78"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/redundant-cast.md")]
    pub(crate) static REDUNDANT_CAST = {
        summary: "detects redundant `cast` calls",
        status: LintStatus::stable("0.0.1-alpha.1"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/redundant-final-classvar.md")]
    pub(crate) static REDUNDANT_FINAL_CLASSVAR = {
        summary: "detects redundant combinations of `ClassVar` and `Final`",
        status: LintStatus::stable("0.0.18"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/shadowed-type-variable.md")]
    pub(crate) static SHADOWED_TYPE_VARIABLE = {
        summary: "detects type variables that shadow type variables from outer scopes",
        status: LintStatus::stable("0.0.20"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unresolved-global.md")]
    pub(crate) static UNRESOLVED_GLOBAL = {
        summary: "detects `global` statements with no definition in the global scope",
        status: LintStatus::stable("0.0.1-alpha.15"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-typed-dict-key.md")]
    pub(crate) static MISSING_TYPED_DICT_KEY = {
        summary: "detects missing required keys when constructing `TypedDict` instances",
        status: LintStatus::stable("0.0.1-alpha.20"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-typed-dict-statement.md")]
    pub(crate) static INVALID_TYPED_DICT_STATEMENT = {
        summary: "detects invalid statements in `TypedDict` class bodies",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-typed-dict-field.md")]
    pub(crate) static INVALID_TYPED_DICT_FIELD = {
        summary: "detects invalid `TypedDict` field declarations",
        status: LintStatus::stable("0.0.28"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-typed-dict-header.md")]
    pub(crate) static INVALID_TYPED_DICT_HEADER = {
        summary: "detects invalid statements in `TypedDict` class headers",
        status: LintStatus::stable("0.0.14"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/incompatible-attribute-override.md")]
    pub(crate) static INCOMPATIBLE_ATTRIBUTE_OVERRIDE = {
        summary: "detects attribute overrides that violate inherited type or access requirements",
        status: LintStatus::stable("0.0.33"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/incompatible-property-override.md")]
    pub(crate) static INCOMPATIBLE_PROPERTY_OVERRIDE = {
        summary: "detects incompatible overrides involving properties",
        status: LintStatus::stable("0.0.81"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/incompatible-mutable-override.md")]
    pub(crate) static INCOMPATIBLE_MUTABLE_OVERRIDE = {
        summary: "detects overrides that narrow writable attribute types",
        status: LintStatus::stable("0.0.81"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/incompatible-method-override.md")]
    pub(crate) static INCOMPATIBLE_METHOD_OVERRIDE = {
        summary: "detects method definitions that violate the Liskov Substitution Principle",
        status: LintStatus::stable("0.0.1-alpha.20"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a subclass whose constructor doesn't accept every call the constructor of a
    /// `@required_init` ancestor accepts.
    ///
    /// ## Why is this bad?
    /// A constructor is otherwise free to change in a subclass, which leaves every call that
    /// builds through a class it can't name statically unsound: `t(...)` for a `t: type[A]`,
    /// `type(a)(...)`, `cls(...)` in a classmethod, and `dataclasses.replace(a, ...)`, which
    /// builds a `type(a)`. `@required_init` (the `required` keyword on an `init(...)` in a
    /// basedpython file) promises those calls are safe, so a subclass that takes less breaks
    /// the promise.
    ///
    /// A subclass may take more: a wider type for a parameter, or a new parameter with a
    /// default. It may not narrow a parameter, require a new one, or drop one.
    ///
    /// ## Example
    ///
    /// ```python
    /// from dataclasses import dataclass, replace
    /// from basedpython_extensions import required_init
    ///
    /// @required_init
    /// @dataclass(frozen=True)
    /// class A:
    ///     a: int
    ///
    /// @dataclass(frozen=True)
    /// class B(A):  # error: `B` can't be built with `A`'s arguments
    ///     a: bool
    ///
    /// def bump(a: A) -> A:
    ///     return replace(a, a=a.a + 1)  # would build a `B` holding an `int`
    /// ```
    pub(crate) static INCOMPATIBLE_CONSTRUCTOR_OVERRIDE = {
        summary: "detects subclasses that break a `required init` promise",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for `@required_init` where it makes no promise: on a function that isn't a
    /// class's own `__init__` or `__new__`, on a constructor another decorator turns into
    /// something other than a function, on a protocol, a `TypedDict` or an enum, on a class
    /// whose constructor a dynamic base may supply, and on a class whose constructor takes a
    /// parameter that narrows with `Self`, which no subclass can take as the promise does.
    ///
    /// ## Why is this bad?
    /// The marker promises that every subclass of a class can be built with its constructor's
    /// arguments. It says that on the class, or on the class's own constructor; anywhere else
    /// it promises nothing, and the subclasses it was meant to bind aren't held to anything.
    ///
    /// ## Example
    ///
    /// ```python
    /// from basedpython_extensions import required_init
    ///
    /// class A:
    ///     @required_init  # error: not a constructor
    ///     def build(self) -> None: ...
    /// ```
    pub(crate) static INVALID_REQUIRED_INIT = {
        summary: "detects `@required_init` on something other than a class or its constructor",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/lost-keyword-for-regular-parameter.md")]
    pub(crate) static LOST_KEYWORD_FOR_REGULAR_PARAMETER = {
        summary: "detects method overrides that drop a positional parameter's keyword name",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-frozen-dataclass-subclass.md")]
    pub(crate) static INVALID_FROZEN_DATACLASS_SUBCLASS = {
        summary: "detects dataclasses with invalid frozen/non-frozen subclassing",
        status: LintStatus::stable("0.0.1-alpha.35"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-total-ordering.md")]
    pub(crate) static INVALID_TOTAL_ORDERING = {
        summary: "detects `@total_ordering` classes without an ordering method",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/invalid-legacy-positional-parameter.md")]
    pub(crate) static INVALID_LEGACY_POSITIONAL_PARAMETER = {
        summary: "detects incorrect usage of the legacy convention for specifying positional-only parameters",
        status: LintStatus::stable("0.0.15"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/truthiness-test-of-none-union.md")]
    pub(crate) static TRUTHINESS_TEST_OF_NONE_UNION = {
        summary: "detects truthiness checks that conflate `None` with other falsy values",
        status: LintStatus::stable("0.0.85"),
        default_level: Level::Warn,
        ty_compat: TyCompat::Level(Level::Ignore),
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/redundant-condition.md")]
    pub(crate) static REDUNDANT_CONDITION = {
        summary: "detects conditions that are always truthy or always falsey",
        status: LintStatus::stable("0.0.79"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/non-exhaustive-match.md")]
    pub(crate) static NON_EXHAUSTIVE_MATCH = {
        summary: "detects match statements that do not cover all possible values",
        status: LintStatus::stable("1.5.0"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/redundant-condition-strict.md")]
    pub(crate) static REDUNDANT_CONDITION_STRICT = {
        summary: "detects conditions that are always truthy or always falsey (strict)",
        status: LintStatus::stable("0.0.79"),
        default_level: Level::Ignore,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/truthiness-test-of-callable.md")]
    pub(crate) static TRUTHINESS_TEST_OF_CALLABLE = {
        summary: "detects truthiness tests of `Callable`-typed objects",
        status: LintStatus::stable("0.0.83"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/truthiness-test-of-iterable.md")]
    pub(crate) static TRUTHINESS_TEST_OF_ITERABLE = {
        summary: "detects truthiness tests of `Iterable`-typed objects",
        status: LintStatus::stable("0.0.83"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a truthiness test whose selected branch holds a value that is
    /// always there alongside one that is only sometimes there.
    ///
    /// ## Why is this bad?
    /// A condition collapses a value to a single bit, so two members that answer
    /// the test the same way become indistinguishable inside the branch. The case
    /// that bites is a sentinel meeting the falsy corner of a value that normally
    /// belongs to the other branch — `False` meeting `[]` in `if not result:`. A
    /// `None` sentinel is reported by `truthiness-test-of-none-union` instead.
    ///
    /// Only the branch the condition *selects* is analyzed: `if a` looks at the
    /// truthy members, `if not a` at the falsy ones. A boolean operator is one
    /// condition per operand rather than one over its value, since each operand's
    /// truthiness is tested on its own.
    ///
    /// Two members that are *each* only partly in the branch are not reported:
    /// `if x:` over a `str | bytes` conflates nothing the union did not already
    /// conflate. Neither are members of one class, or of two classes where one
    /// derives the other, which a condition was never going to tell apart:
    /// `Literal[1] | Literal[2]` and `list[A] | list[B]` are each one kind of
    /// value.
    ///
    /// ## Examples
    /// ```python
    /// from typing import Literal
    ///
    /// def f(result: list[int] | Literal[False]):
    ///     if result:             # ok — only a non-empty list is truthy
    ///         ...
    ///     if not result:         # warning: `False` and `[]` are both falsy
    ///         ...
    ///     if result is False:    # ok — the members are told apart
    ///         ...
    /// ```
    ///
    /// ## Options
    /// - `analysis.overlapping-condition-exempt-types`
    /// - `analysis.overlapping-condition-assume-truthy-instances`
    pub(crate) static OVERLAPPING_CONDITION = {
        summary: "detects a condition that several members of the tested type answer the same way",
        status: LintStatus::stable("0.0.62"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a comparison of a `bool` against `True` or `False`.
    ///
    /// ## Why is this bad?
    /// The operand is already the value the comparison produces, so the
    /// comparison only adds noise. Testing the operand — or its negation —
    /// says the same thing.
    ///
    /// An operand that is *not* a `bool` is left alone: `x == True` where
    /// `x: bool | None` really does tell `True` apart from `False` and `None`,
    /// and `x == True` where `x: int` is a value comparison. A chained comparison
    /// (`a == True == b`) is left alone too: it is two comparisons over one
    /// literal, and neither the operand nor its negation replaces the chain.
    ///
    /// ## Examples
    /// ```python
    /// def f(a: bool):
    ///     if a == True:   # warning: redundant comparison
    ///         ...
    ///     if a is False:  # warning: redundant comparison
    ///         ...
    ///     if a:           # ok
    ///         ...
    ///
    /// def g(a: bool | None):
    ///     if a == True:  # ok — tells `True` apart from `False` and `None`
    ///         ...
    /// ```
    pub(crate) static REDUNDANT_BOOLEAN_COMPARISON = {
        summary: "detects a comparison of a `bool` against `True` or `False`",
        status: LintStatus::stable("0.0.62"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks the format spec in an f-string replacement field against the
    /// `__format__` that will read it.
    ///
    /// ## Why is this bad?
    /// `f"{value:spec}"` calls `type(value).__format__(value, "spec")`, so a
    /// spec the type does not accept is a `TypeError` or `ValueError` at
    /// runtime, on a line that looks like nothing but text.
    ///
    /// Two things are checked. The spec has to be an argument `__format__`
    /// accepts, which for a class that defines none of its own means the empty
    /// spec, because that is all `object.__format__` can do. And when the
    /// `__format__` reached is one of the four that read the [format
    /// specification mini-language] — `str`, `int`, `float`, `complex` — the
    /// spec has to be one those rules allow: `str` has no sign, `int` has no
    /// precision, and neither has the other's presentation types.
    ///
    /// A type with a `__format__` of its own outside that set is checked only
    /// as a call. `datetime` reads the same string as strftime codes, and
    /// nothing about the mini-language applies to it.
    ///
    /// ## Examples
    /// ```python
    /// class Point:
    ///     pass
    ///
    /// f"{Point():>10}"  # error: `Point` only has `object.__format__`
    /// f"{'name':d}"     # error: `d` is not a presentation type for `str`
    /// f"{1:.2}"         # error: an integer has no precision
    /// f"{1:.2f}"        # ok — `f` formats the integer as a float
    /// f"{'name':>10}"   # ok
    /// ```
    ///
    /// [format specification mini-language]: https://docs.python.org/3/library/string.html#format-specification-mini-language
    pub(crate) static INVALID_FORMAT_SPEC = {
        summary: "detects a format spec the value's `__format__` does not accept",
        status: LintStatus::stable("0.0.68"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a value rendered as text when its class says nothing about
    /// how it should look.
    ///
    /// ## Why is this bad?
    /// A class that defines nothing the site can use falls back to the
    /// interpreter's own default, which prints the class name and the address
    /// the object happens to sit at — `<__main__.A object at 0x102bcc6a0>`.
    /// That is never what the message was meant to say, and the address makes
    /// the output differ on every run.
    ///
    /// Which dunders count depends on what the site asks for, because the
    /// fallbacks run one way only: `object.__str__` calls `__repr__`, and
    /// `object.__format__` calls `str`, but nothing falls back to `__str__`.
    ///
    /// - `repr(x)`, `ascii(x)`, `f"{x!r}"` — only `__repr__`
    /// - `str(x)`, `print(x)`, `f"{x!s}"` — `__str__` or `__repr__`
    /// - `format(x)`, `f"{x}"` — `__format__`, `__str__` or `__repr__`
    ///
    /// Only a class written in source is judged. A stub leaves these dunders
    /// out whether or not the runtime class has them — `int` declares none of
    /// the three and still prints as a number — so a class that comes from a
    /// stub, or that inherits from one, is not reported. The exception is a
    /// stub named in `analysis.implicit-object-repr-report-types`, which
    /// defaults to `types.FunctionType` and `builtins.type`: printing a bare
    /// function or class object is the same mistake, and neither stub is
    /// hiding a rendering.
    ///
    /// ## Options
    /// - `analysis.implicit-object-repr-exempt-types`
    /// - `analysis.implicit-object-repr-report-types`
    ///
    /// ## Examples
    /// ```python
    /// class Point:
    ///     def __init__(self, x: int):
    ///         self.x = x
    ///
    /// print(Point(1))    # warning: prints `<__main__.Point object at 0x...>`
    /// f"at {Point(1)}"   # warning
    ///
    /// class Spoken:
    ///     def __str__(self) -> str:
    ///         return "Spoken()"
    ///
    /// print(Spoken())    # ok
    /// repr(Spoken())     # warning: `__str__` is not what `repr` asks for
    ///
    /// class Labelled:
    ///     def __repr__(self) -> str:
    ///         return "Labelled()"
    ///
    /// print(Labelled())  # ok — `str` falls back to `__repr__`
    /// repr(Labelled())   # ok
    ///
    /// def helper() -> None: ...
    ///
    /// print(helper)      # warning: prints `<function helper at 0x...>`
    /// print(Labelled)    # warning: prints `<class '__main__.Labelled'>`
    /// ```
    pub(crate) static IMPLICIT_OBJECT_REPR = {
        summary: "detects a value printed through `object.__repr__`",
        status: LintStatus::stable("0.0.68"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for an explicit `-> None` return annotation that leaves the function's
    /// type exactly where deleting it would.
    ///
    /// ## Why is this bad?
    /// Once unannotated signatures are recovered, `None` is what a `def` already
    /// means when it says nothing about its return type, so writing it out adds a
    /// word without adding information. Leaving it off is also how the type reads
    /// back: `reveal_type` of such a function shows `def f()`, not `def f() -> None`.
    ///
    /// Nothing is reported when neither option below is on — there `-> None` is
    /// load-bearing, since removing it makes the function return `Unknown`.
    ///
    /// Where the type would come from instead does not matter, only whether it is
    /// still `None`. A `def` that would return something else keeps its annotation: a
    /// body that always raises returns `Never`, a generator returns a generator, and
    /// an override or an overload implementation returns whatever it inherits.
    ///
    /// ## Examples
    /// ```python
    /// def f() -> None:  # warning: redundant `-> None`
    ///     print("hi")
    ///
    /// def g():  # ok — says the same thing
    ///     print("hi")
    ///
    /// def h() -> None:  # ok — the body returns `Never`, not `None`
    ///     raise ValueError
    ///
    /// class Base:
    ///     def m(self) -> int | None: ...
    ///
    /// class Sub(Base):
    ///     def m(self) -> None:  # ok — without it, `m` would return `int | None`
    ///         print("hi")
    /// ```
    ///
    /// ## Options
    /// - `analysis.return-type-inference`
    /// - `analysis.sound-types`
    pub(crate) static REDUNDANT_RETURN_ANNOTATION = {
        summary: "detects an explicit `-> None` that is already the default",
        status: LintStatus::stable("0.0.62"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a function that declares a return type but can never return, because a
    /// `while` loop in its body has no way out: once it is entered, it goes round until
    /// something raises.
    ///
    /// ## Why is this bad?
    /// A call to the function never finishes, but its signature says that it hands back a
    /// value, so every caller is written as if it continues after the call. `Never` is the
    /// return type of a function that does not return: with it, the code after a call is
    /// known to be unreachable, and a loop that was meant to stop is told apart from one that
    /// was meant to run forever.
    ///
    /// The loop has to be able to go round: one whose body always raises is not what keeps
    /// the function from returning, and a function that never returns because it always
    /// raises is not reported. Neither is a generator, whose call returns before its body
    /// runs.
    ///
    /// ## Examples
    /// ```python
    /// def f() -> int:  # warning: `f` never returns
    ///     while True:
    ///         pass
    ///
    /// def serve() -> Never:  # ok
    ///     while True:
    ///         handle()
    ///
    /// def first_line() -> str:  # ok — the loop can be left through `return`
    ///     while True:
    ///         if line := input():
    ///             return line
    /// ```
    pub(crate) static NON_TERMINATING_FUNCTION = {
        summary: "detects a function with a return type that never returns because of a loop that never exits",
        status: LintStatus::stable("0.0.10"),
        default_level: Level::Warn,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    /// ## What it does
    /// Checks for a declaration inside a [trailing lambda] block that gives the block a
    /// name the block's receiver already has a member for.
    ///
    /// ## Why is this bad?
    /// The declaration takes the name away from the member for the whole block. A bare
    /// `href = "/x"` there writes the receiver's `href`, and reading `href` means the
    /// receiver's `href` — so a `let href` two lines away silently makes both mean
    /// something else.
    ///
    /// Shadowing is what a declaration is for, so this is a warning rather than an error:
    /// it is how you ask for a name of your own when the receiver happens to have one
    /// already. Renaming the local says the same thing without the ambiguity.
    ///
    /// ## Examples
    /// ```by
    /// class Tag:
    ///     var href: str
    ///
    ///     def div(self, block: Tag.() -> None) -> None:
    ///         block(self)
    ///
    /// def build(t: Tag) -> None:
    ///     t.div:
    ///         href = "/x"      # ok, writes `t.href`
    ///         let href = "/x"  # warning: shadows `t.href` for the whole block
    /// ```
    ///
    /// [trailing lambda]: https://basedpython.org/features/trailing-lambdas/
    pub(crate) static SHADOWED_RECEIVER_MEMBER = {
        summary: "detects a block declaration that shadows the receiver's member of the same name",
        status: LintStatus::stable("0.0.71"),
        default_level: Level::Warn,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unshippable-first-party-module.md")]
    pub(crate) static UNSHIPPABLE_FIRST_PARTY_MODULE = {
        summary: "detects a module a wheel of the project installs otherwise than `by check` resolves it, or does not ship",
        status: LintStatus::stable("0.0.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/shadowed-first-party-module.md")]
    pub(crate) static SHADOWED_FIRST_PARTY_MODULE = {
        summary: "detects a module `by check` resolves to another module than the built project imports",
        status: LintStatus::stable("0.0.3"),
        default_level: Level::Error,
        ty_compat: TyCompat::BasedPython,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-union-attribute.md")]
    pub(crate) static MISSING_UNION_ATTRIBUTE = {
        summary: "detects attribute accesses where some union members lack the attribute",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/non-literal-typed-dict-key.md")]
    pub(crate) static NON_LITERAL_TYPED_DICT_KEY = {
        summary: "detects non-literal string keys in TypedDict subscripts",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/unknown-typed-dict-constructor-key.md")]
    pub(crate) static UNKNOWN_TYPED_DICT_CONSTRUCTOR_KEY = {
        summary: "detects unknown keys when constructing a TypedDict",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/missing-overload-implementation.md")]
    pub(crate) static MISSING_OVERLOAD_IMPLEMENTATION = {
        summary: "detects overloaded functions missing a required implementation",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/inconsistent-overload-implementation.md")]
    pub(crate) static INCONSISTENT_OVERLOAD_IMPLEMENTATION = {
        summary: "detects implementations that are inconsistent with their overloads",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/inconsistent-overload-decorator.md")]
    pub(crate) static INCONSISTENT_OVERLOAD_DECORATOR = {
        summary: "detects inconsistent use of `@staticmethod` or `@classmethod` on overloaded methods",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    #[doc = include_str!("../../resources/lint_docs/misplaced-overload-decorator.md")]
    pub(crate) static MISPLACED_OVERLOAD_DECORATOR = {
        summary: "detects misplaced `@final` or `@override` decorators on overloaded methods",
        status: LintStatus::stable("0.0.100"),
        default_level: Level::Error,
    }
}

declare_lint! {
    /// Use `single-overload`, `inconsistent-overload-decorator`, `misplaced-overload-decorator`,
    /// `missing-overload-implementation`, and/or `inconsistent-overload-implementation` instead.
    static INVALID_OVERLOAD = {
        summary: "detects invalid `@overload` usages",
        status: LintStatus::removed(
            "0.0.100",
            "This rule has been split into multiple focussed rules with different severities.",
        ),
        default_level: Level::Error,
    }
}

/// basedpython: whether what `lint` is reported on may raise when it runs
///
/// an error is taken to say so unless it is known not to, so that a new one makes
/// [`super::ide_support::data_flow()`] say less than it could, never more. a warning about something
/// that raises has to be named here
pub(super) fn may_fail_at_runtime(lint: LintId) -> bool {
    const NOT_FAILING: &[&LintMetadata] = &[
        // about types the program never looks at
        &ASSERT_TYPE_UNSPELLABLE_SUBTYPE,
        &INVALID_PARAMETER_DEFAULT,
        &MISSING_TYPED_DICT_KEY,
        &TYPE_ASSERTION_FAILURE,
        // a `raise` in any of these does raise, and what they object to is where it goes
        &INVALID_RAISE,
        &OVERRIDE_RAISE,
        &UNDECLARED_RAISE,
        &UNHANDLED_EXCEPTION,
    ];
    const FAILING_WARNINGS: &[&LintMetadata] = &[
        &NON_OVERLAPPING_CAST,
        &POSSIBLY_MISSING_IMPLICIT_CALL,
        &POSSIBLY_MISSING_SUBMODULE,
        &UNDEFINED_REVEAL,
        &UNRESOLVED_REFERENCE,
    ];
    let is_in = |rules: &[&'static LintMetadata]| rules.iter().any(|rule| LintId::of(rule) == lint);
    if lint.default_level() == Level::Error {
        !is_in(NOT_FAILING)
    } else {
        is_in(FAILING_WARNINGS)
    }
}

/// A collection of type check diagnostics.
#[derive(Default, Eq, PartialEq, get_size2::GetSize)]
pub struct TypeCheckDiagnostics {
    diagnostics: Vec<Diagnostic>,
    used_suppressions: FxHashSet<FileSuppressionId>,
    /// basedpython: allocated by the first use recorded. every inference builder holds its
    /// diagnostics by value, and inference recurses through builders on the stack, so the
    /// record is kept out of line
    uses: Option<Box<InferenceUses>>,
}

/// basedpython: what an inference relied on that the semantic index has no record of
#[derive(Default, Eq, PartialEq, get_size2::GetSize)]
struct InferenceUses {
    /// the modules whose `extension` or conformance supplied something inference relied on —
    /// a member, an operator's dunder, a conversion, a conformance. none of these reads a name
    /// the module's import binds, so the import that makes the module's extensions applicable
    /// is used only through this record (see `unused-import`)
    extension_modules: FxHashSet<File>,
    /// the names inference read as every binding their scope makes, where the semantic index
    /// records no read — a receiver callable read as a method (`x.fn()`), a name in an
    /// annotation, which is evaluated lazily, a name read through `global`, the enum a
    /// context-sensitive name or case name is lowered to qualify (`Color.Red`), and each
    /// module-level name a runtime spelling the transpiled program writes reads. each is a
    /// symbol of the scope that owns it
    scope_reads: FxHashSet<(FileScopeId, ScopedSymbolId)>,
    /// the sites that write module-level names into code that runs, whose names are checked
    /// once the file is inferred ([`crate::types::runtime_reads`])
    runtime_read_checks: Vec<RuntimeReadCheck>,
    /// every type expression the transpiler writes as the type it means: an f-string inferred
    /// as a template literal type, written as the `str` or `Literal[...]` it means, so none of
    /// the f-string's own syntax reaches the python, whatever version that python is for, and
    /// a symbolic operation, written as the type it folds to
    written_types: Vec<WrittenType>,
    /// every boolean operation read as a type expression, the union `1 or 2` spells in
    /// `a: 1 or 2`, which evaluates all its operands where a value short-circuits. the semantic
    /// index cannot tell which reading an operation has, so reachability asks this record
    /// ([`crate::reachability::is_range_reachable_reading`])
    type_read_bool_ops: FxHashSet<NodeIndex>,
    /// diagnostics reported inside an operand of a boolean operation another inference reads,
    /// as `x` in `a: 1 or (lambda: x)()`, which are reported once the file says whether the
    /// operation was read as a type ([`TypeCheckDiagnostics::decide_reachability`])
    undecided: Vec<UndecidedDiagnostic>,
    /// the operations inference found to fail in a program a debugger is stopped in, whether or
    /// not a comment or a setting hides the report of it, which says nothing of what the program
    /// does ([`may_fail_at_runtime`])
    failing_operations: Vec<TextRange>,
}

/// basedpython: a diagnostic whose code's reachability is decided once the file is inferred
#[derive(Clone, Eq, PartialEq, get_size2::GetSize)]
struct UndecidedDiagnostic {
    diagnostic: Diagnostic,
    scope: FileScopeId,
    range: TextRange,
}

/// reports a bare call of the reified generic function `name` whose specialization cannot be
/// written into the call, saying why — `None` when it would have to pass through unpacked
/// arguments
pub(crate) fn report_unspecialized_reified_call<'db>(
    context: &InferContext<'db, '_>,
    call: TextRange,
    name: &str,
    failure: Option<ReifiedInferenceError<'db>>,
) {
    let Some(builder) = context.report_lint(&UNSPECIALIZED_REIFIED_GENERIC, call) else {
        return;
    };
    let (db, env) = (context.db(), context.program_environment());
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Cannot call reified generic function `{name}` without explicit specialization"
    ));
    match failure {
        None => diagnostic.info(format_args!(
            "the inferred specialization cannot be injected through unpacked arguments — \
             specialize with `{name}[...]`"
        )),
        Some(ReifiedInferenceError::Unsolved(parameter)) => diagnostic.info(format_args!(
            "reified type parameter `{parameter}` cannot be inferred from the arguments — \
             specialize with `{name}[...]`"
        )),
        Some(ReifiedInferenceError::Unspellable(parameter, ty)) => {
            diagnostic.info(format_args!(
                "inferred type `{}` for type parameter `{parameter}` has no runtime spelling — \
                 specialize with `{name}[...]`",
                ty.display(db, env),
            ));
        }
        Some(ReifiedInferenceError::NotAtRuntime(read, binding)) => {
            diagnostic.info(binding.describe(&read));
        }
        Some(ReifiedInferenceError::NoBinding) => diagnostic.info(format_args!(
            "the specialization cannot be inferred from this call — specialize with \
             `{name}[...]`"
        )),
        Some(ReifiedInferenceError::DifferentPerCallee) => diagnostic.info(
            "the call may run one of several functions, and their type parameters are not \
             solved to the same types — call each of them by itself",
        ),
        Some(ReifiedInferenceError::Untestable(ty)) => {
            report_untestable_alternative(context, &mut diagnostic, ty);
        }
        Some(ReifiedInferenceError::UnspellableAlternative(ty)) => {
            report_unspellable_alternative(context, &mut diagnostic, ty);
        }
    }
}

fn report_untestable_alternative<'db>(
    context: &InferContext<'db, '_>,
    diagnostic: &mut Diagnostic,
    ty: Type<'db>,
) {
    diagnostic.info(format_args!(
        "the call is solved differently for each alternative of the argument, and nothing at \
         runtime tells whether a value is a `{}`",
        ty.display(context.db(), context.program_environment()),
    ));
}

fn report_unspellable_alternative<'db>(
    context: &InferContext<'db, '_>,
    diagnostic: &mut Diagnostic,
    ty: Type<'db>,
) {
    diagnostic.info(format_args!(
        "the call is solved differently for each alternative of the argument, and `{}` has no \
         runtime spelling to test a value against",
        ty.display(context.db(), context.program_environment()),
    ));
}

/// reports a call solved once for each alternative of a union argument, or whose callee is
/// written `A[int] & A[str]`, where the specialization to call can't be decided at runtime
pub(crate) fn report_undecided_specialization<'db>(
    context: &InferContext<'db, '_>,
    call: TextRange,
    generic: &ReifiedGeneric,
    failure: ReifiedInferenceError<'db>,
) {
    match generic {
        ReifiedGeneric::Function(name) => {
            report_unspecialized_reified_call(context, call, name, Some(failure));
        }
        ReifiedGeneric::Class(name) => {
            report_unspecialized_reified_construction(context, call, name, failure);
        }
        ReifiedGeneric::Specializations => {
            let Some(builder) = context.report_lint(&UNSPECIALIZED_REIFIED_GENERIC, call) else {
                return;
            };
            let mut diagnostic =
                builder.into_diagnostic("Cannot decide which specialization to call");
            match failure {
                ReifiedInferenceError::Untestable(ty) => {
                    report_untestable_alternative(context, &mut diagnostic, ty);
                }
                ReifiedInferenceError::UnspellableAlternative(ty) => {
                    report_unspellable_alternative(context, &mut diagnostic, ty);
                }
                ReifiedInferenceError::NotAtRuntime(read, binding) => {
                    diagnostic.info(binding.describe(&read));
                }
                ReifiedInferenceError::Unsolved(_)
                | ReifiedInferenceError::Unspellable(..)
                | ReifiedInferenceError::DifferentPerCallee
                | ReifiedInferenceError::NoBinding => {
                    diagnostic.info("the arguments decide it, so none of them can be unpacked");
                }
            }
        }
    }
}

/// reports a bare construction of the reified generic class `name` whose specialization
/// cannot be written into the call, saying why
pub(crate) fn report_unspecialized_reified_construction<'db>(
    context: &InferContext<'db, '_>,
    call: TextRange,
    name: &str,
    failure: ReifiedInferenceError<'db>,
) {
    let Some(builder) = context.report_lint(&UNSPECIALIZED_REIFIED_GENERIC, call) else {
        return;
    };
    let (db, env) = (context.db(), context.program_environment());
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Cannot construct reified generic class `{name}` without a specialization"
    ));
    match failure {
        ReifiedInferenceError::Unsolved(parameter) => diagnostic.info(format_args!(
            "reified type parameter `{parameter}` cannot be inferred here — construct a \
             specialization, as in `{name}[int](...)`"
        )),
        ReifiedInferenceError::Unspellable(parameter, ty) => diagnostic.info(format_args!(
            "inferred type `{}` for type parameter `{parameter}` has no runtime spelling — \
             construct a specialization, as in `{name}[int](...)`",
            ty.display(db, env),
        )),
        ReifiedInferenceError::NotAtRuntime(read, binding) => {
            diagnostic.info(binding.describe(&read));
        }
        ReifiedInferenceError::DifferentPerCallee | ReifiedInferenceError::NoBinding => diagnostic
            .info(format_args!(
                "the specialization cannot be inferred from this call — construct one, as in \
             `{name}[int](...)`"
            )),
        ReifiedInferenceError::Untestable(ty) => {
            report_untestable_alternative(context, &mut diagnostic, ty);
        }
        ReifiedInferenceError::UnspellableAlternative(ty) => {
            report_unspellable_alternative(context, &mut diagnostic, ty);
        }
    }
}

/// reports a call of the classmethod `method` on the reified generic class `class` itself, which
/// reads a type argument the bare class has none of
pub(crate) fn report_unspecialized_reified_classmethod(
    context: &InferContext<'_, '_>,
    call: TextRange,
    method: &str,
    class: &str,
    parameter: &str,
) {
    let Some(builder) = context.report_lint(&UNSPECIALIZED_REIFIED_GENERIC, call) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Cannot call classmethod `{method}` on reified generic class `{class}` without a \
         specialization"
    ));
    diagnostic.info(format_args!(
        "`{method}` reads the type argument of `{parameter}`, which the bare class has none of — \
         call it on a specialization, as in `{class}[int].{method}()`"
    ));
}

pub(crate) fn report_erased_type_check(
    context: &InferContext<'_, '_>,
    primary: TextRange,
    target: &str,
    reason: ErasedTargetReason,
) {
    erased_type_check_diagnostic(context, primary, target, reason);
}

/// reports a type argument given to a type parameter that the generic `generic` goes on to test
/// a value against, which the runtime can't do with this one. the reason is the one `value is
/// target` written in place gets, or would get if a type parameter didn't hold the target
pub(crate) fn report_untestable_type_argument(
    context: &InferContext<'_, '_>,
    primary: TextRange,
    target: &str,
    reason: ErasedTargetReason,
    generic: &str,
    parameter: &str,
) {
    if let Some(mut diagnostic) = erased_type_check_diagnostic(context, primary, target, reason) {
        diagnostic.info(format_args!(
            "`{generic}` tests a value against its type parameter `{parameter}`"
        ));
    }
}

/// reports the operand annotation of a `.by` operator dunder whose domain the runtime can't test
/// an operand against. the dunder would run with an operand dispatch moves past
pub(crate) fn report_untestable_operand(
    context: &InferContext<'_, '_>,
    primary: TextRange,
    target: &str,
    reason: UntestableOperand,
    dunder: &str,
) {
    let diagnostic = match reason {
        UntestableOperand::Erased(reason) => {
            erased_type_check_diagnostic(context, primary, target, reason)
        }
        UntestableOperand::Inexact => {
            context
                .report_lint(&ERASED_TYPE_CHECK, primary)
                .map(|builder| {
                    let mut diagnostic = builder.into_diagnostic(format_args!(
                        "`is {target}` cannot be checked at runtime: the test can't tell that an \
                         operand is outside it"
                    ));
                    diagnostic.info(format_args!(
                        "the runtime test reads what a value's class records of its type, and \
                         a class that records nothing would be taken for one outside `{target}`"
                    ));
                    diagnostic.info(format_args!(
                        "a protocol decorated with `@typing.runtime_checkable` is tested by the \
                         presence of its members, which python checks itself"
                    ));
                    diagnostic
                })
        }
    };
    if let Some(mut diagnostic) = diagnostic {
        diagnostic.info(format_args!(
            "`{dunder}` hands back an operand outside `{target}` as `NotImplemented`, so that \
             python moves on to the other operand, and tests it before its body runs"
        ));
    }
}

fn erased_type_check_diagnostic<'ctx, 'db>(
    context: &'ctx InferContext<'db, '_>,
    primary: TextRange,
    target: &str,
    reason: ErasedTargetReason,
) -> Option<LintDiagnosticGuard<'ctx, 'db>> {
    let builder = context.report_lint(&ERASED_TYPE_CHECK, primary)?;
    Some(match reason {
        ErasedTargetReason::NotAtRuntime(name, binding) => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: {}",
                binding.why_not_checkable(&name)
            ));
            diagnostic.info(binding.describe(&name));
            diagnostic
        }
        ErasedTargetReason::Protocol => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: a protocol's instances don't \
                 record which specialization they satisfy"
            ));
            diagnostic.info(format_args!(
                "an instance's `__orig_class__` names its concrete class, never the protocol, \
                 and a structural `isinstance` check can't see type arguments"
            ));
            diagnostic.info(format_args!(
                "reify the type parameter (`def f[T](x: T)`), or test against a concrete class \
                 that records the specialization on its instances or across its mro"
            ));
            diagnostic
        }
        ErasedTargetReason::NotSubscriptable { asks_even_bare } => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: the target class cannot be \
                 subscripted"
            ));
            match asks_even_bare {
                Some(class) => {
                    diagnostic.info(format_args!(
                        "`{class}` has no `__class_getitem__` on some python version the program \
                         supports, and a type parameter with a default makes it ask for a \
                         specialization even written bare"
                    ));
                    diagnostic.info(format_args!(
                        "test with `isinstance(value, {class})`, which asks only about the class"
                    ));
                }
                None => {
                    diagnostic.info(format_args!(
                        "the class has no `__class_getitem__` on some python version the program \
                         supports, so the test's runtime check would raise `TypeError` evaluating \
                         `{target}`"
                    ));
                    diagnostic.info(format_args!(
                        "drop the type arguments and test against the bare class, which is all \
                         the runtime records anyway"
                    ));
                }
            }
            diagnostic
        }
        ErasedTargetReason::BuiltinCollection => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: a builtin collection's instances \
                 don't record their type arguments"
            ));
            diagnostic.info(format_args!(
                "test against a subclass that fixes the arguments (`class B(list[int])`), \
                 whose `__orig_bases__` the probe can unwind"
            ));
            diagnostic
        }
        ErasedTargetReason::Dynamic => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: `{target}` admits every value, \
                 so there is nothing for the test to look for"
            ));
            diagnostic.info(format_args!(
                "a test that can only answer `True` narrows nothing; drop it, or name the \
                 type the value is expected to have"
            ));
            diagnostic
        }
        ErasedTargetReason::Callable => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: a callable's parameter and \
                 return types are not recorded on the value"
            ));
            diagnostic.info(format_args!(
                "the runtime can see that a value is callable and nothing more, so the \
                 signature would be assumed rather than checked"
            ));
            diagnostic.info(format_args!(
                "test against a bare `Callable`, which asks only what the runtime records, \
                 or take the value's type from the call site"
            ));
            diagnostic
        }
        ErasedTargetReason::TypedDict => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: a `TypedDict`'s instances are \
                 plain dicts"
            ));
            diagnostic.info(format_args!(
                "the test could only ask whether the value is a `dict`, assuming every key \
                 and value type `{target}` declares"
            ));
            diagnostic.info(format_args!(
                "`isinstance` refuses a `TypedDict` for the same reason"
            ));
            diagnostic
        }
        ErasedTargetReason::NonRuntimeCheckableProtocol => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: `{target}` has a member with no \
                 runtime spelling"
            ));
            diagnostic.info(format_args!(
                "a member whose type the emitted python cannot name leaves nothing to check \
                 the value's own annotation against"
            ));
            diagnostic.info(format_args!(
                "decorate `{target}` with `@typing.runtime_checkable` for the check python \
                 itself performs, which asks only that the members are present"
            ));
            diagnostic
        }
        ErasedTargetReason::Intersection => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: an intersection has no single \
                 runtime form"
            ));
            diagnostic.info(format_args!(
                "test each part separately and join the tests with `and`"
            ));
            diagnostic
        }
        ErasedTargetReason::Subclass => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: `issubclass` cannot take what \
                 `{target}` is parameterized by"
            ));
            diagnostic.info(format_args!(
                "the test can see that the value is a class and nothing more; name the class \
                 it must be a subclass of"
            ));
            diagnostic
        }
        ErasedTargetReason::UncomparableLiteral => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: equality does not decide \
                 membership of `{target}`"
            ));
            diagnostic.info(format_args!(
                "`0.0 == -0.0` and `nan != nan`, so a `float` or `complex` literal names a \
                 type the runtime cannot be asked about; `LiteralString` is a property of how \
                 a value was written rather than of the value"
            ));
            diagnostic
        }
        ErasedTargetReason::Unspellable => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`is {target}` cannot be checked at runtime: `{target}` has no runtime form"
            ));
            diagnostic.info(format_args!(
                "the emitted python has no expression to evaluate for this target"
            ));
            diagnostic
        }
    })
}

/// Reports `rule` on `name_arg` when ty cannot establish that the name passed to
/// `constructor` matches the assignment target, `expected_name`.
///
/// Pass `Ok(name)` as `actual_name` after checking that the argument resolves to a string
/// different from `expected_name`. If the rule also diagnoses names whose exact value ty
/// cannot determine, pass `Err(ty)` with the argument's inferred type in that case.
///
/// Pass `None` for `fix_applicability` to report the mismatch without suggesting an edit,
/// for example when the factory would reject `expected_name`. With `Some(applicability)`,
/// [`add_mismatched_name_fix`] suggests replacing `name_arg` with a string literal containing
/// `expected_name` and may mark the edit unsafe depending on the argument and its scope.
/// basedpython: the name a `mismatched-*-name` rule expects a definition to pass its factory
pub(crate) struct ExpectedName<'a> {
    pub(crate) name: Cow<'a, str>,
    /// whether `name` is the variable's name qualified by the classes the definition stands in,
    /// which the diagnostic's message then says
    pub(crate) qualified: bool,
}

impl<'a> ExpectedName<'a> {
    /// the variable's name alone
    pub(crate) fn plain(name: &'a str) -> Self {
        Self {
            name: Cow::Borrowed(name),
            qualified: false,
        }
    }

    /// the variable's name qualified by the classes the definition stands in
    pub(crate) fn qualified(name: String) -> Self {
        Self {
            name: Cow::Owned(name),
            qualified: true,
        }
    }

    /// what a diagnostic's message adds after "the variable it is assigned to"
    pub(crate) fn qualification(&self) -> &'static str {
        if self.qualified {
            ", qualified by its enclosing classes"
        } else {
            ""
        }
    }
}

impl fmt::Display for ExpectedName<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl std::ops::Deref for ExpectedName<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        &self.name
    }
}

pub(crate) fn report_mismatched_type_name<'db>(
    context: &InferContext<'db, '_>,
    rule: &'static LintMetadata,
    name_arg: &ast::Expr,
    constructor: impl fmt::Display,
    expected_name: &ExpectedName<'_>,
    actual_name: Result<&str, Type<'db>>,
    fix_applicability: Option<Applicability>,
) {
    // We infer `LiteralString` for very long strings, so `actual_name` can be `Err` even
    // for a matching literal. Check its value directly so applying the fix clears the diagnostic.
    if actual_name.is_err()
        && let ast::Expr::StringLiteral(literal) = name_arg
        && literal.value == **expected_name
    {
        return;
    }

    let Some(builder) = context.report_lint(rule, name_arg) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "The name passed to `{constructor}` must match the variable it is assigned to{}",
        expected_name.qualification(),
    ));
    match actual_name {
        Ok(actual_name) => {
            diagnostic.set_primary_annotation_message(format_args!(
                "Expected \"{expected_name}\", got \"{actual_name}\""
            ));
        }
        Err(name_ty) => {
            diagnostic.set_primary_annotation_message(format_args!(
                "Cannot verify that a value of type `{}` matches \"{expected_name}\"",
                name_ty.display(context.db(), context.program_environment())
            ));
        }
    }
    if let Some(applicability) = fix_applicability {
        add_mismatched_name_fix(
            context,
            &mut diagnostic,
            name_arg,
            expected_name,
            applicability,
        );
    }
}

/// Adds a fix that replaces `name_arg` with a string literal containing `expected_name`.
/// At module scope or in a stub, a bare name or a single string literal gets the supplied
/// applicability. Every other replacement is unsafe.
pub(super) fn add_mismatched_name_fix(
    context: &InferContext<'_, '_>,
    diagnostic: &mut Diagnostic,
    name_arg: &ast::Expr,
    expected_name: &str,
    applicability: Applicability,
) {
    let db = context.db();
    let flags = if let ast::Expr::StringLiteral(literal) = name_arg {
        literal.value.first_literal_flags()
    } else {
        let quote = stylist(db, context.program_file().python_file(db)).quote();
        ast::StringLiteralFlags::empty().with_quote_style(quote)
    };
    let replacement = flags.display_contents(expected_name).to_string();

    // Replacing an implicitly concatenated string can remove comments between its parts.
    // Replacing a more complex expression can remove side effects.
    let simple_argument = match name_arg {
        ast::Expr::Name(_) => true,
        ast::Expr::StringLiteral(literal) => !literal.value.is_implicit_concatenated(),
        _ => false,
    };
    // basedpython: outside module scope, changing the name changes what pickle looks the object
    // up by: a class attribute's class-qualified name like "C.Id", or the module-level name a
    // factory function's caller binds its return value to, which the local name is not
    let applicability = if simple_argument
        && (context.scope().file_scope_id(db).is_global() || context.in_stub())
    {
        // We *could* mark these fixes as always unsafe in `.py` files, because even at module
        // scope, changing the name passed in can change the behavior of working Python code.
        //
        // For example:
        //
        //     from annotationlib import ForwardRef
        //     from typing import TypeVar
        //
        //     T_co = TypeVar("T", covariant=True)
        //     ForwardRef("T").evaluate(type_params=(T_co,))
        //
        // `ForwardRef.evaluate` looks up type parameters by their runtime names. Before the fix,
        // the forward reference to `T` evaluates to the type variable bound to `T_co` in the
        // source code. However, that seems unlikely to be what anybody would want. After the fix,
        // the runtime name is also `T_co`, so the reference to `T` raises `NameError`.
        //
        // For another example, take this:
        //
        //     from typing import TypedDict
        //
        //     models = {}
        //     for name in ("User", "Team"):
        //         model = TypedDict(name, {"id": int})
        //         models[model.__name__] = model
        //
        //     assert len(models) == 2
        //
        // Here, the fix gives both classes the name "model", so the second entry overwrites
        // the first and the assertion fails. But dynamically creating `TypedDict`s like this
        // is hardly a reasonable use of `TypedDict`. No type checker is going to infer
        // distinct types for `User` and `Team` here, and there's little reason to use
        // `TypedDict` unless you want your type checker to understand the idiom.
        //
        // Since both of these cases are absurd/unreasonable, we keep the caller's
        // `Applicability::Safe` because there are also costs to marking a fix as unsafe. It won't
        // be applied automatically when running `ty check --fix`, and even if we add an
        // `--unsafe-fixes` flag in the future, the fix will still be a lot less discoverable to
        // users and therefore a lot less useful.
        applicability
    } else {
        Applicability::Unsafe
    };

    diagnostic.help(format_args!("Use `{replacement}` as the name"));
    diagnostic.set_fix(Fix::applicable_edit(
        Edit::range_replacement(replacement, name_arg.range()),
        applicability,
    ));
}

impl TypeCheckDiagnostics {
    pub(crate) fn push(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    pub(super) fn extend(&mut self, other: &TypeCheckDiagnostics) {
        self.extend_filtered(other, |_| true);
    }

    /// basedpython: records a diagnostic whose code's reachability is decided once the file is
    /// inferred
    pub(super) fn push_undecided(
        &mut self,
        diagnostic: Diagnostic,
        scope: FileScopeId,
        range: TextRange,
    ) {
        self.uses_mut().undecided.push(UndecidedDiagnostic {
            diagnostic,
            scope,
            range,
        });
    }

    /// basedpython: reports each undecided diagnostic whose code `is_reachable` says may run
    pub(crate) fn decide_reachability(
        &mut self,
        mut is_reachable: impl FnMut(FileScopeId, TextRange) -> bool,
    ) {
        let Some(uses) = &mut self.uses else {
            return;
        };
        for undecided in std::mem::take(&mut uses.undecided) {
            if is_reachable(undecided.scope, undecided.range) {
                self.diagnostics.push(undecided.diagnostic);
            }
        }
    }

    /// every diagnostic, those whose code's reachability is undecided included
    pub(crate) fn iter_with_undecided(&self) -> impl Iterator<Item = &Diagnostic> {
        let undecided = self.uses.iter().flat_map(|uses| &uses.undecided);
        self.diagnostics
            .iter()
            .chain(undecided.map(|undecided| &undecided.diagnostic))
    }

    fn extend_uses(&mut self, other: &TypeCheckDiagnostics) {
        if let Some(other_uses) = &other.uses {
            let uses = self.uses_mut();
            uses.extension_modules.extend(&other_uses.extension_modules);
            uses.scope_reads.extend(&other_uses.scope_reads);
            uses.runtime_read_checks
                .extend_from_slice(&other_uses.runtime_read_checks);
            uses.written_types
                .extend_from_slice(&other_uses.written_types);
            uses.type_read_bool_ops
                .extend(&other_uses.type_read_bool_ops);
            uses.failing_operations
                .extend_from_slice(&other_uses.failing_operations);
        }
    }

    /// basedpython: records a type expression the transpiler writes as the type it means
    pub(super) fn record_written_type(&mut self, written: WrittenType) {
        self.uses_mut().written_types.push(written);
    }

    pub(crate) fn written_types(&self) -> &[WrittenType] {
        self.uses.as_ref().map_or(&[], |uses| &uses.written_types)
    }

    /// basedpython: records that `bool_op` was read as a type expression
    pub(super) fn record_type_read_bool_op(&mut self, bool_op: NodeIndex) {
        self.uses_mut().type_read_bool_ops.insert(bool_op);
    }

    /// basedpython: every boolean operation read as a type expression
    pub(crate) fn type_read_bool_ops(&self) -> impl Iterator<Item = NodeIndex> + '_ {
        self.uses
            .iter()
            .flat_map(|uses| uses.type_read_bool_ops.iter().copied())
    }

    /// basedpython: records an operation found to fail, see [`may_fail_at_runtime`]
    pub(super) fn record_failing_operation(&mut self, operation: TextRange) {
        self.uses_mut().failing_operations.push(operation);
    }

    /// basedpython: each operation found to fail, empty but in a program a debugger is
    /// stopped in
    pub(crate) fn failing_operations(&self) -> &[TextRange] {
        self.uses
            .as_ref()
            .map_or(&[], |uses| &uses.failing_operations)
    }

    /// Extend with selected diagnostics while retaining all used suppressions and everything the
    /// inference relied on.
    pub(super) fn extend_filtered(
        &mut self,
        other: &TypeCheckDiagnostics,
        mut include: impl FnMut(&Diagnostic) -> bool,
    ) {
        self.diagnostics.extend(
            other
                .iter()
                .filter(|diagnostic| include(diagnostic))
                .cloned(),
        );
        self.used_suppressions.extend(&other.used_suppressions);
        self.extend_uses(other);
        if let Some(other_uses) = &other.uses {
            let undecided = other_uses
                .undecided
                .iter()
                .filter(|undecided| include(&undecided.diagnostic))
                .cloned();
            self.uses_mut().undecided.extend(undecided);
        }
    }

    pub(super) fn extend_diagnostics(&mut self, diagnostics: impl IntoIterator<Item = Diagnostic>) {
        self.diagnostics.extend(diagnostics);
    }

    pub(crate) fn mark_used(&mut self, suppression_id: FileSuppressionId) {
        self.used_suppressions.insert(suppression_id);
    }

    pub(crate) fn is_used(&self, suppression_id: FileSuppressionId) -> bool {
        self.used_suppressions.contains(&suppression_id)
    }

    pub(crate) fn used_len(&self) -> usize {
        self.used_suppressions.len()
    }

    /// basedpython: records that an extension or conformance declared in `module` supplied
    /// something inference relied on
    pub(crate) fn mark_extension_module_used(&mut self, module: File) {
        self.uses_mut().extension_modules.insert(module);
    }

    pub(crate) fn is_extension_module_used(&self, module: File) -> bool {
        self.uses
            .as_ref()
            .is_some_and(|uses| uses.extension_modules.contains(&module))
    }

    /// basedpython: records that inference read every binding `symbol` has in `scope`
    pub(crate) fn mark_scope_read(&mut self, scope: FileScopeId, symbol: ScopedSymbolId) {
        self.uses_mut().scope_reads.insert((scope, symbol));
    }

    pub(crate) fn scope_reads(&self) -> impl Iterator<Item = (FileScopeId, ScopedSymbolId)> {
        self.uses
            .iter()
            .flat_map(|uses| uses.scope_reads.iter().copied())
    }

    /// basedpython: records a site whose module-level names are checked once the file is
    /// inferred
    pub(crate) fn record_runtime_read_check(&mut self, check: RuntimeReadCheck) {
        self.uses_mut().runtime_read_checks.push(check);
    }

    pub(crate) fn runtime_read_checks(&self) -> &[RuntimeReadCheck] {
        self.uses
            .as_ref()
            .map_or(&[], |uses| &uses.runtime_read_checks)
    }

    fn uses_mut(&mut self) -> &mut InferenceUses {
        self.uses.get_or_insert_with(Box::default)
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.used_suppressions.shrink_to_fit();
        if let Some(uses) = &mut self.uses {
            uses.extension_modules.shrink_to_fit();
            uses.scope_reads.shrink_to_fit();
            uses.runtime_read_checks.shrink_to_fit();
            uses.written_types.shrink_to_fit();
            uses.type_read_bool_ops.shrink_to_fit();
            uses.undecided.shrink_to_fit();
            uses.failing_operations.shrink_to_fit();
        }
        self.diagnostics.shrink_to_fit();
    }

    pub(crate) fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.diagnostics
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.has_reports() && self.uses.is_none()
    }

    /// whether anything was reported, suppressed or not. a recorded extension use is not a
    /// report
    pub(crate) fn has_reports(&self) -> bool {
        !self.diagnostics.is_empty()
            || !self.used_suppressions.is_empty()
            || self
                .uses
                .as_ref()
                .is_some_and(|uses| !uses.undecided.is_empty())
    }

    fn iter(&self) -> std::slice::Iter<'_, Diagnostic> {
        self.diagnostics().iter()
    }

    fn diagnostics(&self) -> &[Diagnostic] {
        self.diagnostics.as_slice()
    }
}

impl std::fmt::Debug for TypeCheckDiagnostics {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        self.diagnostics().fmt(f)
    }
}

impl IntoIterator for TypeCheckDiagnostics {
    type Item = Diagnostic;
    type IntoIter = std::vec::IntoIter<Diagnostic>;

    fn into_iter(self) -> Self::IntoIter {
        self.into_diagnostics().into_iter()
    }
}

impl<'a> IntoIterator for &'a TypeCheckDiagnostics {
    type Item = &'a Diagnostic;
    type IntoIter = std::slice::Iter<'a, Diagnostic>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Emit a diagnostic declaring that an index is out of bounds for a tuple.
pub(super) fn report_index_out_of_bounds(
    context: &InferContext,
    kind: &'static str,
    node: AnyNodeRef,
    tuple_ty: Type,
    length: impl std::fmt::Display,
    index: i64,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INDEX_OUT_OF_BOUNDS, node) else {
        return;
    };
    let env = &context.program_environment();
    builder.into_diagnostic(format_args!(
        "Index {index} is out of bounds for {kind} `{}` with length {length}",
        tuple_ty.display(db, env)
    ));
}

/// Report why applications of a `type def` that `node` makes could not be evaluated.
pub(super) fn report_applications_not_evaluated(
    context: &InferContext,
    node: &ast::ExprSubscript,
    reasons: &[String],
) {
    for reason in reasons {
        if let Some(builder) = context.report_lint(&INVALID_ARGUMENT_TYPE, node) {
            builder.into_diagnostic(reason);
        }
    }
}

/// Emit a diagnostic declaring that a type does not support subscripting.
pub(super) fn report_not_subscriptable(
    context: &InferContext,
    node: &ast::ExprSubscript,
    not_subscriptable_ty: Type,
    method: &str,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&NOT_SUBSCRIPTABLE, node) else {
        return;
    };
    let env = &context.program_environment();
    if method == "__delitem__" {
        builder.into_diagnostic(format_args!(
            "Cannot delete subscript on object of type `{}` with no `{method}` method",
            not_subscriptable_ty.display(db, env)
        ));
    } else {
        builder.into_diagnostic(format_args!(
            "Cannot subscript object of type `{}` with no `{method}` method",
            not_subscriptable_ty.display(db, env)
        ));
    }
}

pub(super) fn report_slice_step_size_zero(context: &InferContext, node: AnyNodeRef) {
    let Some(builder) = context.report_lint(&ZERO_STEPSIZE_IN_SLICE, node) else {
        return;
    };
    builder.into_diagnostic("Slice step size cannot be zero");
}

// We avoid emitting invalid assignment diagnostic for literal assignments to a `TypedDict`, as
// they can only occur if we already failed to validate the dict (and emitted some diagnostic).
pub(crate) fn is_invalid_typed_dict_literal<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    target_ty: Type<'db>,
    source: AnyNodeRef<'_>,
) -> bool {
    matches!(source, AnyNodeRef::ExprDict(_))
        && target_ty
            .filter_union(db, env, Type::is_typed_dict)
            .as_typed_dict()
            .is_some()
}

pub(super) fn note_numbers_module_not_supported<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    diag: &mut Diagnostic,
    target_ty: Type<'db>,
    value_ty: Type<'db>,
) {
    const BUILTIN_NUMBERS: [KnownClass; 3] =
        [KnownClass::Int, KnownClass::Float, KnownClass::Complex];

    if let Type::NominalInstance(target_instance) = target_ty {
        let file = target_instance
            .class(db, env)
            .class_literal(db)
            .program_file(db);
        if let Some(module) = file_to_module(db, file.resolver_file(db))
            && module.is_known(db, KnownModule::Numbers)
        {
            let is_numeric = value_ty.is_subtype_of(
                db,
                env,
                UnionType::from_elements(
                    db,
                    env,
                    BUILTIN_NUMBERS.iter().map(|cls| cls.to_instance(db, env)),
                ),
            );

            if is_numeric {
                diag.info(
                    "Types from the `numbers` module aren't supported for static type checking",
                );
                diag.help("Consider using a protocol instead, such as `typing.SupportsFloat`");
            }
        }
    }
}

fn covariant_supertype_hint<'db>(
    class: ClassLiteral<'db>,
    db: &'db dyn Db,
    mismatched_invariant_parameters: &[usize],
) -> Option<&'static str> {
    match (class.known(db), mismatched_invariant_parameters) {
        (Some(KnownClass::List | KnownClass::Deque), [0]) => {
            Some("Consider using the covariant supertype `collections.abc.Sequence`")
        }
        (Some(KnownClass::Set), [0]) => {
            Some("Consider using the covariant supertype `collections.abc.Set`")
        }
        (
            Some(
                KnownClass::Dict
                | KnownClass::DefaultDict
                | KnownClass::OrderedDict
                | KnownClass::ChainMap,
            ),
            [1],
        ) => Some(
            "Consider using the supertype `collections.abc.Mapping`, \
            which is covariant in its value type",
        ),
        _ => None,
    }
}

/// Add a diagnostic hint for cases like an invalid `list[bool]` to `list[int]` assignment,
/// that fails due to invariance.
pub(super) fn add_invariant_generic_hints<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    diag: &mut Diagnostic,
    expected_ty: Type<'db>,
    provided_ty: Type<'db>,
) {
    let Some((expected_class, expected_specialization)) = expected_ty.class_specialization(db, env)
    else {
        return;
    };
    let Some((provided_class, provided_specialization)) = provided_ty.class_specialization(db, env)
    else {
        return;
    };

    if expected_class != provided_class {
        return;
    }

    let generic_context = expected_specialization.generic_context(db);
    if generic_context != provided_specialization.generic_context(db) {
        return;
    }

    let mismatched_invariant_arguments = generic_context
        .variables(db)
        .zip(expected_specialization.types(db))
        .zip(provided_specialization.types(db))
        .enumerate()
        .filter_map(|(index, ((bound_typevar, expected_arg), provided_arg))| {
            (bound_typevar.variance(db) == TypeVarVariance::Invariant
                && !expected_arg.is_equivalent_to(db, env, *provided_arg))
            .then_some((index, expected_arg, provided_arg))
        });

    let mut mismatch_indices = Vec::new();
    for (index, expected_arg, provided_arg) in mismatched_invariant_arguments {
        if !provided_arg.is_assignable_to(db, env, *expected_arg) {
            return;
        }
        mismatch_indices.push(index);
    }

    if mismatch_indices.is_empty() {
        return;
    }

    let class_name = expected_class.name(db);
    let message = match (generic_context.len(db), mismatch_indices.as_slice()) {
        (1, _) => {
            format!("`{class_name}` is invariant in its type parameter")
        }
        (_, [0]) => format!("`{class_name}` is invariant in its first type parameter"),
        (_, [1]) => format!("`{class_name}` is invariant in its second type parameter"),
        (_, [2]) => format!("`{class_name}` is invariant in its third type parameter"),
        (2, [0, 1]) => {
            format!("`{class_name}` is invariant in its first and second type parameters")
        }
        _ => format!("`{class_name}` is invariant in (one of) its type parameters"),
    };
    diag.info(message);

    if let Some(note) = covariant_supertype_hint(expected_class, db, &mismatch_indices) {
        diag.info(note);
    }
    diag.info(
        "For more information, see https://docs.astral.sh/ty/reference/typing-faq/#invariant-generics",
    );
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum DeclarationKind {
    VariadicParameter,
    KeywordVariadicParameter,
    Regular,
    InheritedClassVar,
}

#[derive(Copy, Clone)]
pub(super) enum AssignmentDeclaration<'db> {
    /// The assignment has its own annotation or a separate declaration in the same file.
    Ordinary(Option<Definition<'db>>),
    /// A bare `ClassVar` on this assignment takes its value type from a base class.
    InheritedClassVar,
}

struct AssignmentDeclarationAnnotation {
    range: TextRange,
    declaration_kind: DeclarationKind,
}

impl AssignmentDeclarationAnnotation {
    fn into_annotation(
        self,
        context: &InferContext,
        target_type_display: impl fmt::Display,
        ordinary_message: impl fmt::Display,
    ) -> Annotation {
        let annotation = context.secondary(self.range);

        match self.declaration_kind {
            DeclarationKind::KeywordVariadicParameter => annotation.message(format_args!(
                "Keyword-variadic parameter annotation declares the type as `{target_type_display}`"
            )),
            DeclarationKind::VariadicParameter => annotation.message(format_args!(
                "Variadic parameter annotation declares the type as `{target_type_display}`"
            )),
            DeclarationKind::Regular => annotation.message(ordinary_message),
            DeclarationKind::InheritedClassVar => annotation.message(format_args!(
                "Class variable inherits type `{target_type_display}`"
            )),
        }
    }
}

/// Locate the annotation that uniquely declares an assignment target's type.
fn assignment_declaration_annotation<'db>(
    context: &InferContext<'db, '_>,
    definition_kind: &DefinitionKind<'db>,
    declaration: AssignmentDeclaration<'db>,
) -> Option<AssignmentDeclarationAnnotation> {
    let db = context.db();
    let (declaration_definition_kind, kind) = match (declaration, definition_kind) {
        (AssignmentDeclaration::InheritedClassVar, _) => {
            (definition_kind, DeclarationKind::InheritedClassVar)
        }
        (_, DefinitionKind::AnnotatedAssignment(_)) => (definition_kind, DeclarationKind::Regular),
        (AssignmentDeclaration::Ordinary(prior), _) => (prior?.kind(db), DeclarationKind::Regular),
    };

    let (annotation, declaration_kind) = match declaration_definition_kind {
        DefinitionKind::AnnotatedAssignment(assignment) => {
            Some((assignment.annotation(context.module()), kind))
        }
        DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(parameter, _)) => {
            parameter
                .node(context.module())
                .parameter
                .annotation
                .as_deref()
                .map(|annotation| (annotation, DeclarationKind::Regular))
        }
        DefinitionKind::Parameter(ParameterDefinitionNodeKind::VariadicPositionalParameter(
            parameter,
            _,
        )) => parameter
            .node(context.module())
            .annotation
            .as_deref()
            .map(|annotation| (annotation, DeclarationKind::VariadicParameter)),
        DefinitionKind::Parameter(ParameterDefinitionNodeKind::VariadicKeywordParameter(
            parameter,
            _,
        )) => parameter
            .node(context.module())
            .annotation
            .as_deref()
            .map(|annotation| (annotation, DeclarationKind::KeywordVariadicParameter)),
        DefinitionKind::Import(_)
        | DefinitionKind::ImportFrom(_)
        | DefinitionKind::ImportFromSubmodule(_)
        | DefinitionKind::StarImport(_)
        | DefinitionKind::Function(_)
        | DefinitionKind::Class(_)
        | DefinitionKind::TypeAlias(_)
        | DefinitionKind::NamedExpression(_)
        | DefinitionKind::Assignment(_)
        | DefinitionKind::AugmentedAssignment(_)
        | DefinitionKind::DictKeyAssignment(_)
        | DefinitionKind::For(_)
        | DefinitionKind::Comprehension(_)
        | DefinitionKind::LambdaParameter(_)
        | DefinitionKind::WithItem(_)
        | DefinitionKind::MatchPattern(_)
        | DefinitionKind::ExceptHandler(_)
        | DefinitionKind::TypeVar(_)
        | DefinitionKind::ParamSpec(_)
        | DefinitionKind::TypeVarTuple(_)
        | DefinitionKind::LoopHeader(_)
        | DefinitionKind::StatementExpressionValue(_)
        | DefinitionKind::TypeMatchCapture(_)
        | DefinitionKind::NestedBindings(_) => None,
    }?;

    Some(AssignmentDeclarationAnnotation {
        range: annotation.range(),
        declaration_kind,
    })
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum AssignmentDiagnosticKind {
    Invalid,
    Unsound,
}

/// Return the expression assigned by an ordinary or named assignment.
fn assignment_value_node<'db, 'ast>(
    context: &InferContext<'db, 'ast>,
    definition_kind: &DefinitionKind<'db>,
) -> Option<&'ast ast::Expr> {
    match definition_kind {
        DefinitionKind::Assignment(assignment) if let Some(unpack) = assignment.unpack() => {
            let module = context.module();
            let value = assignment.value(module);

            Some(
                unpacked_assignment_value(
                    unpack.target(context.db(), module),
                    value,
                    assignment.target(module),
                )
                .unwrap_or(value),
            )
        }
        DefinitionKind::Assignment(_) | DefinitionKind::AnnotatedAssignment(_) => {
            definition_kind.value(context.module())
        }
        DefinitionKind::NamedExpression(assignment) => {
            Some(&*assignment.node(context.module()).value)
        }
        DefinitionKind::Import(_)
        | DefinitionKind::ImportFrom(_)
        | DefinitionKind::ImportFromSubmodule(_)
        | DefinitionKind::StarImport(_)
        | DefinitionKind::Function(_)
        | DefinitionKind::Class(_)
        | DefinitionKind::TypeAlias(_)
        | DefinitionKind::AugmentedAssignment(_)
        | DefinitionKind::DictKeyAssignment(_)
        | DefinitionKind::For(_)
        | DefinitionKind::Comprehension(_)
        | DefinitionKind::Parameter(_)
        | DefinitionKind::LambdaParameter(_)
        | DefinitionKind::WithItem(_)
        | DefinitionKind::MatchPattern(_)
        | DefinitionKind::ExceptHandler(_)
        | DefinitionKind::TypeVar(_)
        | DefinitionKind::ParamSpec(_)
        | DefinitionKind::TypeVarTuple(_)
        | DefinitionKind::LoopHeader(_)
        | DefinitionKind::StatementExpressionValue(_)
        | DefinitionKind::TypeMatchCapture(_)
        | DefinitionKind::NestedBindings(_) => None,
    }
}

/// Return the range of an assignment's value, including any surrounding parentheses.
fn assignment_diagnostic_range(
    context: &InferContext,
    target_node: AnyNodeRef,
    value_node: Option<&ast::Expr>,
    starred_element: Option<&StarredAssignmentElement>,
) -> TextRange {
    if let Some(starred_element) = starred_element {
        return starred_element.collected_range;
    }

    value_node
        .map(|value_node| {
            // Expand the range to include parentheses around the value, if any. This allows
            // assignment diagnostics to be suppressed on the opening or closing parenthesis:
            // ```py
            // x: str = ( # ty: ignore <- here
            //     1 + 2 + 3
            // )  # ty: ignore <- or here
            // ```
            let tokens = context.module().tokens(context.db());
            parentheses_iterator(value_node.into(), None, tokens)
                .last()
                .unwrap_or(value_node.range())
        })
        .unwrap_or_else(|| target_node.range())
}

/// The incompatible element type and source range collected into a starred unpacking target.
#[derive(Debug)]
struct StarredAssignmentElement<'db> {
    collected_range: TextRange,
    actual_type: Type<'db>,
    expected_type: Type<'db>,
}

fn assignment_display_settings<'db>(
    context: &InferContext<'db, '_>,
    target_type: Type<'db>,
    value_type: Type<'db>,
    starred_element: Option<&StarredAssignmentElement<'db>>,
) -> DisplaySettings<'db> {
    DisplaySettings::from_possibly_ambiguous_types(
        context.db(),
        context.program_environment(),
        starred_element
            .into_iter()
            .flat_map(|element| [element.actual_type, element.expected_type])
            .chain([target_type, value_type]),
    )
}

fn starred_assignment_element<'db>(
    context: &InferContext<'db, '_>,
    definition_kind: &DefinitionKind<'db>,
    target_type: Type<'db>,
    value_type: Type<'db>,
    diagnostic_kind: AssignmentDiagnosticKind,
) -> Option<StarredAssignmentElement<'db>> {
    let DefinitionKind::Assignment(assignment) = definition_kind else {
        return None;
    };
    let unpack = assignment.unpack()?;
    let db = context.db();
    let env = context.program_environment();
    let module = context.module();
    let collected = starred_assignment_values(
        unpack.target(db, module),
        assignment.value(module),
        assignment.target(module),
    )?;
    let expected_type = target_type
        .try_iterate(db, env)
        .ok()?
        .homogeneous_element_type(db, env);
    let actual_type = value_type
        .try_iterate(db, env)
        .ok()?
        .homogeneous_element_type(db, env);

    let compatible = match diagnostic_kind {
        AssignmentDiagnosticKind::Invalid => actual_type.is_assignable_to(db, env, expected_type),
        AssignmentDiagnosticKind::Unsound => {
            actual_type.is_pure_redundant_with(db, env, expected_type)
        }
    };
    if compatible {
        return None;
    }

    Some(StarredAssignmentElement {
        collected_range: collected.first()?.range().cover(collected.last()?.range()),
        actual_type,
        expected_type,
    })
}

fn annotate_unpacked_assignment_target(
    context: &InferContext,
    diagnostic: &mut LintDiagnosticGuard,
    target: AnyNodeRef,
    definition_kind: &DefinitionKind,
) {
    if let DefinitionKind::Assignment(assignment) = definition_kind
        && assignment.unpack().is_some()
    {
        diagnostic.annotate(
            context
                .secondary(target)
                .message("Assigned to this variable"),
        );
    }
}

/// Set an assignment's primary message and return whether a message was added.
fn set_assignment_primary_annotation(
    diagnostic: &mut LintDiagnosticGuard,
    definition_kind: &DefinitionKind,
    value_node: Option<&ast::Expr>,
    value_type_display: impl fmt::Display,
    diagnostic_kind: AssignmentDiagnosticKind,
) -> bool {
    match (value_node, definition_kind, diagnostic_kind) {
        (None, DefinitionKind::AugmentedAssignment(_), _) => {
            diagnostic.set_primary_annotation_message(format_args!(
                "Augmented assignment produces a value of type `{value_type_display}`"
            ));
            true
        }
        (Some(_), _, AssignmentDiagnosticKind::Invalid) => {
            diagnostic.set_primary_annotation_message(format_args!(
                "Incompatible value of type `{value_type_display}`"
            ));
            true
        }
        (_, _, AssignmentDiagnosticKind::Unsound) => {
            diagnostic
                .set_primary_annotation_message(format_args!("Inferred as `{value_type_display}`"));
            true
        }
        (None, _, AssignmentDiagnosticKind::Invalid) => false,
    }
}

/// The numeric types a `bool` reaches by way of `int`: `int` itself, which it
/// subclasses, plus the two the language promotes `int` to.
const NUMERIC_SUPERTYPES_OF_BOOL: [KnownClass; 3] =
    [KnownClass::Int, KnownClass::Float, KnownClass::Complex];

/// Whether `ty` is a boolean and nothing else — `bool`, `Literal[True]`,
/// `Literal[False]`, or a union of those.
///
/// This deliberately walks the type rather than asking whether it is a subtype of
/// `bool`: resolving `KnownClass::Bool` to an instance looks `builtins.bool` up by
/// name, and every declaration in typeshed's own `builtins.pyi` runs through this
/// check, so that lookup is a salsa cycle. Reading the known class *off* a class
/// that is already in hand is the safe direction.
fn is_boolean_type<'db>(db: &'db dyn Db, ty: Type<'db>) -> bool {
    match ty {
        Type::LiteralValue(literal) => matches!(literal.kind(), LiteralValueTypeKind::Bool(_)),
        Type::Union(union) => {
            let elements = union.elements(db);
            !elements.is_empty() && elements.iter().all(|element| is_boolean_type(db, *element))
        }
        other => other.is_instance_of(db, KnownClass::Bool),
    }
}

/// Whether `target` admits a `bool` only because `bool` subclasses `int`: it
/// mentions a numeric type `bool` reaches via `int`, and is not gradual — a
/// dynamic or unsolved component can stand for `bool` in its own right, so the
/// subclass edge is not what let the value through.
///
/// There is deliberately no "unless the annotation also names `bool`" escape. A
/// union of a class and its subclass simplifies to the supertype, so `int | bool`
/// has already become plain `int` before any check sees it; the boolean arm is
/// not something this function could still observe. The one shape that does keep
/// its `bool` arm — `Literal[1] | bool` — has no `int` arm to widen through, and
/// goes unreported for that reason instead.
pub(super) fn target_admits_bool_via_int<'db>(db: &'db dyn Db, target: Type<'db>) -> bool {
    let components = match &target {
        Type::Union(union) => union.elements(db),
        other => std::slice::from_ref(other),
    };

    !components
        .iter()
        .any(|component| matches!(component, Type::Dynamic(_) | Type::TypeVar(_)))
        && components.iter().any(|component| {
            NUMERIC_SUPERTYPES_OF_BOOL
                .iter()
                .any(|numeric| component.is_instance_of(db, *numeric))
        })
}

/// Report a `bool` reaching a numeric target purely because `bool` subclasses
/// `int`. Every caller sits on a path where the assignment already type-checks:
/// whenever this fires the value *is* assignable to the target, so it never
/// doubles up with an assignability error.
pub(super) fn report_bool_as_int<'db>(
    context: &InferContext<'db, '_>,
    node: impl Ranged,
    value_ty: Type<'db>,
    target_ty: Type<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    if !is_boolean_type(db, value_ty) || !target_admits_bool_via_int(db, target_ty) {
        return;
    }
    let Some(builder) = context.report_lint(&BOOL_AS_INT, node) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`{}` is implicitly used as `{}`",
        value_ty.display(db, env),
        target_ty.display(db, env)
    ));
    diagnostic.help("Write `int(...)` if the number is meant, or annotate `bool` if the flag is");
}

/// The right-hand side of the assignment `definition` binds, when it has one.
fn assigned_value_node<'ast, 'db>(
    context: &'ast InferContext<'db, '_>,
    definition: Definition<'db>,
) -> Option<&'ast ast::Expr> {
    match definition.kind(context.db()) {
        DefinitionKind::Assignment(def) => Some(def.value(context.module())),
        DefinitionKind::AnnotatedAssignment(def) => def.value(context.module()),
        DefinitionKind::NamedExpression(def) => Some(&*def.node(context.module()).value),
        _ => None,
    }
}

/// [`report_bool_as_int`] for an assignment, anchored on the assigned value
/// rather than on the target it is being written into.
pub(super) fn report_bool_as_int_assignment<'db>(
    context: &InferContext<'db, '_>,
    target_node: AnyNodeRef,
    definition: Definition<'db>,
    target_ty: Type<'db>,
    value_ty: Type<'db>,
) {
    match assigned_value_node(context, definition) {
        Some(value_node) => {
            report_bool_as_int(context, value_node, value_ty, target_ty);
        }
        None => report_bool_as_int(context, target_node, value_ty, target_ty),
    }
}

/// basedpython: is this assignment a position the transpiler can emit a conversion at?
///
/// It is the one written by hand against a single declared place: `x: A = b`, or `x = b`
/// where an earlier statement declared `x`. Everything else is left out because the
/// transpiler cannot write the same call there — an unpacking binds one element of the
/// value to each name, and `x = y = b` binds one value to two places that need not agree
/// about what it should be converted to.
fn is_conversion_site(definition_kind: &DefinitionKind<'_>, target_node: AnyNodeRef) -> bool {
    match definition_kind {
        DefinitionKind::AnnotatedAssignment(_) => true,
        DefinitionKind::Assignment(assignment) => {
            assignment.unpack().is_none()
                && assignment.is_sole_target()
                && matches!(target_node, AnyNodeRef::ExprName(_))
        }
        _ => false,
    }
}

pub(super) fn report_invalid_assignment<'db>(
    context: &InferContext<'db, '_>,
    target_node: AnyNodeRef,
    definition: Definition<'db>,
    declaration: AssignmentDeclaration<'db>,
    target_ty: Type<'db>,
    value_ty: Type<'db>,
    expression_type: impl Fn(&ast::Expr) -> Option<Type<'db>>,
) {
    // Computing the diagnostic range can require loading an imported module's tokens.
    if !context.is_lint_enabled(&INVALID_ASSIGNMENT) {
        return;
    }

    let env = context.program_environment();
    let db = context.db();
    let definition_kind = definition.kind(context.db());
    let value_node = assignment_value_node(context, definition_kind);
    let original_value_node = definition_kind.value(context.module()).or(value_node);

    if let Some(value_node) = original_value_node
        && is_invalid_typed_dict_literal(
            db,
            context.program_environment(),
            target_ty,
            value_node.into(),
        )
    {
        return;
    }

    // basedpython: an assignment is a conversion site — an in-scope
    // a conformance or a conversion dunder makes the value acceptable
    // where it otherwise is not, and the transpiler emits the conversion for the
    // value (or, for a collection literal, for each of its elements).
    // the transpiler asks `value_conversions` too, reading the same expression types
    // off the finished inference that `expression_type` reads off the running one, so
    // the two agree about what converts
    if let Some(value_node) = value_node
        && is_conversion_site(definition_kind, target_node)
    {
        let conversions = crate::types::conversions::value_conversions(
            context.db(),
            env,
            context.file(),
            value_node,
            target_ty,
            expression_type,
        );
        if let Some(((range, repair), rest)) = conversions.split_first() {
            crate::types::conversions::accept_conversion(context, *range, repair);
            for (_, repair) in rest {
                crate::types::conversions::record_conversion_uses(context, repair);
            }
            return;
        }
    }

    let env = &context.program_environment();
    let invalid_element = starred_assignment_element(
        context,
        definition_kind,
        target_ty,
        value_ty,
        AssignmentDiagnosticKind::Invalid,
    );
    let diagnostic_range =
        assignment_diagnostic_range(context, target_node, value_node, invalid_element.as_ref());
    let Some(builder) = context.report_lint(&INVALID_ASSIGNMENT, diagnostic_range) else {
        return;
    };
    let settings =
        assignment_display_settings(context, target_ty, value_ty, invalid_element.as_ref());
    let mut diag = builder.into_diagnostic(format_args!(
        "Object of type `{}` is not assignable to `{}`",
        value_ty.display_with(db, env, settings.clone()),
        target_ty.display_with(db, env, settings.clone())
    ));

    if matches!(target_node, AnyNodeRef::ExprName(_)) {
        match target_ty {
            Type::ClassLiteral(class) => {
                diag.info(format_args!(
                    "Implicit shadowing of class `{}`. \
                    Add an annotation to make it explicit if this is intentional",
                    class.name(context.db()),
                ));
            }
            Type::FunctionLiteral(function) => {
                diag.info(format_args!(
                    "Implicit shadowing of function `{}`. \
                    Add an annotation to make it explicit if this is intentional",
                    function.name(context.db()),
                ));
            }
            _ => {}
        }
    }

    if let Some(declaration_annotation) =
        assignment_declaration_annotation(context, definition_kind, declaration)
    {
        diag.annotate(declaration_annotation.into_annotation(
            context,
            target_ty.display_with(db, env, settings.clone()),
            "Declared type",
        ));
        annotate_unpacked_assignment_target(context, &mut diag, target_node, definition_kind);
    } else if value_node.is_some() {
        diag.annotate(context.secondary(target_node).message(format_args!(
            "Declared type `{}`",
            target_ty.display_with(db, env, settings.clone())
        )));
    }

    let has_primary_annotation = if let Some(element) = invalid_element {
        diag.set_primary_annotation_message(format_args!(
            "Incompatible iterable element of type `{}` (expected `{}`)",
            element.actual_type.display_with(db, env, settings.clone()),
            element
                .expected_type
                .display_with(db, env, settings.clone()),
        ));
        true
    } else {
        set_assignment_primary_annotation(
            &mut diag,
            definition_kind,
            value_node,
            value_ty.display_with(db, env, settings),
            AssignmentDiagnosticKind::Invalid,
        )
    };

    if value_node.is_some() {
        let error_context = value_ty.assignability_error_context(db, env, target_ty);
        error_context.attach_to(db, env, &mut diag);
    }

    if has_primary_annotation {
        // Overwrite the concise message to avoid showing the value type twice
        let message = diag.headline_message().to_string();
        diag.set_concise_message(message);
    }

    // special case message
    note_numbers_module_not_supported(db, env, &mut diag, target_ty, value_ty);
    add_invariant_generic_hints(db, env, &mut diag, target_ty, value_ty);
}

/// Report an assignment whose value is not a subtype of its declared type.
pub(super) fn report_unsound_assignment<'db>(
    context: &InferContext<'db, '_>,
    target_node: AnyNodeRef,
    definition: Definition<'db>,
    declaration: AssignmentDeclaration<'db>,
    target_ty: Type<'db>,
    value_ty: Type<'db>,
    expression_type: impl FnOnce(&ast::Expr) -> Type<'db>,
) {
    let db = context.db();
    let env = context.program_environment();
    let definition_kind = definition.kind(db);
    let (target_node, value_node) =
        if let DefinitionKind::AugmentedAssignment(assignment) = definition_kind {
            let assignment = assignment.node(context.module());

            if expression_type(&assignment.value).is_equivalent_to(db, env, value_ty) {
                (target_node, Some(assignment.value.as_ref()))
            } else {
                (assignment.into(), None)
            }
        } else {
            (target_node, assignment_value_node(context, definition_kind))
        };

    let unsound_element = starred_assignment_element(
        context,
        definition_kind,
        target_ty,
        value_ty,
        AssignmentDiagnosticKind::Unsound,
    );
    let diagnostic_range =
        assignment_diagnostic_range(context, target_node, value_node, unsound_element.as_ref());

    let Some(builder) = context.report_lint(&UNSOUND_ASSIGNMENT, diagnostic_range) else {
        return;
    };

    let settings =
        assignment_display_settings(context, target_ty, value_ty, unsound_element.as_ref());
    let actual_display = value_ty.display_with(db, env, settings.clone());
    let expected_display = target_ty.display_with(db, env, settings.clone());

    let mut diagnostic = builder.into_diagnostic("Unsound assignment");
    diagnostic.set_concise_message(format_args!(
        "Unsound assignment: `{actual_display}` is not a subtype of `{expected_display}`"
    ));
    if let Some(element) = unsound_element {
        diagnostic.set_primary_annotation_message(format_args!(
            "Iterable element inferred as `{}` (expected a subtype of `{}`)",
            element.actual_type.display_with(db, env, settings.clone()),
            element.expected_type.display_with(db, env, settings),
        ));
    } else {
        set_assignment_primary_annotation(
            &mut diagnostic,
            definition_kind,
            value_node,
            &actual_display,
            AssignmentDiagnosticKind::Unsound,
        );
    }

    if let Some(declaration_annotation) =
        assignment_declaration_annotation(context, definition_kind, declaration)
    {
        diagnostic.annotate(declaration_annotation.into_annotation(
            context,
            &expected_display,
            format_args!("Expected a subtype of `{expected_display}` because of this annotation"),
        ));
        annotate_unpacked_assignment_target(context, &mut diagnostic, target_node, definition_kind);
    } else if value_node.is_some() {
        diagnostic.annotate(context.secondary(target_node).message(format_args!(
            "Expected a subtype of `{expected_display}` because of its declared type"
        )));
    }

    diagnostic.info(format_args!(
        "`{actual_display}` is assignable to `{expected_display}`, \
        but not a subtype of `{expected_display}`"
    ));
    let error_context = value_ty.pure_redundancy_error_context(db, env, target_ty);
    error_context.attach_to(db, env, &mut diagnostic);
    diagnostic.help("Consider using an `assert` to narrow the type before assigning it");
}

pub(super) fn report_invalid_attribute_assignment(
    context: &InferContext,
    range: TextRange,
    target_ty: Type,
    source_ty: Type,
    attribute_name: &'_ str,
) {
    let db = context.db();
    // TODO: Ideally we would not emit diagnostics for `TypedDict` literal arguments
    // here (see `diagnostic::is_invalid_typed_dict_literal`). However, we may have
    // silenced diagnostics during attribute resolution, and rely on the assignability
    // diagnostic being emitted here.

    let Some(builder) = context.report_lint(&INVALID_ASSIGNMENT, range) else {
        return;
    };
    let env = &context.program_environment();
    let settings = DisplaySettings::from_possibly_ambiguous_types(db, env, [source_ty, target_ty]);
    let mut diag = builder.into_diagnostic(format_args!(
        "Object of type `{}` is not assignable to attribute `{attribute_name}` of type `{}`",
        source_ty.display_with(db, env, settings.clone()),
        target_ty.display_with(db, env, settings),
    ));

    let error_context = source_ty.assignability_error_context(db, env, target_ty);
    error_context.attach_to(db, env, &mut diag);
}

/// Reports an invalid implicit call to a descriptor's `__get__` method.
pub(super) fn report_bad_dunder_get_call<'db>(
    context: &InferContext<'db, '_>,
    failure: &CallError<'db>,
    object_type: Type<'db>,
    descriptor_type: Type<'db>,
    target: &ast::ExprAttribute,
) {
    let db = context.db();
    let env = &context.program_environment();
    let attribute = target.attr.as_str();
    if let Some(property) = failure.as_attempt_to_get_property_with_no_getter() {
        let Some(builder) = context.report_lint(&INVALID_ATTRIBUTE_ACCESS, target) else {
            return;
        };
        let object_type = object_type.display(db, env);
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Cannot read property `{attribute}` \
            on object of type `{object_type}` \
            because it has no getter",
        ));
        if let Some(file_range) = property
            .setter(db)
            .and_then(|setter| setter.definition(db, env))
            .or_else(|| {
                property
                    .deleter(db)
                    .and_then(|deleter| deleter.definition(db, env))
            })
            .and_then(|definition| definition.focus_range(db))
        {
            diagnostic.annotate(Annotation::secondary(Span::from(file_range)).message(
                format_args!("Property `{object_type}.{attribute}` defined here with no getter"),
            ));
            diagnostic.set_primary_annotation_message(format_args!(
                "Attempted access to `{object_type}.{attribute}` here"
            ));
        }
    } else {
        failure.report_diagnostics_with_override(
            context,
            target.into(),
            &CallDiagnosticOverride {
                lint: &INVALID_ATTRIBUTE_ACCESS,
                message: format!(
                    "Invalid access to descriptor attribute `{attribute}` on type `{}`",
                    object_type.display(db, env),
                ),
                info: &format!(
                    "This access implicitly calls `__get__` on a descriptor of type `{}`",
                    descriptor_type.display(db, env),
                ),
                argument_ranges: &[target.range(), target.value.range(), target.value.range()],
            },
        );
    }
}

/// A special method invoked implicitly while accessing an attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttributeAccessMethod {
    GetAttr,
    GetAttribute,
}

impl AttributeAccessMethod {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::GetAttr => "__getattr__",
            Self::GetAttribute => "__getattribute__",
        }
    }
}

/// Reports an invalid implicit `__getattr__` or `__getattribute__` call.
///
/// ```python
/// class C:
///     def __getattr__(self) -> int: ...
///
/// C().missing  # Invalid: Python passes the attribute name to __getattr__.
/// ```
///
/// Preserves the underlying call diagnostic and explains why attribute access invoked the method.
pub(super) fn report_bad_attribute_access_call<'db>(
    context: &InferContext<'db, '_>,
    failure: &CallError<'db>,
    object_type: Type<'db>,
    target: &ast::ExprAttribute,
    method: AttributeAccessMethod,
) {
    let db = context.db();
    let env = &context.program_environment();
    let attribute = target.attr.as_str();

    failure.report_diagnostics_with_override(
        context,
        target.into(),
        &CallDiagnosticOverride {
            lint: &INVALID_ATTRIBUTE_ACCESS,
            message: format!(
                "Invalid access to attribute `{attribute}` on type `{}`",
                object_type.display(db, env),
            ),
            info: &format!("This access implicitly calls `{}`", method.as_str()),
            argument_ranges: &[target.range()],
        },
    );
}

/// Reports an import that fails while implicitly calling module-level `__getattr__`.
///
/// ```python
/// from package import missing  # Calls package.__getattr__("missing").
/// ```
pub(super) fn report_bad_import_call<'db>(
    context: &InferContext<'db, '_>,
    failure: &CallError<'db>,
    module: ModuleLiteralType<'db>,
    target: &ast::Alias,
    name: &str,
) {
    let db = context.db();

    failure.report_diagnostics_with_override(
        context,
        target.into(),
        &CallDiagnosticOverride {
            lint: &INVALID_MODULE_GETATTR_CALL,
            message: format!(
                "Cannot import `{name}` from module `{}`",
                module.module(db).name(db),
            ),
            info: "This import implicitly calls a module-level `__getattr__` function",
            argument_ranges: &[target.range()],
        },
    );
}

pub(super) fn report_bad_dunder_set_call<'db>(
    context: &InferContext<'db, '_>,
    dunder_set_failure: &CallError<'db>,
    object_type: Type<'db>,
    descriptor_type: Type<'db>,
    target: &ast::ExprAttribute,
    value: &ast::Expr,
) {
    let db = context.db();
    let env = &context.program_environment();
    let attribute = target.attr.as_str();
    if let Some(property) = dunder_set_failure.as_attempt_to_set_property_with_no_setter() {
        let Some(builder) = context.report_lint(&INVALID_ASSIGNMENT, target) else {
            return;
        };
        let object_type = object_type.display(db, env);
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Cannot assign to read-only property `{attribute}` on object of type `{object_type}`",
        ));
        if let Some(file_range) = property
            .getter(db)
            .and_then(|getter| getter.definition(db, env))
            .and_then(|definition| definition.focus_range(db))
        {
            diagnostic.annotate(Annotation::secondary(Span::from(file_range)).message(
                format_args!("Property `{object_type}.{attribute}` defined here with no setter"),
            ));
            diagnostic.set_primary_annotation_message(format_args!(
                "Attempted assignment to `{object_type}.{attribute}` here"
            ));
        }
    } else {
        let argument_ranges = &[target.value.range(), value.range()];
        dunder_set_failure.report_diagnostics_with_override(
            context,
            target.into(),
            &CallDiagnosticOverride {
                lint: &INVALID_ASSIGNMENT,
                message: format!(
                    "Invalid assignment to data descriptor attribute `{attribute}` on type `{}`",
                    object_type.display(db, env)
                ),
                info: &format!(
                    "This assignment implicitly calls `__set__` on a descriptor of type `{}`",
                    descriptor_type.display(db, env)
                ),
                argument_ranges,
            },
        );
    }
}

pub(super) fn report_bad_dunder_delete_call<'db>(
    context: &InferContext<'db, '_>,
    dunder_delete_failure: &CallError<'db>,
    attribute: &str,
    object_type: Type<'db>,
    target: &ast::ExprAttribute,
) {
    let Some(builder) = context.report_lint(&INVALID_ASSIGNMENT, target) else {
        return;
    };
    let db = context.db();
    let env = &context.program_environment();
    if let Some(property) = dunder_delete_failure.as_attempt_to_delete_property_with_no_deleter() {
        let object_type = object_type.display(db, env);
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Cannot delete read-only property `{attribute}` on object of type `{object_type}`",
        ));
        if let Some(file_range) = property
            .getter(db)
            .and_then(|getter| getter.definition(db, env))
            .or_else(|| {
                property
                    .setter(db)
                    .and_then(|setter| setter.definition(db, env))
            })
            .and_then(|definition| definition.focus_range(db))
        {
            diagnostic.annotate(Annotation::secondary(Span::from(file_range)).message(
                format_args!("Property `{object_type}.{attribute}` defined here with no deleter"),
            ));
            diagnostic.set_primary_annotation_message(format_args!(
                "Attempted deletion of `{object_type}.{attribute}` here"
            ));
        }
    } else {
        builder.into_diagnostic(format_args!(
            "Invalid deletion of data descriptor attribute \
            `{attribute}` on type `{}` with custom `__delete__` method",
            object_type.display(db, env)
        ));
    }
}

pub(super) fn report_bad_dunder_delattr_call(
    context: &InferContext<'_, '_>,
    attribute: &str,
    object_type: Type,
    target: &ast::ExprAttribute,
    binding_error: bool,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_ASSIGNMENT, target) else {
        return;
    };
    let env = &context.program_environment();
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Cannot delete attribute `{attribute}` on type `{}` with custom `__delattr__` method",
        object_type.display(db, env),
    ));
    if binding_error {
        diagnostic.info(format_args!(
            "Type `{}` has a `__delattr__` method, \
            but it cannot be called with the expected arguments",
            object_type.display(db, env)
        ));
        diagnostic.info(
            "Expected a signature at least as permissive as \
            `def __delattr__(self, name: str, /) -> None`",
        );
    }
}

/// basedpython: report each `context` parameter a decoration leaves unfilled.
///
/// `@deco` is a call with no argument list to append to, so the lowering has nowhere to
/// write the ambient value and the parameter takes its default instead. Reporting it is
/// what keeps that from happening quietly; the call form (`deco(f, b=...)`, or a decorator
/// factory `@deco(b=...)`) is where the argument can be written.
pub(super) fn report_unfilled_decoration_context_parameters<'db>(
    context: &InferContext<'db, '_>,
    decorator: &ast::Decorator,
    decorator_ty: Type<'db>,
) {
    // a modifier keyword (`final def f()`) parses as a synthetic decorator that decorates
    // nothing, and resolves to no signature of its own
    if matches!(&decorator.expression, ast::Expr::Name(name) if name.ctx.is_invalid()) {
        return;
    }
    if !matches!(
        decorator_ty,
        Type::FunctionLiteral(_) | Type::BoundMethod(_)
    ) {
        return;
    }
    for parameter in crate::types::context_params::unfilled_decoration_context_parameters(
        context.db(),
        decorator_ty,
    ) {
        let Some(builder) = context.report_lint(&MISSING_CONTEXT_ARGUMENT, decorator) else {
            return;
        };
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "context parameter `{parameter}` cannot be filled at a decoration"
        ));
        diagnostic.sub(SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!(
                "a decoration has no argument list to write it in; call the decorator \
                 explicitly, or give it a factory form the decoration can pass it to"
            ),
        ));
    }
}

pub(super) fn report_dynamic_function_decorator_return<'db>(
    context: &InferContext<'db, '_>,
    decorator: &ast::Decorator,
    decorated_ty: Type<'db>,
    decorator_bindings: &Bindings<'db>,
    decorated_function: &ast::StmtFunctionDef,
    return_ty: Type<'db>,
) {
    // basedpython: a modifier keyword (`private def f()`, and a `context def f()` the parser has
    // already rejected) parses as a synthetic decorator that decorates nothing. it resolves to
    // `Unknown` because it refers to nothing, which is not a decorator losing a type
    if matches!(&decorator.expression, ast::Expr::Name(name) if name.ctx.is_invalid()) {
        return;
    }

    let Some(builder) = context.report_lint(&DYNAMIC_FUNCTION_DECORATOR_RETURN, decorator) else {
        return;
    };

    let db = context.db();
    let env = context.program_environment();
    let returned = return_ty.display(db, env);

    let mut diagnostic = builder.into_diagnostic(format_args!("Decorator returns `{returned}`"));

    let mut secondary_annotation = context.secondary(&decorated_function.name);

    // A function literal is already known to be callable. Resolving its signature here can
    // create a cycle if an annotation refers back to the decorated name, as in
    // `def f(x: lambda: f): ...`.
    secondary_annotation = if decorated_ty.is_function_literal()
        || decorated_ty.try_upcast_to_callable(db, env).is_some()
    {
        secondary_annotation.message(format_args!(
            "Signature of `{}` will be obscured by the decorator",
            decorated_function.name.id
        ))
    } else {
        secondary_annotation.message(format_args!(
            "Previous type of `{}` will be obscured by the decorator",
            decorated_function.name.id
        ))
    };

    diagnostic.annotate(secondary_annotation);

    // Union and intersection bindings can refer to different callables, so there is no single
    // decorator definition or set of overloads that can be safely highlighted.
    let Some(decorator_binding) = decorator_bindings.single_element() else {
        return;
    };

    let decorator_function = match decorator_binding.signature_type {
        Type::FunctionLiteral(function) => function,
        Type::BoundMethod(method) if let Some(function) = method.function(db) => function,
        _ => return,
    };

    let decorator_definition = decorator_function.definition(db);
    let (overloads, _) = decorator_function.overloads_and_implementation(db);

    let mut matching_overloads =
        decorator_binding
            .matching_overloads()
            .filter_map(|(overload_index, binding)| {
                let overload_index = binding
                    .signature
                    .source_overload_index()
                    .unwrap_or(overload_index);
                overloads.get(overload_index).copied()
            });

    let matched_overload = matching_overloads.next();
    let next_matching_overload = matching_overloads.next();
    let has_multiple_matching_overloads = next_matching_overload.is_some();

    let definition_span = match (overloads, has_multiple_matching_overloads) {
        ([first, .., last], true) => {
            let first_span = first.spans(db).decorators_and_header;
            let last_span = last.spans(db).decorators_and_header;
            match (first_span.range(), last_span.range()) {
                (Some(first_range), Some(last_range)) => {
                    first_span.with_range(first_range.cover(last_range))
                }
                _ => decorator_function.spans(db).signature,
            }
        }
        _ => matched_overload
            .map(|overload| overload.spans(db).signature)
            .unwrap_or_else(|| decorator_function.spans(db).signature),
    };

    let definition_annotation = Annotation::secondary(definition_span);

    let missing_return_annotations = if let Some(matched_overload) = matched_overload {
        !matched_overload.has_explicit_return_annotation(db)
            || next_matching_overload
                .into_iter()
                .chain(matching_overloads)
                .any(|overload| !overload.has_explicit_return_annotation(db))
    } else {
        !decorator_function.has_explicit_return_annotation(db)
    };

    let should_add_hint = missing_return_annotations
        && (decorator_definition.file(db) == context.file()
            || file_to_module(db, decorator_definition.program_file(db).resolver_file(db))
                .and_then(|module| module.search_path(db))
                .is_some_and(SearchPath::is_first_party));

    match decorator_definition.name(db) {
        Some(name) => {
            let decorator_description =
                CallableDescription::new(db, Type::FunctionLiteral(decorator_function));
            let name = decorator_description
                .as_ref()
                .map(CallableDescription::name)
                .unwrap_or_else(|| name.as_str());

            if has_multiple_matching_overloads {
                diagnostic.annotate(
                    definition_annotation
                        .message(format_args!("Overloads of `{name}` defined here")),
                );
            } else if matched_overload.is_some() {
                diagnostic
                    .annotate(definition_annotation.message("Matching overload defined here"));
            } else {
                diagnostic
                    .annotate(definition_annotation.message(format_args!("`{name}` defined here")));
            }
            if should_add_hint {
                if has_multiple_matching_overloads {
                    diagnostic.help(format_args!(
                        "Ensure all `{name}` overloads have a return annotation"
                    ));
                } else {
                    diagnostic.help(format_args!("Add a return type annotation to `{name}`"));
                }
            }
        }
        None => {
            diagnostic.annotate(definition_annotation.message(
                if has_multiple_matching_overloads {
                    "Decorator overloads defined here"
                } else {
                    "Decorator defined here"
                },
            ));

            if should_add_hint {
                diagnostic.help(if has_multiple_matching_overloads {
                    "Ensure all overloads have a return annotation"
                } else {
                    "Add a return type annotation to the decorator"
                });
            }
        }
    }
}

pub(super) fn report_invalid_explicit_return<'db, 'env: 'db>(
    context: &'env InferContext,
    object_range: impl Ranged,
    return_type_range: impl Ranged,
    expected_ty: Type,
    actual_ty: Type,
) -> Option<LintDiagnosticGuard<'db, 'env>> {
    let db = context.db();
    let builder = context.report_lint(&INVALID_EXPLICIT_RETURN, object_range)?;

    let env = &context.program_environment();
    let settings =
        DisplaySettings::from_possibly_ambiguous_types(db, env, [expected_ty, actual_ty]);
    let return_type_span = context.span(return_type_range);

    let mut diag = builder.into_diagnostic("Return type does not match returned value");
    diag.set_primary_annotation_message(format_args!(
        "expected `{expected_ty}`, found `{actual_ty}`",
        expected_ty = expected_ty.display_with(db, env, settings.clone()),
        actual_ty = actual_ty.display_with(db, env, settings.clone()),
    ));
    diag.annotate(
        Annotation::secondary(return_type_span).message(format_args!(
            "Expected `{expected_ty}` because of return type",
            expected_ty = expected_ty.display_with(db, env, settings),
        )),
    );

    let error_context = actual_ty.assignability_error_context(db, env, expected_ty);
    error_context.attach_to(db, env, &mut diag);
    Some(diag)
}

/// basedpython: report a `type def` whose body returns `value`, which names no type.
pub(super) fn report_type_def_returns_no_type(
    context: &InferContext,
    range: impl Ranged,
    value: Type,
) {
    let Some(builder) = context.report_lint(&INVALID_EXPLICIT_RETURN, range) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic("A `type def` returns a type");
    diagnostic.set_primary_annotation_message(format_args!(
        "`{}` is not a type",
        value.display(context.db(), context.program_environment()),
    ));
}

pub(super) fn report_unsound_return(
    context: &InferContext,
    object_range: impl Ranged,
    return_type_range: impl Ranged,
    expected_ty: Type,
    actual_ty: Type,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&UNSOUND_RETURN, object_range) else {
        return;
    };

    let env = &context.program_environment();

    // `TypeIs`-annotated functions are expected to return `bool`;
    // this needs to be normalized before we figure out the error context
    // and before we display the types.
    let expected_ty = match expected_ty.resolve_type_alias(db) {
        Type::TypeIs(_) | Type::TypeGuard(_) => KnownClass::Bool.to_instance(db, env),
        _ => expected_ty,
    };

    let settings =
        DisplaySettings::from_possibly_ambiguous_types(db, env, [expected_ty, actual_ty]);

    let mut diag = builder.into_diagnostic("Unsound return statement");
    let actual_ty_display = actual_ty.display_with(db, env, settings.clone());
    let expected_ty_display = expected_ty.display_with(db, env, settings);

    diag.set_concise_message(format_args!(
        "Unsound return statement: `{actual_ty_display}` is not a subtype \
        of `{expected_ty_display}`"
    ));
    diag.set_primary_annotation_message(format_args!("Inferred as `{actual_ty_display}`"));
    diag.annotate(context.secondary(return_type_range).message(format_args!(
        "Expected a subtype of `{expected_ty_display}` because of the return type",
    )));

    diag.info(format_args!(
        "`{actual_ty_display}` is assignable to `{expected_ty_display}`, \
        but not a subtype of `{expected_ty_display}`",
    ));
    let error_context = actual_ty.pure_redundancy_error_context(db, env, expected_ty);
    error_context.attach_to(db, env, &mut diag);
    diag.help("Consider using an `assert` to narrow the type prior to the `return` statement");
}

pub(super) fn report_invalid_generator_function_return_type(
    context: &InferContext,
    return_type_range: TextRange,
    inferred_return: KnownClass,
    expected_ty: Type,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_GENERATOR_RETURN_TYPE, return_type_range)
    else {
        return;
    };

    let env = &context.program_environment();
    let mut diag = builder.into_diagnostic("Return type does not match returned value");
    let inferred_ty = inferred_return.display(env.python_version(db));
    diag.set_primary_annotation_message(format_args!(
        "expected `{expected_ty}`, found `{inferred_ty}`",
        expected_ty = expected_ty.display(db, env),
    ));

    let (description, link) = if inferred_return == KnownClass::AsyncGeneratorType {
        (
            "an async generator function",
            "https://docs.python.org/3/glossary.html#term-asynchronous-generator",
        )
    } else {
        (
            "a generator function",
            "https://docs.python.org/3/glossary.html#term-generator",
        )
    };

    diag.info(format_args!(
        "Function is inferred as returning `{inferred_ty}` because it is {description}"
    ));
    diag.info(format_args!("See {link} for more details"));
}

#[derive(Copy, Clone)]
pub(super) enum GeneratorMismatchKind {
    YieldType,
    SendType,
}

pub(super) fn report_invalid_generator_yield_type(
    context: &InferContext,
    object_range: impl Ranged,
    return_type_span: Option<Span>,
    expected_ty: Type,
    actual_ty: Type,
    kind: GeneratorMismatchKind,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_YIELD, object_range) else {
        return;
    };

    let env = &context.program_environment();
    let settings =
        DisplaySettings::from_possibly_ambiguous_types(db, env, [expected_ty, actual_ty]);
    let expected_display = expected_ty.display_with(db, env, settings.clone());
    let actual_display = actual_ty.display_with(db, env, settings);

    let (kind_name, title, concise) = match kind {
        GeneratorMismatchKind::YieldType => (
            "yield",
            "Yield expression type does not match annotation",
            format!(
                "Yield type `{actual_display}` does not match annotated yield type \
                `{expected_display}`"
            ),
        ),
        GeneratorMismatchKind::SendType => (
            "send",
            "Send type does not match annotation",
            format!(
                "Send type `{actual_display}` does not match annotated send type \
                `{expected_display}`"
            ),
        ),
    };

    let mut diag = builder.into_diagnostic(title);
    diag.set_concise_message(concise);
    let primary = match kind {
        GeneratorMismatchKind::YieldType => {
            format!("expression of type `{actual_display}`, expected `{expected_display}`")
        }
        GeneratorMismatchKind::SendType => {
            format!("generator with send type `{actual_display}`, expected `{expected_display}`")
        }
    };
    diag.set_primary_annotation_message(primary);

    if let Some(return_type_span) = return_type_span {
        diag.annotate(Annotation::secondary(return_type_span).message(format!(
            "Function annotated with {kind_name} type `{expected_display}` here"
        )));
    }

    let error_context = actual_ty.assignability_error_context(db, env, expected_ty);
    error_context.attach_to(db, env, &mut diag);
}

pub(super) fn report_unsound_yield(
    context: &InferContext,
    yield_value: impl Ranged,
    kind: YieldKind,
    return_type_span: Option<Span>,
    expected_ty: Type,
    actual_ty: Type,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&UNSOUND_YIELD, yield_value) else {
        return;
    };

    let env = context.program_environment();
    let settings =
        DisplaySettings::from_possibly_ambiguous_types(db, env, [expected_ty, actual_ty]);
    let actual_display = actual_ty.display_with(db, env, settings.clone());
    let expected_display = expected_ty.display_with(db, env, settings);

    let mut diagnostic = builder.into_diagnostic(format_args!("Unsound `{kind}`"));
    diagnostic.set_concise_message(format_args!(
        "Unsound `{kind}`: `{actual_display}` is not a subtype of `{expected_display}`"
    ));

    match kind {
        YieldKind::Yield => diagnostic
            .set_primary_annotation_message(format_args!("Inferred as `{actual_display}`")),
        YieldKind::YieldFrom => diagnostic.set_primary_annotation_message(format_args!(
            "Yielded elements inferred as `{actual_display}`"
        )),
    }

    if let Some(return_type_span) = return_type_span {
        diagnostic.annotate(
            Annotation::secondary(return_type_span).message(format_args!(
                "Expected a subtype of `{expected_display}` because of the yield type"
            )),
        );
    }

    diagnostic.info(format_args!(
        "`{actual_display}` is assignable to `{expected_display}`, \
        but not a subtype of `{expected_display}`"
    ));
    let error_context = actual_ty.pure_redundancy_error_context(db, env, expected_ty);
    error_context.attach_to(db, env, &mut diagnostic);

    match kind {
        YieldKind::Yield => {
            diagnostic.help("Consider using an `assert` to narrow the type before yielding it");
        }
        YieldKind::YieldFrom => diagnostic.help(
            "Consider using `assert`s to narrow the types of the elements before yielding them",
        ),
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum YieldKind {
    Yield,
    YieldFrom,
}

impl std::fmt::Display for YieldKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            YieldKind::Yield => f.write_str("yield"),
            YieldKind::YieldFrom => f.write_str("yield from"),
        }
    }
}

pub(super) fn report_implicit_return_type(
    context: &InferContext,
    range: impl Ranged,
    expected_ty: Type,
    has_empty_body: bool,
    enclosing_class_of_method: Option<ClassType>,
    no_return: bool,
) {
    let db = context.db();

    // Use INVALID_IMPLICIT_RETURN_IN_FUNCTION_WITH_STUB_BODY lint for functions with empty bodies,
    // INVALID_IMPLICIT_RETURN for others.
    let lint_to_use = if has_empty_body {
        &INVALID_IMPLICIT_RETURN_IN_FUNCTION_WITH_STUB_BODY
    } else {
        &INVALID_IMPLICIT_RETURN
    };

    let Some(builder) = context.report_lint(lint_to_use, range) else {
        return;
    };
    let env = &context.program_environment();

    // If no return statement is defined in the function, then the function always returns `None`
    let mut diagnostic = if no_return {
        let mut diag = builder.into_diagnostic(format_args!(
            "Function always implicitly returns `None`, \
            which is not assignable to return type `{}`",
            expected_ty.display(db, env),
        ));
        diag.info(
            "Consider changing the return annotation to `-> None` or adding a `return` statement",
        );
        diag
    } else {
        builder.into_diagnostic(format_args!(
            "Function can implicitly return `None`, which is not assignable to return type `{}`",
            expected_ty.display(db, env),
        ))
    };
    if !has_empty_body {
        return;
    }
    diagnostic.info("Functions with empty bodies and non-`None` return types are only permitted:");
    diagnostic.info(" - in stub files");
    diagnostic.info(" - in `if TYPE_CHECKING` blocks");
    diagnostic.info(" - as methods on protocol classes");
    diagnostic.info(" - or as `@abstractmethod`-decorated methods on abstract classes");
    let Some(class) = enclosing_class_of_method else {
        return;
    };
    if class.iter_mro(db).contains(&ClassBase::Protocol) {
        diagnostic.info(format_args!(
            "Class `{}` has `typing.Protocol` in its MRO, but it is not a protocol class",
            class.name(db)
        ));

        let mut sub_diagnostic = SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            "Only classes that directly inherit from `typing.Protocol` \
            or `typing_extensions.Protocol` are considered protocol classes",
        );
        sub_diagnostic.annotate(Annotation::primary(class.definition_span(db)).message(
            format_args!(
                "`Protocol` not present in `{class}`'s immediate bases",
                class = class.name(db)
            ),
        ));
        diagnostic.sub(sub_diagnostic);

        diagnostic.info("See https://typing.python.org/en/latest/spec/protocol.html#");
    }
}

/// basedpython: report a `def` written with no body at all, where the position asks for an
/// implementation rather than a declaration.
///
/// The lowering fills the missing body in with `: ...`, so what runs is a function that returns
/// `None`. In a stub file, a protocol, an `abstract def`, an overload group or an
/// `if TYPE_CHECKING` block that is exactly what was meant, and nothing is reported. Everywhere
/// else the declaration stands where the implementation should be, and nothing else says so: the
/// return type may well be `None` already, in which case `empty-body` has nothing to complain
/// about either.
pub(super) fn report_missing_function_body(
    context: &InferContext,
    function: &ast::StmtFunctionDef,
) {
    let Some(builder) = context.report_lint(&MISSING_FUNCTION_BODY, &function.name) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Function `{name}` is declared with no body",
        name = function.name.id
    ));
    diagnostic.info("A `def` with no body declares a signature, which is only permitted:");
    diagnostic.info(" - in stub files");
    diagnostic.info(" - in `if TYPE_CHECKING` blocks");
    diagnostic.info(" - as a member of a protocol class");
    diagnostic.info(" - as an `abstract def` or an `@abstractmethod`-decorated method");
    diagnostic.info(" - or as an overload declaration");
    diagnostic.help("Write the body, or `: ...` if the function is meant to do nothing");
}

/// basedpython: report a parameter list that repeats `_` in a shape the lowering refuses — see
/// [`UnderscoreRefusal`]. the transpiler refuses the same definition for the same reason, so
/// the refusal arrives while the file is being checked
pub(super) fn report_invalid_repeated_underscore(
    context: &InferContext,
    parameter: AnyNodeRef,
    refusal: &UnderscoreRefusal,
) {
    let Some(builder) = context.report_lint(&INVALID_REPEATED_UNDERSCORE, parameter) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(refusal.message());
    diagnostic.help(refusal.help());
}

/// basedpython: report a read of `_` that may read one of a parameter list's repeated `_`s —
/// see [`RepeatedUnderscoreRead`]. the transpiler refuses the same read
pub(super) fn report_repeated_underscore_read(
    context: &InferContext,
    name: &ast::ExprName,
    read: &RepeatedUnderscoreRead,
) {
    let Some(builder) = context.report_lint(&INVALID_REPEATED_UNDERSCORE, name) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(read.message());
    diagnostic.help(read.help());
}

/// basedpython: what is wrong with a `decorator def` the lowering cannot expand.
pub(super) enum InvalidDecoratorDef<'a> {
    /// written in a class body, where the keyword is not available at all
    InClassBody,
    /// no parameter to receive the decorated function
    NoDecoratedParameter,
    /// a variadic parameter, which neither the function nor an option can arrive through
    Variadic,
    /// a default on the parameter that receives the decorated function
    DecoratedParameterDefault { parameter: &'a str },
    /// an option with no default, which decorating without options cannot supply
    OptionWithoutDefault { parameter: &'a str },
}

/// basedpython: report a `decorator def` whose shape has no decorator to expand into.
///
/// The lowering builds the two overloads and the runtime dispatcher out of a first parameter that
/// receives the decorated function and options that each carry a default. Without that shape there
/// is nothing to build, and the transpile refuses the file. ty reports the same refusal, so a
/// `decorator def` that cannot be lowered is caught where the rest of the file's problems are.
pub(super) fn report_invalid_decorator_def(
    context: &InferContext,
    node: AnyNodeRef,
    name: &str,
    problem: &InvalidDecoratorDef,
) {
    let Some(builder) = context.report_lint(&INVALID_DECORATOR_DEF, node) else {
        return;
    };
    let mut diagnostic = match problem {
        InvalidDecoratorDef::InClassBody => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`decorator def {name}` is only valid at module scope"
            ));
            diagnostic.help("Write a plain `def` that returns a callable");
            diagnostic
        }
        InvalidDecoratorDef::NoDecoratedParameter => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`decorator def {name}` declares no parameter for the function it decorates"
            ));
            diagnostic.help(format_args!(
                "Add a first parameter, which `@{name}` hands the decorated function"
            ));
            diagnostic
        }
        InvalidDecoratorDef::Variadic => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "`decorator def {name}` cannot declare `*args` or `**kwargs`"
            ));
            diagnostic.help("Declare the decorated function and each option as a named parameter");
            diagnostic
        }
        InvalidDecoratorDef::DecoratedParameterDefault { parameter } => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "The decorated parameter `{parameter}` of `decorator def {name}` cannot have a default"
            ));
            diagnostic.help("Remove the default");
            diagnostic
        }
        InvalidDecoratorDef::OptionWithoutDefault { parameter } => {
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "Option `{parameter}` of `decorator def {name}` has no default"
            ));
            diagnostic.help(format_args!(
                "Give it one: `@{name}` decorates with no options at all"
            ));
            diagnostic
        }
    };
    diagnostic.info("A `decorator def` takes the decorated function first, then options that each have a default");
}

pub(super) fn report_invalid_type_checking_constant(context: &InferContext, node: AnyNodeRef) {
    let Some(builder) = context.report_lint(&INVALID_TYPE_CHECKING_CONSTANT, node) else {
        return;
    };
    builder.into_diagnostic(
        "The name TYPE_CHECKING is reserved for use as a flag; only False can be assigned to it",
    );
}

pub(super) fn report_possibly_unresolved_reference<'db, 'env: 'db>(
    context: &'env InferContext,
    expr_name_node: &ast::ExprName,
) -> Option<LintDiagnosticGuard<'db, 'env>> {
    let builder = context.report_lint(&POSSIBLY_UNRESOLVED_REFERENCE, expr_name_node)?;

    let ast::ExprName { id, .. } = expr_name_node;
    Some(builder.into_diagnostic(format_args!("Name `{id}` used when possibly not defined")))
}

pub(super) fn report_possibly_missing_attribute(
    context: &InferContext,
    target: &ast::ExprAttribute,
    attribute: &str,
    object_ty: Type,
) {
    let Some(builder) = context.report_lint(&POSSIBLY_MISSING_ATTRIBUTE, target) else {
        return;
    };
    let db = context.db();
    let env = &context.program_environment();
    match object_ty {
        Type::ModuleLiteral(module) => builder.into_diagnostic(format_args!(
            "Member `{attribute}` may be missing on module `{}`",
            module.module(db).name(db),
        )),
        Type::ClassLiteral(class) => builder.into_diagnostic(format_args!(
            "Attribute `{attribute}` may be missing on class `{}`",
            class.name(db),
        )),
        Type::GenericAlias(alias) => builder.into_diagnostic(format_args!(
            "Attribute `{attribute}` may be missing on class `{}`",
            alias.display(db, env),
        )),
        _ => builder.into_diagnostic(format_args!(
            "Attribute `{attribute}` may be missing on object of type `{}`",
            object_ty.display(db, env),
        )),
    };
}

/// Selects a runtime typing module for a fix, checking declared dependencies and installed exports
/// when the requested member needs a backport.
pub(super) fn typing_module_for_fix(
    context: &InferContext,
    member: &str,
    minimum_version: PythonVersion,
) -> Option<KnownModule> {
    let db = context.db();
    let env = context.program_environment();
    let module = if env.python_version(db) >= minimum_version {
        KnownModule::Typing
    } else {
        KnownModule::TypingExtensions
    };
    let model = SemanticModel::new(db, context.program_file());
    let resolved = model.resolve_module(Some(module.as_str()), 0)?;
    if !resolved.is_known(db, module)
        || (module == KnownModule::TypingExtensions
            && !is_direct_dependency(db, context.program_file(), resolved))
    {
        return None;
    }
    if module == KnownModule::TypingExtensions {
        // Bundled stubs can export a member that the installed backport does not provide.
        // A dependency declaration alone is therefore insufficient for a runtime import.
        let runtime_module =
            resolve_real_shadowable_module(db, context.importing_file(), &module.name())?;
        let runtime_file = env.program(db).program_file(db, runtime_module.file(db)?);
        if !imported_symbol(db, env, ModuleGlobals::File(runtime_file), member, None)
            .place
            .is_definitely_bound()
        {
            return None;
        }
    }
    Some(module)
}

pub(super) fn import_literal_for_fix(context: &InferContext, at: TextSize) -> Option<ImportAction> {
    // Only the message and annotations are used when explaining an invalid alias.
    if context.is_type_expression_explanation() {
        return None;
    }
    let module = typing_module_for_fix(context, "Literal", PythonVersion::PY38)?;
    context.importer().import_for_diagnostic(
        ImportRequest::import_from(module.as_str(), "Literal"),
        context.scope().file_scope_id(context.db()),
        at,
    )
}

/// Wraps a literal in `Literal[...]`, preserving its spelling, quotes, and escapes.
/// String annotations retain their original source offsets: `parse_string_annotation` rejects
/// contents that require unescaping, and parses accepted strings directly from the source file.
pub(super) fn autofix_with_literal(
    context: &InferContext,
    diagnostic: &mut Diagnostic,
    node: impl Ranged,
) {
    let Some(action) = import_literal_for_fix(context, node.start()) else {
        return;
    };
    let source = source_text(context.db(), context.file());
    diagnostic.help("Wrap in `Literal[...]`");
    diagnostic.set_fix_adding_imports(
        Fix::unsafe_edits(
            Edit::range_replacement(
                format!("{}[{}]", action.symbol_text(), &source[node.range()]),
                node.range(),
            ),
            action.import().cloned(),
        ),
        action.fix_import(),
    );
}

pub(super) fn report_undefined_reveal(context: &InferContext, name: &ast::ExprName) {
    let Some(builder) = context.report_lint(&UNDEFINED_REVEAL, name) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic("`reveal_type` used without importing it");
    diagnostic.info("This is allowed for debugging convenience but will fail at runtime");

    let Some(module) = typing_module_for_fix(context, "reveal_type", PythonVersion::PY311) else {
        return;
    };
    let module = module.as_str();
    // `reveal_type` is unbound. Force a `from` import to avoid introducing a module name
    // that might be shadowed, without querying inferred types while emitting a diagnostic.
    let action = context.importer().import(
        ImportRequest::import_from(module, "reveal_type").force(),
        &MembersInScope::empty(name.start()),
    );
    if let Some(edit) = action.import() {
        diagnostic.help(format_args!("Import `reveal_type` from `{module}`"));
        diagnostic.set_fix_adding_imports(Fix::unsafe_edit(edit.clone()), action.fix_import());
    }
}

/// Add an autofix to `diagnostic` that replaces the given node with `NotImplementedError`
/// iff `NotImplementedError` definitely has a builtin binding from the given scope.
pub(crate) fn autofix_with_notimplementederror(
    context: &InferContext,
    diagnostic: &mut Diagnostic,
    node: &ast::Expr,
) {
    if SemanticModel::new(context.db(), context.program_file())
        .definitely_has_builtin_binding("NotImplementedError", node.into())
    {
        diagnostic.help("Use `NotImplementedError` instead");
        diagnostic.set_fix(Fix::unsafe_edit(Edit::range_replacement(
            "NotImplementedError".to_string(),
            node.range(),
        )));
    }
}

pub(super) fn report_invalid_exception_tuple_caught<'db, 'ast>(
    context: &InferContext<'db, 'ast>,
    node: &'ast ast::ExprTuple,
    node_type: Type<'db>,
    invalid_tuple_nodes: impl IntoIterator<Item = (&'ast ast::Expr, Type<'db>)>,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_EXCEPTION_CAUGHT, node) else {
        return;
    };

    let env = &context.program_environment();
    let mut diagnostic = builder.into_diagnostic("Invalid tuple caught in an exception handler");
    diagnostic.set_concise_message(format_args!(
        "Cannot catch object of type `{}` in an exception handler",
        node_type.display(db, env)
    ));

    for (sub_node, ty) in invalid_tuple_nodes {
        let span = context.span(sub_node);
        diagnostic.annotate(Annotation::secondary(span.clone()).message(format_args!(
            "Invalid element of type `{}`",
            ty.display(db, env)
        )));
        if ty.is_notimplemented(context.db()) {
            diagnostic.annotate(
                Annotation::secondary(span).message("Did you mean `NotImplementedError`?"),
            );
            autofix_with_notimplementederror(context, &mut diagnostic, sub_node);
        }
    }

    diagnostic.info(
        "Can only catch a subclass of `BaseException` or tuple of `BaseException` subclasses",
    );
}

pub(super) fn report_invalid_exception_caught(context: &InferContext, node: &ast::Expr, ty: Type) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_EXCEPTION_CAUGHT, node) else {
        return;
    };

    let env = &context.program_environment();
    let mut diagnostic = if ty.is_notimplemented(context.db()) {
        let mut diag =
            builder.into_diagnostic("Cannot catch `NotImplemented` in an exception handler");
        diag.set_primary_annotation_message("Did you mean `NotImplementedError`?");
        autofix_with_notimplementederror(context, &mut diag, node);
        diag
    } else {
        let mut diag = builder.into_diagnostic(format_args!(
            "Invalid {thing} caught in an exception handler",
            thing = if ty.tuple_instance_spec(db, env).is_some() {
                "tuple"
            } else {
                "object"
            },
        ));
        diag.set_primary_annotation_message(format_args!(
            "Object has type `{}`",
            ty.display(db, env)
        ));
        diag
    };

    diagnostic.info(
        "Can only catch a subclass of `BaseException` or tuple of `BaseException` subclasses",
    );
}

pub(crate) fn report_invalid_exception_raised(
    context: &InferContext,
    raised_node: &ast::Expr,
    raise_type: Type,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_RAISE, raised_node) else {
        return;
    };
    let env = &context.program_environment();
    if raise_type.is_notimplemented(context.db()) {
        let mut diagnostic = builder.into_diagnostic(format_args!("Cannot raise `NotImplemented`"));
        diagnostic.set_primary_annotation_message("Did you mean `NotImplementedError`?");
        diagnostic.info("Can only raise an instance or subclass of `BaseException`");
        autofix_with_notimplementederror(context, &mut diagnostic, raised_node);
    } else {
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Cannot raise object of type `{}`",
            raise_type.display(db, env)
        ));
        diagnostic.set_primary_annotation_message("Not an instance or subclass of `BaseException`");
    }
}

pub(crate) fn report_invalid_exception_cause(context: &InferContext, node: &ast::Expr, ty: Type) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_RAISE, node) else {
        return;
    };
    let env = &context.program_environment();
    let mut diagnostic = if ty.is_notimplemented(context.db()) {
        let mut diag = builder.into_diagnostic(format_args!(
            "Cannot use `NotImplemented` as an exception cause",
        ));
        diag.set_primary_annotation_message("Did you mean `NotImplementedError`?");
        autofix_with_notimplementederror(context, &mut diag, node);
        diag
    } else {
        builder.into_diagnostic(format_args!(
            "Cannot use object of type `{}` as an exception cause",
            ty.display(db, env)
        ))
    };
    diagnostic.info(
        "An exception cause must be an instance of `BaseException`, \
        subclass of `BaseException`, or `None`",
    );
}

pub(crate) fn report_instance_layout_conflict(
    context: &InferContext,
    header_range: TextRange,
    base_nodes: Option<&[ast::Expr]>,
    disjoint_bases: &IncompatibleBases,
) {
    debug_assert!(disjoint_bases.len() > 1);

    let db = context.db();

    let Some(builder) = context.report_lint(&INSTANCE_LAYOUT_CONFLICT, header_range) else {
        return;
    };

    let mut diagnostic = builder
        .into_diagnostic("Class will raise `TypeError` at runtime due to incompatible bases");

    diagnostic.set_primary_annotation_message(format_args!(
        "Bases {} cannot be combined in multiple inheritance",
        disjoint_bases.describe_problematic_class_bases(db)
    ));

    let mut subdiagnostic = SubDiagnostic::new(
        SubDiagnosticSeverity::Info,
        "Two classes cannot coexist in a class's MRO if their instances \
        have incompatible memory layouts",
    );

    for (disjoint_base, disjoint_base_info) in disjoint_bases {
        let IncompatibleBaseInfo {
            node_index,
            originating_base,
        } = disjoint_base_info;

        // Get the span for this base from the AST (if available)
        let Some(base_node) = base_nodes.and_then(|nodes| nodes.get(*node_index)) else {
            continue;
        };

        let span = context.span(base_node);
        let mut annotation = Annotation::secondary(span.clone());
        if *originating_base == disjoint_base.class {
            match disjoint_base.kind {
                DisjointBaseKind::DefinesSlots => {
                    annotation = annotation.message(format_args!(
                        "`{base}` instances have a distinct memory layout \
                        because `{base}` defines non-empty `__slots__`",
                        base = originating_base.name(db)
                    ));
                }
                DisjointBaseKind::DisjointBaseDecorator => {
                    annotation = annotation.message(format_args!(
                        "`{base}` instances have a distinct memory layout \
                        because of the way `{base}` is implemented in a C extension",
                        base = originating_base.name(db)
                    ));
                }
            }
            subdiagnostic.annotate(annotation);
        } else {
            annotation = annotation.message(format_args!(
                "`{base}` instances have a distinct memory layout \
                because `{base}` inherits from `{disjoint_base}`",
                base = originating_base.name(db),
                disjoint_base = disjoint_base.class.name(db)
            ));
            subdiagnostic.annotate(annotation);

            let mut additional_annotation = Annotation::secondary(span);

            additional_annotation = match disjoint_base.kind {
                DisjointBaseKind::DefinesSlots => additional_annotation.message(format_args!(
                    "`{disjoint_base}` instances have a distinct memory layout \
                    because `{disjoint_base}` defines non-empty `__slots__`",
                    disjoint_base = disjoint_base.class.name(db),
                )),

                DisjointBaseKind::DisjointBaseDecorator => {
                    additional_annotation.message(format_args!(
                        "`{disjoint_base}` instances have a distinct memory layout \
                        because of the way `{disjoint_base}` is implemented in a C extension",
                        disjoint_base = disjoint_base.class.name(db),
                    ))
                }
            };

            subdiagnostic.annotate(additional_annotation);
        }
    }

    diagnostic.sub(subdiagnostic);
}

/// Emit a diagnostic for a metaclass conflict where both conflicting metaclasses
/// are inherited from base classes.
pub(super) fn report_conflicting_metaclass_from_bases(
    context: &InferContext,
    node: AnyNodeRef,
    class_name: &str,
    metaclass1: ClassType,
    base1: impl std::fmt::Display,
    metaclass2: ClassType,
    base2: impl std::fmt::Display,
) {
    let Some(builder) = context.report_lint(&CONFLICTING_METACLASS, node) else {
        return;
    };
    let db = context.db();
    builder.into_diagnostic(format_args!(
        "The metaclass of a derived class (`{class_name}`) \
            must be a subclass of the metaclasses of all its bases, \
            but `{metaclass1}` (metaclass of base class `{base1}`) \
            and `{metaclass2}` (metaclass of base class `{base2}`) \
            have no subclass relationship",
        metaclass1 = metaclass1.name(db),
        metaclass2 = metaclass2.name(db),
    ));
}

/// Information regarding the conflicting disjoint bases a class is inferred to have in its MRO.
///
/// For each disjoint base, we record information about which element in the class's bases list
/// caused the disjoint base to be included in the class's MRO.
///
/// The inner data is an `IndexMap` to ensure that diagnostics regarding conflicting disjoint bases
/// are reported in a stable order.
#[derive(Debug, Default)]
pub(super) struct IncompatibleBases<'db>(FxIndexMap<DisjointBase<'db>, IncompatibleBaseInfo<'db>>);

impl<'db> IncompatibleBases<'db> {
    pub(super) fn insert(
        &mut self,
        base: DisjointBase<'db>,
        node_index: usize,
        class: ClassLiteral<'db>,
    ) {
        let info = IncompatibleBaseInfo {
            node_index,
            originating_base: class,
        };
        self.0.insert(base, info);
    }

    /// List the problematic class bases in a human-readable format.
    fn describe_problematic_class_bases(&self, db: &dyn Db) -> String {
        let bad_base_names = self.0.values().map(|info| info.originating_base.name(db));

        format_enumeration(bad_base_names)
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    /// Two disjoint bases are allowed to coexist in an MRO if one is a subclass of the other.
    /// This method therefore removes any entry in `self` that is a superclass of one or more
    /// other entries also contained in `self`, keeping only the most-derived entries. If more
    /// than one entry remains, no remaining entry is a subclass of another, so they conflict.
    pub(super) fn remove_redundant_entries(&mut self, db: &'db dyn Db) {
        self.0 = self
            .0
            .iter()
            .filter(|(disjoint_base, _)| {
                self.0
                    .keys()
                    .filter(|other_base| other_base != disjoint_base)
                    .all(|other_base| {
                        // CPython's layout check operates on runtime classes. Type arguments are
                        // irrelevant here: a generic disjoint base and any specialization of that
                        // base share the same layout.
                        !other_base
                            .class
                            .default_specialization(db)
                            .is_subtype_of_class_literal(db, disjoint_base.class)
                    })
            })
            .map(|(base, info)| (*base, *info))
            .collect();
    }
}

impl<'a, 'db> IntoIterator for &'a IncompatibleBases<'db> {
    type Item = (&'a DisjointBase<'db>, &'a IncompatibleBaseInfo<'db>);
    type IntoIter = indexmap::map::Iter<'a, DisjointBase<'db>, IncompatibleBaseInfo<'db>>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Information about which class base the "disjoint base" stems from
#[derive(Debug, Copy, Clone)]
pub(super) struct IncompatibleBaseInfo<'db> {
    /// The index of the problematic base in the [`ast::StmtClassDef`]'s bases list.
    node_index: usize,

    /// The base class in the [`ast::StmtClassDef`]'s bases list that caused
    /// the disjoint base to be included in the class's MRO.
    ///
    /// This won't necessarily be the same class as the `DisjointBase`'s class,
    /// as the `DisjointBase` may have found its way into the class's MRO by dint of it being a
    /// superclass of one of the classes in the class definition's bases list.
    originating_base: ClassLiteral<'db>,
}

pub(crate) fn report_invalid_arguments_to_annotated(
    context: &InferContext,
    subscript: &ast::ExprSubscript,
) {
    let Some(builder) = context.report_lint(&INVALID_TYPE_FORM, subscript) else {
        return;
    };
    builder.into_diagnostic(
        "Special form `typing.Annotated` expected at least 2 arguments \
         (one type and at least one metadata element)",
    );
}

pub(crate) fn report_invalid_argument_number_to_special_form(
    context: &InferContext,
    subscript: &ast::ExprSubscript,
    special_form: impl Into<SpecialFormType>,
    received_arguments: usize,
    expected_arguments: u8,
) {
    let noun = if expected_arguments == 1 {
        "type argument"
    } else {
        "type arguments"
    };
    if let Some(builder) = context.report_lint(&INVALID_TYPE_FORM, subscript) {
        builder.into_diagnostic(format_args!(
            "Special form `{special_form}` expected exactly {expected_arguments} {noun}, \
            got {received_arguments}",
            special_form = special_form.into(),
        ));
    }
}

/// `runtime_checkable` applied to `class`, as a decorator or a call. it takes a `typing` protocol,
/// and nothing else: not an ordinary class, and not a basedpython `protocol` on the runtime's own
/// base, which refuses it as the class is made or as it is first tested
pub(super) fn check_runtime_checkable_argument(
    context: &InferContext,
    node: impl Ranged + Copy,
    class: ClassLiteral,
) {
    let db = context.db();
    report_runtime_checkable(context, node);
    let on_runtime_base = class.is_on_runtime_protocol_base(db);
    if class.is_protocol(db) && !on_runtime_base {
        return;
    }
    let Some(builder) = context.report_lint(&INVALID_ARGUMENT_TYPE, node) else {
        return;
    };
    let mut diagnostic =
        builder.into_diagnostic("`runtime_checkable` can only be applied to protocol classes");
    if on_runtime_base {
        diagnostic.annotate(
            Annotation::secondary(class.header_span(db)).message(format_args!(
                "`{}` lowers onto basedpython's protocol base, not `typing.Protocol`",
                class.name(db)
            )),
        );
        diagnostic.info(
            "`lowering.compatibility` lowers a `protocol` onto `typing.Protocol`, \
            which `runtime_checkable` takes",
        );
    } else {
        diagnostic.annotate(
            Annotation::secondary(class.header_span(db))
                .message(format_args!("`{}` is not a protocol class", class.name(db))),
        );
        diagnostic.info(
            "A class is only a protocol if it directly inherits from \
            `typing.Protocol` or `typing_extensions.Protocol`",
        );
    }
}

/// `runtime_checkable` used in basedpython source, which [`RUNTIME_CHECKABLE`] discourages
fn report_runtime_checkable(context: &InferContext, node: impl Ranged) {
    let file = context.file();
    let db = context.db();
    if !file.source_type(db).is_basedpython() || file.is_stub(db) {
        return;
    }
    let Some(builder) = context.report_lint(&RUNTIME_CHECKABLE, node) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(
        "`runtime_checkable` makes `isinstance` test a protocol by its member names alone",
    );
    diagnostic.info("a value whose members have the wrong types passes the test all the same");
    diagnostic.help("test a value against a protocol with `is`, which checks each member");
}

pub(crate) fn report_bad_argument_to_get_protocol_members(
    context: &InferContext,
    call: &ast::ExprCall,
    class: ClassLiteral,
) {
    let Some(builder) = context.report_lint(&INVALID_ARGUMENT_TYPE, call) else {
        return;
    };
    let db = context.db();
    let mut diagnostic = builder.into_diagnostic("Invalid argument to `get_protocol_members`");
    diagnostic.set_primary_annotation_message("This call will raise `TypeError` at runtime");
    diagnostic.info("Only protocol classes can be passed to `get_protocol_members`");

    let mut class_def_diagnostic = SubDiagnostic::new(
        SubDiagnosticSeverity::Info,
        format_args!(
            "`{}` is declared here, but it is not a protocol class:",
            class.name(db)
        ),
    );
    class_def_diagnostic.annotate(Annotation::primary(class.header_span(db)));
    diagnostic.sub(class_def_diagnostic);

    diagnostic.info(
        "A class is only a protocol class if it directly inherits \
            from `typing.Protocol` or `typing_extensions.Protocol`",
    );
    // TODO the typing spec isn't really designed as user-facing documentation,
    // but there isn't really any user-facing documentation that covers this specific issue well
    // (it's not described well in the CPython docs; and PEP-544 is a snapshot of a decision taken
    // years ago rather than up-to-date documentation). We should either write our own docs
    // describing this well or contribute to type-checker-agnostic docs somewhere and link to those.
    diagnostic.info("See https://typing.python.org/en/latest/spec/protocol.html#");
}

pub(crate) fn report_bad_argument_to_protocol_interface(
    context: &InferContext,
    call: &ast::ExprCall,
    param_type: Type,
) {
    let Some(builder) = context.report_lint(&INVALID_ARGUMENT_TYPE, call) else {
        return;
    };
    let db = context.db();
    let mut diagnostic = builder.into_diagnostic("Invalid argument to `reveal_protocol_interface`");
    diagnostic.set_primary_annotation_message(
        "Only protocol classes can be passed to `reveal_protocol_interface`",
    );

    if let Some(class) = param_type.to_class_type(db) {
        let mut class_def_diagnostic = SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!(
                "`{}` is declared here, but it is not a protocol class:",
                class.name(db)
            ),
        );
        if let Some(class_literal) = class.static_class_literal(db) {
            class_def_diagnostic.annotate(Annotation::primary(class_literal.header_span(db)));
        }
        diagnostic.sub(class_def_diagnostic);
    }

    diagnostic.info(
        "A class is only a protocol class if it directly inherits \
            from `typing.Protocol` or `typing_extensions.Protocol`",
    );
    // See TODO in `report_bad_argument_to_get_protocol_members` above
    diagnostic.info("See https://typing.python.org/en/latest/spec/protocol.html");
}

pub(crate) fn report_invalid_arguments_to_callable(
    context: &InferContext,
    subscript: &ast::ExprSubscript,
) {
    let Some(builder) = context.report_lint(&INVALID_TYPE_FORM, subscript) else {
        return;
    };
    builder.into_diagnostic(format_args!(
        "Special form `Callable` expected exactly two arguments (parameter types and return type)",
    ));
}

/// basedpython: a bare `case A:` that turned out to be a capture rather than an
/// enum member, with cases after it that can therefore never run.
///
/// python rejects this as a syntax error, but in basedpython whether the name
/// captures at all is a question for the type checker, so it is reported here.
pub(crate) fn report_capturing_case_name<T: Ranged>(
    context: &InferContext,
    pattern: T,
    kind: &CaseNamePredicateKind,
) {
    let Some(builder) = context.report_lint(&INVALID_MATCH_PATTERN, pattern) else {
        return;
    };
    let name = &kind.name;
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "name capture `{name}` makes remaining patterns unreachable"
    ));
    add_capturing_case_name_context(context, &mut diagnostic, kind);
}

/// Why the name captured — a member the subject does declare but that one of the
/// resolution rules kept from answering is worth naming, since the qualified
/// spelling always works.
fn add_capturing_case_name_context(
    context: &InferContext,
    diagnostic: &mut LintDiagnosticGuard,
    kind: &CaseNamePredicateKind,
) {
    let db = context.db();
    let env = context.program_environment();
    let name = &kind.name;
    match context_sensitive::explain_case_name_miss(db, env, kind) {
        Some(context_sensitive::Miss::Shadowed(enum_class)) => diagnostic.info(format_args!(
            "`{enum_name}` declares `{name}`, but this scope binds `{name}` itself: \
             write `{enum_name}.{name}`",
            enum_name = enum_class.name(db)
        )),
        Some(context_sensitive::Miss::Unnameable(enum_class)) => diagnostic.info(format_args!(
            "`{name}` is a member of `{enum_name}`, which is not in scope here under that name",
            enum_name = enum_class.name(db)
        )),
        Some(context_sensitive::Miss::Ambiguous(first, second)) => diagnostic.info(format_args!(
            "`{first_name}` and `{second_name}` both declare `{name}`: write it qualified",
            first_name = first.name(db),
            second_name = second.name(db)
        )),
        None => diagnostic.info(format_args!(
            "`{name}` names no member of the subject's type, so it captures every value"
        )),
    }
}

/// basedpython: a bare case name that captures, as one alternative of an `or`
/// pattern — its siblings then bind names it does not, which python rejects.
pub(crate) fn report_capturing_case_name_alternative(
    context: &InferContext,
    identifier: &ast::Identifier,
    kind: &CaseNamePredicateKind,
) {
    let Some(builder) = context.report_lint(&INVALID_MATCH_PATTERN, identifier) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic("alternative patterns bind different names");
    add_capturing_case_name_context(context, &mut diagnostic, kind);
}

pub(crate) fn report_invalid_class_match_pattern<T: Ranged>(
    context: &InferContext,
    pattern_cls: T,
    cls_ty: Type,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_MATCH_PATTERN, pattern_cls) else {
        return;
    };
    let env = &context.program_environment();
    let class_display = cls_ty.display(db, env);
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`{class_display}` cannot be used in a class pattern because it is not a type"
    ));
    diagnostic.set_primary_annotation_message("This will raise `TypeError` at runtime");
}

pub(crate) fn report_too_many_positional_patterns_for_class_pattern<T: Ranged>(
    context: &InferContext,
    first_excess_pattern: T,
    positional_limit: usize,
    positional_count: usize,
    class_display: impl std::fmt::Display,
) {
    let Some(builder) = context.report_lint(&INVALID_MATCH_PATTERN, first_excess_pattern) else {
        return;
    };
    builder.into_diagnostic(format_args!(
        "Too many positional subpatterns for `{class_display}`: \
        expected {positional_limit}, got {positional_count}"
    ));
}

/// basedpython: `case A(x, *_, y)` where nothing says how many names `A.__match_args__` has.
pub(crate) fn report_unplaceable_starred_class_pattern<T: Ranged>(
    context: &InferContext,
    star: T,
    class_display: impl std::fmt::Display,
) {
    let Some(builder) = context.report_lint(&INVALID_MATCH_PATTERN, star) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Cannot place `*_`: `__match_args__` for `{class_display}` is not statically known"
    ));
    diagnostic.info(
        "A subpattern written after `*_` names one of the last entries of `__match_args__`, \
        so its position depends on how many entries there are",
    );
}

pub(crate) fn report_invalid_match_args_type<T: Ranged>(
    context: &InferContext,
    pattern: T,
    match_args_ty: Type,
    cls_ty: Type,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_MATCH_PATTERN, pattern) else {
        return;
    };
    let env = &context.program_environment();
    let class_display = cls_ty.display(db, env);
    let match_args_display = match_args_ty.display(db, env);
    builder.into_diagnostic(format_args!(
        "`__match_args__` for `{class_display}` must be an exact tuple, not `{match_args_display}`"
    ));
}

pub(crate) fn add_type_expression_reference_link<'db, 'env>(
    mut diag: LintDiagnosticGuard<'db, 'env>,
) -> LintDiagnosticGuard<'db, 'env> {
    diag.info("See the following page for a reference on valid type expressions:");
    diag.info(
        "https://typing.python.org/en/latest/spec/annotations.html#type-and-annotation-expressions",
    );
    diag
}

pub(crate) fn report_runtime_check_against_non_runtime_checkable_protocol(
    context: &InferContext,
    call: &ast::ExprCall,
    protocol: ProtocolClass,
    function: KnownFunction,
) {
    let Some(builder) = context.report_lint(&ISINSTANCE_AGAINST_PROTOCOL, call) else {
        return;
    };
    let db = context.db();
    let class_name = protocol.name(db);
    let function_name = function.name();
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Class `{class_name}` cannot be used as the second argument to `{function_name}`",
    ));
    diagnostic.set_primary_annotation_message("This call will raise `TypeError` at runtime");
    add_non_runtime_checkable_protocol_context(db, &mut diagnostic, protocol);
    diagnostic.info(format_args!(
        "A protocol class can only be used in `{function_name}` checks \
        if it is decorated with `@typing.runtime_checkable` \
        or `@typing_extensions.runtime_checkable`"
    ));
    diagnostic.info(format_args!("See {RUNTIME_CHECKABLE_DOCS_URL}"));
}

pub(crate) fn report_issubclass_check_against_protocol_with_non_method_members<'db>(
    context: &'db InferContext<'db, '_>,
    call: &ast::ExprCall,
    protocol: ProtocolClass<'db>,
    non_method_members: &[ProtocolMember<'db, 'db>],
) {
    let Some(builder) = context.report_lint(&ISINSTANCE_AGAINST_PROTOCOL, call) else {
        return;
    };
    let db = context.db();
    let class_name = protocol.name(db);
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Class `{class_name}` cannot be used as the second argument to `issubclass`",
    ));
    diagnostic.set_concise_message(format_args!(
        "`{class_name}` cannot be used as the second argument to `issubclass` \
        as it is a protocol with non-method members"
    ));
    diagnostic.set_primary_annotation_message("This call will raise `TypeError` at runtime");
    if let [single_member] = non_method_members {
        let mut sub = SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            "A protocol class cannot be used in `issubclass` checks \
            if it has non-method members",
        );
        if let Some(definition) = single_member.definition() {
            let module = parsed_module(db, definition.python_file(db)).load(db);
            let span = Span::from(definition.focus_range(db, &module));
            sub.annotate(Annotation::primary(span).message(format_args!(
                "Non-method member `{}` declared here",
                single_member.name()
            )));
        }
        diagnostic.sub(sub);
    } else {
        diagnostic.info(
            "A protocol class cannot be used in `issubclass` checks \
            if it has non-method members",
        );
        let mut sub = SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!(
                "`{class_name}` has non-method members {}",
                format_enumeration(non_method_members.iter().map(ProtocolMember::name))
            ),
        );
        if let Some((name, definition)) = non_method_members
            .iter()
            .find_map(|member| Some((member.name(), member.definition()?)))
        {
            let module = parsed_module(db, definition.python_file(db)).load(db);
            let span = Span::from(definition.focus_range(db, &module));
            sub.annotate(
                Annotation::primary(span)
                    .message(format_args!("Non-method member `{name}` declared here")),
            );
        }
        diagnostic.sub(sub);
    }
}

pub(crate) fn report_runtime_check_against_typed_dict(
    context: &InferContext,
    call: &ast::ExprCall,
    class: ClassLiteral,
    function: KnownFunction,
) {
    let Some(builder) = context.report_lint(&ISINSTANCE_AGAINST_TYPED_DICT, call) else {
        return;
    };
    let class_name = class.name(context.db());
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`TypedDict` class `{class_name}` cannot be used as the second argument \
        to `{function_name}`",
        function_name = function.name()
    ));
    diagnostic.set_primary_annotation_message("This call will raise `TypeError` at runtime");
}

pub(crate) fn report_match_pattern_against_non_runtime_checkable_protocol<T: Ranged>(
    context: &InferContext,
    pattern_cls: T,
    protocol: ProtocolClass,
) {
    let Some(builder) = context.report_lint(&ISINSTANCE_AGAINST_PROTOCOL, pattern_cls) else {
        return;
    };
    let db = context.db();
    let class_name = protocol.name(db);
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Class `{class_name}` cannot be used in a class pattern",
    ));
    diagnostic.set_primary_annotation_message("This will raise `TypeError` at runtime");
    add_non_runtime_checkable_protocol_context(db, &mut diagnostic, protocol);
    diagnostic.info(
        "A protocol class can only be used in a match class pattern \
        if it is decorated with `@typing.runtime_checkable` \
        or `@typing_extensions.runtime_checkable`",
    );
    diagnostic.info(format_args!("See {RUNTIME_CHECKABLE_DOCS_URL}"));
}

pub(crate) fn report_match_pattern_against_typed_dict<T: Ranged>(
    context: &InferContext,
    pattern_cls: T,
    class: ClassLiteral,
) {
    let Some(builder) = context.report_lint(&ISINSTANCE_AGAINST_TYPED_DICT, pattern_cls) else {
        return;
    };
    let db = context.db();
    let class_name = class.name(db);
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`TypedDict` class `{class_name}` cannot be used in a class pattern",
    ));
    diagnostic.set_primary_annotation_message("This will raise `TypeError` at runtime");
}

fn add_non_runtime_checkable_protocol_context<'db>(
    db: &'db dyn Db,
    diagnostic: &mut LintDiagnosticGuard<'db, '_>,
    protocol: ProtocolClass,
) {
    let class_name = protocol.name(db);
    let mut class_def_diagnostic = SubDiagnostic::new(
        SubDiagnosticSeverity::Info,
        format_args!(
            "`{class_name}` is declared as a protocol class, \
                but it is not declared as runtime-checkable"
        ),
    );
    class_def_diagnostic.annotate(
        Annotation::primary(protocol.definition_span(db))
            .message(format_args!("`{class_name}` declared here")),
    );
    diagnostic.sub(class_def_diagnostic);
}

/// basedpython: a class member declared less visible than the one it inherits
/// under the same name.
pub(crate) fn report_invalid_override_visibility<'db>(
    context: &InferContext<'db, '_>,
    name: &str,
    definition: crate::types::Definition<'db>,
    class: ClassType<'db>,
    superclass: ClassType<'db>,
    declared: MemberVisibility,
    inherited: MemberVisibility,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(
        &INVALID_OVERRIDE_VISIBILITY,
        definition.focus_range(db, context.module()),
    ) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`{name}` is declared `{keyword}`, so it does not override `{superclass}.{name}`",
        keyword = declared.keyword(),
        superclass = superclass.name(db),
    ));
    diagnostic.info(format_args!(
        "`{keyword}` emits the member as `{prefix}{name}`, a different attribute from the \
         `{inherited_keyword}` one it inherits",
        keyword = declared.keyword(),
        prefix = declared.name_prefix(),
        inherited_keyword = inherited.keyword(),
    ));
    diagnostic.info(format_args!(
        "`{superclass}.{name}` is what `{class}` still answers with",
        superclass = superclass.name(db),
        class = class.name(db),
    ));
    diagnostic.help(format_args!(
        "declare it `{keyword}` to override it",
        keyword = inherited.keyword(),
    ));
}

/// basedpython: `A(...)` where `A`'s constructor is declared `private` and the
/// call is not inside `A`'s own body.
pub(crate) fn report_restricted_constructor<'db>(
    context: &InferContext<'db, '_>,
    call: &ast::ExprCall,
    class: ClassType<'db>,
    constructor: crate::types::visibility::RestrictedConstructor<'db>,
) {
    let Some(builder) = context.report_lint(&PRIVATE_CONSTRUCTOR, call) else {
        return;
    };
    let db = context.db();
    let class_name = class.name(db);
    let owner_name = constructor.owner.name(db);
    // naming the owner is only informative for a subclass, which is being
    // refused over a constructor it did not declare. the classes are compared
    // by identity, not by name: a subclass is free to reuse its base's name,
    // and then the two messages would read the same while meaning different
    // things
    let inherited = class.class_literal(db).as_static() != Some(constructor.owner);
    let keyword = constructor.visibility.keyword();
    let mut diagnostic = if inherited {
        builder.into_diagnostic(format_args!(
            "Cannot construct `{class_name}`: it inherits `{owner_name}`'s {keyword} constructor"
        ))
    } else {
        builder.into_diagnostic(format_args!(
            "Cannot construct `{class_name}`: its constructor is {keyword}"
        ))
    };

    let mut declaration = match constructor.visibility {
        MemberVisibility::Protected => SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!("Only code inside `{owner_name}` or a subclass of it may construct it"),
        ),
        _ => SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!("Only code inside `{owner_name}` may construct it"),
        ),
    };
    declaration.annotate(
        Annotation::secondary(constructor.function.spans(db).name).message(format_args!(
            "`{owner_name}`'s constructor declared {keyword} here"
        )),
    );
    diagnostic.sub(declaration);
}

pub(crate) fn report_attempted_protocol_instantiation(
    context: &InferContext,
    call: &ast::ExprCall,
    protocol: ProtocolClass,
) {
    let Some(builder) = context.report_lint(&ABSTRACT_CLASS_INSTANTIATION, call) else {
        return;
    };
    let db = context.db();
    let class_name = protocol.name(db);
    let mut diagnostic =
        builder.into_diagnostic(format_args!("Cannot instantiate class `{class_name}`"));
    // a basedpython `protocol` on the runtime's own base takes no part in making an instance,
    // so the call runs: what it makes is no value of the protocol's type
    if protocol.class_literal(db).is_on_runtime_protocol_base(db) {
        diagnostic.set_primary_annotation_message(
            "A protocol has no instances of its own: this makes an object that implements nothing",
        );
    } else {
        diagnostic.set_primary_annotation_message("This call will raise `TypeError` at runtime");
    }

    let mut class_def_diagnostic = SubDiagnostic::new(
        SubDiagnosticSeverity::Info,
        format_args!("Protocol classes cannot be instantiated"),
    );
    class_def_diagnostic.annotate(
        Annotation::primary(protocol.definition_span(db))
            .message(format_args!("`{class_name}` declared as a protocol here")),
    );
    diagnostic.sub(class_def_diagnostic);
}

pub(crate) fn report_call_to_abstract_method(
    context: &InferContext,
    call: &ast::ExprCall,
    function: FunctionType,
    method_kind: &str,
) {
    let Some(builder) = context.report_lint(&ABSTRACT_METHOD_CALL, call) else {
        return;
    };
    let db = context.db();
    let name = function.name(db);
    let mut diag = builder.into_diagnostic(format_args!("Cannot call `{name}` on class object"));
    diag.set_primary_annotation_message(format_args!(
        "`{name}` is an abstract {method_kind} with a trivial body"
    ));
    let span = abstract_method_span(
        db,
        function,
        AbstractMethodAnnotationPolicy::AlwaysIncludeBody,
    );
    diag.annotate(
        Annotation::secondary(span).message(format_args!("Method `{name}` defined here")),
    );
}

pub(crate) fn report_attempted_instantiation_of_abstract_class<'db>(
    context: &InferContext<'db, '_>,
    call: &ast::ExprCall,
    class: ClassType<'db>,
    abstract_methods: &AbstractMethods<'db>,
) {
    let db = context.db();
    let Some(first_name) = abstract_methods.first_name() else {
        return;
    };
    let Some(builder) = context.report_lint(&ABSTRACT_CLASS_INSTANTIATION, call) else {
        return;
    };
    let class_name = class.name(db);
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Cannot instantiate abstract class `{class_name}`"
    ));
    abstract_methods.annotate_diagnostic(db, context.program_environment(), &mut diagnostic);

    let num_abstract_methods = abstract_methods.len();
    if num_abstract_methods == 1 {
        diagnostic.set_concise_message(format_args!(
            "Cannot instantiate `{class_name}` with unimplemented abstract method `{first_name}`",
        ));
    } else {
        let formatted_methods = abstract_methods.formatted_names(db);
        if formatted_methods.truncation_occurred {
            diagnostic.set_concise_message(format_args!(
                "Cannot instantiate `{class_name}` with {num_abstract_methods} unimplemented \
                    abstract methods, including {formatted_methods}",
            ));
        } else {
            diagnostic.set_concise_message(format_args!(
                "Cannot instantiate `{class_name}` with unimplemented \
                    abstract methods {formatted_methods}",
            ));
        }
    }
}

/// basedpython: reports a call of a class declared abstract that has no unimplemented abstract method, which
/// python itself would construct
pub(crate) fn report_attempted_instantiation_of_declared_abstract_class<'db>(
    context: &InferContext<'db, '_>,
    call: &ast::ExprCall,
    class: ClassType<'db>,
) {
    let Some(builder) = context.report_lint(&ABSTRACT_CLASS_INSTANTIATION, call) else {
        return;
    };
    let db = context.db();
    let class_name = class.name(db);
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Cannot instantiate abstract class `{class_name}`"
    ));
    diagnostic.annotate(
        Annotation::secondary(class.definition_span(db))
            .message(format_args!("`{class_name}` declared abstract here")),
    );
    diagnostic.info("An abstract class is only constructed through its subclasses");
}

/// basedpython: a value of a `sealed` class is an instance of one of its subclasses, which is what
/// lets a `match` over those subclasses be exhaustive, so the class itself cannot be instantiated.
pub(crate) fn report_attempted_instantiation_of_sealed_class<'db>(
    context: &InferContext<'db, '_>,
    call: &ast::ExprCall,
    class: ClassType<'db>,
) {
    let Some(builder) = context.report_lint(&NOT_CALLABLE, call) else {
        return;
    };
    let db = context.db();
    let class_name = class.name(db);
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Cannot instantiate sealed class `{class_name}`"
    ));
    diagnostic.info("A value of a sealed class is an instance of one of its subclasses");
}

pub(super) fn abstract_method_span<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    policy: AbstractMethodAnnotationPolicy,
) -> Span {
    let (_, implementation) = function.overloads_and_implementation(db);

    let Some(implementation) = implementation else {
        return function.spans(db).name;
    };

    let file = function.file(db);
    let module = parsed_module(db, function.python_file(db)).load(db);
    let node = implementation.node(db, file, &module);
    let source_text = source_text(db, file);

    if policy == AbstractMethodAnnotationPolicy::ExcludeVerboseBody
        && source_text.line_start(node.name.end()) != source_text.line_start(node.end())
    {
        return implementation.spans(db).decorators_and_header;
    }

    if let [single_stmt] = &*node.body
        && source_text.line_start(single_stmt.start()) == source_text.line_start(single_stmt.end())
    {
        Span::from(file).with_range(node.range())
    } else {
        implementation.spans(db).decorators_and_header
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum AbstractMethodAnnotationPolicy {
    AlwaysIncludeBody,
    ExcludeVerboseBody,
}

pub(crate) fn report_undeclared_protocol_member(
    context: &InferContext,
    definition: Definition,
    protocol_class: ProtocolClass,
    class_symbol_table: &PlaceTable,
) {
    /// We want to avoid suggesting an annotation for e.g. `x = None`,
    /// because the user almost certainly doesn't want to write `x: None = None`.
    /// We also want to avoid suggesting invalid syntax such as `x: <class 'int'> = int`.
    fn should_give_hint<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
    ) -> bool {
        let class = match ty {
            Type::ProtocolInstance(protocol) if protocol.class_origin(db).is_some() => return true,
            Type::SubclassOf(subclass_of) => match subclass_of.subclass_of() {
                SubclassOfInner::Class(class) => class,
                SubclassOfInner::Protocol(_) => return true,
                SubclassOfInner::Dynamic(DynamicType::Any) => return true,
                SubclassOfInner::Dynamic(_) | SubclassOfInner::TypeVar(_) => return false,
            },
            Type::NominalInstance(instance) => instance.class(db, env),
            Type::Union(union) => {
                return union
                    .elements(db)
                    .iter()
                    .all(|elem| should_give_hint(db, env, *elem));
            }
            _ => return false,
        };

        !matches!(
            class.known(db),
            Some(KnownClass::NoneType | KnownClass::EllipsisType)
        )
    }

    let db = context.db();

    let Some(builder) = context.report_lint(
        &AMBIGUOUS_PROTOCOL_MEMBER,
        definition.full_range(db, context.module()),
    ) else {
        return;
    };

    let ScopedPlaceId::Symbol(symbol_id) = definition.place(db) else {
        return;
    };

    let symbol_name = class_symbol_table.symbol(symbol_id).name();

    let mut diagnostic = builder
        .into_diagnostic("Cannot assign to undeclared variable in the body of a protocol class");

    if definition.kind(db).is_unannotated_assignment() {
        let env = &context.program_environment();
        let binding_type = binding_type(db, definition);
        let suggestion = binding_type.promote_numbers_in(db, env, definition.file(db));

        if should_give_hint(db, env, suggestion) {
            diagnostic.set_primary_annotation_message(format_args!(
                "Consider adding an annotation, e.g. `{symbol_name}: {} = ...`",
                suggestion.display(db, env)
            ));
        } else {
            diagnostic.set_primary_annotation_message(format_args!(
                "Consider adding an annotation for `{symbol_name}`"
            ));
        }
    } else {
        diagnostic.set_primary_annotation_message(format_args!(
            "`{symbol_name}` is not declared as a protocol member"
        ));
    }

    add_undeclared_protocol_member_context(
        &mut diagnostic,
        db,
        protocol_class,
        symbol_name,
        "Assigning to an undeclared variable in a protocol class leads to an ambiguous interface",
    );
}

pub(crate) fn report_undeclared_protocol_attribute(
    context: &InferContext,
    target: &ast::ExprAttribute,
    protocol_class: ProtocolClass,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&AMBIGUOUS_PROTOCOL_MEMBER, target) else {
        return;
    };

    let symbol_name = target.attr.as_str();
    let mut diagnostic =
        builder.into_diagnostic("Cannot assign to an undeclared attribute in a protocol method");
    diagnostic.set_primary_annotation_message(format_args!(
        "`{symbol_name}` is not declared as a protocol member"
    ));

    add_undeclared_protocol_member_context(
        &mut diagnostic,
        db,
        protocol_class,
        symbol_name,
        "Assigning to an undeclared attribute in a protocol method leads to an ambiguous interface",
    );
}

fn add_undeclared_protocol_member_context(
    diagnostic: &mut Diagnostic,
    db: &dyn Db,
    protocol_class: ProtocolClass,
    symbol_name: &str,
    ambiguity_message: &'static str,
) {
    let class_name = protocol_class.name(db);

    let mut class_def_diagnostic =
        SubDiagnostic::new(SubDiagnosticSeverity::Info, ambiguity_message);
    class_def_diagnostic.annotate(
        Annotation::primary(protocol_class.definition_span(db))
            .message(format_args!("`{class_name}` declared as a protocol here")),
    );
    diagnostic.sub(class_def_diagnostic);

    diagnostic.info(format_args!(
        "No declarations found for `{symbol_name}` \
        in the body of `{class_name}` or any of its superclasses"
    ));
}

pub(crate) fn report_duplicate_bases(
    context: &InferContext,
    class: StaticClassLiteral,
    duplicate_base_error: &DuplicateBaseError,
    bases_list: &[ExpandedClassBaseEntry],
) {
    let db = context.db();

    let Some(builder) = context.report_lint(&DUPLICATE_BASE, class.focus_range(db)) else {
        return;
    };

    let DuplicateBaseError {
        duplicate_base,
        first_index,
        later_indices,
    } = duplicate_base_error;

    let duplicate_name = duplicate_base.name(db);

    let mut diagnostic =
        builder.into_diagnostic(format_args!("Duplicate base class `{duplicate_name}`"));

    diagnostic.info(format_args!(
        "Definition of class `{}` will raise `TypeError` at runtime",
        class.name(db)
    ));

    // a basedpython declaration form (`protocol Foo(Protocol)`) injects a base the
    // header does not spell, and the injected ones are appended after the written
    // ones — so an index past the written list is the declaration itself, which has
    // no base node to point at
    let mut injected_occurrence = false;
    if let Some(first_base) = bases_list.get(*first_index) {
        diagnostic.annotate(
            context
                .secondary(first_base.source_node())
                .message(format_args!(
                    "Class `{duplicate_name}` first included in bases list here"
                )),
        );
    } else {
        injected_occurrence = true;
    }

    for index in later_indices {
        let Some(repeated_base) = bases_list.get(*index) else {
            injected_occurrence = true;
            continue;
        };
        diagnostic.annotate(
            Annotation::primary(context.span(repeated_base.source_node()))
                .message(format_args!("Class `{duplicate_name}` later repeated here")),
        );
    }

    if injected_occurrence {
        diagnostic.info(format_args!(
            "The declaration of `{}` adds `{duplicate_name}` as a base already",
            class.name(db)
        ));
    }
}

pub(crate) fn report_invalid_or_unsupported_base(
    context: &InferContext,
    base_node: &ast::Expr,
    base_type: Type,
    class: StaticClassLiteral,
) {
    let db = context.db();
    let env = &context.program_environment();
    let instance_of_type = KnownClass::Type.to_instance(db, env);

    if base_type.is_assignable_to(db, env, instance_of_type) {
        report_unsupported_base(context, base_node, base_type, class);
        return;
    }

    if let Type::KnownInstance(KnownInstanceType::NewType(newtype)) = base_type {
        let Some(builder) = context.report_lint(&INVALID_BASE, base_node) else {
            return;
        };
        let mut diagnostic = builder.into_diagnostic("Cannot subclass an instance of NewType");
        diagnostic.info(format_args!(
            "Perhaps you were looking for: `{} = NewType('{}', {})`",
            class.name(context.db()),
            class.name(context.db()),
            newtype.name(context.db()),
        ));
        diagnostic.info(format_args!(
            "Definition of class `{}` will raise `TypeError` at runtime",
            class.name(context.db())
        ));
        return;
    }

    let tuple_of_types = Type::homogeneous_tuple(db, env, instance_of_type);

    let explain_mro_entries = |diagnostic: &mut LintDiagnosticGuard| {
        diagnostic.info(
            "An instance type is only a valid class base \
            if it has a valid `__mro_entries__` method",
        );
    };

    let env = &context.program_environment();
    match base_type.try_call_dunder(
        db,
        env,
        "__mro_entries__",
        CallArguments::positional([tuple_of_types]),
        TypeContext::default(),
    ) {
        Ok(ret) => {
            if ret
                .return_type(db, env)
                .is_assignable_to(db, env, tuple_of_types)
            {
                report_unsupported_base(context, base_node, base_type, class);
            } else {
                let Some(mut diagnostic) =
                    report_invalid_base(context, base_node, base_type, class)
                else {
                    return;
                };
                explain_mro_entries(&mut diagnostic);
                diagnostic.info(format_args!(
                    "Type `{}` has an `__mro_entries__` method, \
                    but it does not return a tuple of types",
                    base_type.display(db, env)
                ));
            }
        }
        Err(mro_entries_call_error) => {
            let Some(mut diagnostic) = report_invalid_base(context, base_node, base_type, class)
            else {
                return;
            };

            match mro_entries_call_error {
                CallDunderError::MethodNotAvailable => {}
                CallDunderError::PossiblyUnbound { unbound_on, .. } => {
                    explain_mro_entries(&mut diagnostic);
                    diagnostic.info(format_args!(
                        "Type `{}` may have an `__mro_entries__` attribute, but it may be missing",
                        base_type.display(db, env)
                    ));
                    if let Some(unbound_on) = unbound_on {
                        for ty in unbound_on {
                            diagnostic.info(format_args!(
                                "`{}` does not implement `__mro_entries__`",
                                ty.display(db, env)
                            ));
                        }
                    }
                }
                CallDunderError::CallError(CallErrorKind::NotCallable, _, _) => {
                    explain_mro_entries(&mut diagnostic);
                    diagnostic.info(format_args!(
                        "Type `{}` has an `__mro_entries__` attribute, but it is not callable",
                        base_type.display(db, env)
                    ));
                }
                CallDunderError::CallError(CallErrorKind::BindingError, _, _) => {
                    explain_mro_entries(&mut diagnostic);
                    diagnostic.info(format_args!(
                        "Type `{}` has an `__mro_entries__` method, \
                        but it cannot be called with the expected arguments",
                        base_type.display(db, env)
                    ));
                    diagnostic.info(
                        "Expected a signature at least as permissive as \
                        `def __mro_entries__(self, bases: tuple[type, ...], /) -> tuple[type, ...]`"
                    );
                }
                CallDunderError::CallError(CallErrorKind::PossiblyNotCallable, _, _) => {
                    explain_mro_entries(&mut diagnostic);
                    diagnostic.info(format_args!(
                        "Type `{}` has an `__mro_entries__` method, \
                        but it may not be callable",
                        base_type.display(db, env)
                    ));
                }
            }
        }
    }
}

pub(crate) fn report_unsupported_base(
    context: &InferContext,
    base_node: &ast::Expr,
    base_type: Type,
    class: StaticClassLiteral,
) {
    let Some(builder) = context.report_lint(&UNSUPPORTED_BASE, base_node) else {
        return;
    };
    let db = context.db();
    let env = &context.program_environment();
    let mut diagnostic = builder.into_diagnostic("Unsupported class base");
    diagnostic
        .set_primary_annotation_message(format_args!("Has type `{}`", base_type.display(db, env)));
    diagnostic.set_concise_message(format_args!(
        "Unsupported class base with type `{}`",
        base_type.display(db, env)
    ));
    diagnostic.info(format_args!(
        "ty cannot resolve a consistent method resolution order (MRO) for class `{}` \
        due to this base",
        class.name(db)
    ));
    diagnostic.info("Only class objects or `Any` are supported as class bases");
}

fn report_invalid_base<'env, 'db>(
    context: &'env InferContext<'db, '_>,
    base_node: &ast::Expr,
    base_type: Type<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<LintDiagnosticGuard<'env, 'db>> {
    let db = context.db();
    let builder = context.report_lint(&INVALID_BASE, base_node)?;
    let env = &context.program_environment();
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Invalid class base with type `{}`",
        base_type.display(db, env)
    ));
    diagnostic.info(format_args!(
        "Definition of class `{}` will raise `TypeError` at runtime",
        class.name(context.db())
    ));
    Some(diagnostic)
}

/// Uses `non-literal-typed-dict-key` only when every alternative in the rejected key type is
/// a string of unknown value. This keeps a misspelled literal or a non-string in a mixed union
/// visible when non-literal key errors are suppressed.
pub(super) fn typed_dict_subscript_key_lint<'db>(
    context: &InferContext<'db, '_>,
    key: Type<'db>,
) -> &'static LintMetadata {
    let db = context.db();
    let env = context.program_environment();

    let is_non_literal_string = |ty: Type<'db>| {
        if let Some(literal) = ty.as_literal_value() {
            // basedpython: a template, like `LiteralString`, is a string whose value is not known
            !literal.kind().holds_one_value()
        } else {
            ty.is_subtype_of(db, env, KnownClass::Str.to_instance(db, env))
        }
    };

    let non_literal = match key.expand_top_level_aliases(db, env) {
        Type::Union(union) => union
            .elements(db)
            .iter()
            .copied()
            .all(is_non_literal_string),
        key => is_non_literal_string(key),
    };

    if non_literal {
        &NON_LITERAL_TYPED_DICT_KEY
    } else {
        &INVALID_TYPED_DICT_KEY
    }
}

pub(super) fn report_invalid_key_on_typed_dict<'db>(
    context: &InferContext<'db, '_>,
    typed_dict_node: AnyNodeRef,
    key_node: AnyNodeRef,
    typed_dict: TypedDictType<'db>,
    full_object_ty: Option<&SubscriptedType<'db>>,
    key_ty: Type<'db>,
    lint: &'static LintMetadata,
) {
    let db = context.db();
    if let Some(builder) = context.report_lint(lint, key_node) {
        let typed_dict_ty = Type::TypedDict(typed_dict);
        let env = &context.program_environment();
        match key_ty.as_string_literal() {
            Some(key) => {
                let key = key.value(db);
                let typed_dict_name = typed_dict_ty.display(db, env);

                let mut diagnostic = builder.into_diagnostic(format_args!(
                    "Unknown key \"{key}\" for TypedDict `{typed_dict_name}`",
                ));

                diagnostic.annotate(if let Some(full_object_ty) = full_object_ty {
                    context.secondary(typed_dict_node).message(format_args!(
                        "TypedDict `{typed_dict_name}` in {kind} type `{full_object_ty}`",
                        kind = if full_object_ty.ty.is_union() {
                            "union"
                        } else {
                            "intersection"
                        },
                        full_object_ty = full_object_ty.display(db, env)
                    ))
                } else {
                    context
                        .secondary(typed_dict_node)
                        .message(format_args!("TypedDict `{typed_dict_name}`"))
                });

                let existing_keys = typed_dict.items(db).keys().map(Name::as_str);

                if !matches!(
                    full_object_ty.map(|receiver| receiver.ty),
                    Some(Type::Union(_) | Type::Intersection(_))
                ) && let Some(suggestion) = did_you_mean(existing_keys, key)
                {
                    if let AnyNodeRef::ExprStringLiteral(literal) = key_node {
                        let quoted_suggestion = format!(
                            "{quote}{suggestion}{quote}",
                            quote = literal.value.first_literal_flags().quote_str()
                        );
                        diagnostic.set_primary_annotation_message(format_args!(
                            "Did you mean {quoted_suggestion}?"
                        ));
                        diagnostic.help(format_args!("Replace with {quoted_suggestion}"));
                        diagnostic.set_fix(Fix::unsafe_edit(Edit::range_replacement(
                            quoted_suggestion,
                            key_node.range(),
                        )));
                    } else {
                        diagnostic.set_primary_annotation_message(format_args!(
                            "Unknown key \"{key}\" - did you mean \"{suggestion}\"?",
                        ));
                    }
                    diagnostic.set_concise_message(format_args!(
                        "Unknown key \"{key}\" for TypedDict `{typed_dict_name}` - \
                        did you mean \"{suggestion}\"?",
                    ));
                } else {
                    diagnostic
                        .set_primary_annotation_message(format_args!("Unknown key \"{key}\""));
                    if let Some(full_ty) = full_object_ty {
                        diagnostic.set_concise_message(format_args!(
                            "Unknown key \"{key}\" for TypedDict `{typed_dict_name}` \
                            (subscripted object has type `{full_ty}`)",
                            full_ty = full_ty.display(db, env),
                        ));
                    } else {
                        diagnostic.set_concise_message(format_args!(
                            "Unknown key \"{key}\" for TypedDict `{typed_dict_name}`",
                        ));
                    }
                }
            }
            _ => {
                let mut diagnostic = builder.into_diagnostic(format_args!(
                    "TypedDict `{}` can only be subscripted with a string literal key, \
                     got key of type `{}`",
                    typed_dict_ty.display(db, env),
                    key_ty.display(db, env),
                ));

                if let Some(full_object_ty) = full_object_ty {
                    full_object_ty.add_note(db, env, &mut diagnostic);
                }
            }
        }
    }
}

pub(super) fn report_namedtuple_field_without_default_after_field_with_default<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    (field, field_def): (&str, Option<Definition<'db>>),
    (field_with_default, field_with_default_def): &(Name, Option<Definition<'db>>),
) {
    let db = context.db();
    let module = context.module();

    let diagnostic_range = field_def
        .map(|definition| definition.kind(db).full_range(module))
        .unwrap_or_else(|| class.header_range(db));

    let Some(builder) = context.report_lint(&INVALID_NAMED_TUPLE, diagnostic_range) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(
        "NamedTuple field without default value cannot follow field(s) with default value(s)",
    );

    diagnostic.set_primary_annotation_message(format_args!(
        "Field `{field}` defined here without a default value",
    ));

    let Some(field_with_default_range) =
        field_with_default_def.map(|definition| definition.kind(db).full_range(module))
    else {
        return;
    };

    // If the end-of-scope definition in the class scope of the field-with-a-default-value
    // occurs after the range of the field-without-a-default-value,
    // avoid adding a subdiagnostic that points to the definition of the
    // field-with-a-default-value. It's confusing to talk about a field "before" the
    // field without the default value but then point to a definition that actually
    // occurs after the field without-a-default-value.
    if field_with_default_range.end() < diagnostic_range.start() {
        diagnostic.annotate(
            Annotation::secondary(context.span(field_with_default_range)).message(format_args!(
                "Earlier field `{field_with_default}` defined here with a default value",
            )),
        );
    } else {
        diagnostic.info(format_args!(
            "Earlier field `{field_with_default}` was defined with a default value",
        ));
    }
}

pub(super) fn report_named_tuple_field_with_leading_underscore<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    field_name: &str,
    field_definition: Option<Definition<'db>>,
) {
    let db = context.db();
    let module = context.module();

    let diagnostic_range = field_definition
        .map(|definition| definition.kind(db).full_range(module))
        .unwrap_or_else(|| class.header_range(db));

    let Some(builder) = context.report_lint(&INVALID_NAMED_TUPLE, diagnostic_range) else {
        return;
    };
    let mut diagnostic =
        builder.into_diagnostic("NamedTuple field name cannot start with an underscore");

    if field_definition.is_some() {
        diagnostic.set_primary_annotation_message(
            "Class definition will raise `TypeError` at runtime due to this field",
        );
    } else {
        diagnostic.set_primary_annotation_message(format_args!(
            "Class definition will raise `TypeError` at runtime due to field `{field_name}`",
        ));
    }

    diagnostic.set_concise_message(format_args!(
        "NamedTuple field `{field_name}` cannot start with an underscore"
    ));
}

/// Report a `NamedTuple` field annotated with a type qualifier that `NamedTuple` does not accept.
///
/// The diagnostic is anchored to the annotated assignment that introduced the qualifier. It does
/// not claim that class creation fails at runtime because deferred and wrapped annotations can
/// preserve the qualifier without passing it directly to `typing._type_check`.
pub(super) fn report_invalid_named_tuple_field_qualifier<'db>(
    context: &InferContext<'db, '_>,
    field_name: &str,
    qualifier: TypeQualifier,
    field_definition: Definition<'db>,
) {
    let db = context.db();
    let module = context.module();
    let qualifier = qualifier.name();
    let diagnostic_range = field_definition.kind(db).full_range(module);
    let Some(builder) = context.report_lint(&INVALID_NAMED_TUPLE, diagnostic_range) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Type qualifier `{qualifier}` is not allowed in a NamedTuple field"
    ));
    diagnostic.set_concise_message(format_args!(
        "Type qualifier `{qualifier}` is not allowed on NamedTuple field `{field_name}`"
    ));
}

pub(crate) fn report_missing_typed_dict_key<'db>(
    context: &InferContext<'db, '_>,
    constructor_node: AnyNodeRef,
    typed_dict_ty: Type<'db>,
    missing_field: &str,
) {
    let db = context.db();
    if let Some(builder) = context.report_lint(&MISSING_TYPED_DICT_KEY, constructor_node) {
        let env = &context.program_environment();
        let typed_dict_name = typed_dict_ty.display(db, env);
        builder.into_diagnostic(format_args!(
            "Missing required key '{missing_field}' in TypedDict `{typed_dict_name}` constructor",
        ));
    }
}

pub(crate) fn report_cannot_pop_required_field_on_typed_dict<'db>(
    context: &InferContext<'db, '_>,
    key_node: AnyNodeRef,
    typed_dict_ty: Type<'db>,
    field_name: &str,
) {
    let db = context.db();
    if let Some(builder) = context.report_lint(&INVALID_ARGUMENT_TYPE, key_node) {
        let env = &context.program_environment();
        let typed_dict_name = typed_dict_ty.display(db, env);
        builder.into_diagnostic(format_args!(
            "Cannot pop required field '{field_name}' from TypedDict `{typed_dict_name}`",
        ));
    }
}

/// Enum representing the reason why a key cannot be deleted from a `TypedDict`.
#[derive(Copy, Clone)]
pub(crate) enum TypedDictDeleteErrorKind {
    /// The key exists but is required (not `NotRequired`)
    RequiredKey,
    /// The key exists but is marked `ReadOnly`.
    ReadOnlyKey,
    /// The key refers to a read-only extra item.
    ReadOnlyExtraItem,
    /// The key does not exist in the `TypedDict`
    UnknownKey,
}

pub(crate) fn report_cannot_delete_typed_dict_key<'db>(
    context: &InferContext<'db, '_>,
    key_node: AnyNodeRef,
    typed_dict_ty: TypedDictType<'db>,
    field_name: &str,
    field: Option<&crate::types::typed_dict::TypedDictField<'db>>,
    error_kind: TypedDictDeleteErrorKind,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&INVALID_ARGUMENT_TYPE, key_node) else {
        return;
    };
    let env = &context.program_environment();

    let typed_dict_name = Type::TypedDict(typed_dict_ty).display(db, env);

    let mut diagnostic = match error_kind {
        TypedDictDeleteErrorKind::RequiredKey => builder.into_diagnostic(format_args!(
            "Cannot delete required key \"{field_name}\" from TypedDict `{typed_dict_name}`"
        )),
        TypedDictDeleteErrorKind::ReadOnlyKey => builder.into_diagnostic(format_args!(
            "Cannot delete read-only key \"{field_name}\" from TypedDict `{typed_dict_name}`"
        )),
        TypedDictDeleteErrorKind::ReadOnlyExtraItem => builder.into_diagnostic(format_args!(
            "Cannot delete read-only extra item \"{field_name}\" \
            from TypedDict `{typed_dict_name}`"
        )),
        TypedDictDeleteErrorKind::UnknownKey => builder.into_diagnostic(format_args!(
            "Cannot delete unknown key \"{field_name}\" from TypedDict `{typed_dict_name}`"
        )),
    };

    // Only suggest making the field `NotRequired` when that would allow deletion.
    if matches!(error_kind, TypedDictDeleteErrorKind::RequiredKey)
        && let Some(field) = field
        && let Some(declaration) = field.first_declaration()
    {
        let file = declaration.file(db);
        let module = parsed_module(db, declaration.python_file(db)).load(db);

        let mut sub = SubDiagnostic::new(SubDiagnosticSeverity::Info, "Field defined here");
        for message in [
            format_args!("`{field_name}` declared as required here"),
            format_args!("Consider making it `NotRequired`"),
        ] {
            sub.annotate(
                Annotation::secondary(
                    Span::from(file).with_range(declaration.full_range(db, &module).range()),
                )
                .message(message),
            );
        }

        if let Some(class) = typed_dict_ty.defining_class() {
            sub.annotate(
                Annotation::secondary(
                    Span::from(file).with_range(class.class_literal(db).header_range(db)),
                )
                .message(format_args!("`{}` defined here", class.name(db))),
            );
        }

        diagnostic.sub(sub);
    }

    // Add hint about how to allow deletion
    if matches!(error_kind, TypedDictDeleteErrorKind::RequiredKey) {
        diagnostic.info(
            "Only keys marked as `NotRequired` \
            (or in a TypedDict with `total=False`) can be deleted",
        );
    }
}

pub(crate) fn report_invalid_type_param_order<'db>(
    context: &InferContext<'db, '_>,
    bases: &[ExpandedClassBaseEntry<'_, 'db>],
    typevar_with_default: TypeVarInstance<'db>,
    invalid_later_typevars: &[TypeVarInstance<'db>],
) {
    let db = context.db();

    let base_node = bases
        .iter()
        .find(|entry| {
            matches!(
                entry.ty(),
                Type::KnownInstance(
                    KnownInstanceType::SubscriptedProtocol(_)
                        | KnownInstanceType::SubscriptedGeneric(_)
                )
            )
        })
        .expect(
            "It should not be possible for a class to have \
            a legacy generic context if it does \
            not inherit from `Protocol[]` or `Generic[]`",
        )
        .source_node();

    let primary_diagnostic_range = base_node
        .as_subscript_expr()
        .map(|subscript| &*subscript.slice)
        .unwrap_or(base_node)
        .range();

    let Some(builder) = context.report_lint(&INVALID_GENERIC_CLASS, primary_diagnostic_range)
    else {
        return;
    };

    let mut diagnostic = builder.into_diagnostic(
        "Type parameters without defaults cannot follow type parameters with defaults",
    );

    diagnostic.set_concise_message(format_args!(
        "Type parameter `{}` without a default cannot follow earlier parameter `{}` with a default",
        invalid_later_typevars[0].name(db),
        typevar_with_default.name(db),
    ));

    if let [single_typevar] = invalid_later_typevars {
        diagnostic.set_primary_annotation_message(format_args!(
            "Type variable `{}` does not have a default",
            single_typevar.name(db),
        ));
    } else {
        let later_typevars =
            format_enumeration(invalid_later_typevars.iter().map(|tv| tv.name(db)));
        diagnostic.set_primary_annotation_message(format_args!(
            "Type variables {later_typevars} do not have defaults",
        ));
    }

    diagnostic.annotate(
        Annotation::primary(Span::from(context.file()).with_range(primary_diagnostic_range))
            .message(format_args!(
                "Earlier TypeVar `{}` does",
                typevar_with_default.name(db)
            )),
    );

    for tvar in [typevar_with_default, invalid_later_typevars[0]] {
        let Some(definition) = tvar.definition(db) else {
            continue;
        };
        diagnostic.annotate(
            Annotation::secondary(Span::from(
                definition.full_range(db, &parsed_module(db, definition.python_file(db)).load(db)),
            ))
            .message(format_args!("`{}` defined here", tvar.name(db))),
        );
    }
}

pub(crate) fn report_invalid_typevar_default_reference<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    typevar_with_bad_default: TypeVarInstance<'db>,
    referenced_typevar: TypeVarInstance<'db>,
    is_later_in_list: bool,
) {
    let db = context.db();

    let Some(builder) = context.report_lint(&INVALID_GENERIC_CLASS, class.header_range(db)) else {
        return;
    };

    let mut diagnostic = if is_later_in_list {
        builder.into_diagnostic(format_args!(
            "Default of `{}` cannot reference later type parameter `{}`",
            typevar_with_bad_default.name(db),
            referenced_typevar.name(db),
        ))
    } else {
        builder.into_diagnostic(format_args!(
            "Default of `{}` cannot reference out-of-scope type variable `{}`",
            typevar_with_bad_default.name(db),
            referenced_typevar.name(db),
        ))
    };

    let typevars_to_annotate = if is_later_in_list {
        &[typevar_with_bad_default, referenced_typevar][..]
    } else {
        &[typevar_with_bad_default][..]
    };

    for tvar in typevars_to_annotate {
        let Some(definition) = tvar.definition(db) else {
            continue;
        };
        diagnostic.annotate(
            Annotation::secondary(Span::from(
                definition.full_range(db, &parsed_module(db, definition.python_file(db)).load(db)),
            ))
            .message(format_args!("`{}` defined here", tvar.name(db))),
        );
    }
}

/// A type parameter of a generic ancestor, independent of its specialization.
#[derive(PartialEq, Eq, Hash, Debug)]
struct GenericBaseParameter<'db> {
    origin: ClassLiteral<'db>,
    parameter_index: usize,
}

/// A non-dynamic type argument and the inheritance path that supplies it.
#[derive(Debug)]
struct GenericBaseConstraint<'db> {
    argument: Type<'db>,
    alias: GenericAlias<'db>,
    /// The index in the class's explicit bases list, used to locate the diagnostic annotation.
    base_index: usize,
}

/// Report when separate bases contribute incompatible specializations of a generic ancestor.
///
/// For example, if `A` inherits `G[int]` and `B` inherits `G[str]`, neither
/// `class C(A, B): ...` nor `type("C", (A, B), {})` defines a valid class.
/// The conflicting specialization can also be inherited indirectly:
///
/// ```python
/// class Grandparent(Generic[T1, T2]): ...
/// class Parent(Grandparent[T1, T2]): ...
/// class BadChild(Parent[T1, T2], Grandparent[T2, T1]): ...  # Error
/// ```
///
/// Returns `true` if an inconsistency was found, even when it is inherited or the diagnostic is
/// disabled.
pub(crate) fn report_inconsistent_generic_bases<'db>(
    context: &InferContext<'db, '_>,
    header_range: TextRange,
    explicit_bases: &[Type<'db>],
    base_nodes: Option<&[ast::Expr]>,
) -> bool {
    let db = context.db();
    let env = &context.program_environment();
    // Track the first non-dynamic argument at each position, along with the alias and explicit
    // base that supplied it. Compatibility with a gradual argument is not transitive: both
    // `Base[int, str]` and `Base[int, bytes]` are compatible with `Base[int, Any]`, but conflict
    // with each other.
    let mut ancestor_constraints =
        FxHashMap::<GenericBaseParameter<'db>, GenericBaseConstraint<'db>>::default();

    for (base_index, base) in explicit_bases.iter().enumerate() {
        let base_class = match base {
            Type::GenericAlias(alias) => ClassType::Generic(*alias),
            Type::ClassLiteral(class) if class.generic_context(db).is_none() => {
                ClassType::NonGeneric(*class)
            }
            _ => continue,
        };

        for supercls in base_class.iter_explicit_ancestors(db, env) {
            let ClassType::Generic(supercls_alias) = supercls else {
                continue;
            };
            let origin = supercls_alias.origin(db);

            for (parameter_index, &argument) in supercls_alias
                .specialization(db)
                .types(db)
                .iter()
                .enumerate()
            {
                if argument.is_dynamic() {
                    continue;
                }
                let earlier = ancestor_constraints
                    .entry(GenericBaseParameter {
                        origin,
                        parameter_index,
                    })
                    .or_insert(GenericBaseConstraint {
                        argument,
                        alias: supercls_alias,
                        base_index,
                    });
                if earlier.argument != argument {
                    if earlier.base_index == base_index {
                        return true;
                    }
                    let Some(builder) = context.report_lint(&INVALID_GENERIC_CLASS, header_range)
                    else {
                        return true;
                    };
                    let mut diagnostic = builder.into_diagnostic(format_args!(
                        "Inconsistent type arguments for `{}` among class bases",
                        origin.name(db)
                    ));
                    let later_is_direct = matches!(
                        base,
                        Type::GenericAlias(alias) if alias.origin(db) == origin
                    );

                    if let (Some(earlier_base), Some(later_base)) = (
                        base_nodes.and_then(|nodes| nodes.get(earlier.base_index)),
                        base_nodes.and_then(|nodes| nodes.get(base_index)),
                    ) {
                        diagnostic.annotate(context.secondary(earlier_base).message(format_args!(
                            "Earlier class base inherits from `{}`",
                            earlier.alias.display(db, env)
                        )));
                        let later_annotation = context.secondary(later_base);
                        diagnostic.annotate(if later_is_direct {
                            later_annotation.message(format_args!(
                                "Later class base is `{}`",
                                supercls_alias.display(db, env)
                            ))
                        } else {
                            later_annotation.message(format_args!(
                                "Later class base inherits from `{}`",
                                supercls_alias.display(db, env)
                            ))
                        });
                    } else {
                        diagnostic.info(format_args!(
                            "Earlier class base inherits from `{}`",
                            earlier.alias.display(db, env)
                        ));
                        if later_is_direct {
                            diagnostic.info(format_args!(
                                "Later class base is `{}`",
                                supercls_alias.display(db, env)
                            ));
                        } else {
                            diagnostic.info(format_args!(
                                "Later class base inherits from `{}`",
                                supercls_alias.display(db, env)
                            ));
                        }
                    }
                    diagnostic.set_concise_message(format_args!(
                        "Inconsistent type arguments: class cannot inherit from both `{}` and `{}`",
                        supercls_alias.display(db, env),
                        earlier.alias.display(db, env)
                    ));
                    return true;
                }
            }
        }
    }

    false
}

pub(crate) fn report_shadowed_type_variable<'db>(
    context: &InferContext<'db, '_>,
    typevar_name: &ast::name::Name,
    kind: &str,
    name: &ast::name::Name,
    range: TextRange,
    type_var_kind: TypeVarKind<'db>,
    other_typevar: BoundTypeVarInstance<'db>,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(&SHADOWED_TYPE_VARIABLE, range) else {
        return;
    };
    let typevar_kind = match type_var_kind {
        TypeVarKind::LegacyTypeVar
        | TypeVarKind::Pep695TypeVar
        | TypeVarKind::TypingSelf { .. }
        | TypeVarKind::Pep613Alias
        | TypeVarKind::InferredParameter
        | TypeVarKind::Hole { .. } => "type variable",
        TypeVarKind::LegacyParamSpec | TypeVarKind::Pep695ParamSpec => "ParamSpec",
        TypeVarKind::Pep695KeywordVariadic => "keyword-variadic pack",
        TypeVarKind::LegacyTypeVarTuple | TypeVarKind::Pep695TypeVarTuple => "TypeVarTuple",
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "Generic {kind} `{name}` uses {typevar_kind} `{typevar_name}` \
        already bound by an enclosing scope",
    ));
    diagnostic.set_concise_message(format_args!(
        "Generic {kind} `{name}` uses {typevar_kind} `{typevar_name}` \
        already bound by an enclosing scope",
    ));
    diagnostic.set_primary_annotation_message(format_args!(
        "`{typevar_name}` used in {kind} definition here"
    ));
    let Some(other_definition) = other_typevar.binding_context(db).definition() else {
        return;
    };
    let span = match binding_type(context.db(), other_definition) {
        Type::ClassLiteral(class) => class.header_span(db),
        Type::FunctionLiteral(function) => function.spans(db).signature,
        _ => return,
    };
    let other_typevar_kind = if other_typevar.is_paramspec(db) {
        "ParamSpec"
    } else if other_typevar.is_typevartuple(db) {
        "TypeVarTuple"
    } else {
        "Type variable"
    };
    diagnostic.annotate(Annotation::secondary(span).message(format_args!(
        "{other_typevar_kind} `{typevar_name}` is bound in this enclosing scope"
    )));
}

/// basedpython: an override whose reified type-parameter list is incompatible
/// with the base method's — reported under the same lint as any other Liskov
/// violation, since the `[...]` step is part of the method's interface
pub(crate) fn report_invalid_reified_override<'db>(
    context: &InferContext<'db, '_>,
    member: &str,
    subclass_definition: Definition<'db>,
    subclass_function: FunctionType<'db>,
    superclass: ClassType<'db>,
    error: crate::types::reified_infer::ReifiedOverrideError<'db>,
) {
    use crate::types::reified_infer::ReifiedOverrideError;
    let env = context.program_environment();

    let db = context.db();

    let signature_span =
        |function: FunctionType<'db>| function.literal(db).last_definition.spans(db).signature;
    let diagnostic_range = if subclass_definition.kind(db).is_function_def() {
        signature_span(subclass_function)
            .range()
            .unwrap_or_else(|| {
                subclass_function
                    .node(db, context.file(), context.module())
                    .range
            })
    } else {
        subclass_definition.full_range(db, context.module()).range()
    };

    let Some(builder) = context.report_lint(&INCOMPATIBLE_METHOD_OVERRIDE, diagnostic_range) else {
        return;
    };

    let superclass_name = superclass.name(db);
    let overridden_method = format!("{superclass_name}.{member}");

    let mut diagnostic =
        builder.into_diagnostic(format_args!("Invalid override of method `{member}`"));
    diagnostic.set_primary_annotation_message(format_args!(
        "reified type parameters are incompatible with `{overridden_method}`"
    ));

    match error {
        ReifiedOverrideError::ErasesReified => {
            diagnostic.info(format_args!(
                "`{overridden_method}` reifies its type parameters, but the override \
                 erases them — a specialization `{member}[...]` through the base would \
                 subscript a plain function at runtime"
            ));
        }
        ReifiedOverrideError::ReifiesErased(names) => {
            let s = if names.len() > 1 { "s" } else { "" };
            diagnostic.info(format_args!(
                "the override reifies type parameter{s} `{}` that `{overridden_method}` \
                 leaves erased — a call through the base cannot supply {}; add PEP 696 \
                 defaults or avoid value-position uses",
                names.iter().format("`, `"),
                if names.len() > 1 { "them" } else { "it" },
            ));
        }
        ReifiedOverrideError::Arity {
            base_required,
            base_total,
            sub_required,
            sub_total,
        } => {
            diagnostic.info(format_args!(
                "the override accepts {sub_required}..{sub_total} type argument(s), but \
                 `{overridden_method}` permits {base_required}..{base_total}"
            ));
            diagnostic.info(format_args!(
                "specializations flow through the base type, so the override must accept \
                 every type-argument count the base permits"
            ));
        }
        ReifiedOverrideError::Bound {
            base_name,
            sub_name,
            base_admissible,
            sub_admissible,
        } => {
            diagnostic.info(format_args!(
                "the bound of type parameter `{sub_name}` (`{}`) rejects specializations \
                 `{overridden_method}` permits for `{base_name}` (`{}`) — bounds are \
                 contravariant",
                sub_admissible.display(db, env),
                base_admissible.display(db, env),
            ));
        }
        ReifiedOverrideError::Unnamed(name) => {
            diagnostic.info(format_args!(
                "a specialization through `{overridden_method}` gives `{name}` by name, and the \
                 override has no type parameter `{name}` it can be given by name"
            ));
        }
        ReifiedOverrideError::Reordered => {
            diagnostic.info(format_args!(
                "a specialization through `{overridden_method}` fills the override's type \
                 parameters by position, and the override declares them in another order"
            ));
        }
        ReifiedOverrideError::TestsUntested(names) => {
            let names = names.iter().map(|name| format!("`{name}`")).join(", ");
            diagnostic.info(format_args!(
                "the override tests a value against {names}, and a specialization through \
                 `{overridden_method}` may give it a type argument the runtime has no test for"
            ));
        }
    }

    diagnostic.info("This violates the Liskov Substitution Principle");

    if let Place::Defined(DefinedPlace {
        ty: Type::FunctionLiteral(superclass_function),
        ..
    }) = superclass
        .class_member(db, env, member, MemberLookupPolicy::default())
        .place
    {
        diagnostic.annotate(
            Annotation::secondary(signature_span(superclass_function))
                .message(format_args!("`{overridden_method}` defined here")),
        );
    }
}

/// reports the fixture `member` of `subclass`, which `subclass_definition` declares, where it
/// provides `provided`, which is not a value of `overridden`, what the fixture it overrides in
/// `superclass`, declared by `superclass_definition`, provides
#[expect(clippy::too_many_arguments)]
pub(super) fn report_incompatible_fixture_override<'db>(
    context: &InferContext<'db, '_>,
    member: &str,
    subclass: ClassType<'db>,
    subclass_definition: Definition<'db>,
    superclass: ClassType<'db>,
    superclass_definition: Definition<'db>,
    provided: Type<'db>,
    overridden: Type<'db>,
) {
    let db = context.db();
    let env = &context.program_environment();
    let range = subclass_definition
        .focus_range(db, context.module())
        .range();
    let Some(builder) = context.report_lint(&INCOMPATIBLE_METHOD_OVERRIDE, range) else {
        return;
    };
    let class_name = subclass.name(db);
    let superclass_name = superclass.name(db);
    let overridden_fixture = if class_name == superclass_name {
        format!("{}.{member}", superclass.qualified_name(db))
    } else {
        format!("{superclass_name}.{member}")
    };
    let mut diagnostic =
        builder.into_diagnostic(format_args!("Invalid override of fixture `{member}`"));
    diagnostic.set_primary_annotation_message(format_args!(
        "Provides `{}`, where `{overridden_fixture}` provides `{}`",
        provided.display(db, env),
        overridden.display(db, env),
    ));
    let module = parsed_module(db, superclass_definition.python_file(db)).load(db);
    diagnostic.annotate(
        Annotation::secondary(Span::from(superclass_definition.focus_range(db, &module)))
            .message(format_args!("`{overridden_fixture}` is defined here")),
    );
    diagnostic.info(format_args!(
        "pytest passes a test that requests `{member}` under `{class_name}` what \
         `{class_name}.{member}` provides, though the test was written against \
         `{overridden_fixture}`"
    ));
    diagnostic.info("This violates the Liskov Substitution Principle");
}

// I tried refactoring this function to placate Clippy,
// but it did not improve readability! -- AW.
#[expect(clippy::too_many_arguments)]
pub(super) fn report_incompatible_method_override<'db>(
    context: &InferContext<'db, '_>,
    violation: MethodOverrideViolation,
    member: &str,
    subclass: ClassType<'db>,
    subclass_definition: Definition<'db>,
    subclass_function: FunctionType<'db>,
    superclass: ClassType<'db>,
    superclass_type: Type<'db>,
    superclass_method_kind: MethodKind,
    compared_by_equality: bool,
    error_context: impl FnOnce() -> ErrorContextTree<'db>,
) {
    let db = context.db();

    let signature_span =
        |function: FunctionType<'db>| function.literal(db).last_definition.spans(db).signature;

    let subclass_definition_kind = subclass_definition.kind(db);
    let subclass_definition_signature_span = signature_span(subclass_function);

    // If the function was originally defined elsewhere and simply assigned
    // in the body of the class here, we cannot use the range associated with the `FunctionType`
    let diagnostic_range = if subclass_definition_kind.is_function_def() {
        subclass_definition_signature_span
            .range()
            .unwrap_or_else(|| {
                subclass_function
                    .node(db, context.file(), context.module())
                    .range
            })
    } else {
        subclass_definition.full_range(db, context.module()).range()
    };

    let Some(builder) = context.report_lint(violation.rule(), diagnostic_range) else {
        return;
    };

    let class_name = subclass.name(db);
    let superclass_name = superclass.name(db);

    let overridden_method = if class_name == superclass_name {
        let qualified_name = superclass.qualified_name(db);
        format!("{qualified_name}.{member}")
    } else {
        format!("{superclass_name}.{member}")
    };

    let mut diagnostic = match violation {
        MethodOverrideViolation::General => {
            builder.into_diagnostic(format_args!("Invalid override of method `{member}`"))
        }
        MethodOverrideViolation::DroppedKeywordParameter => builder.into_diagnostic(format_args!(
            "Override of method `{member}` disallows keyword arguments allowed by the method on the base class"
        )),
    };

    diagnostic.set_primary_annotation_message(format_args!(
        "Definition is incompatible with `{overridden_method}`"
    ));

    let env = &context.program_environment();
    let class_member = |cls: ClassType<'db>| {
        cls.class_member(db, env, member, MemberLookupPolicy::default())
            .place
    };

    if let Place::Defined(DefinedPlace {
        ty: Type::FunctionLiteral(subclass_function),
        ..
    }) = class_member(subclass)
        && let Place::Defined(DefinedPlace {
            ty: Type::FunctionLiteral(superclass_function),
            ..
        }) = class_member(superclass)
        && let Some(superclass_function_kind) =
            MethodDecorator::try_from_fn_type(db, superclass_function)
        && let Some(subclass_function_kind) =
            MethodDecorator::try_from_fn_type(db, subclass_function)
        && superclass_function_kind != subclass_function_kind
    {
        diagnostic.info(format_args!(
            "`{class_name}.{member}` is {subclass_function_kind} \
            but `{overridden_method}` is {superclass_function_kind}",
            superclass_function_kind = superclass_function_kind.description(),
            subclass_function_kind = subclass_function_kind.description(),
        ));
    }

    error_context().attach_to(db, env, &mut diagnostic);

    // the `bool` the error context names was not written in the override: it is the identity
    // test that answers an operand the override hands back
    if compared_by_equality {
        let operator = if member == "__ne__" { "!=" } else { "==" };
        diagnostic.info(format_args!(
            "`{operator}` answers an operand `{class_name}.{member}` hands back with an identity \
            test, which is a `bool`"
        ));
    }

    diagnostic.info("This violates the Liskov Substitution Principle");

    if !subclass_definition_kind.is_function_def() {
        diagnostic.annotate(
            Annotation::secondary(subclass_definition_signature_span)
                .message(format_args!("Signature of `{class_name}.{member}`")),
        );
    }

    let Some(superclass_literal) = superclass.static_class_literal(db) else {
        return;
    };
    let superclass_scope = superclass_literal.body_scope(db);

    match superclass_method_kind {
        MethodKind::NotSynthesized => {
            if let Some(superclass_symbol) = place_table(db, superclass_scope).symbol_id(member)
                && let Some(binding) = use_def_map(db, superclass_scope)
                    .end_of_scope_bindings(ScopedPlaceId::Symbol(superclass_symbol))
                    .next()
                && let Some(definition) = binding.binding.definition()
            {
                let definition_span = Span::from(definition.full_range(
                    db,
                    &parsed_module(db, superclass_scope.python_file(db)).load(db),
                ));

                let superclass_function_span = match superclass_type {
                    Type::FunctionLiteral(function) => Some(signature_span(function)),
                    Type::BoundMethod(method) => method.function(db).map(signature_span),
                    _ => None,
                };

                let superclass_definition_kind = definition.kind(db);

                let secondary_span = if superclass_definition_kind.is_function_def()
                    && let Some(function_span) = superclass_function_span.clone()
                {
                    function_span
                } else {
                    definition_span
                };

                diagnostic.annotate(
                    Annotation::secondary(secondary_span.clone())
                        .message(format_args!("`{overridden_method}` defined here")),
                );

                if !superclass_definition_kind.is_function_def()
                    && let Some(function_span) = superclass_function_span
                    && function_span != secondary_span
                {
                    diagnostic.annotate(
                        Annotation::secondary(function_span)
                            .message(format_args!("Signature of `{overridden_method}`")),
                    );
                }
            }
        }
        MethodKind::Synthesized(class_kind) => {
            let make_sub =
                |message: fmt::Arguments| SubDiagnostic::new(SubDiagnosticSeverity::Info, message);

            let mut sub = match class_kind {
                CodeGeneratorKind::DataclassLike(_) => make_sub(format_args!(
                    "`{overridden_method}` is a generated method created because \
                        `{superclass_name}` is a dataclass"
                )),
                CodeGeneratorKind::Pydantic(_) => make_sub(format_args!(
                    "`{overridden_method}` is a generated method created because \
                        `{superclass_name}` is a Pydantic model"
                )),
                CodeGeneratorKind::Django => make_sub(format_args!(
                    "`{overridden_method}` is a generated method created because \
                        `{superclass_name}` is a Django model"
                )),
                CodeGeneratorKind::SqlalchemyDeclarative => make_sub(format_args!(
                    "`{overridden_method}` is a generated method created because \
                        `{superclass_name}` is a SQLAlchemy declarative model"
                )),
                CodeGeneratorKind::NamedTuple => make_sub(format_args!(
                    "`{overridden_method}` is a generated method created because \
                        `{superclass_name}` inherits from `typing.NamedTuple`"
                )),
                CodeGeneratorKind::TypedDict => make_sub(format_args!(
                    "`{overridden_method}` is a generated method created because \
                        `{superclass_name}` is a `TypedDict`"
                )),
            };

            sub.annotate(
                Annotation::primary(superclass.definition_span(db))
                    .message(format_args!("Definition of `{superclass_name}`")),
            );
            diagnostic.sub(sub);
        }
    }

    // an `__eq__` read as `==` sees it may already narrow its operand, so this only helps one
    // that wasn't: a `.py` `__eq__` the project doesn't check hands back nothing it doesn't take
    if !compared_by_equality && superclass.is_object(db) && matches!(member, "__eq__" | "__ne__") {
        // Inspired by mypy's subdiagnostic at <https://github.com/python/mypy/blob/1b6ebb17b7fe64488a7b3c3b4b0187bb14fe331b/mypy/messages.py#L1307-L1318>
        let eq_subdiagnostics = [
            format_args!(
                "It is recommended for `{member}` to work with arbitrary objects, for example:",
            ),
            format_args!(""),
            format_args!("    def {member}(self, other: object) -> bool:"),
            format_args!("        if not isinstance(other, {class_name}):"),
            format_args!("            return False"),
            format_args!("        return <logic to compare two `{class_name}` instances>"),
            format_args!(""),
        ];

        for subdiag in eq_subdiagnostics {
            diagnostic.help(subdiag);
        }
    }
}

/// Reports an incompatible pair of source-defined methods in a resolved MRO.
pub(super) fn report_incompatible_base_method<'db>(
    context: &InferContext<'db, '_>,
    violation: MethodOverrideViolation,
    class: StaticClassLiteral<'db>,
    member: &str,
    selected: (ClassType<'db>, Definition<'db>, MethodDecorator),
    contract: (ClassType<'db>, Definition<'db>, MethodDecorator),
    error_context: impl FnOnce() -> ErrorContextTree<'db>,
) {
    let db = context.db();
    let Some(builder) = context.report_lint(violation.rule(), class.header_range(db)) else {
        return;
    };

    let (selected_owner, selected_definition, selected_decorator) = selected;
    let (contract_owner, contract_definition, contract_decorator) = contract;
    let types = [
        Type::from(class),
        Type::from(selected_owner),
        Type::from(contract_owner),
    ];
    let settings =
        DisplaySettings::from_possibly_ambiguous_types(db, context.program_environment(), types);
    let env = context.program_environment();
    let class_name = ClassLiteral::Static(class).display_with(db, env, settings.clone());
    let selected_name = selected_owner
        .class_literal(db)
        .display_with(db, env, settings.clone());
    let contract_name = contract_owner
        .class_literal(db)
        .display_with(db, env, settings);
    let mut diagnostic = match violation {
        MethodOverrideViolation::General => builder.into_diagnostic(format_args!(
            "Base classes for class `{class_name}` define method `{member}` incompatibly",
        )),
        MethodOverrideViolation::DroppedKeywordParameter => builder.into_diagnostic(format_args!(
            "Base classes for class `{class_name}` disagree on keywords for method `{member}`",
        )),
    };
    diagnostic.set_primary_annotation_message(format_args!(
        "`{selected_name}.{member}` is incompatible with `{contract_name}.{member}`"
    ));
    if selected_decorator != contract_decorator {
        diagnostic.info(format_args!(
            "`{selected_name}.{member}` is {} but `{contract_name}.{member}` is {}",
            selected_decorator.description(),
            contract_decorator.description(),
        ));
    }
    error_context().attach_to(db, context.program_environment(), &mut diagnostic);
    diagnostic.info("This violates the Liskov Substitution Principle");

    for (definition, owner_name) in [
        (selected_definition, selected_name),
        (contract_definition, contract_name),
    ] {
        let module = parsed_module(db, definition.python_file(db)).load(db);
        diagnostic.annotate(
            Annotation::secondary(Span::from(definition.focus_range(db, &module)))
                .message(format_args!("`{owner_name}.{member}` defined here")),
        );
    }
}

pub(super) fn report_overridden_final_method<'db>(
    context: &InferContext<'db, '_>,
    member: &str,
    subclass_definition: Definition<'db>,
    // N.B. the type of the *definition*, not the type on an instance of the subclass
    subclass_type: Type<'db>,
    superclass: ClassType<'db>,
    subclass: ClassType<'db>,
    superclass_method_defs: &[FunctionType<'db>],
) {
    let db = context.db();
    // Some hijinks so that we emit a diagnostic on the property getter rather than the property setter
    let property_getter_definition = if subclass_definition.kind(db).is_function_def()
        && let Type::PropertyInstance(property) = subclass_type
        && let Some(Type::FunctionLiteral(getter)) = property.getter(db)
    {
        let getter_definition = getter.definition(db);
        if getter_definition.scope(db) == subclass_definition.scope(db) {
            Some(getter_definition)
        } else {
            None
        }
    } else {
        None
    };

    let subclass_definition = property_getter_definition.unwrap_or(subclass_definition);

    let Some(builder) = context.report_lint(
        &OVERRIDE_OF_FINAL_METHOD,
        subclass_definition.focus_range(db, context.module()),
    ) else {
        return;
    };

    let superclass_name = if superclass.name(db) == subclass.name(db) {
        superclass.qualified_name(db).to_string()
    } else {
        superclass.name(db).to_string()
    };

    let mut diagnostic =
        builder.into_diagnostic(format_args!("Cannot override `{superclass_name}.{member}`"));
    diagnostic.set_primary_annotation_message(format_args!(
        "Overrides a definition from superclass `{superclass_name}`"
    ));
    diagnostic.set_concise_message(format_args!(
        "Cannot override final member `{member}` from superclass `{superclass_name}`"
    ));

    let mut sub = SubDiagnostic::new(
        SubDiagnosticSeverity::Info,
        format_args!(
            "`{superclass_name}.{member}` is decorated with `@final`, forbidding overrides"
        ),
    );

    let first_final_superclass_definition = superclass_method_defs
        .iter()
        .find(|function| function.has_known_decorator(db, FunctionDecorators::FINAL))
        .expect(
            "At least one function definition in the superclass should be decorated with `@final`",
        );

    let superclass_function_literal = if first_final_superclass_definition.file(db).is_stub(db) {
        first_final_superclass_definition.first_overload_or_implementation(db)
    } else {
        first_final_superclass_definition
            .literal(db)
            .last_definition
    };

    sub.annotate(
        Annotation::secondary(Span::from(superclass_function_literal.focus_range(
            db,
            &parsed_module(db, first_final_superclass_definition.python_file(db)).load(db),
        )))
        .message(format_args!("`{superclass_name}.{member}` defined here")),
    );

    if let Some(decorator_span) =
        superclass_function_literal.find_known_decorator_span(context.db(), KnownFunction::Final)
    {
        sub.annotate(Annotation::secondary(decorator_span));
    }

    diagnostic.sub(sub);

    // It's tempting to autofix properties as well,
    // but you'd want to delete the `@my_property.deleter` as well as the getter and the setter,
    // and we don't yet track those definitions precisely enough to offer a safe fix.
    //
    // Only delete the function defined by the override. An assignment or a decorator can bind
    // the name to a different function, possibly from another file.
    if let Type::FunctionLiteral(function) = subclass_type
        && function.contains_definition(db, subclass_definition)
    {
        let Some(subclass_literal) = subclass.static_class_literal(db) else {
            return;
        };
        let class_node = subclass_literal
            .body_scope(db)
            .node(db)
            .expect_class()
            .node(context.module());

        let (overloads, implementation) = function.overloads_and_implementation(db);
        let overload_count = overloads.len() + usize::from(implementation.is_some());
        let is_only = overload_count >= class_node.body.len();

        let overload_deletion = |overload: &OverloadLiteral<'db>| {
            let range = overload.node(db, context.file(), context.module()).range();
            if is_only {
                Edit::range_replacement("pass".to_string(), range)
            } else {
                Edit::range_deletion(range)
            }
        };

        let should_fix = overloads
            .iter()
            .copied()
            .chain(implementation)
            .all(|overload| {
                class_node
                    .body
                    .iter()
                    .filter_map(ast::Stmt::as_function_def_stmt)
                    .contains(overload.node(db, context.file(), context.module()))
            });

        let isolate = IsolationLevel::Group(
            class_node
                .node_index()
                .load()
                .as_u32()
                .expect("`parsed_module` should have assigned a node index"),
        );

        match function.overloads_and_implementation(db) {
            ([first_overload, rest @ ..], None) => {
                diagnostic.help(format_args!("Remove all overloads for `{member}`"));
                diagnostic.set_optional_fix(should_fix.then(|| {
                    Fix::unsafe_edits(
                        overload_deletion(first_overload),
                        rest.iter().map(overload_deletion),
                    )
                    .isolate(isolate)
                }));
            }
            ([first_overload, rest @ ..], Some(implementation)) => {
                diagnostic.help(format_args!(
                    "Remove all overloads and the implementation for `{member}`"
                ));
                diagnostic.set_optional_fix(should_fix.then(|| {
                    Fix::unsafe_edits(
                        overload_deletion(first_overload),
                        rest.iter().chain([&implementation]).map(overload_deletion),
                    )
                    .isolate(isolate)
                }));
            }
            ([], Some(implementation)) => {
                diagnostic.help(format_args!("Remove the override of `{member}`"));
                diagnostic.set_optional_fix(should_fix.then(|| {
                    Fix::unsafe_edit(overload_deletion(&implementation)).isolate(isolate)
                }));
            }
            ([], None) => {
                // Should be impossible to get here: how would we even infer a function as a function
                // if it has 0 overloads and no implementation?
                unreachable!(
                    "A function should always have an implementation and/or >=1 overloads"
                );
            }
        }
    } else if let Type::PropertyInstance(property) = subclass_type
        && property.setter(db).is_some()
    {
        diagnostic.help(format_args!("Remove the getter and setter for `{member}`"));
    } else {
        diagnostic.help(format_args!("Remove the override of `{member}`"));
    }
}

pub(super) fn report_overridden_final_variable<'db>(
    context: &InferContext<'db, '_>,
    member: &str,
    subclass_definition: Definition<'db>,
    superclass: ClassType<'db>,
    subclass: ClassType<'db>,
    superclass_definition: Option<Definition<'db>>,
) {
    let db = context.db();

    let Some(builder) = context.report_lint(
        &OVERRIDE_OF_FINAL_VARIABLE,
        subclass_definition.focus_range(db, context.module()),
    ) else {
        return;
    };

    let superclass_name = if superclass.name(db) == subclass.name(db) {
        superclass.qualified_name(db).to_string()
    } else {
        superclass.name(db).to_string()
    };

    let mut diagnostic =
        builder.into_diagnostic(format_args!("Cannot override `{superclass_name}.{member}`"));
    diagnostic.set_primary_annotation_message(format_args!(
        "Overrides a final variable from superclass `{superclass_name}`"
    ));
    diagnostic.set_concise_message(format_args!(
        "Cannot override final variable `{member}` from superclass `{superclass_name}`"
    ));

    if let Some(superclass_def) = superclass_definition {
        let mut sub = SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!(
                "`{superclass_name}.{member}` is declared as `Final`, forbidding overrides"
            ),
        );
        sub.annotate(
            Annotation::secondary(Span::from(superclass_def.focus_range(
                db,
                &parsed_module(db, superclass_def.python_file(db)).load(db),
            )))
            .message(format_args!("`{superclass_name}.{member}` defined here")),
        );
        diagnostic.sub(sub);
    } else {
        diagnostic.info(format_args!(
            "`{superclass_name}.{member}` is declared as `Final`, forbidding overrides"
        ));
    }
}

pub(super) fn report_unsupported_comparison<'db>(
    context: &InferContext<'db, '_>,
    error: &UnsupportedComparisonError<'db>,
    range: TextRange,
    left: &ast::Expr,
    right: &ast::Expr,
    left_ty: Type<'db>,
    right_ty: Type<'db>,
) {
    let db = context.db();
    let Some(diagnostic_builder) = context.report_lint(&UNSUPPORTED_OPERATOR, range) else {
        return;
    };

    let env = &context.program_environment();
    let display_settings = DisplaySettings::from_possibly_ambiguous_types(
        db,
        env,
        [error.left_ty, error.right_ty, left_ty, right_ty],
    );

    let mut diagnostic =
        diagnostic_builder.into_diagnostic(format_args!("Unsupported `{}` operation", error.op));

    if left_ty.is_equivalent_to(db, env, right_ty) {
        diagnostic.set_primary_annotation_message(format_args!(
            "Both operands have type `{}`",
            left_ty.display_with(db, env, display_settings.clone())
        ));
        diagnostic.annotate(context.secondary(left));
        diagnostic.annotate(context.secondary(right));
        diagnostic.set_concise_message(format_args!(
            "Operator `{}` is not supported between two objects of type `{}`",
            error.op,
            left_ty.display_with(db, env, display_settings.clone())
        ));
    } else {
        for (ty, expr) in [(left_ty, left), (right_ty, right)] {
            diagnostic.annotate(context.secondary(expr).message(format_args!(
                "Has type `{}`",
                ty.display_with(db, env, display_settings.clone())
            )));
        }
        diagnostic.set_concise_message(format_args!(
            "Operator `{}` is not supported between objects of type `{}` and `{}`",
            error.op,
            left_ty.display_with(db, env, display_settings.clone()),
            right_ty.display_with(db, env, display_settings.clone())
        ));
    }

    // For non-atomic types like unions and tuples, we now provide context
    // on the underlying elements that caused the error.
    // If we're emitting a diagnostic for something like `(1, "foo") < (2, 3)`:
    //
    // - `left_ty` is `tuple[Literal[1], Literal["foo"]]`
    // - `right_ty` is `tuple[Literal[2], Literal[3]]
    // - `error.left_ty` is `Literal["foo"]`
    // - `error.right_ty` is `Literal[3]`
    if (error.left_ty, error.right_ty) != (left_ty, right_ty) {
        if let Some(TupleSpec::Fixed(lhs_spec)) = left_ty.tuple_instance_spec(db, env).as_deref()
            && let Some(TupleSpec::Fixed(rhs_spec)) =
                right_ty.tuple_instance_spec(db, env).as_deref()
            && lhs_spec.len() == rhs_spec.len()
            && let Some(position) = lhs_spec
                .all_elements()
                .iter()
                .zip(rhs_spec.all_elements())
                .position(|tup| tup == (&error.left_ty, &error.right_ty))
        {
            if error.left_ty.is_equivalent_to(db, env, error.right_ty) {
                diagnostic.info(format_args!(
                    "Operation fails because operator `{}` is not supported between \
                    the tuple elements at index {} (both of type `{}`)",
                    error.op,
                    position + 1,
                    error.left_ty.display_with(db, env, display_settings),
                ));
            } else {
                diagnostic.info(format_args!(
                    "Operation fails because operator `{}` is not supported between \
                    the tuple elements at index {} (of type `{}` and `{}`)",
                    error.op,
                    position + 1,
                    error
                        .left_ty
                        .display_with(db, env, display_settings.clone()),
                    error.right_ty.display_with(db, env, display_settings),
                ));
            }
        } else {
            if error.left_ty.is_equivalent_to(db, env, error.right_ty) {
                diagnostic.info(format_args!(
                    "Operation fails because operator `{}` is not supported \
                    between two objects of type `{}`",
                    error.op,
                    error.left_ty.display_with(db, env, display_settings),
                ));
            } else {
                diagnostic.info(format_args!(
                    "Operation fails because operator `{}` is not supported \
                    between objects of type `{}` and `{}`",
                    error.op,
                    error
                        .left_ty
                        .display_with(db, env, display_settings.clone()),
                    error.right_ty.display_with(db, env, display_settings)
                ));
            }
        }
    }
}

pub(super) fn report_unsupported_augmented_assignment<'db>(
    context: &InferContext<'db, '_>,
    stmt: &ast::StmtAugAssign,
    left_ty: Type<'db>,
    right_ty: Type<'db>,
) {
    report_unsupported_binary_operation_impl(
        context,
        stmt.range(),
        &stmt.target,
        &stmt.value,
        left_ty,
        right_ty,
        OperatorDisplay {
            operator: stmt.op,
            is_augmented_assignment: true,
        },
    );
}

pub(super) fn report_unsupported_binary_operation<'db>(
    context: &InferContext<'db, '_>,
    binary_expression: &ast::ExprBinOp,
    left_ty: Type<'db>,
    right_ty: Type<'db>,
    operator: ast::Operator,
) {
    report_unsupported_binary_operation_impl(
        context,
        binary_expression.range(),
        &binary_expression.left,
        &binary_expression.right,
        left_ty,
        right_ty,
        OperatorDisplay {
            operator,
            is_augmented_assignment: false,
        },
    );
}

#[derive(Debug, Copy, Clone)]
struct OperatorDisplay {
    operator: ast::Operator,
    is_augmented_assignment: bool,
}

impl std::fmt::Display for OperatorDisplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_augmented_assignment {
            write!(f, "{}=", self.operator)
        } else {
            write!(f, "{}", self.operator)
        }
    }
}

fn report_unsupported_binary_operation_impl<'a>(
    context: &'a InferContext<'a, 'a>,
    range: TextRange,
    left: &ast::Expr,
    right: &ast::Expr,
    left_ty: Type<'a>,
    right_ty: Type<'a>,
    operator: OperatorDisplay,
) -> Option<LintDiagnosticGuard<'a, 'a>> {
    let db = context.db();
    let diagnostic_builder = context.report_lint(&UNSUPPORTED_OPERATOR, range)?;
    let env = &context.program_environment();
    let display_settings =
        DisplaySettings::from_possibly_ambiguous_types(db, env, [left_ty, right_ty]);

    let mut diagnostic =
        diagnostic_builder.into_diagnostic(format_args!("Unsupported `{operator}` operation"));

    if left_ty.is_equivalent_to(db, env, right_ty) {
        diagnostic.set_primary_annotation_message(format_args!(
            "Both operands have type `{}`",
            left_ty.display_with(db, env, display_settings.clone())
        ));
        diagnostic.annotate(context.secondary(left));
        diagnostic.annotate(context.secondary(right));
        diagnostic.set_concise_message(format_args!(
            "Operator `{operator}` is not supported between two objects of type `{}`",
            left_ty.display_with(db, env, display_settings.clone())
        ));
    } else {
        for (ty, expr) in [(left_ty, left), (right_ty, right)] {
            diagnostic.annotate(context.secondary(expr).message(format_args!(
                "Has type `{}`",
                ty.display_with(db, env, display_settings.clone())
            )));
        }
        diagnostic.set_concise_message(format_args!(
            "Operator `{operator}` is not supported between objects of type `{}` and `{}`",
            left_ty.display_with(db, env, display_settings.clone()),
            right_ty.display_with(db, env, display_settings.clone())
        ));
    }

    Some(diagnostic)
}

pub(super) fn report_bad_frozen_dataclass_inheritance<'db>(
    context: &InferContext<'db, '_>,
    class: StaticClassLiteral<'db>,
    class_node: &ast::StmtClassDef,
    base_class: StaticClassLiteral<'db>,
    base_class_node: &ast::Expr,
    base_is_frozen: bool,
) {
    let db = context.db();
    let Some(builder) =
        context.report_lint(&INVALID_FROZEN_DATACLASS_SUBCLASS, class.header_range(db))
    else {
        return;
    };

    let mut diagnostic = if base_is_frozen {
        let mut diagnostic =
            builder.into_diagnostic("Non-frozen dataclass cannot inherit from frozen dataclass");
        diagnostic.set_concise_message(format_args!(
            "Non-frozen dataclass `{}` cannot inherit from frozen dataclass `{}`",
            class.name(db),
            base_class.name(db)
        ));
        diagnostic.set_primary_annotation_message(format_args!(
            "Subclass `{}` is not frozen but base class `{}` is",
            class.name(db),
            base_class.name(db)
        ));
        diagnostic
    } else {
        let mut diagnostic =
            builder.into_diagnostic("Frozen dataclass cannot inherit from non-frozen dataclass");
        diagnostic.set_concise_message(format_args!(
            "Frozen dataclass `{}` cannot inherit from non-frozen dataclass `{}`",
            class.name(db),
            base_class.name(db)
        ));
        diagnostic.set_primary_annotation_message(format_args!(
            "Subclass `{}` is frozen but base class `{}` is not",
            class.name(db),
            base_class.name(db)
        ));
        diagnostic
    };

    diagnostic.annotate(context.secondary(base_class_node));

    if let Some(position) = class.find_dataclass_decorator_position(db) {
        diagnostic.annotate(
            context
                .secondary(&class_node.decorator_list[position])
                .message(format_args!("`{}` dataclass parameters", class.name(db))),
        );
    }
    diagnostic.info("This causes the class creation to fail");

    if let Some(decorator_position) = base_class.find_dataclass_decorator_position(db) {
        let mut sub = SubDiagnostic::new(
            SubDiagnosticSeverity::Info,
            format_args!("Base class definition"),
        );
        sub.annotate(
            Annotation::primary(base_class.header_span(db))
                .message(format_args!("`{}` definition", base_class.name(db))),
        );

        let base_class_file = base_class.file(db);
        let module = parsed_module(db, base_class.python_file(db)).load(db);

        let decorator_range = base_class
            .body_scope(db)
            .node(db)
            .expect_class()
            .node(&module)
            .decorator_list[decorator_position]
            .range();

        sub.annotate(
            Annotation::secondary(Span::from(base_class_file).with_range(decorator_range)).message(
                format_args!("`{}` dataclass parameters", base_class.name(db)),
            ),
        );

        diagnostic.sub(sub);
    }
}

pub(super) fn report_invalid_total_ordering(
    context: &InferContext<'_, '_>,
    class: ClassLiteral<'_>,
    decorator: &ast::Decorator,
) {
    let db = context.db();

    let Some(builder) = context.report_lint(&INVALID_TOTAL_ORDERING, decorator) else {
        return;
    };

    let mut diagnostic = builder.into_diagnostic(
        "Class decorated with `@total_ordering` must define at least one ordering method",
    );
    diagnostic.set_primary_annotation_message(format_args!(
        "`{}` does not define `__lt__`, `__le__`, `__gt__`, or `__ge__`",
        class.name(db)
    ));
    diagnostic.annotate(context.secondary(class.header_range(db)));
    diagnostic.info("The decorator will raise `ValueError` at runtime");
}

/// Reports an invalid `total_ordering(cls)` function call where the class
/// does not define any ordering method.
pub(super) fn report_invalid_total_ordering_call(
    context: &InferContext<'_, '_>,
    class: ClassLiteral<'_>,
    call_expression: &ast::ExprCall,
) {
    let db = context.db();

    let Some(builder) = context.report_lint(&INVALID_TOTAL_ORDERING, call_expression) else {
        return;
    };

    let mut diagnostic = builder.into_diagnostic(
        "`@functools.total_ordering` requires at least one ordering method \
        (`__lt__`, `__le__`, `__gt__`, or `__ge__`) \
        to be defined",
    );
    diagnostic.set_primary_annotation_message(format_args!(
        "`{}` does not define `__lt__`, `__le__`, `__gt__`, or `__ge__`",
        class.name(db)
    ));
    diagnostic.info("The function will raise `ValueError` at runtime");
}

/// This function receives an unresolved `from foo import bar` import,
/// where `foo` can be resolved to a module but that module does not
/// have a `bar` member or submodule.
///
/// If the `foo` module originates from the standard library and `foo.bar`
/// *does* exist as a submodule in the standard library on *other* Python
/// versions, we add a hint to the diagnostic that the user may have
/// misconfigured their Python version.
///
/// The function returns `true` if a hint was added, `false` otherwise.
pub(super) fn hint_if_stdlib_submodule_exists_on_other_versions(
    db: &dyn Db,
    file: File,
    env: &ProgramEnvironment<'_>,
    diagnostic: &mut Diagnostic,
    full_submodule_name: &ModuleName,
    parent_module: Module,
) -> bool {
    let Some(search_path) = parent_module.search_path(db) else {
        return false;
    };

    if !search_path.is_standard_library() {
        return false;
    }

    let program = env.program(db);
    let typeshed_versions = program.search_paths(db).typeshed_versions();

    let Some(version_range) = typeshed_versions.exact(full_submodule_name) else {
        return false;
    };

    let python_version = parent_module.python_version(db);
    if version_range.contains(python_version) {
        return false;
    }

    diagnostic.info(format_args!(
        "The stdlib module `{module_name}` only has a `{name}` \
            submodule on Python {version_range}",
        module_name = parent_module.name(db),
        name = full_submodule_name.last_component(),
        version_range = version_range.diagnostic_display(),
    ));

    add_inferred_python_version_hint_to_diagnostic(db, file, diagnostic, "resolving modules");

    true
}

/// This function receives an unresolved `foo.bar` attribute access,
/// where `foo` can be resolved to have a type but that type does not
/// have a `bar` attribute.
///
/// If the type of `foo` has a definition that originates in the
/// standard library and `foo.bar` *does* exist as an attribute on *other*
/// Python versions, we add a hint to the diagnostic that the user may have
/// misconfigured their Python version.
pub(super) fn hint_if_stdlib_attribute_exists_on_other_versions(
    db: &dyn Db,
    source_file: ProgramFile<'_>,
    mut diagnostic: LintDiagnosticGuard,
    value_type: Type,
    attr: &str,
    action: &str,
) {
    // Currently we limit this analysis to attributes of stdlib modules,
    // as this covers the most important cases while not being too noisy
    // about basic typos or special types like `super(C, self)`
    let Type::ModuleLiteral(module_ty) = value_type else {
        return;
    };
    let module = module_ty.module(db);
    let Some(module_file) = module.file(db) else {
        return;
    };
    let Some(search_path) = module.search_path(db) else {
        return;
    };
    if !search_path.is_standard_library() {
        return;
    }

    // We populate place_table entries for stdlib items across all known versions and platforms,
    // so if this lookup succeeds then we know that this lookup *could* succeed with possible
    // configuration changes.
    let program_file = ProgramFile::new(db, module_file, source_file.program(db));
    let symbol_table = place_table(db, global_scope(db, program_file));
    let Some(symbol) = symbol_table.symbol_by_name(attr) else {
        return;
    };

    if !symbol.is_bound() {
        return;
    }

    diagnostic.info("The member may be available on other Python versions or platforms");

    // For now, we just mention the current version they're on, and hope that's enough of a nudge.
    // TODO: determine what version they need to be on
    // TODO: also mention the platform we're assuming
    // TODO: determine what platform they need to be on
    add_inferred_python_version_hint_to_diagnostic(
        db,
        source_file.file(db),
        &mut diagnostic,
        action,
    );
}

pub(super) fn report_invalid_concatenate_last_arg<'db>(
    context: &InferContext<'db, '_>,
    last_arg: &ast::Expr,
    last_arg_type: Type<'db>,
) {
    let db = context.db();
    if let Some(builder) = context.report_lint(&INVALID_TYPE_ARGUMENTS, last_arg) {
        let env = &context.program_environment();
        let mut diag = builder.into_diagnostic(
            "The last argument to `typing.Concatenate` must be either `...` or a `ParamSpec` \
                type variable",
        );
        diag.set_primary_annotation_message(format_args!(
            "Got `{}`",
            last_arg_type.display(db, env)
        ));
    }
}

/// basedpython: whether [`REFUTABLE_UNPACKING`] has anything to say about unpacking a value
/// of type `value_ty`, which iterates as `value_tuple`.
pub(super) fn refutable_unpacking_applies<'db>(
    db: &'db dyn Db,
    value_ty: Type<'db>,
    value_tuple: &TupleSpec<'db>,
) -> bool {
    // a value with no type at all is exempt from every check, not just this one
    if value_ty.is_dynamic() {
        return false;
    }

    // an element type of `Unknown` means nobody said what is in here — an unannotated
    // `*args`, a bare `tuple`, a `NamedTuple` whose fields could not be read, `Never`. a
    // length is not worth complaining about when the contents were never stated either.
    // `Any` is a different matter: it is what someone writes to say the contents are
    // anything, and `list[Any]` states the length just as precisely as `list[int]` does
    //
    // the divergence marker is the same case at its strongest. a tuple grown out of its own
    // value — `self.t = (a,)` where `a` came from unpacking `self.t` — is widened to
    // `tuple[Divergent, ...]` by cycle recovery, because the iteration had no fixed point to
    // reach. that variable length is the recovery's own artefact, not something the program
    // says, so a `may not have exactly one element` here would be complaining about our
    // having given up rather than about the code
    if value_tuple
        .variable_element_type(db)
        .is_some_and(|element| element.is_unknown() || element.is_divergent())
    {
        return false;
    }

    // the anonymous type parameter an unannotated parameter opens is bounded by what the body
    // asks of it — including this very unpacking. reporting it would be complaining about a
    // requirement read off the line doing the complaining
    if value_ty.is_inferred_parameter_hole(db) {
        return false;
    }

    // a string or bytes literal has exactly one length, but above a threshold ty stops writing
    // it into the tuple spec, for performance. so the spec being variable-length does not mean
    // the length is unknown
    !matches!(value_ty, Type::LiteralValue(literal)
    if matches!(
        literal.kind(),
        LiteralValueTypeKind::String(_) | LiteralValueTypeKind::Bytes(_)
    ))
}

/// basedpython: describes how many elements an unpacking needs, for a
/// [`REFUTABLE_UNPACKING`] message.
///
/// `maximum` is `None` when something absorbs whatever is left over — a starred assignment
/// target, or an `*args` parameter at a call site.
pub(super) fn display_required_elements(required: usize, maximum: Option<usize>) -> String {
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    match maximum {
        None => format!("at least {required} element{}", plural(required)),
        Some(maximum) if maximum == required => {
            format!("exactly {required} element{}", plural(required))
        }
        Some(maximum) if required == 0 => format!("at most {maximum} element{}", plural(maximum)),
        Some(maximum) => format!("between {required} and {maximum} elements"),
    }
}

pub(super) fn report_subclass_of_class_with_non_callable_init_subclass<'db>(
    context: &InferContext<'db, '_>,
    call_error: CallError<'db>,
    class: StaticClassLiteral<'db>,
    class_node: &ast::StmtClassDef,
) {
    let db = context.db();
    let CallError(err_kind, bindings) = call_error;

    match err_kind {
        CallErrorKind::NotCallable | CallErrorKind::PossiblyNotCallable => {
            let Some(builder) =
                context.report_lint(&NON_CALLABLE_INIT_SUBCLASS, class.header_range(db))
            else {
                return;
            };
            let class_name = class.name(db);
            let mut diagnostic =
                builder.into_diagnostic(format_args!("Invalid definition of class `{class_name}`"));
            let env = &context.program_environment();
            let class_and_def = class
                .iter_mro(db, None)
                .filter_map(|base| base.into_class()?.static_class_literal(db))
                .find_map(|class| {
                    let scope = class.body_scope(db);
                    let place_table = place_table(db, scope);
                    let symbol = place_table.symbol_id("__init_subclass__")?;
                    let use_def = use_def_map(db, scope);
                    let bindings = use_def.end_of_scope_bindings(ScopedPlaceId::Symbol(symbol));
                    let place_with_def = place_from_bindings(db, env, bindings);
                    if place_with_def.place.is_undefined() {
                        return None;
                    }
                    Some((class, place_with_def.first_definition?))
                });

            if let Some((superclass, definition)) = class_and_def {
                let superclass_name = superclass.name(db);
                diagnostic.set_primary_annotation_message(format_args!(
                    "Superclass `{superclass_name}` cannot be subclassed",
                ));
                let definition_module = parsed_module(db, definition.python_file(db));
                let mut annotation = Annotation::secondary(Span::from(
                    definition.focus_range(db, &definition_module.load(db)),
                ));
                if err_kind == CallErrorKind::NotCallable {
                    diagnostic.set_concise_message(format_args!(
                        "Class `{superclass_name}` cannot be subclassed due \
                        to a non-callable `__init_subclass__` definition"
                    ));
                    annotation = annotation.message(format_args!(
                        "`{superclass_name}.__init_subclass__` has type `{}`, \
                        which is not callable",
                        bindings.callable_type().display(db, env)
                    ));
                } else {
                    diagnostic.set_concise_message(format_args!(
                        "Class `{superclass_name}` cannot be subclassed due \
                        to an `__init_subclass__` definition that may not be callable"
                    ));
                    annotation = annotation.message(format_args!(
                        "`{superclass_name}.__init_subclass__` has type `{}`, \
                        which may not be callable",
                        bindings.callable_type().display(db, env)
                    ));
                }
                diagnostic.annotate(annotation);
            } else if err_kind == CallErrorKind::NotCallable {
                diagnostic.set_primary_annotation_message(
                    "`class` statement will fail because `__init_subclass__` \
                    on a superclass is not callable",
                );
                diagnostic.set_concise_message(format_args!(
                    "Creation of class `{class_name}` will fail due to a non-callable \
                    `__init_subclass__` definition on a superclass",
                ));
            } else {
                diagnostic.set_primary_annotation_message(
                    "`class` statement may fail because `__init_subclass__` \
                    on a superclass may not be callable",
                );
                diagnostic.set_concise_message(format_args!(
                    "Creation of class `{class_name}` may fail due to an \
                    `__init_subclass__` definition on a superclass that may \
                    not be callable",
                ));
            }
            diagnostic.info(
                "`__init_subclass__` on a superclass is implicitly called \
                during creation of a class object",
            );
            diagnostic.info(
                "See https://docs.python.org/3/reference/datamodel.html\
                #customizing-class-creation",
            );
        }
        CallErrorKind::BindingError => {
            bindings.report_diagnostics(context, class_node.into());
        }
    }
}
