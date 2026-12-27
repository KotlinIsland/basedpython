#![warn(
    clippy::disallowed_methods,
    reason = "Prefer System trait methods over std methods in ty crates"
)]
use crate::fstring_fields::{FStringFields, LiteralValue};
use crate::lint::{LintRegistry, LintRegistryBuilder};
use crate::suppression::{
    BLANKET_IGNORE_COMMENT, INVALID_IGNORE_COMMENT, RENAMED_RULE_IN_IGNORE_COMMENT,
    UNKNOWN_RULE_IN_IGNORE_COMMENT, UNUSED_TYPE_IGNORE_COMMENT,
};
use crate::types::check_types_with;
use crate::types::template::{Written, WrittenType};
pub use db::{Db, TypeFunctionInterpreter};
pub(crate) use diagnostic::add_inferred_python_version_hint_to_diagnostic;
pub use diagnostic::{did_you_mean, inferred_python_version_source_annotation};
pub use fixes::{FixAllResult, FixProgress, fix_all_diagnostics, suppress_all_diagnostics};
pub use place::definitions::DefinitionResolution;
pub use place::{
    basedpython_module_symbol, basedpython_typing_added_in, basedpython_warnings_added_in,
    basedpython_warnings_symbol, basedpython_weakref_symbol,
};
pub use preset::TypeCheckingPreset;
use ruff_db::PythonFile;
use ruff_db::diagnostic::{Annotation, Diagnostic, DiagnosticId, LintName, Severity, Span};
use ruff_db::files::File;
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::source::{SourceTextError, source_text};
use ruff_python_ast::PythonVersion;
use ruff_python_codegen::Stylist;
use ruff_python_parser::{UnsupportedSyntaxError, UnsupportedSyntaxErrorKind};
use ruff_text_size::TextRange;
use rustc_hash::FxHasher;
pub use semantic_model::{
    Completion, DjangoLookupArgument, ExpectedStringLiteralCompletion, ExtensionOperatorRewrite,
    HasDefinition, HasType, ImplicitReceiverReference, LoweringModel, MemberDefinition,
    MethodReceiver, NameKind, PreludeDunderReceiver, PythonParameterList, ReferencePaths,
    SemanticModel, SubscriptTypeArguments, basedpython_augmented_assignment_type,
    basedpython_class_type, star_imported_names,
};
use std::hash::BuildHasherDefault;
pub use suppression::UNUSED_IGNORE_COMMENT;
pub(crate) use suppression::{SuppressFix, is_unused_ignore_comment_lint, suppress_all};
pub use suppression::{
    suppress_in_file, suppress_single, suppression_code_at, suppression_code_written_at,
};
use ty_module_resolver::ModuleGlobSet;
pub use ty_python_core::Program;
use ty_python_core::ProgramFile;
use ty_python_core::definition::docstring_from_body;
use ty_python_core::platform::PythonPlatform;
use ty_python_core::scope::ScopeId;
use ty_python_core::{
    BindingWithConstraints, DeclarationsIterator, FileScopeId, receiver_attribute_places,
    semantic_index,
};
pub use ty_site_packages::{
    NoInterpreter, PythonEnvironment, PythonVersionFileSource, PythonVersionSource,
    PythonVersionWithSource, SitePackagesDiscoveryError, SitePackagesPaths, SysPrefixPathOrigin,
    UserPackages, VirtualEnvironmentCandidates,
};
pub use types::conformance::declares_conformances;
pub use types::conformance::{ConformanceRegistration, WitnessDispatch, WitnessKind};
pub use types::conversions::{
    ConversionImport, ConversionInfo, ConversionRuntime, DISCARD_ADAPTER, OPTIONAL_WRAPPER,
};
pub use types::dedicated::playwright::PlaywrightObject;
pub use types::deferred_imports::DeferrableImport;
pub use types::extensions::{
    ExtensionAttributeInfo, ExtensionMemberKind, decides_receiver_binding, declares_extensions,
    extension_backing_function, extension_backing_functions, extension_member_kind,
};
pub use types::ide_support::{
    CompiledPattern, ConstantValue, DJANGO_FIELD_SPELLED_MEMBERS, ImplementationsFinder,
    ImportAliasResolution, OverridableMember, ResolvedDefinition, TypeHierarchyClass, class_bases,
    class_definition_mro, compiled_pattern, constant_value, definitions_for_attribute,
    definitions_for_bin_op, definitions_for_case_name, definitions_for_django_constructor_attname,
    definitions_for_django_field_spelled_member, definitions_for_django_lookup_root,
    definitions_for_django_synthesized_member, definitions_for_imported_symbol,
    definitions_for_name, definitions_for_unary_op, instance_member_names, is_playwrights_member,
    is_within_classes, map_stub_definition, playwright_object, type_hierarchy_mro,
    type_hierarchy_prepare, type_hierarchy_subtypes, type_hierarchy_supertypes,
};
pub use types::implicit_names::implicit_names;
pub use types::reified_infer::{
    AlternativeTest, ArgVariance, CallSpecialization, DistributedCallee, DistributedRow,
    ErasedTargetReason, ErasedUnion, ForwardedTypeParams, ParametricIsPlan, ProtocolMemberCheck,
    TargetSpelling, python_bytes_literal, python_str_literal,
};
pub use types::runtime_spelling::{RuntimeSpelling, SpellingHelper};
pub use types::shadowed_modules::suppressed_reports;
pub use types::static_resource::{ResourceError, render_as, resolve_static_resource};
pub use types::template::{finite_string_set, is_symbolic_type_operation};
pub use types::type_fn::{
    TypeFunctionLowering, set_type_function_lowering, type_function_runs, type_functions_unanswered,
};
pub use types::unused_imports::UnreadImport;
pub use types::visibility::private_symbols;
pub use types::{
    AnonNamedTupleClass, AnonNamedTupleId, AutouseFixture, CollectedTest, CollectedTestClass,
    DisplaySettings, FixedLengthTuple, FixtureBinding, FixtureCompletion, FixtureExposure,
    FixtureNameSource, FixtureRenameConflict, FixtureStringCompletions, LiteralFixtureRequest,
    NearestPytestConfiguration, PYTEST_CONFIG_FILE_NAMES, ParameterRequest, ParameterSlot,
    ParametrizeMark, ParametrizedName, ProgramEnvironment, PytestCollectionError, PytestMarker,
    PytestTest, Specialization, TestCase, Tuple, TupleSpec, TypeQualifiers, VariableLengthTuple,
    VariableSegment, autouse_fixtures_of_tests, collected_pytest_tests, collected_unittest_tests,
    fixture_bindings_for_parameter, fixture_exposures_for_definition,
    fixture_parameter_completions, fixture_rename_conflict, fixture_rename_conflict_in_file,
    fixture_string_completions, indirect_fixture_requests, is_autouse_fixture,
    is_collected_by_pytest, is_pytest_mark_generator, literal_fixture_request_type,
    literal_fixture_requests, literal_fixture_string_at, nearest_pytest_configuration,
    parameter_request, parametrize_mark, pytest_collection_errors, pytest_global_plugin_files,
    pytest_markers, pytest_registered_plugin_files, pytest_run_may_collect, pytest_test_cases,
    pytest_tests_in_file, unread_fixture_request_conflict, unread_import_removals, unread_imports,
    unused_import_removals,
};

/// the environment variable that turns fluid specializations off
const DISABLE_FLUID_SPECIALIZATIONS: &str = "TY_DISABLE_FLUID_SPECIALIZATIONS";

/// every environment variable analysis reads, each of which can change what it infers. a result
/// of analysis kept beyond the process that made it is kept with their values
pub const ANALYSIS_ENVIRONMENT_VARIABLES: [&str; 3] = [
    ty_static::EnvVars::TY_CONSTRAINT_SET_ORDER,
    types::type_fn::NO_TYPE_FUNCTIONS,
    DISABLE_FLUID_SPECIALIZATIONS,
];

pub mod api_lockfile;
mod assumed;
pub use assumed::{names_bound_by_comprehensions_on, stop_offset};
mod db;
pub mod declaration;
pub mod dependencies;
pub mod dependency;
pub mod django_registry;
pub mod django_settings;
pub mod django_template;
mod dunder_all;
mod fixes;
pub mod fstring_fields;
pub mod importer;
mod lexical_name_path;
pub mod lint;
pub(crate) mod place;
pub(crate) mod place_load;
mod preset;
mod reachability;
pub mod reified;
mod semantic_model;
pub mod stub_mapping;
mod subscript;
mod suppression;
pub mod types;

mod diagnostic;

type FxOrderMap<K, V> = ordermap::map::OrderMap<K, V, BuildHasherDefault<FxHasher>>;
type FxOrderSet<V> = ordermap::set::OrderSet<V, BuildHasherDefault<FxHasher>>;
type FxIndexMap<K, V> = indexmap::IndexMap<K, V, BuildHasherDefault<FxHasher>>;
type FxIndexSet<V> = indexmap::IndexSet<V, BuildHasherDefault<FxHasher>>;

/// Returns the default registry with all known semantic lints.
pub fn default_lint_registry() -> &'static LintRegistry {
    static REGISTRY: std::sync::LazyLock<LintRegistry> = std::sync::LazyLock::new(|| {
        let mut registry = LintRegistryBuilder::default();
        register_lints(&mut registry);
        registry.build()
    });

    &REGISTRY
}

/// Register all known semantic lints.
pub fn register_lints(registry: &mut LintRegistryBuilder) {
    types::register_lints(registry);
    django_template::register_lints(registry);
    registry.register_lint(&UNUSED_IGNORE_COMMENT);
    registry.register_lint(&UNUSED_TYPE_IGNORE_COMMENT);
    registry.register_lint(&UNKNOWN_RULE_IN_IGNORE_COMMENT);
    registry.register_alias(
        LintName::of("ignore-comment-unknown-rule"),
        &UNKNOWN_RULE_IN_IGNORE_COMMENT,
    );
    registry.register_lint(&RENAMED_RULE_IN_IGNORE_COMMENT);
    registry.register_lint(&INVALID_IGNORE_COMMENT);
    registry.register_lint(&BLANKET_IGNORE_COMMENT);
}

/// The experimental features a project has opted in to, from `[tool.ty.experimental]`.
///
/// An experimental feature is off unless the project asks for it by name. It is
/// deliberately not part of [`AnalysisSettings`]: an analysis setting says how to
/// read code that is already understood, while this says whether a language
/// feature is on at all, and switching one on for some files and off for others
/// would make a module's meaning depend on which file asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, get_size2::GetSize)]
pub struct ExperimentalSettings {
    /// Whether `implements` declarations are enforced.
    ///
    /// The declaration parses and lowers either way — it has to, or emitted python
    /// would carry a name that does not exist at runtime — but nothing is checked
    /// against it until the project opts in, and a declaration written with the
    /// feature off says so rather than being quietly ignored.
    pub module_api: bool,

    /// Whether a `build:` block declares build stamps.
    ///
    /// Like [`module_api`](Self::module_api), the block parses and lowers either
    /// way — a program that reads `build.GIT_SHA` must keep working when the
    /// project turns the feature off — but a block written while it is off is
    /// reported, because a stamp nobody settles is a value that quietly stands
    /// for nothing.
    pub build_stamps: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent analysis toggle; a state machine would not model them"
)]
pub struct AnalysisSettings {
    /// Whether to infer return types for functions without return annotations.
    pub return_type_inference: ReturnTypeInference,

    /// Whether narrowing with generic classes uses the top materialization.
    pub strict_generic_narrowing: bool,

    /// basedpython: which places whose value can change behind a test's back a test or an
    /// assignment still narrows. See [`NarrowUnstable`].
    pub narrow_unstable: NarrowUnstable,

    /// Whether ty should use conservative equality and inequality semantics.
    pub strict_equality_semantics: bool,

    /// Whether errors can be suppressed with `type: ignore` comments.
    ///
    /// If set to false, ty won't:
    ///
    /// * allow suppressing errors with `type: ignore` comments
    /// * report unused `type: ignore` comments
    /// * report invalid `type: ignore` comments
    pub respect_type_ignore_comments: bool,

    pub allowed_unresolved_imports: ModuleGlobSet,

    pub replace_imports_with_any: ModuleGlobSet,

    /// The requirement groups this file may import from, by name, or `None` to
    /// derive it from whether the file is part of what the project ships.
    ///
    /// `project` names `[project].dependencies` and `*` names every group. See
    /// `available_groups` in [`crate::dependencies`].
    pub dependency_groups: Option<Box<[Box<str>]>>,

    /// The top-level modules the project ships, or `None` to derive them from
    /// the name the project gives itself.
    ///
    /// Only a project that ships several unrelated modules needs to say.
    pub shipped_modules: Option<Box<[Box<str>]>>,

    /// The dependencies this project hands to its own users, which a build writes
    /// into the `by.typed` its package ships.
    ///
    /// Nothing about checking *this* project reads it: it is a statement to the
    /// projects that depend on this one, and they read it from the marker.
    pub exported_dependencies: Option<Box<[Box<str>]>>,

    /// Whether `float` and `complex` annotations mean *only* themselves, rather than
    /// admitting the wider numeric types the typing spec's special case allows.
    ///
    /// The special case says an `int` is acceptable wherever a `float` is asked for, so
    /// `x: float` really declares `int | float`. That is what a `.by` file opts out of
    /// already; this makes the same model available to a `.py` one, per module.
    ///
    /// It is not only a checking question. The wider annotation is why a `.py`
    /// `list[float]` cannot be laid out as an unboxed buffer and a `.py` class cannot
    /// have `double` fields — an element or a field has to be able to hold either type.
    /// So this is the setting the native compiler reads to choose a representation.
    pub strict_float: bool,

    /// basedpython: whether a `let` / `var` declaration written inside a block binds
    /// its name for that block only.
    ///
    /// Python has no block scopes — a name bound anywhere in a function is a local of
    /// that whole function — and the python this lowers to keeps it that way, so this
    /// is a rule the checker enforces rather than something the emitted code does. A
    /// plain assignment is unaffected: only the binding keyword scopes a name to its
    /// block.
    pub block_scoped_declarations: bool,

    /// basedpython: whether the module's python is written for other python tools to read
    /// (`lowering.compatibility`).
    ///
    /// It decides what a `protocol` lowers onto: `typing.Protocol`, which every checker reads,
    /// or by default the runtime's own protocol base, which has no metaclass, so a protocol
    /// declared with the keyword is not an ABC, mixes with no `typing` protocol, and is no
    /// argument `runtime_checkable` takes. The transpiler reads the same setting, so the
    /// checker models the class the module makes.
    pub compatibility: bool,

    /// Whether the basedpython "fluid specializations" feature is disabled.
    ///
    /// When disabled, inferred generic specializations are not widened flow-sensitively by
    /// later uses of a binding; each binding keeps its creation-time specialization.
    pub disable_fluid_specializations: bool,

    /// Whether to infer sound (non-gradual) types wherever a precise type is available, rather
    /// than falling back to a gradual type because an annotation is missing.
    ///
    /// This deliberately breaks the gradual guarantee. With it enabled: an unannotated parameter
    /// with a default is declared with the default's promoted type (`def f(a=1)` declares `int`),
    /// an unannotated method inherits the signature of the base method it overrides, a bare
    /// `ClassVar` declares its inferred type instead of `Unknown | <inferred>`, and an empty
    /// collection literal has element type `Never` rather than `Unknown`.
    pub sound_types: bool,

    /// Whether only a type written as `Any` is gradual in a python file, as in a `.by` file.
    ///
    /// The typing spec gives several other forms a gradual reading: `Callable[..., R]`,
    /// `*args: Any, **kwargs: Any` as a whole, the length of `tuple[Any, ...]`, and a generic
    /// written without its arguments. With it enabled, the first is the top callable, the next two
    /// say only what they spell, and the last is the generic's top.
    pub explicit_gradual: bool,

    /// Whether a function with no annotations is given the signature its body determines.
    ///
    /// Each unannotated parameter opens an anonymous type parameter — a `some` hole — bounded by
    /// everything the function requires of it, and a missing return type is the union of what the
    /// body returns. When this is disabled, an unannotated parameter accepts anything and an
    /// unannotated function returns `Unknown`, as the gradual guarantee requires.
    pub infer_unannotated_signatures: bool,

    /// Whether a private attribute leaves an inferred type parameter bivariant.
    ///
    /// A private (single-underscore or name-mangled) member is invisible to external observers,
    /// so it cannot be used to distinguish two specializations of its class and therefore
    /// constrains variance not at all. When this is disabled, private attributes are instead
    /// treated as immutable-but-readable, which constrains the type parameter to covariance.
    pub bivariant_private_attributes: bool,

    /// Whether a type parameter that nothing in its generic mentions is inferred bivariant.
    ///
    /// No member of the class, and nothing else the generic is made of, can tell two
    /// specializations apart, so each is assignable to the other. When this is disabled, such a
    /// type parameter is inferred covariant, as the typing spec's inference algorithm reports it.
    pub bivariant_unused_type_parameters: bool,

    /// Whether a type variable that a call leaves unsolved is solved to `Never`.
    ///
    /// `Never` is the precise answer for a type variable that no argument mentions: no value ever
    /// reaches that position. When this is disabled, such a type variable falls back to the
    /// gradual `Unknown`. A PEP 696 default always takes priority over either.
    ///
    /// Only an occurrence that is an output is solved this way; an invariant or contravariant
    /// occurrence stays gradual, since `Never` there would say nothing can be written or passed.
    pub precise_unsolved_typevars: bool,

    /// Whether an operator dunder of a `.py` class is checked against what python hands it.
    ///
    /// Python calls `__add__` and the other operator dunders with whatever the other operand is,
    /// and dispatch reads an operand outside a parameter's domain as handed back with
    /// `NotImplemented`. With this enabled the body sees an operand outside the domain too, has
    /// to have tested the operand into the domain wherever it returns a value or raises, and a
    /// `NotImplemented` it returns for an operand inside the domain makes the operation move on
    /// with that operand. An operand that may share a subclass with the domain may reach the
    /// method. Only a plain `def` of the dunder is taken to hand an operand back.
    /// A `.by` dunder is lowered with the test whatever this says.
    pub checked_operator_operands: bool,

    /// Whether a float literal in a `.py` file is inferred as a literal type of its own, as it is
    /// in a `.by` file.
    ///
    /// `1.5` is then the literal type `1.5` rather than `float`, and arithmetic over literals folds
    /// to the float python computes, so `1 / 2` is `0.5`. Promotion widens such a literal as far
    /// as `float` widens in the module doing the widening. A `.py` annotation still cannot spell
    /// a float literal type, since `Literal[1.5]` is not a literal type python's typing accepts. A
    /// `.by` file infers float literals whatever this says.
    pub float_literal_types: bool,

    /// Whether an operation on literal operands that raises at runtime is inferred as `Never`.
    ///
    /// `Never` is the precise answer for an operation that never produces a value: `1 / 0` raises
    /// `ZeroDivisionError` and `1 << -1` raises `ValueError`. When this is disabled, such an
    /// operation falls back to the type it would produce were it to return, such as `float` for
    /// `1 / 0`. Only operands with literal types count. A `.by` file infers
    /// `Never` whatever this says.
    pub precise_raising_literal_operations: bool,

    /// Whether the name a functional typing definition in a class body passes its factory is
    /// expected to be qualified by the classes it stands in, the name pickle finds a class
    /// attribute by: `"A.N"` for `N = NewType(...)` in `class A`, rather than `"N"`.
    ///
    /// It decides what the `mismatched-*-name` rules expect of `NewType`, `TypeVar`,
    /// `ParamSpec`, `TypeVarTuple`, `TypeAliasType`, functional `TypedDict`, functional `Enum` and
    /// `sentinel`. A `.by` file expects the qualified name whatever this says, as that is the
    /// name its lowering writes.
    pub qualified_class_attribute_names: bool,

    /// Whether a type variable that only appears in a function's returned callable stays bound to
    /// the function.
    ///
    /// When this is disabled, `def f[T]() -> Callable[[T], T]` is read as returning a generic
    /// callable `[T](T) -> T`: the type variable is moved off the function and onto the callable it
    /// returns, so every call of the result solves it afresh. That reading is unsound whenever the
    /// function's body ties the returned callable to one solution, such as through state it
    /// closes over.
    pub lexical_return_callable_typevars: bool,

    /// Whether [`Self::lexical_return_callable_typevars`] also applies to the standard library's
    /// stubs.
    ///
    /// typeshed is written for the other reading — `unittest.skip(reason)` returns a
    /// `Callable[[F], F]` it relies on being generic — so it keeps that reading unless this is
    /// enabled as well. On its own it has no effect.
    pub lexical_return_callable_typevars_in_typeshed: bool,

    /// Whether the exceptions raised in a python file are tracked, as they are in a basedpython one.
    ///
    /// Python has no `raises` clause, so a python function's set is what its body raises. That
    /// set is what a basedpython caller sees, and what decides whether a `with` statement in the
    /// file can swallow what its body raises.
    pub python_exception_tracking: bool,

    /// Whether a context manager's exit method swallows an exception wherever its return type may
    /// be truthy, as it does at runtime.
    ///
    /// When this is disabled, the typing specification's rule applies: only an exit method
    /// returning exactly `bool` or `Literal[True]` can swallow, so one returning `bool | None` is
    /// taken to swallow nothing. The setting is that of the code declaring the exit method, not
    /// the code using the manager.
    pub truthy_exit_suppression: bool,

    /// Classes whose values do not count as a distinct member of an overlapping condition.
    ///
    /// Entries are qualified class names (`decimal.Decimal`); a class in `builtins` may also be
    /// spelled bare (`int`), and `None` stands for the type of `None`.
    pub overlapping_condition_exempt_types: Box<[Box<str>]>,

    /// Whether an instance with no `__bool__` and no `__len__` counts as always truthy when
    /// looking for an overlapping condition.
    ///
    /// Such an instance is only *ambiguously* truthy — a subclass may define `__bool__` — so by
    /// default it is a falsy member of `if not x` just as `None` is. Enabling this assumes the
    /// class means what it looks like it means, which drops the reports for the very common
    /// `if not x` over an optional instance.
    pub overlapping_condition_assume_truthy_instances: bool,

    /// Classes never reported as rendering through `object.__repr__`.
    ///
    /// Entries are qualified class names (`decimal.Decimal`); a class in `builtins` may also be
    /// spelled bare (`int`). A class deriving from one of these is exempt too.
    pub implicit_object_repr_exempt_types: Box<[Box<str>]>,

    /// Classes whose stub is taken at its word when looking for a value rendered through
    /// `object.__repr__`.
    ///
    /// A stub normally settles nothing, because it omits `__str__` and `__repr__` whether or not
    /// the runtime class has them. For a class listed here the omission counts as real, the same
    /// way it would for a class written in source.
    pub implicit_object_repr_report_types: Box<[Box<str>]>,

    /// Declarations whose result a caller may throw away, as `@ignorable_return_value` marks
    /// them: dotted names of functions, methods, classes (their constructor and methods) and
    /// modules or packages (everything declared in them).
    pub ignorable_return_value: Box<[Box<str>]>,

    /// Declarations whose result a caller must use, as `@must_use_return_value` marks them,
    /// named as for [`Self::ignorable_return_value`].
    pub must_use_return_value: Box<[Box<str>]>,
}

/// the stdlib classes whose default rendering says nothing about the value, and
/// which therefore default to being reported
///
/// membership is decided by one question asked of a real interpreter — does
/// `repr(v)` contain `hex(id(v))` — not by whether the stub declares a
/// `__repr__`. the two come apart in both directions: `generator` defines one
/// and it is still an address, while `threading.Thread` and `itertools.count`
/// declare nothing and print perfectly well. a class that ends up here is still
/// only reported when nothing in its hierarchy supplies a rendering, so a
/// subclass that writes a `__repr__` is quiet
///
/// only the stdlib is listed. an extension class from somewhere else cannot be
/// judged from its stub, and is left alone rather than guessed at
const OPAQUE_REPR_CLASSES: &[&str] = &[
    // `<function f at 0x…>`
    "types.FunctionType",
    // the one entry the address question does not settle: `<class 'C'>` carries
    // no address, but it identifies the class rather than a value, and printing
    // a class where an instance was meant is the same mistake
    "builtins.type",
    // the lazy sequences, which are printed instead of consumed
    "types.GeneratorType",
    "types.AsyncGeneratorType",
    "types.CoroutineType",
    "builtins.map",
    "builtins.filter",
    "builtins.zip",
    "builtins.enumerate",
    "builtins.reversed",
    "itertools.chain",
    "itertools.islice",
    "itertools.cycle",
    "itertools.accumulate",
    "itertools.groupby",
    "itertools.product",
    "itertools.permutations",
    // `_thread` renames its lock across versions, so both spellings are listed
    "_thread.LockType",
    "_thread.lock",
    "_thread.RLock",
    "threading.Event",
    "threading.Semaphore",
    "contextlib.ExitStack",
    "contextlib.AsyncExitStack",
    "builtins.memoryview",
    "builtins.property",
    "builtins.staticmethod",
    "builtins.classmethod",
];

impl AnalysisSettings {
    /// the settings a project starts from under `preset`, before its own `analysis` table
    pub fn from_preset(preset: TypeCheckingPreset) -> Self {
        let basedpython = preset.is_strict();

        Self {
            return_type_inference: if basedpython {
                ReturnTypeInference::Always
            } else {
                ReturnTypeInference::Never
            },
            strict_generic_narrowing: basedpython,
            narrow_unstable: NarrowUnstable::All,
            strict_equality_semantics: false,
            respect_type_ignore_comments: true,
            allowed_unresolved_imports: ModuleGlobSet::empty(),
            replace_imports_with_any: ModuleGlobSet::empty(),
            dependency_groups: None,
            shipped_modules: None,
            exported_dependencies: None,
            strict_float: false,
            block_scoped_declarations: basedpython,
            compatibility: false,
            disable_fluid_specializations: !basedpython,
            sound_types: basedpython,
            explicit_gradual: false,
            infer_unannotated_signatures: basedpython,
            bivariant_private_attributes: basedpython,
            bivariant_unused_type_parameters: basedpython,
            precise_unsolved_typevars: basedpython,
            checked_operator_operands: basedpython,
            float_literal_types: basedpython,
            precise_raising_literal_operations: basedpython,
            qualified_class_attribute_names: basedpython,
            lexical_return_callable_typevars: false,
            lexical_return_callable_typevars_in_typeshed: false,
            python_exception_tracking: basedpython,
            truthy_exit_suppression: basedpython,
            overlapping_condition_exempt_types: Box::default(),
            overlapping_condition_assume_truthy_instances: false,
            implicit_object_repr_exempt_types: Box::default(),
            implicit_object_repr_report_types: OPAQUE_REPR_CLASSES
                .iter()
                .map(|name| Box::from(*name))
                .collect(),
            ignorable_return_value: Box::default(),
            must_use_return_value: Box::default(),
        }
    }
}

impl Default for AnalysisSettings {
    fn default() -> Self {
        Self::from_preset(TypeCheckingPreset::default())
    }
}

/// basedpython: the options `sound-types` implies, as one table of settings gives them: the table's
/// own setting of each, or else on where the same table turns `sound-types` on
///
/// The implication belongs to the table that writes `sound-types`, so it is resolved in each table
/// before tables are merged. A table of higher precedence that sets only `sound-types` therefore
/// leaves a lower table's implication in place, and `sound-types = false` turns nothing off
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundTypesImplications {
    pub return_type_inference: Option<ReturnTypeInference>,
    pub infer_unannotated_signatures: Option<bool>,
}

impl SoundTypesImplications {
    pub fn resolve(
        sound_types: Option<bool>,
        return_type_inference: Option<ReturnTypeInference>,
        infer_unannotated_signatures: Option<bool>,
    ) -> Self {
        let implied = sound_types == Some(true);
        Self {
            return_type_inference: return_type_inference
                .or(implied.then_some(ReturnTypeInference::Always)),
            infer_unannotated_signatures: infer_unannotated_signatures.or(implied.then_some(true)),
        }
    }
}

/// Controls return type inference for functions without explicit return annotations.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum ReturnTypeInference {
    /// Do not infer return types from function bodies. Unannotated functions
    /// will have an inferred return type of `Unknown`.
    #[default]
    Never,
    /// Infer return types for unannotated functions and methods.
    Always,
}

impl ReturnTypeInference {
    const fn is_active(self) -> bool {
        matches!(self, Self::Always)
    }
}

impl ty_combine::Combine for ReturnTypeInference {
    fn combine_with(&mut self, _other: Self) {}
}

/// basedpython: which unstable places a test or an assignment narrows.
///
/// A test narrows the place it reads for the code it guards, and an assignment narrows the place it
/// binds for the code after it. A place is stable when nothing between its narrowing and a later
/// read can rebind it: a local variable no nested function rebinds through `nonlocal`, a free
/// variable that the enclosing function doesn't bind again after it defines the nested function,
/// nor in a loop, and that none rebinds through `nonlocal`, and a name declared `Final` or `let`.
/// Any other place is unstable. An attribute or a subscript reads whatever the object holds at the
/// time, which a call in between may change, and so does a local another function rebinds through
/// `nonlocal`. A free variable its owner binds again after defining the nested function can change
/// while the nested function runs, when the owner is a generator or a coroutine that resumes, or
/// runs on another thread, though not while a list, set or dict comprehension or a class body in it
/// runs, since those run where they are written. A module-level name is unstable too, since any
/// function may rebind it through `global`, but it is set apart because it is rebound much less
/// often than an attribute.
///
/// ```python
/// class A:
///     x: int | None
///
/// def f(a: A) -> int:
///     if a.x is not None:
///         reset(a)  # may set `a.x` back to `None`
///         return a.x  # `int` under `all`, `int | None` under `module-names` and `none`
///     return 0
///
/// def g(a: A) -> int | None:
///     a.x = 1
///     reset(a)
///     return a.x  # `Literal[1]` under `all`, `int | None` under `module-names` and `none`
/// ```
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum NarrowUnstable {
    /// Every place narrows, stable or not.
    #[default]
    All,
    /// Of the unstable places, only module-level names narrow.
    ModuleNames,
    /// No unstable place narrows: a test or an assignment narrows a stable place only.
    None,
}

impl ty_combine::Combine for NarrowUnstable {
    fn combine_with(&mut self, _other: Self) {}
}

/// Returns all attribute assignments (and their method scope IDs) with a symbol name matching
/// the one given for a specific class body scope.
///
/// Loop headers are excluded: rebinding an attribute's receiver can create a loop header for the
/// attribute without assigning to the attribute itself.
///
/// Only call this when doing type inference on the same file as `class_body_scope`, otherwise it
/// introduces a direct dependency on that file's AST.
pub(crate) fn attribute_assignments<'db, 's>(
    db: &'db dyn Db,
    class_body_scope: ScopeId<'db>,
    name: &'s str,
) -> impl Iterator<
    Item = (
        impl Iterator<Item = BindingWithConstraints<'db, 'db>>,
        FileScopeId,
    ),
> + use<'s, 'db> {
    let index = semantic_index(db, class_body_scope.program_file(db));

    receiver_attribute_places(db, class_body_scope, name).map(move |(function_scope_id, member)| {
        let use_def = index.use_def_map(db, function_scope_id);
        let assignments = use_def
            .reachable_member_bindings(member)
            .filter(move |binding| {
                !binding
                    .binding
                    .is_defined_and(|definition| definition.kind(db).is_loop_header())
            });
        (assignments, function_scope_id)
    })
}

/// Returns all attribute declarations (and their method scope IDs) with a symbol name matching
/// the one given for a specific class body scope.
///
/// Only call this when doing type inference on the same file as `class_body_scope`, otherwise it
/// introduces a direct dependency on that file's AST.
pub(crate) fn attribute_declarations<'db, 's>(
    db: &'db dyn Db,
    class_body_scope: ScopeId<'db>,
    name: &'s str,
) -> impl Iterator<Item = (DeclarationsIterator<'db, 'db>, FileScopeId)> + use<'s, 'db> {
    let index = semantic_index(db, class_body_scope.program_file(db));

    receiver_attribute_places(db, class_body_scope, name).map(move |(function_scope_id, member)| {
        let use_def = index.use_def_map(db, function_scope_id);
        (
            use_def.reachable_member_declarations(member),
            function_scope_id,
        )
    })
}

/// Get the module-level docstring for the given file.
pub(crate) fn module_docstring(db: &dyn Db, file: PythonFile<'_>) -> Option<String> {
    let module = parsed_module(db, file).load(db);
    docstring_from_body(module.suite())
        .map(|docstring_expr| docstring_expr.value.to_str().to_owned())
}

/// Detects source style once per file revision, shared by diagnostics and IDE features.
#[salsa::tracked(returns(ref))]
pub(crate) fn stylist(db: &dyn Db, file: PythonFile<'_>) -> Stylist<'static> {
    let parsed = parsed_module(db, file).load(db);
    let source = source_text(db, file.file(db));
    Stylist::from_tokens(parsed.tokens(db), &source).into_owned()
}

pub fn check_file_unwrap(db: &dyn Db, file: ProgramFile<'_>) -> Vec<Diagnostic> {
    check_file(db, file)
        .map(<[ruff_db::diagnostic::Diagnostic]>::into_vec)
        .unwrap_or_else(|error| vec![error])
}

fn check_file(db: &dyn Db, file: ProgramFile<'_>) -> Result<Box<[Diagnostic]>, Diagnostic> {
    check_file_with(db, file, Vec::new())
}

/// `check_file`, with lint diagnostics worked out elsewhere folded in.
///
/// `external` are diagnostics about `file` that this crate cannot compute — the
/// django route checks read the project's whole url tree, which is not something
/// a pass over one file can see. They arrive with the file's suppression comments
/// *not* applied, so that applying them happens here alongside the type checker's
/// own: one `ty: ignore` then silences either kind of diagnostic, and counts as
/// used either way.
pub fn check_file_with(
    db: &dyn Db,
    file: ProgramFile<'_>,
    external: Vec<Diagnostic>,
) -> Result<Box<[Diagnostic]>, Diagnostic> {
    with_display_for_file(db, file.file(db), || check_file_inner(db, file, external))
}

/// Run `body` with the type display `file` is written in: basedpython surface
/// syntax (`(1, 2)` rather than `tuple[Literal[1], Literal[2]]`) for a `.by`
/// file, the standard typing-spec spelling otherwise.
///
/// Anything that renders a type *for* a file — a diagnostic, a hover, an inlay
/// hint — should go through this, or it will spell types in a syntax the file
/// cannot be written in.
pub fn with_display_for_file<R>(db: &dyn Db, file: File, body: impl FnOnce() -> R) -> R {
    crate::types::display::with_basedpython_display(file.source_type(db).is_basedpython(), body)
}

fn check_file_inner(
    db: &dyn Db,
    file: ProgramFile<'_>,
    external: Vec<Diagnostic>,
) -> Result<Box<[Diagnostic]>, Diagnostic> {
    let source_file = file.file(db);
    let mut diagnostics: Vec<Diagnostic> = Vec::new();

    // Abort checking if there are IO errors.
    let source = source_text(db, source_file);

    if let Some(read_error) = source.read_error() {
        return Err(IOErrorDiagnostic {
            file: source_file,
            error: read_error.clone(),
        }
        .to_diagnostic());
    }

    let parsed = parsed_module(db, file.python_file(db));

    let parsed_ref = parsed.load(db);
    diagnostics.extend(
        parsed_ref
            .errors()
            .iter()
            .map(|error| Diagnostic::invalid_syntax(source_file, &error.error, error)),
    );

    let (type_diagnostics, written_types) = check_types_with(db, file, external);

    diagnostics.extend(
        parsed_ref
            .unsupported_syntax_errors()
            .iter()
            .filter(|error| !is_lowered_template_literal_type(error, &written_types))
            .map(|error| {
                let mut error = Diagnostic::invalid_syntax(source_file, error, error);
                add_inferred_python_version_hint_to_diagnostic(
                    db,
                    source_file,
                    &mut error,
                    "parsing syntax",
                );
                error
            }),
    );

    diagnostics.extend(unwritable_written_types(
        db,
        source_file,
        &parsed_ref,
        &written_types,
    ));

    diagnostics.extend(type_diagnostics);

    let resolver: &dyn ruff_db::Db = db;
    diagnostics.sort_unstable_by(|a, b| {
        a.rendering_sort_key(&resolver)
            .cmp(&b.rendering_sort_key(&resolver))
    });

    Ok(diagnostics.into_boxed_slice())
}

/// basedpython: whether `error` is a pep 701 f-string error written in one of the f-strings ty
/// inferred as template literal types
///
/// which syntax the lowering rewrites is the parser's to say, in
/// `UnsupportedSyntaxErrorKind::is_lowered_by_basedpython`, and it holds a pep 701 f-string to
/// python 3.12. a template literal type is the exception, which only the checker can tell apart:
/// the lowering writes the `str` or `Literal[...]` it means in place of the whole f-string, so
/// none of the f-string's syntax reaches the python. that holds wherever it is written, in a
/// replacement field of an f-string value too (`f"{cast(f"{int}", n)}"`)
fn is_lowered_template_literal_type(
    error: &UnsupportedSyntaxError,
    written_types: &[WrittenType],
) -> bool {
    matches!(error.kind, UnsupportedSyntaxErrorKind::Pep701FString(_))
        && written_types.iter().any(|written| {
            matches!(written.written, Written::TemplateLiteral(_))
                && written.range.contains_range(error.range)
        })
}

/// basedpython: an error for each type expression written as the type it means whose spelling
/// the transpiler cannot write where it stands
///
/// one in a replacement field of an f-string the python keeps (`f"{cast(f"a{1 | 2}", n)}"`,
/// `f"{list['a' + 'b']()}"`) is written into that field, which before python 3.12 holds only the
/// strings [`FStringFields::str_literal`] can spell. the lowering spells them with the same
/// function, so where this reports nothing the transpiler writes them. a type written inside
/// another goes with the outer one
fn unwritable_written_types(
    db: &dyn Db,
    file: File,
    parsed: &ParsedModuleRef,
    written_types: &[WrittenType],
) -> Vec<Diagnostic> {
    let version = parsed.python_version();
    if version >= PythonVersion::PY312 || written_types.is_empty() {
        return Vec::new();
    }
    let fields = FStringFields::collect(parsed.suite(), version);
    let mut seen: Vec<TextRange> = Vec::new();
    let mut diagnostics = Vec::new();
    for written in written_types {
        if seen.contains(&written.range)
            || written_types.iter().any(|outer| {
                outer.range != written.range && outer.range.contains_range(written.range)
            })
        {
            continue;
        }
        seen.push(written.range);
        let (unwritable, kind, spelling) = match &written.written {
            Written::TemplateLiteral(None) => continue,
            Written::TemplateLiteral(Some(strings)) => (
                strings.iter().find_map(|string| {
                    fields
                        .str_literal(written.range, string)
                        .err()
                        .map(|why| (LiteralValue::Str(string.clone()), why))
                }),
                "a template literal type",
                "the template literal type is written as the `Literal[...]` it means",
            ),
            Written::Fold(text) => (
                fields
                    .respell(written.range, text, |literal, why| {
                        Err((literal.clone(), why))
                    })
                    .err(),
                "a folded type",
                "the operation is written as the type it folds to",
            ),
            Written::Defaults(text) => (
                fields
                    .respell(written.range, text, |literal, why| {
                        Err((literal.clone(), why))
                    })
                    .err(),
                "a type parameter default",
                "a keyword subscript is written with each type parameter it leaves out as its \
                default",
            ),
        };
        let Some((literal, why)) = unwritable else {
            continue;
        };
        let mut diagnostic = Diagnostic::new(
            DiagnosticId::InvalidSyntax,
            Severity::Error,
            format_args!(
                "Cannot write the {} `{literal}` of {kind} in an f-string replacement field on \
                Python {version} (syntax was added in Python 3.12)",
                literal.kind(),
            ),
        );
        diagnostic.annotate(Annotation::primary(
            Span::from(file).with_range(written.range),
        ));
        diagnostic.info(format_args!(
            "{spelling}, in a replacement field that holds neither a backslash nor the quote of \
            an f-string around it, and {why}"
        ));
        add_inferred_python_version_hint_to_diagnostic(db, file, &mut diagnostic, "parsing syntax");
        diagnostics.push(diagnostic);
    }
    diagnostics
}

#[derive(Debug, Clone, get_size2::GetSize)]
pub struct IOErrorDiagnostic {
    file: File,
    error: SourceTextError,
}

impl IOErrorDiagnostic {
    fn to_diagnostic(&self) -> Diagnostic {
        let mut diag = Diagnostic::new(DiagnosticId::Io, Severity::Error, &self.error);
        diag.annotate(Annotation::primary(Span::from(self.file)));
        diag
    }
}

/// Many type-inference queries union together results from previous iterations to
/// ensure convergence. However, the first couple iterations are often prone to get
/// values that will soon converge, but where unioning in the early value causes an
/// unrecoverable loss of precision. This constant controls how many iterations
/// are considered likely to produce "tainted" results that should be discarded.
const TAINTED_CYCLES: u32 = 3;
