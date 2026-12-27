//! Contains representations of function literals. There are several complicating factors:
//!
//! - Functions can be generic, and can have specializations applied to them. These are not the
//!   same thing! For instance, a method of a generic class might not itself be generic, but it can
//!   still have the class's specialization applied to it.
//!
//! - Functions can be overloaded, and each overload can be independently generic or not, with
//!   different sets of typevars for different generic overloads. In some cases we need to consider
//!   each overload separately; in others we need to consider all of the overloads (and any
//!   implementation) as a single collective entity.
//!
//! - Certain “known” functions need special treatment — for instance, inferring a special return
//!   type, or raising custom diagnostics.
//!
//! - TODO: Some functions don't correspond to a function definition in the AST, and are instead
//!   synthesized as we mimic the behavior of the Python interpreter. Even though they are
//!   synthesized, and are “implemented” as Rust code, they are still functions from the POV of the
//!   rest of the type system.
//!
//! Given these constraints, we have the following representation: a function is a list of one or
//! more overloads, with zero or more specializations (more specifically, “type mappings”) applied
//! to it. [`FunctionType`] is the outermost type, which is what [`Type::FunctionLiteral`] wraps.
//! It contains the list of type mappings to apply. It wraps a [`FunctionLiteral`], which collects
//! together all of the overloads (and implementation) of an overloaded function. An
//! [`OverloadLiteral`] represents an individual function definition in the AST — that is, each
//! overload (and implementation) of an overloaded function, or the single definition of a
//! non-overloaded function.
//!
//! Technically, each `FunctionLiteral` wraps a particular overload and all _previous_ overloads.
//! So it's only true that it wraps _all_ overloads if you are looking at the last definition. For
//! instance, in
//!
//! ```py
//! @overload
//! def f(x: int) -> None: ...
//! # <-- 1
//!
//! @overload
//! def f(x: str) -> None: ...
//! # <-- 2
//!
//! def f(x): pass
//! # <-- 3
//! ```
//!
//! resolving `f` at each of the three numbered positions will give you a `FunctionType`, which
//! wraps a `FunctionLiteral`, which contain `OverloadLiteral`s only for the definitions that
//! appear before that position. We rely on the fact that later definitions shadow earlier ones, so
//! the public type of `f` is resolved at position 3, correctly giving you all of the overloads
//! (and the implementation).

use std::{borrow::Cow, str::FromStr};

use bitflags::bitflags;
use itertools::Either;
use ruff_db::PythonFile;
use ruff_db::diagnostic::{Annotation, DiagnosticId, Severity, Span};
use ruff_db::files::{File, FileRange};
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::source::source_text;
use ruff_python_ast::helpers::{last_bound_parameter, parameter_modifiers};
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast, ParameterWithDefault, PythonVersion};
use ruff_text_size::Ranged;
use salsa::plumbing::AsId;
use ty_module_resolver::{KnownModule, file_to_module};

use crate::place::{
    DefinedPlace, Definedness, Place, declared_type_at_load, place_from_bindings,
    promote_undeclared,
};
use crate::types::call::CallArguments;
use crate::types::callable::CallableTypeKind;
use crate::types::constraints::ConstraintSet;
use crate::types::context::InferContext;
use crate::types::cyclic::ActiveRecursionDetector;

use crate::types::dedicated::{attrs, pytest};
use crate::types::generics::{
    ApplySpecialization, GenericContext, Specialization, enclosing_binding_contexts, typing_self,
};
use crate::types::infer::{
    function_known_decorators, infer_definition_types, nearest_enclosing_class, original_class_type,
};
use crate::types::inferred_narrowing::{
    inferred_predicate_guards, may_recover_assertions, recovered_assertion_guards,
};
use crate::types::inferred_signature::inferred_return_type;
use crate::types::known_instance::DeprecatedInstance;
use crate::types::narrow::ClassInfoConstraintFunction;
use crate::types::overrides::{OverrideStep, is_constructor_like_method, overridden_declarations};
use crate::types::reified_infer::{ForwardedTypeParams, forwarded_type_params, target_can_forward};
use crate::types::relation::TypeRelationChecker;
use crate::types::repeated_underscore::{
    BaseParameter, LoweredParameters, ParameterSlot, UnderscoreLowering, UnderscoreRefusal,
    WrittenNames, lower_repeated_underscores, parameter_slots, reads_from_enclosing_scope,
};
use crate::types::signatures::{
    CallableSignature, DeferredAssertions, NarrowingGuard, NarrowingGuardKind, Parameter,
    Parameters, ReturnCallableTypeVarScope, Signature, SignatureRaises,
};
use crate::types::stub_implementation::{stub_names_self, stub_return_type, stub_signatures};
use crate::types::type_fn::returned_type;
use crate::types::variance::{VarianceInferable, VarianceOrigin, VarianceTerm};
use crate::types::visitor::any_over_type;
use crate::types::{
    ApplyTypeMappingVisitor, BindingContext, BoundMethodType, BoundTypeVarIdentity,
    BoundTypeVarInstance, CallableType, ClassLiteral, ClassType, DataclassFlags, DataclassParams,
    FindLegacyTypeVarsVisitor, KnownClass, MemberLookupPolicy, RecursiveTypeNormalizer,
    SubclassOfInner, SubclassOfType, Type, TypeContext, TypeIsType, TypeMapping, UnionType,
    binding_type, definition_expression_type,
};
use crate::{Db, FxOrderSet, ProgramEnvironment};
use ty_python_core::ast_ids::HasScopedUseId;
use ty_python_core::ast_node_ref::AstNodeRef;
use ty_python_core::definition::Definition;
use ty_python_core::scope::ScopeId;
use ty_python_core::{FileScopeId, ProgramFile, SemanticIndex, semantic_index};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RecursiveTypeNormalizationKey {
    function_literal: salsa::Id,
    nested: bool,
}

// Keep this detector thread-local rather than threading it through every recursive
// normalization helper. Passing an explicit visitor would model the recursion state more
// directly, but it would touch a wide slice of the type-normalization plumbing for no current
// behavioral benefit. This works because recursive normalization currently stays on a single
// thread/query stack; if that ever changes, revisit this and prefer explicit visitor propagation.
std::thread_local! {
    static ACTIVE_RECURSIVE_TYPE_NORMALIZATIONS: ActiveRecursionDetector<RecursiveTypeNormalizationKey> =
        ActiveRecursionDetector::default();
}

/// Runs recursive type normalization under a scoped guard keyed by function literal identity.
///
/// `TypeOf` can make a function signature refer back to the same function through many different
/// type components. Keeping this guard scoped here lets those components keep their ordinary
/// `recursive_type_normalized_impl(db, div, nested)` signatures.
fn visit_recursive_type_normalization<R>(
    function_literal: FunctionLiteral<'_>,
    nested: bool,
    on_cycle: impl FnOnce() -> R,
    func: impl FnOnce() -> R,
) -> R {
    ACTIVE_RECURSIVE_TYPE_NORMALIZATIONS.with(|detector| {
        detector.visit(
            &RecursiveTypeNormalizationKey {
                function_literal: function_literal.last_definition.as_id(),
                nested,
            },
            on_cycle,
            func,
        )
    })
}

/// A collection of useful spans for annotating functions.
///
/// This can be retrieved via `FunctionType::spans` or
/// `Type::function_spans`.
pub(crate) struct FunctionSpans {
    /// The span of the entire function "signature." This includes
    /// the name, parameter list and return type (if present).
    pub(crate) signature: Span,
    /// The span of the function name. i.e., `foo` in `def foo(): ...`.
    pub(crate) name: Span,
    /// The span of the parameter list, including the opening and
    /// closing parentheses.
    pub(crate) parameters: Span,
    /// The span of the annotated return type, if present.
    pub(crate) return_type: Option<Span>,
    /// A span that starts at the beginning of the first decorator (if any),
    /// and ends at the end of the function signature (either the last parameter,
    /// or the return type if present).
    pub(crate) decorators_and_header: Span,
}

bitflags! {
    #[derive(Copy, Clone, Debug, Eq, PartialEq, Default, Hash)]
    pub struct FunctionDecorators: u32 {
        /// `@classmethod`
        const CLASSMETHOD = 1 << 0;
        /// `@typing.no_type_check`
        const NO_TYPE_CHECK = 1 << 1;
        /// `@typing.overload`
        const OVERLOAD = 1 << 2;
        /// `@abc.abstractmethod`, or `@basedpython_extensions.abstract` on a method
        const ABSTRACT_METHOD = 1 << 3;
        /// `@typing.final`
        const FINAL = 1 << 4;
        /// `@staticmethod`
        const STATICMETHOD = 1 << 5;
        /// `@typing.override`
        const OVERRIDE = 1 << 6;
        /// `@typing.type_check_only`
        const TYPE_CHECK_ONLY = 1 << 7;
        /// basedpython: the function is a `type def` — a type function, applied
        /// with `[]` in a type expression and evaluated by executing its body
        const TYPE_FN = 1 << 8;
        /// basedpython: the getter of a `static let` property accessor block. the
        /// descriptor calls it with the owning class, so its implicit first
        /// parameter is `type[Self]` like a classmethod's — but the decorated
        /// member is the descriptor, not a bound method, so this is its own flag
        const BY_STATIC_PROPERTY = 1 << 9;
        /// basedpython: the method carries the `private` modifier keyword. A private
        /// member is invisible outside its class, so it neither constrains the class's
        /// variance nor may be reached through a widened view of it
        const PRIVATE = 1 << 10;
        /// basedpython: `@ignorable_return_value` — a call to this function may
        /// have its result thrown away
        const IGNORABLE_RETURN_VALUE = 1 << 11;
        /// basedpython: `@must_use_return_value` — a call to this function must
        /// have its result used, even where the enclosing class says otherwise
        const MUST_USE_RETURN_VALUE = 1 << 12;
        /// basedpython-ui: the function is decorated with the framework's
        /// `@composable` — its body is a composition scope. The function keeps its
        /// literal type, and the keyword parameters the decorator adds are read
        /// into its signature: see [`OverloadLiteral::composable_signature`]
        const COMPOSABLE = 1 << 13;
        /// basedpython-ui: the function is decorated with the framework's
        /// `@builder` — a widget builder, which emits into the composition being
        /// built and so, like a composable, can only be called while composing
        const UI_BUILDER = 1 << 14;
        /// basedpython: the method carries the `protected` modifier keyword. A
        /// protected member is reachable from the declaring class's body and from
        /// a subclass's, and from nowhere else
        const PROTECTED = 1 << 15;
        /// basedpython: the method is made abstract with the `abstract` keyword in a `.by`
        /// module, rather than with `@abstractmethod`. it reads through to an implementation
        /// later in the MRO of the class it is looked up on, so a class mixed in after the
        /// declaring one can implement it
        const ABSTRACT_FORWARDING = 1 << 16;
        /// basedpython: `@required_init`, or the `required` keyword on an `init(...)` —
        /// every subclass of the class this constructs can be built with its arguments
        const REQUIRED_INIT = 1 << 17;
        /// basedpython: `@basedpython_extensions.builtin_function` — the function a stub declares is
        /// written in C, so it is no descriptor and a class attribute holding it never binds
        const BUILTIN_FUNCTION = 1 << 18;
    }
}

impl get_size2::GetSize for FunctionDecorators {}

impl FunctionDecorators {
    pub(super) fn from_decorator_type(db: &dyn Db, decorator_type: Type) -> Self {
        match decorator_type {
            Type::FunctionLiteral(function) => match function.known(db) {
                Some(KnownFunction::NoTypeCheck) => FunctionDecorators::NO_TYPE_CHECK,
                Some(KnownFunction::Overload) => FunctionDecorators::OVERLOAD,
                Some(KnownFunction::AbstractMethod | KnownFunction::Abstract) => {
                    FunctionDecorators::ABSTRACT_METHOD
                }
                Some(KnownFunction::Final) => FunctionDecorators::FINAL,
                Some(KnownFunction::Override) => FunctionDecorators::OVERRIDE,
                Some(KnownFunction::TypeCheckOnly) => FunctionDecorators::TYPE_CHECK_ONLY,
                Some(KnownFunction::IgnorableReturnValue) => {
                    FunctionDecorators::IGNORABLE_RETURN_VALUE
                }
                Some(KnownFunction::MustUseReturnValue) => {
                    FunctionDecorators::MUST_USE_RETURN_VALUE
                }
                Some(KnownFunction::RequiredInit) => FunctionDecorators::REQUIRED_INIT,
                Some(KnownFunction::BuiltinFunction) => FunctionDecorators::BUILTIN_FUNCTION,
                Some(KnownFunction::BasedpythonUiComposable) => FunctionDecorators::COMPOSABLE,
                Some(KnownFunction::BasedpythonUiBuilder) => FunctionDecorators::UI_BUILDER,
                _ => FunctionDecorators::empty(),
            },
            Type::ClassLiteral(class) => match class.known(db) {
                Some(KnownClass::Classmethod) => FunctionDecorators::CLASSMETHOD,
                Some(KnownClass::Staticmethod) => FunctionDecorators::STATICMETHOD,
                // basedpython: not `CLASSMETHOD` — that would make ty bind the
                // member as a classmethod and bypass the descriptor. the flag only
                // decides the implicit receiver's type
                Some(KnownClass::ByStaticProperty) => FunctionDecorators::BY_STATIC_PROPERTY,
                _ => FunctionDecorators::empty(),
            },
            _ => FunctionDecorators::empty(),
        }
    }
}

/// basedpython modifier keywords (`final`, `abstract`, `override`, `static`,
/// `class def`, `data class`, `frozen data class`) parse as synthetic decorators
/// whose source text starts with the keyword letter rather than `@`. resolve
/// them to the equivalent stdlib decorator type so `ty` treats them like the
/// user wrote `@typing.final` etc
pub(crate) fn synthetic_decorator_target_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    decorator: &ast::Decorator,
) -> Option<Type<'db>> {
    let source = ruff_db::source::source_text(db, file);
    let start = usize::from(decorator.range.start());
    if source.as_bytes().get(start).copied() == Some(b'@') {
        return None;
    }
    let ast::Expr::Name(name) = &decorator.expression else {
        return None;
    };

    // dataclass kw produce a fully applied `@dataclass(...)` equivalent — same shape
    // as ty already builds when it walks a `Call(dataclass, ...)` decorator
    if let Some(flags) = match name.id.as_str() {
        "data_class" => {
            Some(crate::types::DataclassFlags::default() | crate::types::DataclassFlags::SLOTS)
        }
        "frozen_data_class" => Some(
            crate::types::DataclassFlags::default()
                | crate::types::DataclassFlags::SLOTS
                | crate::types::DataclassFlags::FROZEN,
        ),
        _ => None,
    } {
        let params = crate::types::DataclassParams::from_flags(db, env, flags);
        return Some(Type::DataclassDecorator(params));
    }

    let (modules, member): (&[KnownModule], &str) = match name.id.as_str() {
        "final" => (
            &[KnownModule::Typing, KnownModule::TypingExtensions],
            "final",
        ),
        "abstract" => (&[KnownModule::Abc], "abstractmethod"),
        "override" => (
            &[KnownModule::Typing, KnownModule::TypingExtensions],
            "override",
        ),
        "static" => (&[KnownModule::Builtins], "staticmethod"),
        "classmethod" => (&[KnownModule::Builtins], "classmethod"),
        "required" => (&[KnownModule::BasedpythonExtensionsCore], "required_init"),
        // basedpython: a property accessor block synthesizes a getter tagged with
        // this marker instead of a literal `@property`, since there is no `@` in
        // the surface syntax. resolving it to the builtin makes ty's existing
        // property handling apply to the accessor form unchanged
        "__property__" => (&[KnownModule::Builtins], "property"),
        // basedpython: `static let x: T` + `get()` is a class-level computed
        // property, which `builtins.property` cannot express — see the descriptor's
        // docstring in `ty_extensions._internal`
        "__static_property__" => (&[KnownModule::TyExtensionsInternal], "_by_static_property"),
        _ => return None,
    };
    modules.iter().find_map(|module| {
        crate::place::known_module_symbol(db, env, *module, member)
            .place
            .ignore_possibly_undefined()
    })
}

bitflags! {
    /// Used for the return type of `dataclass_transform(…)` calls. Keeps track of the
    /// arguments that were passed in. For the precise meaning of the fields, see [1].
    ///
    /// [1]: https://docs.python.org/3/library/typing.html#typing.dataclass_transform
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct DataclassTransformerFlags: u8 {
        const EQ_DEFAULT = 1 << 0;
        const ORDER_DEFAULT = 1 << 1;
        const KW_ONLY_DEFAULT = 1 << 2;
        const FROZEN_DEFAULT = 1 << 3;
        const SLOTS_DEFAULT = 1 << 4;
    }
}

impl get_size2::GetSize for DataclassTransformerFlags {}

impl Default for DataclassTransformerFlags {
    fn default() -> Self {
        Self::EQ_DEFAULT
    }
}

/// Metadata for a dataclass-transformer. Stored inside a `Type::DataclassTransformer(…)`
/// instance that we use as the return type for `dataclass_transform(…)` calls.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct DataclassTransformerParams<'db> {
    #[returns(copy)]
    pub flags: DataclassTransformerFlags,

    #[returns(deref)]
    pub field_specifiers: Box<[Type<'db>]>,
}

impl get_size2::GetSize for DataclassTransformerParams<'_> {}

impl<'db> DataclassTransformerParams<'db> {
    pub(super) fn recursive_type_normalized_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        div: Type<'db>,
        nested: bool,
    ) -> Option<Self> {
        let field_specifiers =
            super::normalize_field_specifiers(db, env, self.field_specifiers(db), div, nested)?;

        Some(Self::new(db, self.flags(db), field_specifiers))
    }
}

/// Whether a function should implicitly be treated as a staticmethod based on its name.
/// Returns `true` if `function` is decorated with `@overload` (the stub declaration, not the
/// implementation) or `@abstractmethod`, so that its body, and the `...` it writes for a
/// parameter's default, stand in for something it does not provide itself.
pub(crate) fn is_overload_or_abstractmethod<'db>(
    db: &'db dyn Db,
    function: Definition<'db>,
    node: &ast::StmtFunctionDef,
) -> bool {
    let decorators = infer_definition_types(db, function);
    node.decorator_list.iter().any(|decorator| {
        match decorators.expression_type(&decorator.expression) {
            Type::FunctionLiteral(decorator) => matches!(
                decorator.known(db),
                Some(
                    KnownFunction::Overload
                        | KnownFunction::AbstractMethod
                        | KnownFunction::Abstract
                )
            ),
            // In unreachable code, we infer `Never` for decorators like `typing.overload`. Count
            // those too, to avoid false positive `invalid-return-type` lints for `@overload`ed
            // functions without a body in unreachable code.
            Type::Never | Type::Divergent(_) => true,
            _ => false,
        }
    })
}

/// The overloads that precede `last` in its overload set, with `last` itself appended when it is
/// an overload, and `last` as the implementation when it is not
#[salsa::tracked(
    returns(ref),
    cycle_initial=|_, _, _, _| (Box::default(), None),
    heap_size=ruff_memory_usage::heap_size,
)]
fn overloads_and_implementation_ending_at<'db>(
    db: &'db dyn Db,
    last: OverloadLiteral<'db>,
) -> (Box<[OverloadLiteral<'db>]>, Option<OverloadLiteral<'db>>) {
    let mut overloads: Vec<_> = last.previous_overloads(db).collect();

    // Overloads are inserted in reverse order, from bottom to top.
    overloads.reverse();

    let implementation = if last.is_overload(db) {
        overloads.push(last);
        None
    } else {
        Some(last)
    };

    (overloads.into_boxed_slice(), implementation)
}

pub(crate) fn is_implicit_staticmethod(function_name: &str) -> bool {
    matches!(function_name, "__new__")
}

/// Whether a function should implicitly be treated as a classmethod based on its name.
pub(crate) fn is_implicit_classmethod(function_name: &str) -> bool {
    matches!(function_name, "__init_subclass__" | "__class_getitem__")
}

/// Look up the function that owns this body scope without querying the semantic index again.
fn function_node_ref<'db>(
    index: &'db SemanticIndex<'db>,
    body: FileScopeId,
) -> &'db AstNodeRef<ast::StmtFunctionDef> {
    index.scope(body).node().expect_function()
}

/// How Python executes a function, determined by `async def` and the presence
/// of `yield` or `yield from` in the function's own scope.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
#[repr(u8)]
pub enum FunctionExecutionKind {
    /// Calling the function runs its body immediately.
    Regular,
    /// Calling the function creates a coroutine.
    Coroutine,
    /// Calling the function creates a synchronous generator.
    Generator,
    /// Calling the function creates an asynchronous generator.
    AsyncGenerator,
}

/// Representation of a function definition in the AST: either a non-generic function, or a generic
/// function that has not been specialized.
///
/// If a function has multiple overloads, each overload is represented by a separate function
/// definition in the AST, and is therefore a separate `OverloadLiteral` instance.
#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct OverloadLiteral<'db> {
    /// Name of the function at definition.
    #[returns(ref)]
    pub name: ast::name::Name,

    /// Is this a function that we special-case somehow? If so, which one?
    #[returns(copy)]
    pub(crate) known: Option<KnownFunction>,

    /// The scope that's created by the function, in which the function body is evaluated.
    #[returns(copy)]
    pub(crate) body_scope: ScopeId<'db>,

    /// A set of special decorators that were applied to this function
    #[returns(copy)]
    pub(crate) decorators: FunctionDecorators,

    /// If `Some` then contains the `@warnings.deprecated`
    #[returns(copy)]
    pub(crate) deprecated: Option<DeprecatedInstance<'db>>,

    /// The arguments to `dataclass_transformer`, if this function was annotated
    /// with `@dataclass_transformer(...)`.
    #[returns(copy)]
    pub(crate) dataclass_transformer_params: Option<DataclassTransformerParams<'db>>,

    /// Whether this overload or implementation has an explicit return annotation.
    #[returns(copy)]
    pub(crate) has_explicit_return_annotation: bool,

    /// The kind of the original, undecorated function.
    #[returns(copy)]
    pub(crate) kind: FunctionExecutionKind,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for OverloadLiteral<'_> {}

/// basedpython: the `local` / `once` parameter modifiers of a function, laid out
/// for argument binding. Produced by [`OverloadLiteral::callback_parameter_modifiers`],
/// a tracked query, so the callee's AST / source dependency is memoized rather
/// than re-read (via `.node()` + `source_text`) at every call site that inspects
/// a `local` / `once` argument or a trailing block's `once`-ness.
///
/// A `once` parameter is a `local` borrow with an extra "called exactly once"
/// obligation, so "borrowed" means `local` *or* `once`; the separate `once`
/// flags let the strict `once` → `once` propagation rule distinguish them.
#[derive(Debug, Default, PartialEq, Eq, salsa::SalsaValue, get_size2::GetSize)]
pub(crate) struct CallbackParameterModifiers {
    /// `once` on the parameter a trailing block binds to — the last declared
    /// parameter, keyword-only included (see [`last_bound_parameter`])
    pub(crate) last_bound_once: bool,
    /// whether that last-bound parameter is a borrow (`local` or `once`) — a
    /// trailing block bound to it is confined to the call
    pub(crate) last_bound_borrowed: bool,
    /// borrow flags for positional-only then positional-or-keyword parameters,
    /// in positional order — a positional argument indexes straight into these
    pub(crate) positional_borrowed: Box<[bool]>,
    /// `once` flags, aligned with `positional_borrowed`
    pub(crate) positional_once: Box<[bool]>,
    /// `Some(borrowed)` / `Some(once)` when a `*args` catches overflow positionals
    pub(crate) vararg_borrowed: Option<bool>,
    pub(crate) vararg_once: Option<bool>,
    /// names of the positional-or-keyword then keyword-only parameters, for
    /// matching a keyword argument (aligned with `keyword_borrowed` / `keyword_once`)
    pub(crate) keyword_names: Box<[ast::name::Name]>,
    pub(crate) keyword_borrowed: Box<[bool]>,
    pub(crate) keyword_once: Box<[bool]>,
    /// `Some(borrowed)` / `Some(once)` when a `**kwargs` catches unknown keywords
    pub(crate) kwarg_borrowed: Option<bool>,
    pub(crate) kwarg_once: Option<bool>,
}

/// basedpython: what a function's `def` line says; see [`OverloadLiteral::header`]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct FunctionHeader {
    /// an `async def`
    pub(crate) is_async: bool,
    /// `-> asserts x`
    pub(crate) is_asserts_return: bool,
    /// the `def` writes a return annotation, rather than leaving its return type to be
    /// inferred from the body
    pub(crate) writes_return: bool,
    pub(crate) form: FunctionForm,
}

/// basedpython: what a `def` defines, where that is more than a function
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum FunctionForm {
    Function,
    /// the getter of a property with an accessor block
    PropertyGetter,
    /// a `decorator def`
    DecoratorKeyword,
}

impl FunctionHeader {
    pub(crate) fn of(function: &ast::StmtFunctionDef) -> Self {
        let form = if function.property_construct_range().is_some() {
            FunctionForm::PropertyGetter
        } else if is_decorator_keyword_def(function) {
            FunctionForm::DecoratorKeyword
        } else {
            FunctionForm::Function
        };
        Self {
            is_async: function.is_async,
            is_asserts_return: function.is_asserts_return,
            writes_return: function.returns.is_some(),
            form,
        }
    }
}

#[salsa::tracked]
impl<'db> OverloadLiteral<'db> {
    /// The overloads of the set this declaration ends, and its implementation when it is not an
    /// overload itself. `def f(x)` after two `@overload` stubs answers with the stubs and `f`
    fn overloads_and_implementation(
        self,
        db: &'db dyn Db,
    ) -> (&'db [OverloadLiteral<'db>], Option<OverloadLiteral<'db>>) {
        let (overloads, implementation) = overloads_and_implementation_ending_at(db, self);
        (overloads.as_ref(), *implementation)
    }

    /// basedpython: what this function's `def` line says, read once so that asking it of a
    /// function in another module does not tie the asker to that module's syntax tree
    #[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
    pub(crate) fn header(self, db: &'db dyn Db) -> FunctionHeader {
        let module = parsed_module(db, self.python_file(db)).load(db);
        FunctionHeader::of(self.node(db, self.file(db), &module))
    }

    /// basedpython: the type an untyped property declares through its initialiser, when this
    /// function is one of that property's accessors
    ///
    /// `var c = 0` with an accessor block is the property `var c: int = 0` with its type left for
    /// the initialiser to say, the way a declaration's type is — `int`, not the literal `0`. both
    /// accessors are held to it: the getter returns it and the setter accepts it. without an
    /// initialiser (only a `let` may leave both out) the property's type is whatever its getter
    /// returns, and this answers `None`
    ///
    /// the parser lowers the construct to a getter carrying the construct's range, a backing
    /// declaration and a setter, all ranged inside that span — see
    /// [`ast::StmtFunctionDef::property_construct_range`]
    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, _, _, _| None,
        heap_size=ruff_memory_usage::heap_size,
    )]
    pub(crate) fn property_initialiser_type(self, db: &'db dyn Db) -> Option<Type<'db>> {
        if !self.file(db).source_type(db).is_basedpython() {
            return None;
        }
        let body_scope = self.body_scope(db);
        let module = parsed_module(db, self.python_file(db)).load(db);
        let accessor = body_scope.node(db).expect_function().node(&module);
        let index = semantic_index(db, body_scope.program_file(db));
        let class = index
            .class_definition_of_method(db, body_scope.file_scope_id(db))?
            .kind(db)
            .as_class()?
            .node(&module);

        let (getter, construct) = class.body.iter().find_map(|member| {
            let getter = member.as_function_def_stmt()?;
            let construct = getter.property_construct_range()?;
            (getter.name.id == accessor.name.id && construct.contains_range(accessor.range()))
                .then_some((getter, construct))
        })?;
        // a written type rides on the getter as its return annotation
        if getter.returns.is_some() {
            return None;
        }

        // the initialiser written on the declaration is stored by a backing assignment the parser
        // synthesizes, which spans no source of its own. an explicit `field = ...` is ranged on
        // what was written, and states the storage's type rather than the property's
        let target = class.body.iter().find_map(|member| match member {
            ast::Stmt::Assign(assign)
                if assign.range.is_empty() && construct.contains_range(assign.range) =>
            {
                match assign.targets.as_slice() {
                    [ast::Expr::Name(target)] => Some(target),
                    _ => None,
                }
            }
            _ => None,
        })?;
        let definition = index.try_definition(db, target)?;
        let env = ProgramEnvironment::from_scope(body_scope);
        Some(promote_undeclared(
            db,
            &env,
            binding_type(db, definition),
            definition.file(db),
        ))
    }

    pub(super) fn with_deprecated(
        self,
        db: &'db dyn Db,
        deprecated: DeprecatedInstance<'db>,
    ) -> Self {
        Self::new(
            db,
            self.name(db),
            self.known(db),
            self.body_scope(db),
            self.decorators(db),
            Some(deprecated),
            self.dataclass_transformer_params(db),
            self.has_explicit_return_annotation(db),
            self.kind(db),
        )
    }

    fn with_dataclass_transformer_params(
        self,
        db: &'db dyn Db,
        params: DataclassTransformerParams<'db>,
    ) -> Self {
        Self::new(
            db,
            self.name(db),
            self.known(db),
            self.body_scope(db),
            self.decorators(db),
            self.deprecated(db),
            Some(params),
            self.has_explicit_return_annotation(db),
            self.kind(db),
        )
    }

    pub(crate) fn file(self, db: &'db dyn Db) -> File {
        // NOTE: Do not use `self.definition(db).file(db)` here, as that could create a
        // cross-module dependency on the full AST.
        self.body_scope(db).file(db)
    }

    pub(crate) fn python_file(self, db: &'db dyn Db) -> PythonFile<'db> {
        self.body_scope(db).python_file(db)
    }

    pub(crate) fn program_file(self, db: &'db dyn Db) -> ProgramFile<'db> {
        self.body_scope(db).program_file(db)
    }

    pub(crate) fn has_known_decorator(self, db: &dyn Db, decorator: FunctionDecorators) -> bool {
        self.decorators(db).contains(decorator)
    }

    pub(crate) fn is_overload(self, db: &dyn Db) -> bool {
        if self.has_known_decorator(db, FunctionDecorators::OVERLOAD) {
            return true;
        }
        // basedpython: a bodyless `def` whose name is later redefined in the
        // same scope is an *implicit* overload entry (the lowering pass adds
        // `@overload` decorators automatically). recognise it here so ty's
        // overload chain follows the same shape as the emitted Python output
        self.is_implicit_overload(db)
    }

    /// Recognise the basedpython implicit-overload pattern: a function whose
    /// body is either absent (`def f(...) -> T` with no `:` and no statements)
    /// or only a docstring belongs to a same-name run in the enclosing scope.
    /// The lowering pass rewrites such runs to `@overload`-decorated stubs (+
    /// optional final implementation), so ty must see them as overloads here
    /// for type checks to align with the emitted Python output
    fn is_implicit_overload(self, db: &dyn Db) -> bool {
        // the scope carries the program this query is running under; asking the db for
        // the file's *default* program would resolve the node against a different python
        // version when the same file is checked under several
        let body_scope = self.body_scope(db);
        let module = parsed_module(db, body_scope.python_file(db)).load(db);
        let func_node = body_scope.node(db).expect_function().node(&module);
        let body_is_stub_shaped = func_node.body.is_empty()
            || matches!(
                func_node.body.as_slice(),
                [ast::Stmt::Expr(e)] if matches!(e.value.as_ref(), ast::Expr::StringLiteral(_))
            );
        if !body_is_stub_shaped {
            return false;
        }
        let scope = self.definition(db).scope(db);
        let index = semantic_index(db, scope.program_file(db));
        let use_def = index.use_def_map(db, scope.file_scope_id(db));
        let Some(symbol_id) = index
            .place_table(scope.file_scope_id(db))
            .symbol_id(self.name(db))
        else {
            return false;
        };
        // any other def of the same name in the same scope makes this a
        // member of an implicit-overload group (the lowering rewrites runs
        // of bodyless defs of the same name to `@overload` decorations).
        // walk *all* reachable bindings — `end_of_scope_symbol_bindings`
        // hides shadowed earlier bindings, so it would miss the previous
        // bodyless `def` from the perspective of the latest definition
        for binding in use_def.reachable_symbol_bindings(symbol_id) {
            let Some(definition) = binding.binding.definition() else {
                continue;
            };
            // a loop header is not a `def`: it stands for whatever the loop carries round to
            // the next iteration, which for a `def` in a loop body is that same `def`. the
            // definitions it stands for are in this very list, so skipping it loses nothing
            // and keeps a lone `def` in a loop body from reading as a run of two
            if definition.kind(db).is_loop_header() {
                continue;
            }
            if definition != self.definition(db) {
                return true;
            }
        }
        false
    }

    /// basedpython: how the lowering writes this definition's parameters when it spells `_`
    /// more than once — see [`lower_repeated_underscores`]. `None` when it does not, and
    /// outside basedpython files, where a repeated parameter is a syntax error
    ///
    /// ty's signature of the definition and the transpiler's output are both built from this
    /// answer, so a call ty accepts is one the emitted python accepts
    #[salsa::tracked(
        returns(ref),
        cycle_initial=|_, _, _, _| None,
        heap_size=ruff_memory_usage::heap_size,
    )]
    pub(crate) fn repeated_underscores(
        self,
        db: &'db dyn Db,
    ) -> Option<Result<UnderscoreLowering, UnderscoreRefusal>> {
        if !self.file(db).source_type(db).is_basedpython() {
            return None;
        }
        let module = parsed_module(db, self.python_file(db)).load(db);
        let node = self.body_scope(db).node(db).expect_function().node(&module);
        let mut slots = parameter_slots(&node.parameters);
        if slots.iter().filter(|(_, name)| *name == "_").count() < 2 {
            return None;
        }
        // a `decorator def` is passed its options as `@d(option=...)`, so the python it
        // lowers to declares every parameter after the decorated one keyword-only
        let is_decorator_keyword = node.decorator_list.iter().any(|decorator| {
            matches!(&decorator.expression, ast::Expr::Name(name)
                if name.ctx.is_invalid() && name.id == "decorator_keyword")
        });
        if is_decorator_keyword {
            for (slot, _) in slots.iter_mut().skip(1) {
                if matches!(
                    slot,
                    ParameterSlot::PositionalOnly | ParameterSlot::PositionalOrKeyword
                ) {
                    *slot = ParameterSlot::KeywordOnly;
                }
            }
        }

        let env = ProgramEnvironment::from_scope(self.body_scope(db));
        let base: Option<Vec<Option<BaseParameter>>> = self
            .overridden_method(db, &env)
            .filter(|base| base.signature(db).overloads.len() == 1)
            .map(|base| {
                base_raw_signature(db, base)
                    .parameters()
                    .iter()
                    .take_while(|parameter| parameter.is_positional())
                    .map(|parameter| {
                        Some(BaseParameter {
                            name: parameter.name()?.clone(),
                            positional_only: parameter.is_positional_only(),
                            underscore: parameter.is_repeated_underscore(),
                        })
                    })
                    .collect()
            });

        let index = semantic_index(db, self.program_file(db));
        let body_scope = self.body_scope(db).file_scope_id(db);
        lower_repeated_underscores(
            &slots,
            self.binds_first_parameter(db),
            base.as_deref(),
            |name| reads_from_enclosing_scope(index, body_scope, name),
            env.python_version(db) >= PythonVersion::PY38,
        )
    }

    /// basedpython: names of the pep 695 type parameters this definition
    /// reifies (declared `reified`, or referenced in a value position in the
    /// body), in declaration order. always empty outside basedpython files
    #[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
    pub(crate) fn reified_type_params(self, db: &'db dyn Db) -> Box<[ast::name::Name]> {
        let file = self.file(db);
        let source_type = file.source_type(db);
        if !source_type.is_basedpython() {
            return Box::default();
        }
        // the module has to come from *this* overload's python file, not from
        // `db.program_file(file)`. those differ for a vendored stub reached from a
        // pep 723 script: the script's program checks it at the script's version,
        // while a file with no system path falls back to the project's, and the node
        // below belongs to whichever one the body scope was built for
        let module = parsed_module(db, self.python_file(db)).load(db);
        let node = self.body_scope(db).node(db).expect_function().node(&module);
        crate::reified::reified_type_param_names(source_type, node).into_boxed_slice()
    }

    /// basedpython: reified type parameters that a call must supply a value
    /// for — these make explicit specialization mandatory at call sites. a
    /// parameter with a pep 696 default is excluded, and so are `*Ts` and
    /// `**Kwargs`: an unfilled variadic or pack binds empty, which is a
    /// complete answer rather than a missing one
    #[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
    pub(crate) fn reified_type_params_requiring_argument(
        self,
        db: &'db dyn Db,
    ) -> Box<[ast::name::Name]> {
        let reified = self.reified_type_params(db);
        if reified.is_empty() {
            return Box::default();
        }
        let module = parsed_module(db, self.python_file(db)).load(db);
        let node = self.body_scope(db).node(db).expect_function().node(&module);
        let Some(type_params) = node.type_params.as_deref() else {
            return Box::default();
        };
        type_params
            .type_params
            .iter()
            .filter(|param| {
                param.default().is_none()
                    && param.is_type_var()
                    && reified.contains(&param.name().id)
            })
            .map(|param| param.name().id.clone())
            .collect()
    }

    /// basedpython: the `local` / `once` modifiers on this function's parameters,
    /// read from its source span. Tracked so the AST / source dependency is
    /// memoized once per function rather than recomputed at each call site that
    /// inspects a `local` argument or a trailing block's `once`-ness.
    #[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
    pub(crate) fn callback_parameter_modifiers(
        self,
        db: &'db dyn Db,
    ) -> CallbackParameterModifiers {
        let file = self.file(db);
        let module = parsed_module(db, self.python_file(db)).load(db);
        let parameters = &self.node(db, file, &module).parameters;
        let source = source_text(db, file);

        // a `once` parameter is a `local` borrow with an extra obligation, so it
        // is "borrowed" too
        let borrowed = |parameter: &ast::Parameter| {
            let modifiers = parameter_modifiers(&source, parameter);
            modifiers.local || modifiers.once
        };
        let is_once = |parameter: &ast::Parameter| parameter_modifiers(&source, parameter).once;

        let last_bound = last_bound_parameter(parameters);
        let last_bound_once = last_bound.is_some_and(is_once);
        let last_bound_borrowed = last_bound.is_some_and(borrowed);
        let positional_borrowed = parameters
            .posonlyargs
            .iter()
            .chain(parameters.args.iter())
            .map(|param| borrowed(&param.parameter))
            .collect();
        let positional_once = parameters
            .posonlyargs
            .iter()
            .chain(parameters.args.iter())
            .map(|param| is_once(&param.parameter))
            .collect();
        let vararg_borrowed = parameters.vararg.as_deref().map(borrowed);
        let vararg_once = parameters.vararg.as_deref().map(is_once);
        let keyword_names = parameters
            .args
            .iter()
            .chain(parameters.kwonlyargs.iter())
            .map(|param| param.parameter.name.id.clone())
            .collect();
        let keyword_borrowed = parameters
            .args
            .iter()
            .chain(parameters.kwonlyargs.iter())
            .map(|param| borrowed(&param.parameter))
            .collect();
        let keyword_once = parameters
            .args
            .iter()
            .chain(parameters.kwonlyargs.iter())
            .map(|param| is_once(&param.parameter))
            .collect();
        let kwarg_borrowed = parameters.kwarg.as_deref().map(borrowed);
        let kwarg_once = parameters.kwarg.as_deref().map(is_once);

        CallbackParameterModifiers {
            last_bound_once,
            last_bound_borrowed,
            positional_borrowed,
            positional_once,
            vararg_borrowed,
            vararg_once,
            keyword_names,
            keyword_borrowed,
            keyword_once,
            kwarg_borrowed,
            kwarg_once,
        }
    }

    /// Returns true if this overload is decorated with `@staticmethod`, or if it is implicitly a
    /// staticmethod.
    fn is_staticmethod(self, db: &dyn Db) -> bool {
        self.has_known_decorator(db, FunctionDecorators::STATICMETHOD)
            || is_implicit_staticmethod(self.name(db))
    }

    /// Returns true if this overload is decorated with `@classmethod`, or if it is implicitly a
    /// classmethod.
    fn is_classmethod(self, db: &dyn Db) -> bool {
        self.has_known_decorator(db, FunctionDecorators::CLASSMETHOD)
            || is_implicit_classmethod(self.name(db))
    }

    /// basedpython: whether this overload is the getter of a `static let` property.
    /// Its implicit first parameter is the owning class, like a classmethod's, but
    /// the member it decorates is a descriptor rather than a bound method.
    fn takes_implicit_class_receiver(self, db: &dyn Db) -> bool {
        self.is_classmethod(db)
            || self.has_known_decorator(db, FunctionDecorators::BY_STATIC_PROPERTY)
    }

    /// Constructor methods are exempt from return type inference; see `return_type_inference.md`.
    fn is_exempt_from_return_type_inference(self, db: &'db dyn Db) -> bool {
        matches!(self.name(db).as_str(), "__new__" | "__init__")
            && self.body_scope(db).is_method_scope(db)
    }

    /// Returns true if this overload has an implicit `self` or `cls` receiver parameter.
    pub(crate) fn has_implicit_receiver(self, db: &'db dyn Db) -> bool {
        self.body_scope(db).is_method_scope(db) && !self.is_staticmethod(db)
    }

    /// basedpython: whether this method's first parameter is bound by the *receiver* rather than
    /// supplied as an argument.
    ///
    /// `__new__` is an implicit staticmethod, so it has no `self` and
    /// [`Signature::add_implicit_self_annotation`] leaves its `cls` alone — but construction
    /// still binds the class there, and nothing a call site writes lands in it. A parameter no
    /// caller fills is not a hole for one to fill.
    pub(crate) fn binds_first_parameter(self, db: &'db dyn Db) -> bool {
        self.body_scope(db).is_method_scope(db)
            && (!self.is_staticmethod(db) || is_implicit_staticmethod(self.name(db)))
    }

    pub(crate) fn node<'ast>(
        self,
        db: &dyn Db,
        file: File,
        module: &'ast ParsedModuleRef,
    ) -> &'ast ast::StmtFunctionDef {
        debug_assert_eq!(
            file,
            self.file(db),
            "OverloadLiteral::node() must be called with the same file as the one where \
            the function is defined."
        );

        self.body_scope(db).node(db).expect_function().node(module)
    }

    /// Iterate through the decorators on this function, returning the span of the first one
    /// that matches the given predicate.
    fn find_decorator_span(
        self,
        db: &'db dyn Db,
        predicate: impl Fn(Type<'db>) -> bool,
    ) -> Option<Span> {
        let definition = self.definition(db);
        let file = definition.file(db);
        self.node(
            db,
            file,
            &parsed_module(db, definition.python_file(db)).load(db),
        )
        .decorator_list
        .iter()
        .find(|decorator| {
            predicate(definition_expression_type(
                db,
                definition,
                &decorator.expression,
            ))
        })
        .map(|decorator| Span::from(file).with_range(decorator.range))
    }

    /// Iterate through the decorators on this function, returning the span of the first one
    /// that matches the given [`KnownFunction`].
    pub(super) fn find_known_decorator_span(
        self,
        db: &'db dyn Db,
        needle: KnownFunction,
    ) -> Option<Span> {
        self.find_decorator_span(db, |ty| {
            ty.as_function_literal()
                .is_some_and(|f| f.is_known(db, needle))
        })
    }

    /// Returns the [`FileRange`] of the function's name.
    pub(crate) fn focus_range(self, db: &dyn Db, module: &ParsedModuleRef) -> FileRange {
        FileRange::new(
            self.file(db),
            self.body_scope(db)
                .node(db)
                .expect_function()
                .node(module)
                .name
                .range,
        )
    }

    /// Returns the [`Definition`] of this function.
    ///
    /// ## Warning
    ///
    /// This uses the semantic index to find the definition of the function. This means that if the
    /// calling query is not in the same file as this function is defined in, then this will create
    /// a cross-module dependency directly on the full AST which will lead to cache
    /// over-invalidation.
    pub(super) fn definition(self, db: &'db dyn Db) -> Definition<'db> {
        let body_scope = self.body_scope(db);
        let index = semantic_index(db, body_scope.program_file(db));
        let node = function_node_ref(index, body_scope.file_scope_id(db));
        index.expect_single_definition(db, node)
    }

    /// Walk the preceding overload declarations, newest first.
    fn previous_overloads(self, db: &'db dyn Db) -> impl Iterator<Item = Self> + 'db {
        std::iter::successors(self.previous_overload_in_chain(db), move |current| {
            current.previous_overload_in_chain(db)
        })
    }

    /// Overload sets ending at different declarations share their earlier links.
    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, _, _, _| None,
        heap_size=ruff_memory_usage::heap_size,
    )]
    fn previous_overload_in_chain(self, db: &'db dyn Db) -> Option<OverloadLiteral<'db>> {
        let scope = self.body_scope(db);
        let file = scope.program_file(db);
        let module = parsed_module(db, file.python_file(db)).load(db);
        let index = semantic_index(db, file);
        let node = function_node_ref(index, scope.file_scope_id(db)).node(&module);
        self.previous_overload(db, index, node, index.expect_single_definition(db, node))
    }

    /// Find the previous overload using the declaration already available during inference.
    /// Keeping the binding out of the literal's identity lets importers reuse the function
    /// when an edit renumbers places in the enclosing scope.
    fn previous_overload(
        self,
        db: &'db dyn Db,
        index: &SemanticIndex<'db>,
        node: &ast::StmtFunctionDef,
        definition: Definition<'db>,
    ) -> Option<OverloadLiteral<'db>> {
        // The semantic model records a use for each function on the name node. This is used
        // here to get the previous function definition with the same name.
        let scope = definition.scope(db);
        let local_scope = scope.file_scope_id(db);
        // A loop can reach this same def from a previous iteration. An undecorated
        // def cannot be its own overload, and there is no other local binding.
        if node.decorator_list.is_empty()
            && index.scope(local_scope).kind().is_function_like()
            && index
                .place_table(local_scope)
                .symbol_by_name(node.name.as_str())
                .is_some_and(|symbol| symbol.is_local() && !symbol.is_reassigned())
        {
            return None;
        }
        let use_def = index.use_def_map(db, local_scope);
        let use_id = node.name.scoped_use_id(db, scope.program_file(db));

        let env = ProgramEnvironment::from_scope(scope);
        let Place::Defined(DefinedPlace {
            ty: previous_type,
            definedness: Definedness::AlwaysDefined,
            provenance,
            ..
        }) = place_from_bindings(db, &env, use_def.bindings_at_use(use_id)).place
        else {
            return None;
        };

        let previous_literal = match previous_type {
            Type::FunctionLiteral(previous_type) => previous_type.literal(db),
            Type::Callable(_) => {
                let definition = provenance.definition()?;
                infer_definition_types(db, definition)
                    .function_type(definition)?
                    .literal(db)
            }
            _ => return None,
        };
        let previous_overload = previous_literal.last_definition;
        if !previous_overload.is_overload(db) {
            return None;
        }

        // These can both happen in edge cases where a definition created with a `def`
        // statement shadows a non-`def` symbol with the same name.
        if previous_overload.name(db) != self.name(db) {
            return None;
        }
        if previous_overload.definition(db).scope(db) != scope {
            return None;
        }

        Some(previous_overload)
    }

    /// Typed internally-visible signature for this function.
    ///
    /// This represents the annotations on the function itself, unmodified by decorators and
    /// overloads.
    ///
    /// ## Warning
    ///
    /// For definitions without `@overload`, this calls [`Self::raw_signature`] directly. A query
    /// in another module then depends on the full AST of the defining file, so even unrelated
    /// edits to that file can invalidate the query.
    pub(crate) fn signature(self, db: &'db dyn Db) -> Signature<'db> {
        let mut signature = if self.is_overload(db) {
            self.public_overload_signature(db).clone()
        } else {
            self.raw_signature(db, ReturnCallableTypeVarScope::Public)
        };

        if self.returns_coroutine(db) {
            let index = semantic_index(db, self.body_scope(db).program_file(db));
            let env = ProgramEnvironment::from_program(index.program);
            signature.return_ty = signature.return_ty.wrap_in_coroutine(db, &env);
        }

        signature
    }

    /// basedpython-ui: [`Self::signature`] with the keyword parameters `@composable` adds, as
    /// the function's callers see it
    ///
    /// `@composable` is declared `[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context site:
    /// CallSite) -> R`. applying that would leave a callable type, which has lost the function's
    /// `once` blocks and its definition, so what it adds is read off the declaration instead and
    /// the function stays the function it was written as
    pub(super) fn composable_signature(self, db: &'db dyn Db) -> Signature<'db> {
        let signature = self.signature(db);
        let added = self.composable_parameters(db);
        if added.is_empty() {
            signature
        } else {
            signature.with_keyword_suffix(db, added)
        }
    }

    /// basedpython-ui: the keyword parameters `@composable` adds to this function, empty when it
    /// is not a composable or the decorator adds none
    pub(super) fn composable_parameters(self, db: &'db dyn Db) -> Vec<Parameter<'db>> {
        if !self.has_known_decorator(db, FunctionDecorators::COMPOSABLE) {
            return Vec::new();
        }
        let module = parsed_module(db, self.python_file(db)).load(db);
        let function = self.body_scope(db).node(db).expect_function().node(&module);
        let decorators = function_known_decorators(db, self.definition(db));
        function
            .decorator_list
            .iter()
            .filter_map(|decorator| decorators.expression_type(&decorator.expression))
            .filter_map(Type::as_function_literal)
            .filter(|decorator| decorator.is_known(db, KnownFunction::BasedpythonUiComposable))
            .flat_map(|decorator| decorator.signature(db).keyword_parameters_added_to_pack(db))
            .cloned()
            .collect()
    }

    /// basedpython: whether a call to this function returns a coroutine of what its body
    /// returns, as an `async def` that is not an asynchronous generator does
    fn returns_coroutine(self, db: &'db dyn Db) -> bool {
        self.kind(db) == FunctionExecutionKind::Coroutine
    }

    /// basedpython: the signatures a `decorator def` is called with, if this is one.
    ///
    /// A `decorator def` declares one function and is applied in two shapes — `@d`, which hands it
    /// the decorated function, and `@d(option=...)`, which hands it the options and decorates with
    /// what it returns. The lowering writes an overload for each, and this is the same pair.
    ///
    /// `None` for a `decorator def` the lowering refuses: one inside a class body, or one whose
    /// parameters are not a decorated function followed by options with defaults. Its declared
    /// signature stands there, as it did before.
    fn decorator_keyword_signatures(self, db: &'db dyn Db) -> Option<[Signature<'db>; 2]> {
        let scope = self.body_scope(db);
        let program_file = self.program_file(db);
        let module = parsed_module(db, program_file.python_file(db)).load(db);
        let function_node = scope.node(db).expect_function().node(&module);
        if !is_decorator_keyword_def(function_node) {
            return None;
        }
        let index = semantic_index(db, program_file);
        if index
            .ancestor_scopes(scope.file_scope_id(db))
            .skip(1)
            .any(|(_, ancestor)| ancestor.kind().is_class())
        {
            return None;
        }
        Signature::decorator_keyword_overloads(
            db,
            &self.signature(db),
            &self.raw_signature(db, ReturnCallableTypeVarScope::Lexical),
            self.definition(db),
        )
    }

    /// Returns the effective signatures of this overload after applying decorators.
    fn decorated_signatures(
        self,
        db: &'db dyn Db,
    ) -> impl Iterator<Item = Signature<'db>> + Clone + 'db {
        match binding_type(db, self.definition(db)) {
            Type::Callable(callable) => {
                Either::Left(callable.signatures(db).overloads.iter().cloned())
            }
            _ => Either::Right(std::iter::once(self.composable_signature(db))),
        }
    }

    /// An overload's signature is used both to validate its declaration and to
    /// assemble the callable. The individual declaration can also occur in more
    /// than one overload set.
    #[salsa::tracked(
        returns(ref),
        cycle_initial=|_, _, _, _| Signature::bottom(),
        heap_size=ruff_memory_usage::heap_size,
    )]
    pub(super) fn public_overload_signature(self, db: &'db dyn Db) -> Signature<'db> {
        self.raw_signature(db, ReturnCallableTypeVarScope::Public)
    }

    /// the [raw signature](Self::raw_signature) of this function short of the return type it
    /// recovers: every parameter with the type it is written with or takes from elsewhere, and the
    /// return type only when one is written (or an untyped property's initialiser declares it)
    ///
    /// a parameter's type never depends on what the body returns, so whatever reads a parameter
    /// of this function from inside its body — the parameter's own definition, the default it
    /// inherits, a type variable or `ParamSpec` of its signature that the body names — reads it
    /// from here rather than from the raw signature. through the raw signature, inferring the body
    /// would depend on the return type recovered from that same body, and every such body would be
    /// a cycle through itself
    #[salsa::tracked(
        returns(ref),
        cycle_initial=|_, _, _, _, _| Signature::bottom(),
        heap_size=ruff_memory_usage::heap_size,
    )]
    pub(super) fn parameter_signature(
        self,
        db: &'db dyn Db,
        return_callable_typevar_scope: ReturnCallableTypeVarScope,
    ) -> Signature<'db> {
        /// `self` or `cls` can be implicitly positional-only if:
        /// - It is a method AND
        /// - No parameters in the method use PEP-570 syntax AND
        /// - It is not a `@staticmethod` AND
        /// - `self`/`cls` is not explicitly positional-only using the PEP-484 convention AND
        /// - Either the next parameter after `self`/`cls` uses the PEP-484 convention,
        ///   or the enclosing class is a `Protocol` class
        fn has_implicitly_positional_only_first_param<'db>(
            db: &'db dyn Db,
            literal: OverloadLiteral<'db>,
            node: &ast::StmtFunctionDef,
            scope: FileScopeId,
            index: &SemanticIndex,
        ) -> bool {
            let parameters = &node.parameters;

            if !parameters.posonlyargs.is_empty() {
                return false;
            }

            let Some(first_param) = parameters.args.first() else {
                return false;
            };

            if first_param.uses_pep_484_positional_only_convention() {
                return false;
            }

            if literal.is_staticmethod(db) && literal.name(db) != "__new__" {
                return false;
            }

            let Some(class_definition) = index.class_definition_of_method(db, scope) else {
                return false;
            };

            // `self` and `cls` are always positional-only if the next parameter uses the
            // PEP-484 convention.
            if parameters
                .args
                .get(1)
                .is_some_and(ParameterWithDefault::uses_pep_484_positional_only_convention)
            {
                return true;
            }

            // If there isn't any parameter other than `self`/`cls`,
            // or there is but it isn't using the PEP-484 convention,
            // then `self`/`cls` are only implicitly positional-only if
            // it is a protocol class.
            original_class_type(db, class_definition)
                .map(|class_literal| class_literal.default_specialization(db))
                .is_some_and(|class| class.is_protocol(db))
        }

        let scope = self.body_scope(db);
        let index = semantic_index(db, scope.program_file(db));
        let env = &ProgramEnvironment::from_program(index.program);
        let module = parsed_module(db, index.python_file).load(db);
        let file_scope_id = scope.file_scope_id(db);
        let function_stmt_node = function_node_ref(index, file_scope_id).node(&module);
        let definition = index.expect_single_definition(db, function_stmt_node);
        let pep695_ctx = function_stmt_node
            .type_params
            .as_ref()
            .and_then(|type_params| {
                GenericContext::from_type_params(db, index, definition, type_params)
            });

        let has_implicitly_positional_first_parameter = has_implicitly_positional_only_first_param(
            db,
            self,
            function_stmt_node,
            file_scope_id,
            index,
        );

        let lowered_parameters = match self.repeated_underscores(db) {
            Some(Ok(lowering)) => {
                let source = source_text(db, self.file(db));
                let slots = parameter_slots(&function_stmt_node.parameters);
                Some(LoweredParameters::new(
                    lowering,
                    &slots,
                    WrittenNames::new(source.as_str()),
                ))
            }
            _ => None,
        };

        let mut raw_signature = Signature::from_function(
            db,
            env,
            pep695_ctx,
            definition,
            function_stmt_node,
            has_implicitly_positional_first_parameter,
            return_callable_typevar_scope,
            lowered_parameters.as_ref(),
        );

        let generic_context = raw_signature.generic_context;
        raw_signature.add_implicit_self_annotation(db, env, || {
            let is_staticmethod = self.is_staticmethod(db);
            let is_dunder_new = self.name(db) == "__new__";
            if is_staticmethod && !is_dunder_new {
                return None;
            }

            // We have not yet added an implicit annotation to the `self` parameter, so any
            // typevars that currently appear in the method's generic context come from explicit
            // annotations.
            //
            // basedpython: what the module's stub declares for the method counts as written here,
            // so a stub that says `-> Self` makes the receiver the `Self` its callers solve
            let method_has_explicit_self = generic_context
                .is_some_and(|context| context.variables(db).any(|v| v.typevar(db).is_self(db)))
                || (!self.is_overload(db) && stub_names_self(db, env, definition));

            let class_scope_id = definition.scope(db);
            let class_scope = index.scope(class_scope_id.file_scope_id(db));
            let class_node = class_scope.node().as_class()?;
            let class_def = index.expect_single_definition(db, class_node);
            let class_literal = original_class_type(db, class_def)?;

            // basedpython: an extension method's `self` is a `Self` bounded by the
            // *extended* type (see `typing_self`), so it always needs the typevar. an
            // extension of something that is not a class extends nothing, and `invalid-extension`
            // has already said so, so its `self` is left gradual
            let class_is_extension = match class_literal {
                ClassLiteral::Static(static_literal) if static_literal.is_extension(db) => {
                    crate::types::extensions::body_view_class(db, static_literal)?;
                    true
                }
                _ => false,
            };
            let class_is_generic = class_literal.generic_context(db).is_some();
            let class_is_fallback = class_literal
                .known(db)
                .is_some_and(KnownClass::is_fallback_class);

            // Normally we implicitly annotate `self` or `cls` with `Self` or `type[Self]`, and
            // create a `Self` typevar that we then have to solve for whenever this method is
            // called. As an optimization, we can skip creating that typevar in certain situations:
            //
            //   - The method cannot use explicit `Self` in any other parameter annotations,
            //     or in its return type. If it does, then we really do need specialization
            //     inference at each call site to see which specific instance type should be
            //     used in those other parameters / return type.
            //
            //   - The class cannot be generic. If it is, then we might need an actual `Self`
            //     typevar to help carry through constraints that relate the instance type to
            //     other typevars in the method signature.
            //
            //   - The class cannot be a "fallback class". A fallback class is used like a mixin,
            //     and so we need specialization inference to determine the "real" class that the
            //     fallback is augmenting. (See KnownClass::is_fallback_class for more details.)
            //
            // We cannot skip creating `Self` if return type inference is active. Otherwise, a function
            // like `def method(self): return self`, that has an inferred return type of `Self`, would
            // not be generic.
            let return_type_inference_is_active = function_stmt_node.returns.is_none()
                && infers_return_types(db, self.file(db))
                && !self.is_exempt_from_return_type_inference(db);

            if method_has_explicit_self
                || class_is_generic
                || class_is_fallback
                || class_is_extension
                || return_type_inference_is_active
            {
                let scope_id = definition.scope(db);
                let typevar_binding_context = Some(definition);
                let index = semantic_index(db, scope_id.program_file(db));
                let class = nearest_enclosing_class(db, index, scope_id).unwrap();

                let typing_self = typing_self(db, scope_id, typevar_binding_context, class.into())
                    .expect(
                        "We should always find the surrounding class \
                     for an implicit self: Self annotation",
                    );

                if self.takes_implicit_class_receiver(db) || is_dunder_new {
                    Some(SubclassOfType::from(
                        db,
                        env,
                        SubclassOfInner::TypeVar(typing_self),
                    ))
                } else {
                    Some(Type::TypeVar(typing_self))
                }
            } else {
                // If skip creating the typevar, we use "instance of class" or "subclass of
                // class" as the implicit annotation instead.
                if self.takes_implicit_class_receiver(db) || is_dunder_new {
                    Some(SubclassOfType::from(
                        db,
                        env,
                        SubclassOfInner::Class(ClassType::NonGeneric(class_literal)),
                    ))
                } else {
                    Some(class_literal.to_non_generic_instance(db, env))
                }
            }
        });

        // basedpython: an untyped property with an initialiser is held to the type that
        // initialiser declares as though it were written — see `property_initialiser_type`. so it
        // counts as written for every source below, which only fill in what the source left out
        let property_type = self.property_initialiser_type(db);
        let is_property_getter = function_stmt_node.property_construct_range().is_some();
        if let Some(property_type) = property_type {
            if is_property_getter {
                raw_signature.return_ty = property_type;
            } else if let Some(value) = function_stmt_node.parameters.args.get(1) {
                raw_signature
                    .declare_unannotated_parameter(&value.parameter.name.id, property_type);
            }
        }

        // basedpython: if this is the implementation of an overloaded function
        // (i.e. preceded by `@overload` stubs), infer unannotated parameter
        // types from the union of the sibling overloads. this lets `def foo(i)`
        // after `def foo(i: str) -> int` and `def foo(i: int) -> str` see `i` as
        // `str | int`. the return type is `return_type_source`'s to decide
        if !self.is_overload(db)
            && let Some(previous) = self.previous_overload_in_chain(db)
        {
            let (overload_list, _) = previous.overloads_and_implementation(db);
            if !overload_list.is_empty() {
                let binds_receiver = self.binds_first_parameter(db);
                let overload_sigs: Vec<(Signature<'db>, bool)> = overload_list
                    .iter()
                    .map(|ol| {
                        let signature = ol
                            .parameter_signature(db, ReturnCallableTypeVarScope::Public)
                            .clone();
                        (signature, binds_receiver)
                    })
                    .collect();
                // an implementation is read against its overloads' own type variables, which a
                // call through any one of them solves: `def f[T](x: T)` gives the `x` of the
                // implementation the type `T@f`
                raw_signature.inherit_unannotated_parameters(
                    db,
                    env,
                    &overload_sigs,
                    binds_receiver,
                    |_| true,
                );
            }
        }

        // basedpython: a function its module's stub declares takes the parameter types the stub
        // gives it, as the implementation of overloads takes its overloads': a parameter the
        // stub overloads is the union of what each overload says. an `@overload` of the runtime
        // module's own declares its signature itself, and only its implementation is the
        // stub's. the stub speaks for this very function, so it comes before the method it
        // overrides. the stub's types are read in this module's terms, its classes as this
        // module's and its type variables as this function's own; see `stub_implementation`
        if !self.is_overload(db)
            && let Some(stub_signatures) = stub_signatures(db, definition).as_deref()
        {
            if raw_signature.has_inherited_annotations_to_fill() {
                let sources: Vec<(Signature<'db>, bool)> = stub_signatures
                    .iter()
                    .map(|stub_signature| {
                        (
                            stub_signature.signature.clone(),
                            stub_signature.binds_receiver,
                        )
                    })
                    .collect();
                raw_signature.inherit_unannotated_parameters(
                    db,
                    env,
                    &sources,
                    self.binds_first_parameter(db),
                    |_| true,
                );
            }
            // a type variable of the stub's function is this function's now, so this function is
            // generic over it wherever its parameters or the return type it takes from the stub
            // name it
            let stub_return = (function_stmt_node.returns.is_none()
                && self.previous_overload_in_chain(db).is_none())
            .then(|| stub_return_type(db, env, definition, function_stmt_node.is_async))
            .flatten();
            raw_signature.bind_type_variables_of(db, env, definition, stub_return);
        }

        // basedpython: an unannotated method inherits its parameter types from the methods it
        // overrides, so `def m(self, a)` over `def m(self, a: int)` sees `a: int`. a constructor
        // is not held to the signature of the one it overrides, since a subclass's constructor
        // takes what that subclass needs, so it inherits nothing. the recovery of a return type
        // draws on the nearest overridden method; see `return_type_source`
        if infers_unannotated_signatures(db, self.file(db))
            && !is_constructor_like_method(self.name(db))
            && raw_signature.has_inherited_annotations_to_fill()
            && self.takes_types_of_overridden(db)
            && let Some(sources) = self.overridden_parameter_sources(db, env)
        {
            // a type variable this method can see is one bound by its class or a scope around
            // that. anything else an inherited type mentions belongs to a base method
            let visible: Vec<BindingContext<'db>> =
                enclosing_binding_contexts(db, index, definition.scope(db).file_scope_id(db))
                    .collect();
            raw_signature.inherit_unannotated_parameters(
                db,
                env,
                &sources,
                self.binds_first_parameter(db),
                |context| visible.contains(&context),
            );
        }

        // basedpython: a method's defaults are part of what it declares, so an override that
        // re-declares a parameter without one takes the base's: `def f(self, a)` over
        // `def f(self, a=1)` is still callable as `f()`. unlike the annotation inheritance above
        // this is a language rule rather than a recovery, so it holds whatever
        // `infer-unannotated-signatures` is set to — but only in a basedpython file, since python
        // itself does not carry a default across an override and the lowering is what makes it
        // true at runtime
        //
        // a vendored stub is the exception: it is typeshed's description of python's standard
        // library written as basedpython, and describes modules no lowering ever touched. an
        // override there that leaves a default out is python's override, which drops it, and
        // basedpython has no way to spell that, so the rule does not apply there: tkinter's
        // `OptionMenu.__init__(self, master, ...)` does not take `Menubutton`'s `master=None`
        if self.file(db).source_type(db).is_basedpython()
            && !self.file(db).path(db).is_vendored_path()
            && raw_signature.has_inheritable_defaults_to_fill(self.binds_first_parameter(db))
            && let Some(base) = self.overridden_method(db, env)
            && base.signature(db).overloads.len() == 1
        {
            raw_signature.inherit_defaults_from(db, env, base_raw_signature(db, base));
        }

        // basedpython: `@d` on `def f(i)` hands `f` straight to `d`, so a parameter left
        // unannotated takes its type from the callable `d` declares it accepts — the same context
        // that types the parameters of `d(lambda i: ...)`. this runs after the sources that say
        // something about this parameter in particular (a sibling overload, an overridden base)
        // and before the anonymous hole, which stands in only where nothing else answered
        if !function_stmt_node.is_trailing_lambda
            && raw_signature.has_inherited_annotations_to_fill()
            && let Some(expected) = self.decorated_as_signature(db, env, function_stmt_node)
        {
            raw_signature.inherit_unannotated_from_callable(db, env, &expected);
        }

        // basedpython: a parameter nothing else typed opens an anonymous type parameter, so
        // that what a call passes in stays connected to what it gets back
        if infers_unannotated_signatures(db, self.file(db)) {
            raw_signature.open_unannotated_parameter_holes(
                db,
                env,
                definition,
                self.binds_first_parameter(db),
            );
        }

        raw_signature
    }

    /// typed internally-visible "raw" signature for this function.
    /// that is, the return types of async functions are not wrapped in `CoroutineType[...]`.
    /// the `return_callable_typevar_scope` controls whether type variables that only appear in a
    /// return-position `Callable` stay bound to the function or move to the returned callable
    ///
    /// this is [`Self::parameter_signature`] with the return type that is not written filled in,
    /// which can mean inferring the function's body
    ///
    /// ## Warning
    ///
    /// this uses the semantic index to find the definition of the function. this means that if the
    /// calling query is not in the same file as this function is defined in, then this will create
    /// a cross-module dependency directly on the full AST which will lead to cache
    /// over-invalidation
    pub(super) fn raw_signature(
        self,
        db: &'db dyn Db,
        return_callable_typevar_scope: ReturnCallableTypeVarScope,
    ) -> Signature<'db> {
        let env = &ProgramEnvironment::from_scope(self.body_scope(db));
        let mut raw_signature = self
            .parameter_signature(db, return_callable_typevar_scope)
            .clone();

        // basedpython: a return type nobody wrote is drawn from the first source that supplies
        // one; see `return_type_source`. the body is the last of them, and recovering from it
        // takes the union of what it returns, and `None` when it can also fall off the end
        let mut reads_body_for_guards = false;
        match self.return_type_source(db, env, false, |base| {
            Self::overridden_return_type(db, env, base, self.returns_coroutine(db))
        }) {
            ReturnTypeSource::Overridden(ty)
            | ReturnTypeSource::Overloads(ty)
            | ReturnTypeSource::Stub(ty) => {
                raw_signature.return_ty = ty;
            }
            ReturnTypeSource::Body => {
                raw_signature.return_ty =
                    if self.has_known_decorator(db, FunctionDecorators::TYPE_FN) {
                        // the return type of a `type def` is the type an application of it has
                        returned_type(db, self).unwrap_or_else(Type::unknown)
                    } else {
                        inferred_return_type(db, self)
                    };

                // basedpython: a returned expression says more than its own type does —
                // `return a is int` tells every caller what a truthy result means about the
                // argument. That reading is recovered beside the return type and only where it
                // is: a base's return type stands for its overrides, so a body that answered
                // nothing about the return type answers nothing about the narrowing either
                let guards = inferred_predicate_guards(db, self);
                if !guards.is_empty() {
                    let type_is_parameter = raw_signature
                        .implicitly_narrowed_parameter(self.has_implicit_receiver(db))
                        .cloned();
                    if let Some(narrowed) =
                        Self::symmetric_guard_type(db, env, guards, type_is_parameter.as_ref())
                    {
                        raw_signature.return_ty = TypeIsType::from_type_expression(db, narrowed);
                    }
                    raw_signature.narrowing_guards.clone_from(guards);
                }
                reads_body_for_guards = true;
            }
            ReturnTypeSource::Written
            | ReturnTypeSource::PropertyInitialiser(_)
            | ReturnTypeSource::Gradual => {}
        }

        // basedpython: a body that hands back nothing makes assertions instead of predicates, and
        // an override makes the assertions of the method it overrides. neither is worked out
        // here — see [`DeferredAssertions`]
        let from_body = reads_body_for_guards && may_recover_assertions(db, self);
        if from_body || self.may_inherit_assertions(db) {
            raw_signature.deferred_assertions = Some(DeferredAssertions {
                function: self,
                from_body,
            });
        }

        raw_signature.name_implicitly_narrowed_parameter(self.has_implicit_receiver(db));

        // basedpython: what a call raises is worked out only where a callable type with a
        // `raises` clause asks — see [`SignatureRaises`]
        if crate::types::exceptions::tracks_exceptions(db, self.file(db)) {
            raw_signature.raises = SignatureRaises::Function(self);
        }

        raw_signature
    }

    /// basedpython: the `T` for which a recovered guard set says exactly what `TypeIs[T]` says.
    ///
    /// One place narrowed to `T` where the call is truthy and to everything but `T` where it is
    /// falsy is exactly what `TypeIs[T]` means, so a return type recovered that way is written
    /// that way: the narrowing is then visible in the type, and a result held in a variable
    /// carries it to wherever that variable is tested.
    ///
    /// A guard set that says anything else — two places narrowed, or one side narrowed and not
    /// the other — has no such spelling, and stays on the signature alone. so does one about any
    /// place but `type_is_parameter`, the one a `TypeIs` narrows: the type is read without the
    /// signature wherever it goes — through a decorator typed `Callable[P, R]`, say — and there it
    /// would be about the first argument
    fn symmetric_guard_type(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        guards: &[NarrowingGuard<'db>],
        type_is_parameter: Option<&Name>,
    ) -> Option<Type<'db>> {
        let [guard] = guards else {
            return None;
        };
        if !guard.members.is_empty() || type_is_parameter != Some(&guard.name) {
            return None;
        }
        guard.kind.symmetric_narrowing(db, env)
    }

    /// basedpython: the callable that the innermost applied decorator declares this function to
    /// be.
    ///
    /// `@d` on `def f(...)` hands the undecorated `f` to `d`, so the parameter that `d` receives it
    /// as says what shape the function it is given is expected to have. Only the innermost
    /// decorator sees the undecorated function; the ones outside it see whatever the one below
    /// returned.
    ///
    /// `None` whenever nothing usable is declared: the decorator is overloaded or not inspectable,
    /// the parameter it receives the function as is not a plain positional one, or the type of that
    /// parameter is not a single non-overloaded callable.
    fn decorated_as_signature(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        function_stmt_node: &ast::StmtFunctionDef,
    ) -> Option<Signature<'db>> {
        let decorator = self.innermost_applied_decorator(db, function_stmt_node)?;
        let decorator_callable = decorator.try_upcast_to_callable(db, env)?.exactly_one()?;
        // a decoration calls the decorator with the function as its one positional argument, so an
        // overload that cannot be called that way is never the one it picks. when more than one
        // can be, which of them a decoration picks is decided by the types — that is, by the very
        // type this is trying to fill in
        let decoration = CallArguments::positional([Type::unknown()]);
        let bindings = Type::Callable(decorator_callable)
            .bindings(db, env)
            .match_parameters(db, env, &decoration);
        let mut matching = bindings.single_element()?.matching_overloads();
        let (Some((index, _)), None) = (matching.next(), matching.next()) else {
            return None;
        };
        let signatures = decorator_callable.signatures(db);
        let decorator_signature = signatures.overloads.get(index)?;
        let decorated = decorator_signature.parameters().iter().next()?;
        if !decorated.is_positional() {
            return None;
        }
        let expected = match decorated.annotated_type() {
            // a callback protocol describes a function shape just as directly as a callable type
            // does, and is the only one of the two that can spell a keyword-only parameter
            expected @ (Type::ProtocolInstance(_) | Type::NominalInstance(_)) => {
                expected.try_upcast_to_callable(db, env)?.exactly_one()?
            }
            // the parameter is often declared optional — `property`'s `fget` is
            // `Callable[[Any], Any] | None` — and what a decoration passes it is the callable
            expected => expected
                .filter_union(db, env, Type::is_callable_type)
                .as_callable()?,
        };
        let [expected_signature] = expected.signatures(db).overloads.as_slice() else {
            return None;
        };
        Some(expected_signature.clone())
    }

    /// basedpython: the type of the innermost decorator that is applied to this function.
    ///
    /// A basedpython modifier keyword (`private def f()`) parses as a synthetic decorator that is
    /// not a decoration at all, and a decorator that is recorded as a flag instead of being applied
    /// (`@overload`, `@final`, `@staticmethod`) leaves the function's type as it was. Neither
    /// changes what the decorator written above it is handed, so neither stands between this
    /// function and the decorator that does decorate it.
    fn innermost_applied_decorator(
        self,
        db: &'db dyn Db,
        function_stmt_node: &ast::StmtFunctionDef,
    ) -> Option<Type<'db>> {
        let decorators = function_known_decorators(db, self.definition(db));
        for decorator in function_stmt_node.decorator_list.iter().rev() {
            let decorator_ty = decorators.expression_type(&decorator.expression)?;

            // a synthetic marker is a keyword rather than a reference to anything, and resolves to
            // `Unknown` for that reason. `Unknown` on a written `@…` is a decorator that could not
            // be resolved, and what *that* hands on is anyone's guess, so it does hide the
            // decorator above it
            let is_marker =
                matches!(&decorator.expression, ast::Expr::Name(name) if name.ctx.is_invalid());
            if is_marker && decorator_ty.is_unknown() {
                continue;
            }

            // the static-property marker is the one flag that is also applied: the flag says only
            // how the getter's receiver is typed, while the descriptor it resolves to is the
            // member's actual type
            if !FunctionDecorators::from_decorator_type(db, decorator_ty)
                .difference(FunctionDecorators::BY_STATIC_PROPERTY)
                .is_empty()
            {
                continue;
            }

            return Some(decorator_ty);
        }
        None
    }

    /// basedpython: the return type this function would have if its return annotation were
    /// deleted.
    ///
    /// The body is the one source not computed here. It reads the function's own scope
    /// inference, and the `redundant-return-annotation` lint calls this from inside that very
    /// inference, so the caller supplies it.
    pub(crate) fn return_type_without_annotation(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        from_body: impl FnOnce() -> Type<'db>,
    ) -> Type<'db> {
        match self.return_type_source(db, env, true, |base| {
            Self::overridden_return_type(db, env, base, self.returns_coroutine(db))
        }) {
            ReturnTypeSource::PropertyInitialiser(ty)
            | ReturnTypeSource::Overridden(ty)
            | ReturnTypeSource::Overloads(ty)
            | ReturnTypeSource::Stub(ty) => ty,
            ReturnTypeSource::Body => from_body(),
            ReturnTypeSource::Written | ReturnTypeSource::Gradual => Type::unknown(),
        }
    }

    /// basedpython: where this function's return type comes from, in the order every reader of
    /// it consults the sources: [`OverloadLiteral::raw_signature`], which builds the signature;
    /// [`OverloadLiteral::return_type_without_annotation`], which the
    /// `redundant-return-annotation` lint compares an annotation against; and the reading of
    /// whether a call to the function can return (`normal_completion`)
    ///
    /// the stub of the function's module, where it declares the function, answers ahead of the
    /// method it overrides and the function's body, unless the module overloads the function
    /// itself: see `stub_implementation`
    ///
    /// `without_annotation` answers for the function as though its return annotation were
    /// deleted. `overridden` says what the method this one overrides supplies. the signature and
    /// the lint read the base's signature for that; whether a call can return is answered without
    /// recovering any return type, so that reading says what it can of the base without one
    ///
    /// the body is not read when a base answers. that includes a base whose answer cannot be
    /// copied, because it is overloaded or in terms of its own type variables: the body must not
    /// answer differently from the base, so the return type stays gradual. a narrowing return
    /// type is not copied at all. it is a claim about what the base's body tests, so an override
    /// that tests something else — or nothing — would be handed a claim it does not make, and
    /// every call through it would narrow on the strength of it. that one is left to the
    /// override's own body
    ///
    /// `__new__`'s return type is not read off its body. construction reads it structurally — it
    /// decides whether the result is an instance and so whether `__init__` runs at all — and the
    /// usual body, `return super().__new__(cls)`, does not currently describe one:
    /// `object.__new__(cls)` solves to `Never`
    pub(crate) fn return_type_source(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        without_annotation: bool,
        overridden: impl FnOnce(FunctionType<'db>) -> OverriddenReturnType<'db>,
    ) -> ReturnTypeSource<'db> {
        let header = self.header(db);
        if header.is_asserts_return
            || (!without_annotation && self.has_explicit_return_annotation(db))
        {
            return ReturnTypeSource::Written;
        }
        if header.form == FunctionForm::PropertyGetter
            && let Some(property_type) = self.property_initialiser_type(db)
        {
            return ReturnTypeSource::PropertyInitialiser(property_type);
        }

        // basedpython: the stub of the module speaks for this very function, ahead of anything
        // it overrides or infers. overloads the module writes itself speak for their
        // implementation, as they do for its parameters
        if !self.is_overload(db)
            && self.previous_overload_in_chain(db).is_none()
            && let Some(stub_return) =
                stub_return_type(db, env, self.definition(db), header.is_async)
        {
            return ReturnTypeSource::Stub(stub_return);
        }

        let infers = infers_return_types(db, self.file(db));
        let base = if infers && self.takes_types_of_overridden(db) {
            self.overridden_method(db, env)
                .map_or(OverriddenReturnType::NotOverridden, overridden)
        } else {
            OverriddenReturnType::NotOverridden
        };
        if let OverriddenReturnType::Declared(base_return) = base
            && !matches!(base_return, Type::TypeIs(_) | Type::TypeGuard(_))
        {
            return ReturnTypeSource::Overridden(base_return);
        }

        if !self.is_overload(db)
            && let Some(previous) = self.previous_overload_in_chain(db)
        {
            let (overload_list, _) = previous.overloads_and_implementation(db);
            if !overload_list.is_empty() {
                // a call to the implementation gives what a call to an overload gives, which for
                // an `async def` overload is its coroutine. an implementation that is itself
                // `async` wraps its own result, so it takes what those coroutines resolve to
                let returned = UnionType::from_elements(
                    db,
                    env,
                    overload_list.iter().map(|overload| {
                        if header.is_async {
                            overload
                                .raw_signature(db, ReturnCallableTypeVarScope::Public)
                                .return_ty
                        } else {
                            overload.signature(db).return_ty
                        }
                    }),
                );
                if !returned.is_unknown() {
                    return ReturnTypeSource::Overloads(returned);
                }
            }
        }

        if !infers || self.name(db) == "__new__" || base == OverriddenReturnType::Inexpressible {
            return ReturnTypeSource::Gradual;
        }
        ReturnTypeSource::Body
    }

    /// basedpython: what the method `base` says its return type is, as it would stand for the
    /// return type of a method that overrides it and writes none
    ///
    /// `def __len__(self): ...` under `Collection.__len__` returns `int`, not the `None` that
    /// running its placeholder body would give. this reads `base`'s whole signature, so a base
    /// that writes no return type either supplies the one it recovers in turn
    ///
    /// an override that `returns_coroutine` returns a coroutine of what its body returns, so what
    /// stands for that is what awaiting a call to `base` gives: `str` under
    /// `async def m(self) -> str`, and `int` under `def m(self) -> Awaitable[int]`
    fn overridden_return_type(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        base: FunctionType<'db>,
        returns_coroutine: bool,
    ) -> OverriddenReturnType<'db> {
        let [public] = base.signature(db).overloads.as_slice() else {
            // which type an overloaded base returns depends on the arguments, so there is no one
            // type to copy
            return OverriddenReturnType::Inexpressible;
        };
        let signature = base_raw_signature(db, base);
        // a `bool` the base's body was recovered to test a place with is a claim about that body,
        // as a `TypeIs` is, so an override answers it with what its own body tests
        if signature
            .narrowing_guards
            .iter()
            .any(|guard| matches!(guard.kind, NarrowingGuardKind::InferredPredicate { .. }))
        {
            return OverriddenReturnType::NotOverridden;
        }
        if !returns_coroutine {
            return OverriddenReturnType::of(db, env, signature.return_ty);
        }
        match public.return_ty.try_await(db, env) {
            Ok(awaited) => OverriddenReturnType::of(db, env, awaited),
            // the base returns nothing a coroutine could stand for, so no result of the
            // override's body does either
            Err(_) => OverriddenReturnType::Inexpressible,
        }
    }

    /// basedpython: how to name the method this one overrides, for a diagnostic about it.
    pub(crate) fn overridden_method_display(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<String> {
        let base = self.overridden_method(db, env)?;
        let base = base.literal(db).last_definition;
        let definition = base.definition(db);
        let index = semantic_index(db, definition.program_file(db));
        let class = index
            .scope(definition.scope(db).file_scope_id(db))
            .node()
            .as_class()
            .map(|class| {
                class
                    .node(&parsed_module(db, base.python_file(db)).load(db))
                    .name
                    .to_string()
            });
        Some(match class {
            Some(class) => format!("{class}.{name}", name = base.name(db)),
            None => base.name(db).to_string(),
        })
    }

    /// basedpython: the assertions the method this one overrides makes about its parameters.
    ///
    /// A call through the base narrows on the strength of what the base asserts, and the value it
    /// is called on may be an instance of this class, so an override has to make the same
    /// assertion. It carries here — a caller of the override narrows by it too — and the
    /// override's body is checked against it, which is where an override that does not establish
    /// it is reported.
    ///
    /// The guard names a parameter of the base by name, and an override is free to rename its
    /// parameters, so it is matched by position instead. A base guard on a place that is not a
    /// parameter names a place of the base's own module, which is not this one's, and an override
    /// with no parameter in that position has nothing for the guard to name; neither is inherited.
    pub(crate) fn inherited_assertion_guards(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parameters: &Parameters<'db>,
    ) -> Box<[NarrowingGuard<'db>]> {
        self.inherited_assertions(db, env, parameters).0
    }

    /// basedpython: [`Self::inherited_assertion_guards`], and whether every assertion the methods
    /// this one overrides make lines up with one of its parameters.
    ///
    /// each method up the chain is read on its own, since one between may assert less than one
    /// above it — a `staticmethod` override of an instance method cannot carry an assertion about
    /// the receiver, and the method below it still has to make it. a parameter lines up with the
    /// one at the same place among those a call passes, past whatever receiver each is bound to,
    /// and a receiver only with a receiver bound alike: an instance with an instance, a class with
    /// a class. an assertion with nothing to line up with is one the body cannot establish
    pub(crate) fn inherited_assertions(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        parameters: &Parameters<'db>,
    ) -> (Box<[NarrowingGuard<'db>]>, bool) {
        let binding = MethodBinding::of_overload(db, self);
        let mut guards: Vec<NarrowingGuard<'db>> = Vec::new();
        let mut complete = true;
        let bases = std::iter::successors(self.overridden_method(db, env), |base| {
            let literal = base.literal(db).last_definition;
            let env = ProgramEnvironment::from_scope(literal.body_scope(db));
            literal.overridden_method(db, &env)
        });
        for base in bases {
            let base_binding = MethodBinding::of_function(db, base);
            let base_signature = base_raw_signature(db, base);
            for guard in base_signature
                .all_narrowing_guards(db)
                .iter()
                .filter(|guard| guard.kind.is_assertion())
            {
                // a variable of an enclosing scope is the same variable whatever the override's
                // parameters are called
                let mapped = if matches!(
                    guard.kind,
                    NarrowingGuardKind::InferredAssertion {
                        variable_scope: Some(_),
                        ..
                    }
                ) {
                    Some(guard.clone())
                } else {
                    base_signature
                        .parameters()
                        .iter()
                        .position(|parameter| parameter.name() == Some(&guard.name))
                        .and_then(|index| binding.line_up(base_binding, index))
                        .and_then(|index| {
                            let name = parameters.iter().nth(index)?.name()?;
                            Some(NarrowingGuard {
                                name: name.clone(),
                                members: guard.members.clone(),
                                root_is_first_parameter: index == 0,
                                kind: guard.kind,
                            })
                        })
                };
                let Some(mapped) = mapped else {
                    complete = false;
                    continue;
                };
                if !guards
                    .iter()
                    .any(|made| made.name == mapped.name && made.members == mapped.members)
                {
                    guards.push(mapped);
                }
            }
        }
        (guards.into_boxed_slice(), complete)
    }

    /// basedpython: whether an assertion can reach this method from one it overrides: written by
    /// a method up the chain, or recovered from one's body. It resolves no signature, so a
    /// signature being built can ask it.
    fn may_inherit_assertions(self, db: &'db dyn Db) -> bool {
        self.overridden_chain(db)
            .any(|base| base.declares_assertion(db) || may_recover_assertions(db, base))
    }

    /// basedpython: whether a method this one overrides, however far up, writes an `asserts`.
    pub(crate) fn overrides_a_written_assertion(self, db: &'db dyn Db) -> bool {
        self.overridden_chain(db)
            .any(|base| base.declares_assertion(db))
    }

    /// basedpython: the methods this one overrides, nearest first.
    fn overridden_chain(self, db: &'db dyn Db) -> impl Iterator<Item = OverloadLiteral<'db>> {
        std::iter::successors(Some(self), move |method| {
            let env = ProgramEnvironment::from_scope(method.body_scope(db));
            method
                .overridden_method(db, &env)
                .map(|base| base.literal(db).last_definition)
        })
        .skip(1)
    }

    /// basedpython: whether this function's return annotation is an `asserts`.
    fn declares_assertion(self, db: &'db dyn Db) -> bool {
        let module = parsed_module(db, self.python_file(db)).load(db);
        self.node(db, self.file(db), &module).is_asserts_return
    }

    /// basedpython: the signatures of the methods this one overrides, whose calls it accepts in
    /// their place: every superclass declaration of its name that [`overridden_declarations`]
    /// finds, which is what the override checks hold it to. each is read as this class sees it,
    /// so `class B(A[int])` reads `A`'s `T` as `int`, and as its callers do, one signature per
    /// overload, paired with whether its first parameter is bound by the receiver
    ///
    /// a base whose members cannot be known declares nothing to hold the method to, and is
    /// passed over. `None` when this function is not a method, and when a declaration is
    /// something other than a method, such as an attribute or a property: what it accepts
    /// cannot be lined up with this method's parameters, so nothing is inherited from the rest
    fn overridden_parameter_sources(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Vec<(Signature<'db>, bool)>> {
        let definition = self.definition(db);
        let index = semantic_index(db, definition.program_file(db));
        let class_node = index
            .scope(definition.scope(db).file_scope_id(db))
            .node()
            .as_class()?;
        let class = original_class_type(db, index.expect_single_definition(db, class_node))?;

        let mut sources = Vec::new();
        for step in
            overridden_declarations(db, env, class.identity_specialization(db), self.name(db))
        {
            let OverrideStep::Overrides(declaration) = step else {
                continue;
            };
            let base = match declaration.ty {
                Type::FunctionLiteral(base) => base,
                Type::BoundMethod(method) => method.function(db)?,
                _ => return None,
            };
            let binds_receiver = base.literal(db).last_definition.binds_first_parameter(db);
            sources.extend(
                base.signature(db)
                    .overloads
                    .iter()
                    .map(|signature| (signature.clone(), binds_receiver)),
            );
        }
        Some(sources)
    }

    /// basedpython: whether the types this method does not write may be taken from the method it
    /// overrides. a pytest fixture's may not: pytest never calls a fixture through the attribute,
    /// but calls the function it wraps, passing each parameter what the fixture of its name
    /// provides, and passes on what the function returns, whatever the fixture it overrides takes
    /// and returns
    ///
    /// ```py
    /// class TestBase:
    ///     @pytest.fixture
    ///     def value(self): return 1
    ///
    /// class TestStr(TestBase):
    ///     @pytest.fixture
    ///     def value(self): return "s"  # provides `str`
    /// ```
    fn takes_types_of_overridden(self, db: &'db dyn Db) -> bool {
        !pytest::is_fixture_definition(db, self.definition(db))
    }

    /// basedpython: the method this method overrides, found by looking `self`'s name up in the
    /// enclosing class's MRO starting *after* the class itself — the same lookup `super()` performs.
    fn overridden_method(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<FunctionType<'db>> {
        let definition = self.definition(db);
        let index = semantic_index(db, definition.program_file(db));

        let class_scope_id = definition.scope(db);
        let class_scope = index.scope(class_scope_id.file_scope_id(db));
        let class_node = class_scope.node().as_class()?;
        let class_def = index.expect_single_definition(db, class_node);
        let class_literal = original_class_type(db, class_def)?;

        let name = self.name(db);
        // skip the class itself, so we find what this method overrides rather than the method
        let mro = class_literal.iter_mro(db).skip(1);
        let member =
            class_literal.class_member_from_mro(db, env, name, MemberLookupPolicy::default(), mro);

        match member.place.ignore_possibly_undefined()? {
            Type::FunctionLiteral(base) => Some(base),
            _ => None,
        }
    }

    pub(crate) fn parameter_span(
        self,
        db: &'db dyn Db,
        parameter_index: Option<usize>,
    ) -> (Span, Span) {
        let file = self.file(db);
        let span = Span::from(file);
        let module = parsed_module(db, self.python_file(db)).load(db);
        let func_def = self.node(db, file, &module);
        let range = parameter_index
            .and_then(|parameter_index| {
                func_def
                    .parameters
                    .iter()
                    .nth(parameter_index)
                    .map(|param| param.range())
            })
            .unwrap_or(func_def.parameters.range);
        let name_span = span.clone().with_range(func_def.name.range);
        let parameter_span = span.with_range(range);
        (name_span, parameter_span)
    }

    pub(crate) fn spans(self, db: &'db dyn Db) -> FunctionSpans {
        let file = self.file(db);
        let span = Span::from(file);
        let module = parsed_module(db, self.python_file(db)).load(db);
        let func_def = self.node(db, file, &module);
        let return_type_range = func_def.returns.as_ref().map(|returns| returns.range());
        let mut signature = func_def.name.range.cover(func_def.parameters.range);
        if let Some(return_type_range) = return_type_range {
            signature = signature.cover(return_type_range);
        }
        FunctionSpans {
            signature: span.clone().with_range(signature),
            name: span.clone().with_range(func_def.name.range),
            parameters: span.clone().with_range(func_def.parameters.range),
            return_type: return_type_range.map(|range| span.clone().with_range(range)),
            decorators_and_header: span.with_range(signature.cover_offset(func_def.start())),
        }
    }
}

/// Representation of a function definition in the AST, along with any previous overloads of the
/// function. Each overload can be separately generic or not, and each generic overload uses
/// distinct typevars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub struct FunctionLiteral<'db> {
    pub(crate) last_definition: OverloadLiteral<'db>,
    overloaded: bool,
    last_definition_is_classmethod: bool,
    last_definition_is_staticmethod: bool,
}

impl<'db> FunctionLiteral<'db> {
    pub(super) fn new(
        db: &'db dyn Db,
        last_definition: OverloadLiteral<'db>,
        index: &SemanticIndex<'db>,
        node: &ast::StmtFunctionDef,
        definition: Definition<'db>,
    ) -> Self {
        let decorators = last_definition.decorators(db);
        Self {
            last_definition,
            last_definition_is_classmethod: decorators.contains(FunctionDecorators::CLASSMETHOD)
                || is_implicit_classmethod(&node.name),
            last_definition_is_staticmethod: decorators.contains(FunctionDecorators::STATICMETHOD)
                || is_implicit_staticmethod(&node.name),
            overloaded: decorators.contains(FunctionDecorators::OVERLOAD)
                || last_definition
                    .previous_overload(db, index, node, definition)
                    .is_some(),
        }
    }

    /// Ignore previous overloads when applying decorators to an individual definition.
    pub(super) const fn without_overloads(self) -> Self {
        Self {
            overloaded: false,
            ..self
        }
    }

    /// Preserve the overload set and last-definition identity while updating decorator metadata.
    pub(super) fn with_last_definition_metadata(
        self,
        db: &'db dyn Db,
        decorated: OverloadLiteral<'db>,
    ) -> Self {
        let definition = self.last_definition;
        Self {
            last_definition: OverloadLiteral::new(
                db,
                definition.name(db),
                definition.known(db),
                definition.body_scope(db),
                definition.decorators(db),
                decorated.deprecated(db),
                decorated.dataclass_transformer_params(db),
                definition.has_explicit_return_annotation(db),
                definition.kind(db),
            ),
            ..self
        }
    }

    fn name(self, db: &'db dyn Db) -> &'db ast::name::Name {
        // All of the overloads of a function literal should have the same name.
        self.last_definition.name(db)
    }

    fn known(self, db: &'db dyn Db) -> Option<KnownFunction> {
        // Whether a function is known is based on its name (and its containing module's name), so
        // all overloads should be known (or not) equivalently.
        self.last_definition.known(db)
    }

    fn has_known_decorator(self, db: &'db dyn Db, decorator: FunctionDecorators) -> bool {
        self.iter_overloads_and_implementation(db)
            .any(|overload| overload.decorators(db).contains(decorator))
    }

    /// Whether every definition is explicitly or implicitly a classmethod.
    fn is_classmethod(self, db: &'db dyn Db) -> bool {
        self.last_definition_is_classmethod
            && (!self.overloaded
                || self.all_definitions_match(db, |definition| definition.is_classmethod(db)))
    }

    /// Whether every definition is explicitly or implicitly a staticmethod.
    fn is_staticmethod(self, db: &'db dyn Db) -> bool {
        self.last_definition_is_staticmethod
            && (!self.overloaded
                || self.all_definitions_match(db, |definition| definition.is_staticmethod(db)))
    }

    /// Check all overloads and the implementation. During cycle recovery, overload
    /// discovery can return no definitions, in which case neither decorator applies.
    fn all_definitions_match(
        self,
        db: &'db dyn Db,
        predicate: impl Fn(OverloadLiteral<'db>) -> bool,
    ) -> bool {
        let mut definitions = self.iter_overloads_and_implementation(db);
        definitions.next().is_some_and(&predicate) && definitions.all(predicate)
    }

    /// If the implementation of this function is deprecated, returns the `@warnings.deprecated`.
    ///
    /// Checking if an overload is deprecated requires deeper call analysis.
    fn implementation_deprecated(self, db: &'db dyn Db) -> Option<DeprecatedInstance<'db>> {
        let (_overloads, implementation) = self.overloads_and_implementation(db);
        implementation.and_then(|overload| overload.deprecated(db))
    }

    fn definition(self, db: &'db dyn Db) -> Definition<'db> {
        self.last_definition.definition(db)
    }

    fn parameter_span(self, db: &'db dyn Db, parameter_index: Option<usize>) -> (Span, Span) {
        self.last_definition.parameter_span(db, parameter_index)
    }

    fn spans(self, db: &'db dyn Db) -> FunctionSpans {
        self.last_definition.spans(db)
    }

    pub(super) fn declarations_rev(
        self,
        db: &'db dyn Db,
    ) -> impl Iterator<Item = Definition<'db>> + 'db {
        let previous = self
            .overloaded
            .then_some(self.last_definition)
            .into_iter()
            .flat_map(move |last| last.previous_overloads(db));
        std::iter::once(self.last_definition)
            .chain(previous)
            .map(move |overload| overload.definition(db))
    }

    fn overloads_and_implementation(
        self,
        db: &'db dyn Db,
    ) -> (&'db [OverloadLiteral<'db>], Option<OverloadLiteral<'db>>) {
        if !self.overloaded {
            return (&[], Some(self.last_definition));
        }

        self.last_definition.overloads_and_implementation(db)
    }

    pub(super) fn has_separate_implementation(self, db: &'db dyn Db) -> bool {
        self.overloaded && !self.last_definition.is_overload(db)
    }

    pub(super) fn iter_overloads_and_implementation(
        self,
        db: &'db dyn Db,
    ) -> impl DoubleEndedIterator<Item = OverloadLiteral<'db>> + 'db {
        let (overloads, implementation) = self.overloads_and_implementation(db);
        overloads.iter().copied().chain(implementation)
    }

    /// Typed externally-visible signature for this function.
    ///
    /// This is the signature as seen by external callers, possibly modified by decorators and/or
    /// overloaded.
    ///
    /// ## Warning
    ///
    /// This uses the semantic index to find the definition of the function. This means that if the
    /// calling query is not in the same file as this function is defined in, then this will create
    /// a cross-module dependency directly on the full AST which will lead to cache
    /// over-invalidation.
    pub(super) fn signature(self, db: &'db dyn Db) -> CallableSignature<'db> {
        // We only include an implementation (i.e. a definition not decorated with `@overload`) if
        // it's the only definition.
        let (overloads, implementation) = self.overloads_and_implementation(db);
        if let Some(implementation) = implementation
            && overloads.is_empty()
        {
            // basedpython: a `decorator def` is written once and called in two shapes, so it is
            // overloaded even though the source spells no `@overload`
            if let Some(signatures) = implementation.decorator_keyword_signatures(db) {
                return CallableSignature::from_overloads(signatures);
            }
            return CallableSignature::single(implementation.composable_signature(db));
        }

        CallableSignature::from_overloads(overloads.iter().enumerate().flat_map(
            |(source_overload_index, overload)| {
                // The last overload may still be inferred, so querying its binding would create a cycle.
                if *overload == self.last_definition {
                    Either::Left(std::iter::once(
                        overload
                            .composable_signature(db)
                            .with_source_overload_index(Some(source_overload_index)),
                    ))
                } else {
                    Either::Right(overload.decorated_signatures(db).map(move |signature| {
                        signature.with_source_overload_index(Some(source_overload_index))
                    }))
                }
            },
        ))
    }

    /// Typed externally-visible signature of the last overload or implementation of this function.
    ///
    /// ## Warning
    ///
    /// This uses the semantic index to find the definition of the function. This means that if the
    /// calling query is not in the same file as this function is defined in, then this will create
    /// a cross-module dependency directly on the full AST which will lead to cache
    /// over-invalidation.
    fn last_definition_signature(self, db: &'db dyn Db) -> Signature<'db> {
        self.last_definition.composable_signature(db)
    }

    /// Typed externally-visible "raw" signature of the last overload or implementation of this function.
    /// The `return_callable_typevar_scope` controls whether type variables that only appear in a
    /// return-position `Callable` stay bound to the function or move to the returned callable.
    ///
    /// ## Warning
    ///
    /// This uses the semantic index to find the definition of the function. This means that if the
    /// calling query is not in the same file as this function is defined in, then this will create
    /// a cross-module dependency directly on the full AST which will lead to cache
    /// over-invalidation.
    fn last_definition_raw_signature(
        self,
        db: &'db dyn Db,
        return_callable_typevar_scope: ReturnCallableTypeVarScope,
    ) -> Signature<'db> {
        self.last_definition
            .raw_signature(db, return_callable_typevar_scope)
    }

    /// Return `Some()` if this function is an abstract method.
    ///
    /// A method can be abstract if it is explicitly decorated with `@abstractmethod`,
    /// or if it is an overloaded `Protocol` method without an implementation,
    /// or if it is a `Protocol` method with a body that solely consists of `pass`/`...`
    /// statements, or if it is a `Protocol` method that only has a docstring,
    /// or if it is a `Protocol` method whose body only consists of a single
    /// `raise NotImplementedError` statement.
    fn as_abstract_method(
        self,
        db: &'db dyn Db,
        enclosing_class: ClassType<'db>,
    ) -> Option<AbstractMethodKind> {
        if self.has_known_decorator(db, FunctionDecorators::ABSTRACT_METHOD) {
            return Some(
                if self.has_known_decorator(db, FunctionDecorators::ABSTRACT_FORWARDING) {
                    AbstractMethodKind::Forwarding
                } else {
                    AbstractMethodKind::Explicit
                },
            );
        }
        if self.last_definition.file(db).is_stub(db) {
            return None;
        }
        if !enclosing_class.is_protocol(db) {
            return None;
        }
        match self.body_kind(db) {
            FunctionBodyKind::Stub => Some(AbstractMethodKind::ImplicitDueToStubBody),
            FunctionBodyKind::AlwaysRaisesNotImplementedError => {
                Some(AbstractMethodKind::ImplicitDueToAlwaysRaising)
            }
            FunctionBodyKind::Regular => None,
        }
    }

    /// Returns the [`FunctionBodyKind`] of this function.
    ///
    /// For functions without an implementation (e.g., overloaded functions),
    /// returns [`FunctionBodyKind::Stub`].
    fn body_kind(self, db: &'db dyn Db) -> FunctionBodyKind {
        #[salsa::tracked(returns(copy))]
        fn implementation_body_kind<'db>(
            db: &'db dyn Db,
            implementation: OverloadLiteral<'db>,
        ) -> FunctionBodyKind {
            let definition = implementation.definition(db);
            let program_file = definition.program_file(db);
            let python_file = program_file.python_file(db);
            let env = ProgramEnvironment::from_file(program_file);
            let file = python_file.file(db);
            let module = parsed_module(db, python_file).load(db);
            let node = implementation.node(db, file, &module);
            function_body_kind(db, &env, node, |expr| {
                definition_expression_type(db, definition, expr)
            })
        }

        let (_, implementation) = self.overloads_and_implementation(db);
        let Some(implementation) = implementation else {
            return FunctionBodyKind::Stub;
        };
        implementation_body_kind(db, implementation)
    }

    /// Returns `true` if this function has a trivial body.
    ///
    /// A trivial body is one that consists only of `...`, `pass`, or
    /// `raise NotImplementedError`.
    ///
    /// Methods defined in stub files are never considered to have trivial bodies,
    /// since stubs use `...` as a placeholder regardless of the runtime implementation.
    fn has_trivial_body(self, db: &'db dyn Db) -> bool {
        !self.last_definition.file(db).is_stub(db)
            && matches!(
                self.body_kind(db),
                FunctionBodyKind::Stub | FunctionBodyKind::AlwaysRaisesNotImplementedError
            )
    }
}

/// ## Warning
///
/// This uses the semantic index to find the definition of the function. This means that if the
/// calling query is not in the same file as this function is defined in, then this will create
/// a cross-module dependency directly on the full AST which will lead to cache
/// over-invalidation. Cross-module callers should use the tracked
/// [`FunctionType::last_definition_raw_signature`] query instead.
/// basedpython: the base method's *raw* signature — the one whose return type has not yet been
/// wrapped for `async`.
///
/// An unannotated override copies into its own raw signature, which `FunctionType::signature`
/// then wraps. Copying the already-wrapped form would wrap a coroutine in a coroutine.
/// basedpython: the assertions a call to `function` makes beyond the guards its signature carries:
/// the ones recovered from its body, when `from_body`, then the ones it takes on from the method it
/// overrides — see [`DeferredAssertions`].
///
/// A guard `function` makes itself about a place is the whole of what it says about it, so an
/// inherited guard about the same place is left out. A cycle starts at "no assertions", for the
/// reason [`inferred_predicate_guards`] gives.
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn deferred_assertion_guards<'db>(
    db: &'db dyn Db,
    function: OverloadLiteral<'db>,
    from_body: bool,
) -> Box<[NarrowingGuard<'db>]> {
    let mut guards = if from_body {
        recovered_assertion_guards(db, function).to_vec()
    } else {
        Vec::new()
    };

    let signature = function.raw_signature(db, ReturnCallableTypeVarScope::Public);
    let env = ProgramEnvironment::from_scope(function.body_scope(db));
    for inherited in function.inherited_assertion_guards(db, &env, signature.parameters()) {
        let made = signature
            .narrowing_guards
            .iter()
            .chain(&guards)
            .any(|guard| guard.name == inherited.name && guard.members == inherited.members);
        if !made {
            guards.push(inherited);
        }
    }
    guards.into_boxed_slice()
}

fn base_raw_signature<'db>(db: &'db dyn Db, base: FunctionType<'db>) -> &'db Signature<'db> {
    base.last_definition_raw_signature(db, ReturnCallableTypeVarScope::Public)
}

pub(super) fn same_module_uncached_raw_signature<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    return_callable_typevar_scope: ReturnCallableTypeVarScope,
) -> Signature<'db> {
    function
        .literal(db)
        .last_definition_raw_signature(db, return_callable_typevar_scope)
}

/// basedpython: whether `function` is a `decorator def`, which the parser marks with a decorator
/// no source can spell.
fn is_decorator_keyword_def(function: &ast::StmtFunctionDef) -> bool {
    function.decorator_list.iter().any(|decorator| {
        matches!(&decorator.expression, ast::Expr::Name(name)
            if name.ctx.is_invalid() && name.id == "decorator_keyword")
    })
}

/// basedpython: whether a function in `file` with unannotated parameters is given the parameter
/// types its body determines.
///
/// `sound-types` is a mode for inferring a precise type wherever one is available rather than
/// falling back to a gradual one, so it implies this; the settings already hold that implication
/// (see `SoundTypesImplications`), and an explicit setting of this option wins over it.
///
/// A vendored stub is part of the language ty defines rather than the consumer's own code, so what
/// its unannotated forms mean cannot depend on a consumer's setting: `list.append` returns `None`
/// whatever a project — or an `[[overrides]]` section covering part of one — has asked for. A
/// third-party stub in the user's own environment is their code and follows their settings.
pub(crate) fn infers_unannotated_signatures(db: &dyn Db, file: File) -> bool {
    if file.path(db).is_vendored_path() {
        return true;
    }
    let settings = db.analysis_settings(file);
    settings.infer_unannotated_signatures
}

/// basedpython: whether a function in `file` with no return annotation is given the return type
/// its body (or the method it overrides) determines — the `return-type-inference` option, which
/// `sound-types` implies as it does [`infers_unannotated_signatures`], and always on in a vendored
/// stub for the same reason
pub(crate) fn infers_return_types(db: &dyn Db, file: File) -> bool {
    if file.path(db).is_vendored_path() {
        return true;
    }
    let settings = db.analysis_settings(file);
    settings.return_type_inference.is_active()
}

/// basedpython: what a method is bound to when it is looked up on an instance
#[derive(Clone, Copy, PartialEq, Eq)]
enum MethodBinding {
    /// a `staticmethod`: nothing
    Unbound,
    /// an ordinary function stored on a class: the instance
    Instance,
    /// a `classmethod`: the class
    Class,
}

impl MethodBinding {
    fn of_overload(db: &dyn Db, overload: OverloadLiteral<'_>) -> Self {
        if overload.is_staticmethod(db) {
            Self::Unbound
        } else if overload.is_classmethod(db) {
            Self::Class
        } else {
            Self::Instance
        }
    }

    fn of_function<'db>(db: &'db dyn Db, function: FunctionType<'db>) -> Self {
        if function.is_staticmethod(db) {
            Self::Unbound
        } else if function.is_classmethod(db) {
            Self::Class
        } else {
            Self::Instance
        }
    }

    /// how many leading parameters the binding fills
    fn receivers(self) -> usize {
        usize::from(self != Self::Unbound)
    }

    /// the index among this method's parameters of the one at `index` among those of a method
    /// bound as `base`, if there is one
    fn line_up(self, base: Self, index: usize) -> Option<usize> {
        if index < base.receivers() {
            return (self == base).then_some(index);
        }
        Some(index - base.receivers() + self.receivers())
    }
}

/// basedpython: what the method an unannotated method overrides says about its return type.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum OverriddenReturnType<'db> {
    /// the base has nothing to say: nothing in the MRO after this class defines the name, or what
    /// does leaves its return type gradual
    NotOverridden,
    /// the base declares this, and it can stand as this method's own return type
    Declared(Type<'db>),
    /// the base declares one that cannot be written as a single return type here — it is
    /// overloaded, so which type it returns depends on the arguments, or it is in terms of type
    /// variables bound to the base's own scope. the base has still answered the question, so the
    /// body must not answer it differently
    Inexpressible,
}

impl<'db> OverriddenReturnType<'db> {
    /// what a base whose return type is `return_ty` says about the return type of an override
    pub(crate) fn of(db: &'db dyn Db, env: &ProgramEnvironment<'db>, return_ty: Type<'db>) -> Self {
        if return_ty.is_unknown() {
            return Self::NotOverridden;
        }
        // a type variable in the base's return type is bound to the base method's scope, so
        // copying it here would silently rebind it
        if any_over_type(db, env, return_ty, false, |ty| {
            matches!(ty, Type::TypeVar(_))
        }) {
            return Self::Inexpressible;
        }
        Self::Declared(return_ty)
    }
}

/// basedpython: where a function's return type comes from; see
/// [`OverloadLiteral::return_type_source`]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum ReturnTypeSource<'db> {
    /// the function writes it: an annotation, or an `asserts` clause, which returns `None`
    Written,
    /// the getter of an untyped property is held to the type its initialiser declares
    PropertyInitialiser(Type<'db>),
    /// the method this one overrides supplies it
    Overridden(Type<'db>),
    /// the union of what the sibling `@overload`s return
    Overloads(Type<'db>),
    /// the stub of the function's module declares it, as the union of its overloads' where it
    /// overloads the function
    Stub(Type<'db>),
    /// the function's own body
    Body,
    /// nothing supplies one, so it stays gradual
    Gradual,
}

/// Indicates whether a method is explicitly or implicitly abstract.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
pub(super) enum AbstractMethodKind {
    /// The method is explicitly marked as abstract using `@abstractmethod`.
    Explicit,
    /// basedpython: the method is marked as abstract with the `abstract` keyword in a `.by`
    /// module. a definition later in the MRO than the declaring class implements it, unless
    /// the declaring class inherits that definition: there the keyword declares it abstract
    /// again
    ///
    /// ```by
    /// abstract class D:
    ///     abstract def greet(self) -> str
    ///
    /// class Impl:
    ///     def greet(self) -> str: ...
    ///
    /// class E(D, Impl)  # not abstract: `Impl.greet` implements `D.greet`
    /// ```
    Forwarding,
    /// The method is implicitly abstract due to being in a `Protocol` class without an
    /// implementation.
    ImplicitDueToStubBody,
    /// The method is implicitly abstract due to being in a `Protocol` class with a body that
    /// solely consists of `raise NotImplementedError` statements.
    ImplicitDueToAlwaysRaising,
}

impl AbstractMethodKind {
    pub(super) const fn is_explicit(self) -> bool {
        matches!(
            self,
            AbstractMethodKind::Explicit | AbstractMethodKind::Forwarding
        )
    }

    pub(super) const fn forwards(self) -> bool {
        matches!(self, AbstractMethodKind::Forwarding)
    }

    pub(super) const fn is_implicit_due_to_stub_body(self) -> bool {
        matches!(self, AbstractMethodKind::ImplicitDueToStubBody)
    }
}

/// Contains potentially modified signatures for a function literal.
///
/// This uncommon payload is boxed to keep ordinary function types small.
#[derive(Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub struct UpdatedFunctionSignatures<'db> {
    /// Contains a potentially modified signature for this function literal, in case certain
    /// operations (like type mappings) have been applied to it.
    ///
    /// See also: [`FunctionLiteral::signature`].
    signature: Option<CallableSignature<'db>>,

    /// Contains the potentially modified callables for the implementation of an overloaded
    /// function, in case decorators or type mappings have been applied to it. Each callable can
    /// itself be overloaded.
    ///
    /// See also: [`FunctionLiteral::last_definition_signature`].
    implementation_callables: Option<Box<[CallableType<'db>]>>,

    /// basedpython: the specializations applied to this function, one per generic context, each
    /// already composed with every specialization applied after it.
    ///
    /// Applying a specialization rewrites the signature and keeps nothing of the mapping. A
    /// function's exception set is not part of its signature, though: it is written in terms of
    /// the function's own type parameters and its class's, and has to be specialized the same
    /// way for a call through `f[OSError]`, `Reader[KeyError].read` or a bound method to raise
    /// what it says. Only a basedpython function has an exception set, so only its type records
    /// them.
    specializations: Box<[Specialization<'db>]>,
}

impl<'db> UpdatedFunctionSignatures<'db> {
    fn new(
        signature: Option<CallableSignature<'db>>,
        implementation_callables: Option<Box<[CallableType<'db>]>>,
        specializations: Box<[Specialization<'db>]>,
    ) -> Option<Box<Self>> {
        (signature.is_some() || implementation_callables.is_some() || !specializations.is_empty())
            .then(|| {
                Box::new(Self {
                    signature,
                    implementation_callables,
                    specializations,
                })
            })
    }
}

/// `recorded` with the specialization `type_mapping` applies composed onto it, when that
/// specialization can change what a call to `literal` raises.
///
/// Every earlier entry has the new specialization applied to its types, so a class projection
/// (`T@Reader` to `U@Sub`) followed by a specialization of the subclass (`U@Sub` to `KeyError`)
/// records `T@Reader` to `KeyError`. A generic context keeps its first entry: once its variables
/// are substituted they no longer appear, so a later specialization of the same context changes
/// nothing.
///
/// Anything recorded is part of the function type's identity, so nothing is recorded that cannot
/// matter: a specialization that substitutes nothing, or one
/// [`specialization_reaches_exception_set`](crate::types::exceptions::specialization_reaches_exception_set)
/// rules out. Without that, passing a function through a generic call (`reveal_type(f)`) would
/// hand back a type that differs from `f` by the call's own solution.
///
/// `None` when nothing is to be recorded, so the record stays as it was. `reaches` says whether a
/// specialization can change the exception set at all.
pub(crate) fn compose_applied_specializations<'db>(
    db: &'db dyn Db,
    recorded: &[Specialization<'db>],
    type_mapping: &TypeMapping<'_, 'db>,
    reaches: impl FnOnce(Specialization<'db>) -> bool,
) -> Option<Box<[Specialization<'db>]>> {
    let (TypeMapping::ApplySpecialization(ApplySpecialization::Specialization {
        specialization,
        ..
    })
    | TypeMapping::ApplySpecializationWithMaterialization {
        specialization: ApplySpecialization::Specialization { specialization, .. },
        ..
    }
    | TypeMapping::ProjectUseSiteVariance {
        specialization: ApplySpecialization::Specialization { specialization, .. },
        ..
    }) = type_mapping
    else {
        return None;
    };
    let specialization = *specialization;
    if specialization.substitutes_nothing(db) || !reaches(specialization) {
        return None;
    }

    let mut composed: Vec<Specialization<'db>> = recorded
        .iter()
        .map(|earlier| earlier.apply_specialization(db, specialization))
        .collect();
    if !composed
        .iter()
        .any(|earlier| earlier.generic_context(db) == specialization.generic_context(db))
    {
        composed.push(specialization);
    }
    Some(composed.into_boxed_slice())
}

/// Represents a function type, which might be a non-generic function, or a specialization of a
/// generic function.
#[salsa::interned(debug, constructor=new_internal, heap_size=ruff_memory_usage::heap_size)]
pub struct FunctionType<'db> {
    #[returns(copy)]
    pub(crate) literal: FunctionLiteral<'db>,

    #[returns(ref)]
    updated_signatures: Option<Box<UpdatedFunctionSignatures<'db>>>,

    /// This field is used to override the descriptor kind inferred from the function's declaration.
    /// When it is set to `None`, the kind is inferred from the decorators on the function definition
    /// (e.g. `@classmethod`). This field is set to `Some(..)` to override that kind after applying
    /// decorators or descriptor access; for example, extracting a classmethod's `__func__` sets it
    /// to `Some(CallableTypeKind::FunctionLike)`.
    #[returns(copy)]
    descriptor_kind: Option<CallableTypeKind>,
}

// The Salsa heap is tracked separately.
impl get_size2::GetSize for FunctionType<'_> {}

pub(super) fn walk_function_type<'db, V: super::visitor::TypeVisitor<'db> + ?Sized>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    visitor: &V,
) {
    if let Some(callable_signature) = function.updated_signature(db) {
        for signature in &callable_signature.overloads {
            visitor.visit_signature(db, signature);
        }
    }
    if let Some(callables) = function.updated_implementation_callables(db) {
        for callable in callables {
            visitor.visit_callable_type(db, *callable);
        }
    }
}

#[salsa::tracked]
impl<'db> FunctionType<'db> {
    /// basedpython: the type parameters a subscript of this function specializes (`f[int]`)
    pub(crate) fn explicit_specialization_context(
        self,
        db: &'db dyn Db,
    ) -> Option<GenericContext<'db>> {
        self.signature(db).overloads.first()?.generic_context
    }

    /// basedpython: the specializations applied to this function — see
    /// [`UpdatedFunctionSignatures::specializations`].
    pub(crate) fn applied_specializations(self, db: &'db dyn Db) -> &'db [Specialization<'db>] {
        self.updated_signatures(db)
            .as_deref()
            .map_or(&[], |updated| &updated.specializations)
    }

    /// Whether a decorator replaced this function's signature or its implementation's, as opposed
    /// to only specializing them.
    pub(super) fn has_replaced_signature(self, db: &'db dyn Db) -> bool {
        self.updated_signature(db).is_some() || self.updated_implementation_callables(db).is_some()
    }

    pub(crate) fn new(
        db: &'db dyn Db,
        literal: FunctionLiteral<'db>,
        updated_signatures: Option<Box<UpdatedFunctionSignatures<'db>>>,
    ) -> Self {
        Self::new_internal(db, literal, updated_signatures, None)
    }

    pub(super) fn underlying_function(self, db: &'db dyn Db) -> Self {
        if self.is_classmethod(db) || self.is_staticmethod(db) {
            self.with_descriptor_kind(db, self.unwrapped_kind(db))
        } else {
            self
        }
    }

    pub(super) fn with_descriptor_kind(self, db: &'db dyn Db, kind: CallableTypeKind) -> Self {
        // Keep the original representation when wrapping and unwrapping returns to
        // the declaration's kind, so the same function retains a single identity.
        let declared = Self::new_internal(db, self.literal(db), self.updated_signatures(db), None);
        if declared.callable_type_kind(db) == kind {
            return declared;
        }
        Self::new_internal(
            db,
            self.literal(db),
            self.updated_signatures(db),
            Some(kind),
        )
    }

    pub(super) fn without_updated_signatures(self, db: &'db dyn Db) -> Self {
        Self::new_internal(db, self.literal(db), None, self.descriptor_kind(db))
    }

    pub(super) fn updated_signature(self, db: &'db dyn Db) -> Option<&'db CallableSignature<'db>> {
        self.updated_signatures(db)
            .as_deref()
            .and_then(|updated| updated.signature.as_ref())
    }

    fn updated_implementation_signature(self, db: &'db dyn Db) -> Option<&'db Signature<'db>> {
        let [callable] = self.updated_implementation_callables(db)? else {
            return None;
        };
        let [signature] = callable.signatures(db).overloads.as_slice() else {
            return None;
        };
        Some(signature)
    }

    fn updated_implementation_callables(self, db: &'db dyn Db) -> Option<&'db [CallableType<'db>]> {
        self.updated_signatures(db)
            .as_deref()
            .and_then(|updated| updated.implementation_callables.as_deref())
    }

    /// Return all effective implementation callables, falling back to the raw implementation.
    pub(super) fn implementation_callables(self, db: &'db dyn Db) -> Cow<'db, [CallableType<'db>]> {
        self.updated_implementation_callables(db).map_or_else(
            || {
                Cow::Owned(vec![CallableType::single(
                    db,
                    self.last_definition_signature(db).clone(),
                )])
            },
            Cow::Borrowed,
        )
    }

    /// Retain decorated implementation callables without changing the caller-visible overloads.
    pub(super) fn with_implementation_callables(
        self,
        db: &'db dyn Db,
        implementation_callables: Box<[CallableType<'db>]>,
    ) -> Self {
        Self::new_internal(
            db,
            self.literal(db),
            UpdatedFunctionSignatures::new(
                self.updated_signature(db).cloned(),
                Some(implementation_callables),
                self.applied_specializations(db).into(),
            ),
            self.descriptor_kind(db),
        )
    }

    pub(crate) fn with_inherited_generic_context(
        self,
        db: &'db dyn Db,
        inherited_generic_context: GenericContext<'db>,
    ) -> Self {
        self.map_signatures(db, |signature| {
            signature.with_inherited_generic_context(db, inherited_generic_context)
        })
    }

    /// Transforms the public overloads and any separate implementation signatures.
    pub(super) fn map_signatures(
        self,
        db: &'db dyn Db,
        mut map: impl FnMut(&CallableSignature<'db>) -> CallableSignature<'db>,
    ) -> Self {
        let signature = self.signature(db);
        let updated_signature = map(signature);
        let mut changed = updated_signature != *signature;
        let literal = self.literal(db);
        let updated_implementation_callables = literal.has_separate_implementation(db).then(|| {
            self.implementation_callables(db)
                .iter()
                .map(|callable| {
                    let mapped = callable.with_signatures(db, map(callable.signatures(db)));
                    changed |= mapped != *callable;
                    mapped
                })
                .collect()
        });
        if !changed {
            return self;
        }
        Self::new_internal(
            db,
            literal,
            UpdatedFunctionSignatures::new(
                Some(updated_signature),
                updated_implementation_callables,
                self.applied_specializations(db).into(),
            ),
            self.descriptor_kind(db),
        )
    }

    /// An inferred signature can mention the function it belongs to: `def f(self): return
    /// self.f` gives `f` a return type that contains a bound method of `f`. Mapping that
    /// signature reaches the same function again, so the descent has to be guarded here rather
    /// than at each of the [`Type`] variants that hold a `FunctionType`.
    ///
    /// A mapping that selects parameter lists for this function's `ParamSpec`s comes from a caller
    /// that is already visiting the enclosing callable, once per selection. The visitor's cache
    /// does not tell those selections apart, so that descent is not visited again here: its nested
    /// types are mapped without the selection, and are guarded as usual.
    pub(crate) fn apply_type_mapping_impl<'a>(
        self,
        db: &'db dyn Db,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        if type_mapping.without_bindings().is_some() {
            return self.apply_type_mapping_to_signatures(db, type_mapping, tcx, visitor);
        }
        let mapped = visitor.visit(db, Type::FunctionLiteral(self), type_mapping, || {
            Type::FunctionLiteral(self.apply_type_mapping_to_signatures(
                db,
                type_mapping,
                tcx,
                visitor,
            ))
        });
        let Type::FunctionLiteral(mapped) = mapped else {
            return self;
        };
        mapped
    }

    fn apply_type_mapping_to_signatures<'a>(
        self,
        db: &'db dyn Db,
        type_mapping: &TypeMapping<'a, 'db>,
        tcx: TypeContext<'db>,
        visitor: &ApplyTypeMappingVisitor<'_, 'db>,
    ) -> Self {
        // Returned-callable rescoping and type-alias specialization should not rebuild signatures from the
        // function literal; doing so can re-enter recursive `TypeOf` evaluation.
        let literal = self.literal(db);
        let (updated_signature, updated_implementation_callables) = if type_mapping.is_structural()
            || matches!(
                type_mapping,
                TypeMapping::ApplySpecialization(specialization)
                    | TypeMapping::ApplySpecializationWithMaterialization { specialization, .. }
                    if specialization.preserves_lazy_signatures()
            ) {
            (
                self.updated_signature(db).map(|signature| {
                    signature.apply_type_mapping_impl(db, type_mapping, tcx, visitor)
                }),
                self.updated_implementation_callables(db).map(|callables| {
                    callables
                        .iter()
                        .map(|callable| {
                            callable.apply_type_mapping_impl(db, type_mapping, tcx, visitor)
                        })
                        .collect()
                }),
            )
        } else {
            (
                Some(
                    self.signature(db)
                        .apply_type_mapping_impl(db, type_mapping, tcx, visitor),
                ),
                literal.has_separate_implementation(db).then(|| {
                    self.implementation_callables(db)
                        .iter()
                        .map(|callable| {
                            callable.apply_type_mapping_impl(db, type_mapping, tcx, visitor)
                        })
                        .collect()
                }),
            )
        };

        if updated_signature.is_none() && updated_implementation_callables.is_none() {
            self
        } else {
            Self::new_internal(
                db,
                literal,
                UpdatedFunctionSignatures::new(
                    updated_signature,
                    updated_implementation_callables,
                    compose_applied_specializations(
                        db,
                        self.applied_specializations(db),
                        type_mapping,
                        |specialization| {
                            crate::types::exceptions::specialization_reaches_exception_set(
                                db,
                                literal,
                                specialization,
                            )
                        },
                    )
                    .unwrap_or_else(|| self.applied_specializations(db).into()),
                ),
                self.descriptor_kind(db),
            )
        }
    }

    /// Default dataclass parameters when this function is used as a decorator or decorator factory.
    pub(super) fn dataclass_params(self, db: &'db dyn Db) -> Option<DataclassParams<'db>> {
        // Ideally, either the implementation, or exactly one of the overloads
        // of the function can have the dataclass_transform decorator applied.
        // However, we do not yet enforce this, and in the case of multiple
        // applications of the decorator, we will only consider the last one.
        let params = self
            .iter_overloads_and_implementation(db)
            .rev()
            .find_map(|overload| overload.dataclass_transformer_params(db))?;
        let mut flags = DataclassFlags::from(params.flags(db));
        flags.set(DataclassFlags::ATTRS, attrs::is_known_decorator(db, self));
        Some(DataclassParams::new(db, flags, params.field_specifiers(db)))
    }

    pub(crate) fn with_dataclass_transformer_params(
        self,
        db: &'db dyn Db,
        params: DataclassTransformerParams<'db>,
    ) -> Self {
        // A decorator only applies to the specific overload that it is attached to, not to all
        // previous overloads.
        let literal = self.literal(db);
        let literal = FunctionLiteral {
            last_definition: literal
                .last_definition
                .with_dataclass_transformer_params(db, params),
            ..literal
        };
        Self::new_internal(
            db,
            literal,
            UpdatedFunctionSignatures::new(None, None, Box::default()),
            self.descriptor_kind(db),
        )
    }

    pub(crate) fn with_deprecated(
        self,
        db: &'db dyn Db,
        deprecated: DeprecatedInstance<'db>,
    ) -> Self {
        // A decorator only applies to the specific overload that it is attached to, not to all
        // previous overloads.
        let literal = self.literal(db);
        let literal = FunctionLiteral {
            last_definition: literal.last_definition.with_deprecated(db, deprecated),
            ..literal
        };
        Self::new_internal(
            db,
            literal,
            self.updated_signatures(db),
            self.descriptor_kind(db),
        )
    }

    /// Returns the [`File`] in which this function is defined.
    pub(crate) fn file(self, db: &'db dyn Db) -> File {
        self.literal(db).last_definition.file(db)
    }

    pub(crate) fn python_file(self, db: &'db dyn Db) -> PythonFile<'db> {
        self.literal(db).last_definition.python_file(db)
    }

    pub(crate) fn program_file(self, db: &'db dyn Db) -> ProgramFile<'db> {
        self.literal(db).last_definition.program_file(db)
    }

    /// Returns the AST node for this function.
    pub(super) fn node<'ast>(
        self,
        db: &dyn Db,
        file: File,
        module: &'ast ParsedModuleRef,
    ) -> &'ast ast::StmtFunctionDef {
        self.literal(db).last_definition.node(db, file, module)
    }

    pub(crate) fn name(self, db: &'db dyn Db) -> &'db ast::name::Name {
        self.literal(db).name(db)
    }

    /// the name to describe the function by, which an anonymous `def` (`a = def (x: int):`)
    /// does not have: like a lambda, it is described without one
    pub(crate) fn written_name(self, db: &'db dyn Db) -> Option<&'db ast::name::Name> {
        let name = self.name(db);
        (!name.is_empty()).then_some(name)
    }

    pub(crate) fn known(self, db: &'db dyn Db) -> Option<KnownFunction> {
        self.literal(db).known(db)
    }

    pub(crate) fn is_known(self, db: &'db dyn Db, known_function: KnownFunction) -> bool {
        self.known(db) == Some(known_function)
    }

    /// Returns if any of the overloads of this function have a particular decorator.
    ///
    /// Some decorators are expected to appear on every overload; others are expected to appear
    /// only the implementation or first overload. This method does not check either of those
    /// conditions.
    pub(crate) fn has_known_decorator(
        self,
        db: &'db dyn Db,
        decorator: FunctionDecorators,
    ) -> bool {
        self.literal(db).has_known_decorator(db, decorator)
    }

    /// basedpython: whether this function is one of the checker markers: the
    /// return-value markers `ignorable_return_value` and `must_use_return_value`,
    /// and `required_init`.
    ///
    /// Each is a pure declaration — it says what the checker holds a caller or a
    /// subclass to and does nothing itself — so the transpiler drops the decorator
    /// rather than emitting a call to a function that only exists as a stub.
    pub fn is_checker_marker(self, db: &'db dyn Db) -> bool {
        matches!(
            self.known(db),
            Some(
                KnownFunction::IgnorableReturnValue
                    | KnownFunction::MustUseReturnValue
                    | KnownFunction::RequiredInit
            )
        )
    }

    /// basedpython: whether this function is the `required_init` checker marker, which the
    /// reverse transpiler writes back as the `required` keyword on a constructor
    pub fn is_required_init_marker(self, db: &'db dyn Db) -> bool {
        self.known(db) == Some(KnownFunction::RequiredInit)
    }

    /// basedpython: whether this function has reified type parameters (a pep
    /// 695 type parameter referenced in a value position in the body). a
    /// reified generic is structurally a two-step callable — `f[…]` then
    /// `(…)` — so it is distinct from a plain callable
    pub fn is_reified(self, db: &'db dyn Db) -> bool {
        !self
            .literal(db)
            .last_definition
            .reified_type_params(db)
            .is_empty()
    }

    /// basedpython: reified type parameters with no pep 696 default
    pub(crate) fn reified_type_params_requiring_argument(
        self,
        db: &'db dyn Db,
    ) -> &'db [ast::name::Name] {
        self.literal(db)
            .last_definition
            .reified_type_params_requiring_argument(db)
    }

    /// basedpython: the type parameters this function's body forwards into a specialization
    /// without its source reifying them. this reads the inference of the body, so nothing
    /// inference asks may depend on it
    pub(crate) fn forwarded_type_params(self, db: &'db dyn Db) -> &'db ForwardedTypeParams {
        forwarded_type_params(db, self.literal(db).last_definition.body_scope(db))
    }

    /// basedpython: whether the type parameter `name` has a pep 696 default, so a call that
    /// supplies nothing for it still gives it a value
    pub(crate) fn type_param_has_default(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &ast::name::Name,
    ) -> bool {
        self.signature(db).overloads.iter().any(|overload| {
            overload.generic_context.is_some_and(|context| {
                context.variables(db).any(|bound_typevar| {
                    let typevar = bound_typevar.typevar(db);
                    typevar.name(db) == name && typevar.default_type(db, env).is_some()
                })
            })
        })
    }

    /// basedpython: a function that takes a specialization only because its body forwards
    /// one, and has not been given it yet
    pub(crate) fn is_unspecialized_forwarding(self, db: &'db dyn Db) -> bool {
        self.is_unspecialized(db) && !self.forwarded_type_params(db).names.is_empty()
    }

    /// basedpython: whether the python generated for `min_version` keeps the native type
    /// parameter list of this function, which is what holds a forwarded type argument
    pub(crate) fn can_forward_at(self, db: &'db dyn Db, min_version: PythonVersion) -> bool {
        target_can_forward(
            db,
            self.literal(db).last_definition.body_scope(db),
            min_version,
        )
    }

    /// basedpython: a reified generic not yet put through the `f[...]`
    /// specialization step. only this form is the two-step callable; a
    /// specialized reified generic behaves as a plain callable again
    pub(crate) fn is_unspecialized_reified(self, db: &'db dyn Db) -> bool {
        self.is_reified(db) && self.is_unspecialized(db)
    }

    /// basedpython: whether the function's own type parameters are still to be given type
    /// arguments. a method read off an `A[int]` has the class's in its signature, and keeps its own
    fn is_unspecialized(self, db: &'db dyn Db) -> bool {
        self.updated_signature(db).is_none_or(|signature| {
            signature.overloads.iter().any(|overload| {
                overload.generic_context.is_some_and(|context| {
                    context
                        .variables(db)
                        .any(|variable| variable.typevar(db).takes_type_argument(db))
                })
            })
        })
    }

    /// Whether this function acts as a classmethod after any descriptor override.
    pub(crate) fn is_classmethod(self, db: &'db dyn Db) -> bool {
        self.descriptor_kind(db).map_or_else(
            || self.literal(db).is_classmethod(db),
            |kind| kind == CallableTypeKind::ClassMethodLike,
        )
    }

    /// Whether this function acts as a staticmethod after any descriptor override.
    pub(crate) fn is_staticmethod(self, db: &'db dyn Db) -> bool {
        self.descriptor_kind(db).map_or_else(
            || self.has_staticmethod_declaration(db),
            |kind| kind == CallableTypeKind::StaticMethodLike,
        )
    }

    /// Whether this function was declared as a staticmethod, even if descriptor access has
    /// already exposed the ordinary function. Diagnostics can still use its declaration kind.
    pub(super) fn has_staticmethod_declaration(self, db: &'db dyn Db) -> bool {
        self.literal(db).is_staticmethod(db)
    }

    /// Returns true if this function has an implicit `self` or `cls` receiver parameter.
    pub(crate) fn has_implicit_receiver(self, db: &'db dyn Db) -> bool {
        self.literal(db).last_definition.has_implicit_receiver(db)
    }

    /// If the implementation of this function is deprecated, returns the `@warnings.deprecated`.
    ///
    /// Checking if an overload is deprecated requires deeper call analysis.
    pub(crate) fn implementation_deprecated(
        self,
        db: &'db dyn Db,
    ) -> Option<DeprecatedInstance<'db>> {
        self.literal(db).implementation_deprecated(db)
    }

    /// Returns the [`Definition`] of the implementation or last overload of this function.
    ///
    /// ## Warning
    ///
    /// This uses the semantic index to find the definition of the function. This means that if the
    /// calling query is not in the same file as this function is defined in, then this will create
    /// a cross-module dependency directly on the full AST which will lead to cache
    /// over-invalidation.
    pub(crate) fn definition(self, db: &'db dyn Db) -> Definition<'db> {
        self.literal(db).definition(db)
    }

    /// Returns `true` if this function's last definition uses the same place as `other`.
    pub(crate) fn has_same_place_as(self, db: &'db dyn Db, other: FunctionType<'db>) -> bool {
        self.last_definition(db).place(db) == other.last_definition(db).place(db)
    }

    /// Returns the [`Definition`] for the last overload or implementation in this function.
    pub(crate) fn last_definition(self, db: &'db dyn Db) -> Definition<'db> {
        self.literal(db).last_definition.definition(db)
    }

    /// Returns `true` if this function includes `definition` as one of its overload signatures or
    /// implementation.
    pub(crate) fn contains_definition(self, db: &'db dyn Db, definition: Definition<'db>) -> bool {
        self.iter_overloads_and_implementation(db)
            .any(|overload| overload.definition(db) == definition)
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
    pub(crate) fn parameter_span(
        self,
        db: &'db dyn Db,
        parameter_index: Option<usize>,
    ) -> (Span, Span) {
        self.literal(db).parameter_span(db, parameter_index)
    }

    /// Returns a collection of useful spans for a
    /// function signature. These are useful for
    /// creating annotations on diagnostics.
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
    pub(crate) fn spans(self, db: &'db dyn Db) -> FunctionSpans {
        self.literal(db).spans(db)
    }

    /// Returns `true` if this function has a trivial body.
    pub(crate) fn has_trivial_body(self, db: &'db dyn Db) -> bool {
        self.literal(db).has_trivial_body(db)
    }

    /// Returns `true` if any overload or implementation has an explicit return annotation.
    ///
    /// This distinguishes untyped decorators that infer an unknown return from decorators that
    /// explicitly promise a replacement type:
    /// ```python
    /// def identity(cls):
    ///     return cls
    ///
    /// def replace(cls) -> object:
    ///     return object()
    /// ```
    pub(crate) fn has_explicit_return_annotation(self, db: &'db dyn Db) -> bool {
        self.iter_overloads_and_implementation(db)
            .any(|overload| overload.has_explicit_return_annotation(db))
    }

    /// Returns all of the overload signatures and the implementation definition, if any, of this
    /// function. The overload signatures will be in source order.
    pub(crate) fn overloads_and_implementation(
        self,
        db: &'db dyn Db,
    ) -> (&'db [OverloadLiteral<'db>], Option<OverloadLiteral<'db>>) {
        self.literal(db).overloads_and_implementation(db)
    }

    /// Returns an iterator of all of the definitions of this function, including both overload
    /// signatures and any implementation, all in source order.
    pub(crate) fn iter_overloads_and_implementation(
        self,
        db: &'db dyn Db,
    ) -> impl DoubleEndedIterator<Item = OverloadLiteral<'db>> + 'db {
        self.literal(db).iter_overloads_and_implementation(db)
    }

    pub(crate) fn first_overload_or_implementation(self, db: &'db dyn Db) -> OverloadLiteral<'db> {
        self.iter_overloads_and_implementation(db)
            .next()
            .expect("A function must have at least one overload/implementation")
    }

    /// Typed externally-visible signature for this function.
    ///
    /// This is the signature as seen by external callers, possibly modified by decorators and/or
    /// overloaded.
    pub(crate) fn signature(self, db: &'db dyn Db) -> &'db CallableSignature<'db> {
        self.updated_signature(db)
            .unwrap_or_else(|| self.literal_signature(db))
    }

    /// Returns the callable signature for this definition if the function has no overloads
    /// and no decorator has modified its signature.
    pub(super) fn unmodified_signature_for_definition(
        self,
        db: &'db dyn Db,
        definition: Definition<'db>,
    ) -> Option<&'db Signature<'db>> {
        if self.updated_signature(db).is_none()
            && let ([], Some(_)) = self.overloads_and_implementation(db)
            && let [signature] = self.signature(db).overloads.as_slice()
            && signature.definition == Some(definition)
        {
            Some(signature)
        } else {
            None
        }
    }

    /// The signature of this function, with the return type possibly inferred from the body.
    ///
    /// basedpython: the signature already carries any return type recovered from the body, along
    /// with the one an override inherits — see [`OverloadLiteral::return_type_source`] — so there
    /// is nothing left to add here
    pub(super) fn signature_with_inferred_return_type(
        self,
        db: &'db dyn Db,
    ) -> Cow<'db, CallableSignature<'db>> {
        Cow::Borrowed(self.signature(db))
    }

    /// This query isolates the function's AST dependency, so callers only invalidate when the
    /// computed signature changes. Updated signatures are already stored on the interned function.
    #[salsa::tracked(
        returns(ref),
        cycle_initial=|_, id, _, _| CallableSignature::cycle_initial(id),
        cycle_fn=|db, cycle, previous, value: CallableSignature<'db>, function: FunctionType<'db>| {
            let env = ProgramEnvironment::from_scope(
                function.literal(db).last_definition.body_scope(db),
            );
            value.cycle_normalized(db, &env, previous, cycle)
        },
        heap_size=ruff_memory_usage::heap_size,
    )]
    fn literal_signature(self, db: &'db dyn Db) -> CallableSignature<'db> {
        self.literal(db).signature(db)
    }

    /// Refer to this signature's equation, including recursive `TypeOf` references to itself.
    pub(crate) fn variance_of(
        self,
        db: &'db dyn Db,
        typevar: BoundTypeVarIdentity<'db>,
    ) -> VarianceTerm<'db> {
        VarianceTerm::variable(db, VarianceOrigin::Function(self), typevar)
    }

    /// Build the signature's equation in the function's defining environment, independent of
    /// the caller's environment. Recursive `TypeOf` annotations remain named references.
    #[salsa::tracked(
        returns(copy),
        cycle_initial=|_, _, _, _, _| VarianceTerm::BIVARIANT,
        heap_size=ruff_memory_usage::heap_size,
    )]
    pub(in crate::types) fn variance_equation(
        self,
        db: &'db dyn Db,
        typevar: BoundTypeVarIdentity<'db>,
    ) -> VarianceTerm<'db> {
        let env = ProgramEnvironment::from_scope(self.literal(db).last_definition.body_scope(db));
        self.signature(db).variance_of(db, &env, typevar)
    }

    /// Typed externally-visible signature of the last overload or implementation of this function.
    ///
    /// ## Why is this a salsa query?
    ///
    /// This is a salsa query to short-circuit the invalidation
    /// when the function's AST node changes.
    ///
    /// Were this not a salsa query, then the calling query
    /// would depend on the function's AST and rerun for every change in that file.
    #[salsa::tracked(
        returns(ref),
        cycle_initial=|_, _, _, _|Signature::bottom(),
        heap_size=ruff_memory_usage::heap_size,
    )]
    pub(crate) fn last_definition_signature(self, db: &'db dyn Db) -> Signature<'db> {
        let literal = self.literal(db);
        if literal.has_separate_implementation(db) {
            self.updated_implementation_signature(db)
                .cloned()
                .unwrap_or_else(|| literal.last_definition_signature(db))
        } else {
            self.updated_signature(db)
                .and_then(|signature| signature.overloads.last().cloned())
                .unwrap_or_else(|| literal.last_definition_signature(db))
        }
    }

    /// Typed externally-visible "raw" signature of the last overload or implementation of this function.
    /// The `return_callable_typevar_scope` controls whether type variables that only appear in a
    /// return-position `Callable` stay bound to the function or move to the returned callable.
    #[salsa::tracked(
        returns(ref),
        cycle_initial=|_, _, _, _, _|Signature::bottom(),
        heap_size=ruff_memory_usage::heap_size,
    )]
    pub(super) fn last_definition_raw_signature(
        self,
        db: &'db dyn Db,
        return_callable_typevar_scope: ReturnCallableTypeVarScope,
    ) -> Signature<'db> {
        self.literal(db)
            .last_definition_raw_signature(db, return_callable_typevar_scope)
    }

    /// [`OverloadLiteral::parameter_signature`] of the last overload or implementation of this
    /// function: its raw signature short of a return type recovered from its body
    pub(super) fn last_definition_parameter_signature(
        self,
        db: &'db dyn Db,
        return_callable_typevar_scope: ReturnCallableTypeVarScope,
    ) -> &'db Signature<'db> {
        self.literal(db)
            .last_definition
            .parameter_signature(db, return_callable_typevar_scope)
    }

    /// The kind of this function with any `staticmethod` or `classmethod` taken off it.
    fn unwrapped_kind(self, db: &'db dyn Db) -> CallableTypeKind {
        if self.has_known_decorator(db, FunctionDecorators::BUILTIN_FUNCTION) {
            CallableTypeKind::Regular
        } else {
            CallableTypeKind::FunctionLike
        }
    }

    /// Return the kind for this function when it is converted into a [`CallableType`].
    pub(crate) fn callable_type_kind(self, db: &'db dyn Db) -> CallableTypeKind {
        if let Some(kind) = self.descriptor_kind(db) {
            return kind;
        }
        let literal = self.literal(db);
        if literal.is_classmethod(db) {
            CallableTypeKind::ClassMethodLike
        } else if literal.is_staticmethod(db) {
            CallableTypeKind::StaticMethodLike
        } else {
            self.unwrapped_kind(db)
        }
    }

    pub(super) fn runtime_class(self, db: &'db dyn Db) -> KnownClass {
        match self.callable_type_kind(db) {
            CallableTypeKind::ClassMethodLike => KnownClass::Classmethod,
            CallableTypeKind::StaticMethodLike => KnownClass::Staticmethod,
            CallableTypeKind::Regular => KnownClass::BuiltinFunctionType,
            _ => KnownClass::FunctionType,
        }
    }

    /// Convert the `FunctionType` into a [`CallableType`].
    pub(crate) fn into_callable_type(self, db: &'db dyn Db) -> CallableType<'db> {
        CallableType::new(db, self.signature(db), self.callable_type_kind(db))
    }

    pub(crate) fn into_bound_method_type(
        self,
        db: &'db dyn Db,
        self_instance: Type<'db>,
    ) -> BoundMethodType<'db> {
        BoundMethodType::new(db, self, self_instance)
    }

    pub(crate) fn find_legacy_typevars_impl(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        binding_context: Option<Definition<'db>>,
        typevars: &mut FxOrderSet<BoundTypeVarInstance<'db>>,
        visitor: &FindLegacyTypeVarsVisitor<'db>,
    ) {
        let signatures = self.signature(db);
        for signature in &signatures.overloads {
            signature.find_legacy_typevars_impl(db, env, binding_context, typevars, visitor);
        }
    }

    pub(super) fn normalize_recursive(
        self,
        db: &'db dyn Db,
        normalizer: &mut RecursiveTypeNormalizer<'_, 'db>,
        nested: bool,
    ) -> Option<Self> {
        let env = normalizer.env;
        visit_recursive_type_normalization(
            self.literal(db),
            nested,
            || None,
            || {
                let mut literal = self.literal(db);
                // A field specifier may refer back to this function or its result.
                if let Some(params) = literal.last_definition.dataclass_transformer_params(db) {
                    let params = params.recursive_type_normalized_impl(
                        db,
                        env,
                        normalizer.marker(),
                        nested,
                    )?;
                    literal.last_definition = literal
                        .last_definition
                        .with_dataclass_transformer_params(db, params);
                }
                let updated_signature = match self.updated_signature(db) {
                    Some(signature) => Some(signature.recursive_type_normalized_impl(
                        db,
                        env,
                        normalizer.marker(),
                        nested,
                    )?),
                    None => None,
                };
                let updated_implementation_callables =
                    match self.updated_implementation_callables(db) {
                        Some(callables) => Some(
                            callables
                                .iter()
                                .map(|callable| {
                                    callable.recursive_type_normalized_impl(
                                        db,
                                        env,
                                        normalizer.marker(),
                                        nested,
                                    )
                                })
                                .collect::<Option<Box<_>>>()?,
                        ),
                        None => None,
                    };
                Some(Self::new_internal(
                    db,
                    literal,
                    UpdatedFunctionSignatures::new(
                        updated_signature,
                        updated_implementation_callables,
                        self.applied_specializations(db).into(),
                    ),
                    self.descriptor_kind(db),
                ))
            },
        )
    }

    pub(super) fn as_abstract_method(
        self,
        db: &'db dyn Db,
        enclosing_class: ClassType<'db>,
    ) -> Option<AbstractMethodKind> {
        self.literal(db).as_abstract_method(db, enclosing_class)
    }
}

impl<'c, 'db> TypeRelationChecker<'_, 'c, 'db> {
    pub(super) fn check_function_pair(
        &self,
        db: &'db dyn Db,
        source: FunctionType<'db>,
        target: FunctionType<'db>,
    ) -> ConstraintSet<'db, 'c> {
        if source.literal(db) != target.literal(db)
            || source.descriptor_kind(db) != target.descriptor_kind(db)
        {
            return self.never();
        }
        self.check_callable_signature_pair(db, source.signature(db), target.signature(db))
    }
}

/// Returns `true` if the function body is stub-like, ignoring a leading docstring.
pub(crate) fn function_has_stub_body(node: &ast::StmtFunctionDef) -> bool {
    let suite = ast::helpers::body_without_leading_docstring(&node.body);

    suite.iter().all(|stmt| match stmt {
        ast::Stmt::Pass(_) => true,
        ast::Stmt::Expr(ast::StmtExpr { value, .. }) => value.is_ellipsis_literal_expr(),
        _ => false,
    })
}

/// Classify the body of this function:
/// - [`FunctionBodyKind::Stub`] if it is a stub function (i.e., only contains `pass` or `...`
/// - [`FunctionBodyKind::AlwaysRaisesNotImplementedError`] if it consists of a single
///   `raise NotImplementedError` statement
/// - [`FunctionBodyKind::Regular`] otherwise
///
/// In all cases, we allow a docstring as the first statement in the function body;
/// the analysis is only done on the remaining statements if the first is a docstring.
pub(super) fn function_body_kind<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    node: &ast::StmtFunctionDef,
    infer_type: impl Fn(&ast::Expr) -> Type<'db>,
) -> FunctionBodyKind {
    // Allow docstrings, but only as the first statement.
    let suite = ast::helpers::body_without_leading_docstring(&node.body);

    if function_has_stub_body(node) {
        return FunctionBodyKind::Stub;
    }

    if let [ast::Stmt::Raise(raise)] = suite
        && let ast::StmtRaise {
            exc: Some(exc),
            cause: None,
            node_index: _,
            range: _,
        } = raise
    {
        let exception = infer_type(exc);

        // `Never` is a subtype of every exception. An operand of this type
        // cannot produce an exception for `raise` to raise.
        if exception.is_equivalent_to(db, env, Type::Never) {
            return FunctionBodyKind::Regular;
        }

        if exception.is_subtype_of(
            db,
            env,
            UnionType::from_two_elements(
                db,
                env,
                KnownClass::NotImplementedError.to_class_literal(db, env),
                KnownClass::NotImplementedError.to_instance(db, env),
            ),
        ) {
            return FunctionBodyKind::AlwaysRaisesNotImplementedError;
        }
    }

    FunctionBodyKind::Regular
}

/// Classification of function body kinds.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum FunctionBodyKind {
    /// The function body only consists of `...`, `pass`, and/or a docstring.
    Stub,
    /// The function body consists of a single `raise NotImplementedError` statement,
    /// possibly preceded by a docstring.
    AlwaysRaisesNotImplementedError,
    /// Any function body that is not a stub and does not consist of a single
    /// `raise NotImplementedError` statement.
    Regular,
}

/// Non-exhaustive enumeration of known functions (e.g. `builtins.reveal_type`, ...) that might
/// have special behavior.
#[derive(
    Debug,
    Copy,
    Clone,
    PartialEq,
    Eq,
    Hash,
    strum_macros::EnumString,
    strum_macros::IntoStaticStr,
    get_size2::GetSize,
)]
#[strum(serialize_all = "snake_case")]
#[cfg_attr(test, derive(strum_macros::EnumIter))]
pub enum KnownFunction {
    /// `builtins.isinstance`
    #[strum(serialize = "isinstance")]
    IsInstance,
    /// `builtins.issubclass`
    #[strum(serialize = "issubclass")]
    IsSubclass,
    /// `builtins.hasattr`
    #[strum(serialize = "hasattr")]
    HasAttr,
    /// `builtins.getattr`
    #[strum(serialize = "getattr")]
    GetAttr,
    /// `builtins.reveal_type`, `typing.reveal_type` or `typing_extensions.reveal_type`
    RevealType,
    /// `builtins.len`
    Len,
    /// `builtins.repr`
    Repr,
    /// `builtins.print`
    Print,
    /// `builtins.format`
    Format,
    /// `builtins.ascii`
    Ascii,
    /// `builtins.__import__`, which returns the top-level module.
    #[strum(serialize = "__import__")]
    DunderImport,
    /// `collections.namedtuple`
    #[strum(serialize = "namedtuple")]
    NamedTuple,
    /// `importlib.import_module`, which returns the submodule.
    ImportModule,
    /// `typing(_extensions).final`
    Final,
    /// `typing(_extensions).disjoint_base`
    DisjointBase,
    /// [`typing(_extensions).no_type_check`](https://typing.python.org/en/latest/spec/directives.html#no-type-check)
    NoTypeCheck,
    /// `typing(_extensions).type_check_only`
    TypeCheckOnly,

    /// `typing(_extensions).assert_type`
    AssertType,
    /// `typing(_extensions).assert_never`
    AssertNever,
    /// `typing(_extensions).cast`
    Cast,
    /// `typing(_extensions).overload`
    Overload,
    /// `typing(_extensions).override`
    Override,
    /// `typing(_extensions).is_protocol`
    IsProtocol,
    /// `typing(_extensions).get_protocol_members`
    GetProtocolMembers,
    /// `typing(_extensions).runtime_checkable`
    RuntimeCheckable,
    /// `typing(_extensions).dataclass_transform`
    DataclassTransform,

    /// `abc.abstractmethod`
    #[strum(serialize = "abstractmethod")]
    AbstractMethod,

    /// `dataclasses.dataclass`
    Dataclass,
    /// `dataclasses.field`
    Field,

    /// `attr.attrs`, also exported as `attr.s`, `attr.attributes`, and `attr.dataclass`.
    #[strum(serialize = "attrs")]
    AttrAttrs,
    /// `attr.attrib`, also exported as `attr.ib` and `attr.attr`.
    #[strum(serialize = "attrib")]
    AttrAttrib,
    /// `attrs.field`
    AttrsField,
    /// `attrs.define`, also exported as `attrs.mutable`.
    #[strum(serialize = "define")]
    AttrsDefine,
    /// `attrs.frozen`
    #[strum(serialize = "frozen")]
    AttrsFrozen,

    /// `pydantic.fields.Field`
    #[strum(serialize = "Field")]
    PydanticField,
    /// `pydantic.functional_validators.field_validator`
    #[strum(serialize = "field_validator")]
    PydanticFieldValidator,

    /// `_pytest.fixtures.fixture` — the `@pytest.fixture` decorator
    #[strum(serialize = "fixture")]
    PytestFixture,
    /// `_pytest.outcomes.importorskip`, re-exported as `pytest.importorskip`.
    #[strum(serialize = "importorskip")]
    PytestImportOrSkip,
    /// `_pytest.fixtures.yield_fixture`
    #[strum(serialize = "yield_fixture")]
    PytestYieldFixture,
    /// `pytest_asyncio.plugin.fixture` — pytest-asyncio's `@pytest_asyncio.fixture`, which declares
    /// a pytest fixture that pytest-asyncio runs in every mode
    PytestAsyncioFixture,

    /// `basedpython_ui.runtime.composable` — the framework's `@composable`
    /// decorator, which marks a function as a composition scope
    #[strum(serialize = "composable")]
    BasedpythonUiComposable,
    /// `basedpython_ui.runtime.builder` — the framework's `@builder` decorator,
    /// which marks a widget builder: a function that emits into the composition
    /// being built
    #[strum(serialize = "builder")]
    BasedpythonUiBuilder,
    /// `basedpython_ui.runtime.state` — remembers a `State[T]` cell for the
    /// enclosing composition scope
    #[strum(serialize = "state")]
    BasedpythonUiState,
    /// `basedpython_ui.runtime.state_list`
    #[strum(serialize = "state_list")]
    BasedpythonUiStateList,
    /// `basedpython_ui.runtime.state_dict`
    #[strum(serialize = "state_dict")]
    BasedpythonUiStateDict,
    /// `basedpython_ui.runtime.derived` — a memoised `Derived[T]` over state
    #[strum(serialize = "derived")]
    BasedpythonUiDerived,
    /// `basedpython_ui.runtime.remember` — a value computed once per scope
    #[strum(serialize = "remember")]
    BasedpythonUiRemember,
    /// `basedpython_ui.runtime.launched_effect`
    #[strum(serialize = "launched_effect")]
    BasedpythonUiLaunchedEffect,
    /// `basedpython_ui.runtime.disposable_effect`
    #[strum(serialize = "disposable_effect")]
    BasedpythonUiDisposableEffect,
    /// `basedpython_ui.runtime.side_effect`
    #[strum(serialize = "side_effect")]
    BasedpythonUiSideEffect,
    /// `basedpython_ui.runtime.provide` — overrides an `Ambient[T]` for a subtree
    #[strum(serialize = "provide")]
    BasedpythonUiProvide,
    /// `basedpython_ui.app.run_app` — composes its `root` block into a window
    #[strum(serialize = "run_app")]
    BasedpythonUiRunApp,
    /// `basedpython_ui.app.compose_test` — composes its `root` block headlessly
    #[strum(serialize = "compose_test")]
    BasedpythonUiComposeTest,
    /// `basedpython_ui.app.open_window` — composes its `root` block into another window
    #[strum(serialize = "open_window")]
    BasedpythonUiOpenWindow,
    /// `functools.total_ordering`
    TotalOrdering,

    /// `inspect.getattr_static`
    GetattrStatic,

    /// `ty_extensions.static_assert`
    StaticAssert,
    /// basedpython: `basedpython_extensions.ignorable_return_value`
    IgnorableReturnValue,
    /// basedpython: `basedpython_extensions.must_use_return_value`
    MustUseReturnValue,
    /// basedpython: `basedpython_extensions.required_init`
    RequiredInit,
    /// basedpython: `basedpython_extensions.abstract`, which is `abc.abstractmethod` on a method
    /// and the `abstract` keyword on a class
    Abstract,
    /// basedpython: `basedpython_extensions.builtin_function`
    BuiltinFunction,
    /// `ty_extensions._internal.is_equivalent_to`
    IsEquivalentTo,
    /// `ty_extensions._internal.is_subtype_of`
    IsSubtypeOf,
    /// `ty_extensions._internal.is_constraint_set_subtype_of`
    IsConstraintSetSubtypeOf,
    /// `ty_extensions._internal.is_assignable_to`
    IsAssignableTo,
    /// `ty_extensions._internal.is_constraint_set_assignable_to`
    IsConstraintSetAssignableTo,
    /// `ty_extensions._internal.is_disjoint_from`
    IsDisjointFrom,
    /// `ty_extensions._internal.is_singleton`
    IsSingleton,
    /// `ty_extensions._internal.is_deeply_immutable` (basedpython)
    IsDeeplyImmutable,
    /// `ty_extensions._internal.generic_context`
    GenericContext,
    /// `ty_extensions._internal.into_callable`
    IntoCallable,
    /// `ty_extensions._internal.into_regular_callable`
    IntoRegularCallable,
    /// `ty_extensions._internal.dunder_all_names`
    DunderAllNames,
    /// `ty_extensions._internal.enum_members`
    EnumMembers,
    /// `ty_extensions._internal.all_members`
    AllMembers,
    /// `ty_extensions._internal.has_member`
    HasMember,
    /// `ty_extensions._internal.reveal_protocol_interface`
    RevealProtocolInterface,
    /// `ty_extensions._internal.reveal_mro`
    RevealMro,
    /// `struct.unpack`
    Unpack,
    /// `struct.unpack_from`
    UnpackFrom,
    /// `types.new_class`
    NewClass,
}

impl KnownFunction {
    pub fn into_classinfo_constraint_function(self) -> Option<ClassInfoConstraintFunction> {
        match self {
            Self::IsInstance => Some(ClassInfoConstraintFunction::IsInstance),
            Self::IsSubclass => Some(ClassInfoConstraintFunction::IsSubclass),
            _ => None,
        }
    }

    /// whether a function decorated by this one is a pytest fixture
    pub(crate) const fn declares_pytest_fixture(self) -> bool {
        matches!(
            self,
            Self::PytestFixture | Self::PytestYieldFixture | Self::PytestAsyncioFixture
        )
    }

    pub(crate) fn try_from_definition_and_name<'db>(
        db: &'db dyn Db,
        definition: Definition<'db>,
        name: &str,
    ) -> Option<Self> {
        // Special case: `__dataclass_transform__` is recognized as `DataclassTransform`
        // regardless of module, for backwards compatibility with earlier versions of the
        // `dataclass_transform` specification. This matches pyright's behavior:
        // https://github.com/microsoft/pyright/blob/1.1.396/packages/pyright-internal/src/analyzer/dataClasses.ts#L1024-L1033
        if name == "__dataclass_transform__" {
            return Some(Self::DataclassTransform);
        }

        let candidates: &[Self] = match name {
            "field" => &[Self::Field, Self::AttrsField],
            "fixture" => &[Self::PytestFixture, Self::PytestAsyncioFixture],
            _ => &[Self::from_str(name).ok()?],
        };

        let file = definition.program_file(db).resolver_file(db);
        let module = file_to_module(db, file)?.known(db)?;

        candidates
            .iter()
            .copied()
            .find(|candidate| candidate.check_module(module))
    }

    /// Return `true` if `self` is defined in `module`
    const fn check_module(self, module: KnownModule) -> bool {
        match self {
            Self::IsInstance
            | Self::IsSubclass
            | Self::HasAttr
            | Self::GetAttr
            | Self::Len
            | Self::Repr
            | Self::Print
            | Self::Format
            | Self::Ascii
            | Self::DunderImport => module.is_builtins(),
            Self::AssertType
            | Self::AssertNever
            | Self::Cast
            | Self::Overload
            | Self::Override
            | Self::RevealType
            | Self::Final
            | Self::IsProtocol
            | Self::GetProtocolMembers
            | Self::RuntimeCheckable
            | Self::DataclassTransform
            | Self::DisjointBase
            | Self::NoTypeCheck => {
                matches!(module, KnownModule::Typing | KnownModule::TypingExtensions)
            }
            Self::AbstractMethod => {
                matches!(module, KnownModule::Abc)
            }
            Self::Dataclass | Self::Field => {
                matches!(module, KnownModule::Dataclasses)
            }
            Self::AttrAttrs | Self::AttrAttrib => matches!(module, KnownModule::Attr),
            // Older attrs stubs define the modern API in `attr`.
            Self::AttrsDefine | Self::AttrsFrozen | Self::AttrsField => {
                matches!(module, KnownModule::Attr | KnownModule::Attrs)
            }
            Self::PydanticField => matches!(module, KnownModule::PydanticFields),
            Self::BasedpythonUiComposable
            | Self::BasedpythonUiBuilder
            | Self::BasedpythonUiState
            | Self::BasedpythonUiStateList
            | Self::BasedpythonUiStateDict
            | Self::BasedpythonUiDerived
            | Self::BasedpythonUiRemember
            | Self::BasedpythonUiLaunchedEffect
            | Self::BasedpythonUiDisposableEffect
            | Self::BasedpythonUiSideEffect
            | Self::BasedpythonUiProvide => matches!(module, KnownModule::BasedpythonUiRuntime),
            Self::BasedpythonUiRunApp
            | Self::BasedpythonUiComposeTest
            | Self::BasedpythonUiOpenWindow => {
                matches!(module, KnownModule::BasedpythonUiApp)
            }
            Self::PydanticFieldValidator => {
                matches!(module, KnownModule::PydanticFunctionalValidators)
            }
            Self::PytestFixture => matches!(module, KnownModule::PytestFixtures),
            Self::PytestAsyncioFixture => matches!(module, KnownModule::PytestAsyncioPlugin),
            Self::PytestImportOrSkip => matches!(module, KnownModule::PytestOutcomes),
            Self::PytestYieldFixture => matches!(module, KnownModule::PytestFixtures),
            Self::TotalOrdering => module.is_functools(),
            Self::GetattrStatic => module.is_inspect(),
            Self::StaticAssert => module.is_ty_extensions(),
            // basedpython: the bundled core declares them for a basedpython file, which uses them
            // without importing them, and the `basedpython-extensions` distribution defines them
            // for a program to import
            Self::IgnorableReturnValue
            | Self::MustUseReturnValue
            | Self::RequiredInit
            | Self::BuiltinFunction => {
                module.is_basedpython_extensions_core() || module.is_basedpython_extensions()
            }
            // a basedpython file has the keyword, so the bundled core has no need of the decorator
            Self::Abstract => module.is_basedpython_extensions(),
            Self::IsAssignableTo
            | Self::IsConstraintSetAssignableTo
            | Self::IsConstraintSetSubtypeOf
            | Self::IsDisjointFrom
            | Self::IsEquivalentTo
            | Self::IsSingleton
            | Self::IsDeeplyImmutable
            | Self::IsSubtypeOf
            | Self::GenericContext
            | Self::IntoCallable
            | Self::IntoRegularCallable
            | Self::DunderAllNames
            | Self::EnumMembers
            | Self::HasMember
            | Self::RevealProtocolInterface
            | Self::RevealMro
            | Self::AllMembers => module.is_ty_extensions_internal(),
            Self::ImportModule => module.is_importlib(),
            Self::Unpack | Self::UnpackFrom => {
                matches!(module, KnownModule::Struct)
            }
            Self::NewClass => {
                matches!(module, KnownModule::Types)
            }

            Self::TypeCheckOnly => matches!(module, KnownModule::Typing),
            Self::NamedTuple => matches!(module, KnownModule::Collections),
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Field | Self::AttrsField => "field",
            Self::PytestFixture | Self::PytestAsyncioFixture => "fixture",
            _ => self.into(),
        }
    }
}

/// Emit a `revealed-type` diagnostic for a `reveal_type(...)` call.
///
/// `declared_type` is the wider type the revealed place was declared with, when the call read
/// something narrower than the declaration allows.
pub(super) fn report_revealed_type<'db>(
    context: &InferContext<'db, '_>,
    revealed_type: Type<'db>,
    declared_type: Option<Type<'db>>,
    argument_node: impl Ranged,
) {
    let db = context.db();
    if let Some(builder) = context.report_diagnostic(DiagnosticId::RevealedType, Severity::Info) {
        let env = context.program_environment();
        let mut diag = builder.into_diagnostic("Revealed type");
        diag.annotate(
            Annotation::primary(context.span(argument_node)).message(format_args!(
                "`{}`",
                revealed_type.display(db, env).preserve_long_unions()
            )),
        );
        if let Some(declared_type) = declared_type {
            diag.info(format_args!(
                "Declared type: `{}`",
                declared_type.display(db, env).preserve_long_unions()
            ));
        }
    }
}

/// The declared type bounding the place a `reveal_type(...)` call reads, when the call revealed
/// something narrower.
pub(super) fn revealed_declared_type<'db>(
    context: &InferContext<'db, '_>,
    revealed_type: Type<'db>,
    call_expression: &ast::ExprCall,
) -> Option<Type<'db>> {
    let argument = call_expression.arguments.find_argument_value("obj", 0)?;
    declared_type_at_load(
        context.db(),
        context.program_environment(),
        context.program_file(),
        ast::ExprRef::from(argument),
        revealed_type,
    )
}

/// The return type `function` declares — the annotation it wrote, or what its body returns
/// when it wrote none.
///
/// This is the function's own signature, before a `decorator def` is expanded into the two
/// shapes it is applied in (`Signature::decorator_keyword_overloads`): both of those state
/// this same type, and the transpiler writes them out, so it has to be able to ask for it.
/// `None` when `function` is not a function literal.
pub fn declared_return_type<'db>(db: &'db dyn Db, function: Type<'db>) -> Option<Type<'db>> {
    let Type::FunctionLiteral(function) = function else {
        return None;
    };
    Some(function.literal(db).last_definition.signature(db).return_ty)
}

#[cfg(test)]
pub(crate) mod tests {
    use strum::IntoEnumIterator;

    use super::*;
    use crate::db::tests::setup_db;
    use crate::place::known_module_symbol;

    #[test]
    fn known_function_roundtrip_from_str() {
        let db = setup_db();

        for function in KnownFunction::iter() {
            let function_name = function.name();

            let module = match function {
                KnownFunction::Len
                | KnownFunction::Repr
                | KnownFunction::IsInstance
                | KnownFunction::HasAttr
                | KnownFunction::GetAttr
                | KnownFunction::IsSubclass
                | KnownFunction::Print
                | KnownFunction::Format
                | KnownFunction::Ascii
                | KnownFunction::DunderImport => KnownModule::Builtins,

                KnownFunction::AbstractMethod => KnownModule::Abc,

                KnownFunction::Dataclass | KnownFunction::Field => KnownModule::Dataclasses,

                KnownFunction::AttrAttrs | KnownFunction::AttrAttrib => KnownModule::Attr,
                KnownFunction::AttrsDefine
                | KnownFunction::AttrsFrozen
                | KnownFunction::AttrsField => KnownModule::Attrs,
                KnownFunction::PydanticField => KnownModule::PydanticFields,
                KnownFunction::PydanticFieldValidator => KnownModule::PydanticFunctionalValidators,
                KnownFunction::PytestFixture | KnownFunction::PytestYieldFixture => {
                    KnownModule::PytestFixtures
                }
                KnownFunction::PytestAsyncioFixture => KnownModule::PytestAsyncioPlugin,
                KnownFunction::BasedpythonUiComposable
                | KnownFunction::BasedpythonUiBuilder
                | KnownFunction::BasedpythonUiState
                | KnownFunction::BasedpythonUiStateList
                | KnownFunction::BasedpythonUiStateDict
                | KnownFunction::BasedpythonUiDerived
                | KnownFunction::BasedpythonUiRemember
                | KnownFunction::BasedpythonUiLaunchedEffect
                | KnownFunction::BasedpythonUiDisposableEffect
                | KnownFunction::BasedpythonUiSideEffect
                | KnownFunction::BasedpythonUiProvide => KnownModule::BasedpythonUiRuntime,
                KnownFunction::BasedpythonUiRunApp
                | KnownFunction::BasedpythonUiComposeTest
                | KnownFunction::BasedpythonUiOpenWindow => KnownModule::BasedpythonUiApp,
                KnownFunction::PytestImportOrSkip => KnownModule::PytestOutcomes,

                KnownFunction::GetattrStatic => KnownModule::Inspect,

                KnownFunction::Cast
                | KnownFunction::Final
                | KnownFunction::Overload
                | KnownFunction::Override
                | KnownFunction::RevealType
                | KnownFunction::AssertType
                | KnownFunction::AssertNever
                | KnownFunction::IsProtocol
                | KnownFunction::GetProtocolMembers
                | KnownFunction::RuntimeCheckable
                | KnownFunction::DataclassTransform
                | KnownFunction::DisjointBase
                | KnownFunction::NoTypeCheck => KnownModule::TypingExtensions,

                KnownFunction::TypeCheckOnly => KnownModule::Typing,

                KnownFunction::StaticAssert => KnownModule::TyExtensions,

                KnownFunction::IgnorableReturnValue
                | KnownFunction::MustUseReturnValue
                | KnownFunction::RequiredInit
                | KnownFunction::BuiltinFunction => KnownModule::BasedpythonExtensionsCore,

                KnownFunction::IsSingleton
                | KnownFunction::IsDeeplyImmutable
                | KnownFunction::IsSubtypeOf
                | KnownFunction::IsConstraintSetSubtypeOf
                | KnownFunction::GenericContext
                | KnownFunction::IntoCallable
                | KnownFunction::IntoRegularCallable
                | KnownFunction::DunderAllNames
                | KnownFunction::EnumMembers
                | KnownFunction::IsDisjointFrom
                | KnownFunction::IsAssignableTo
                | KnownFunction::IsConstraintSetAssignableTo
                | KnownFunction::IsEquivalentTo
                | KnownFunction::HasMember
                | KnownFunction::RevealProtocolInterface
                | KnownFunction::RevealMro
                | KnownFunction::AllMembers => KnownModule::TyExtensionsInternal,

                KnownFunction::Abstract => KnownModule::BasedpythonExtensions,
                KnownFunction::ImportModule => KnownModule::ImportLib,
                KnownFunction::NamedTuple => KnownModule::Collections,
                KnownFunction::TotalOrdering => KnownModule::Functools,
                KnownFunction::Unpack | KnownFunction::UnpackFrom => KnownModule::Struct,
                KnownFunction::NewClass => KnownModule::Types,
            };

            if module.is_third_party() {
                continue;
            }

            let function_definition =
                known_module_symbol(&db, &db.program_environment(), module, function_name)
                    .place
                    .expect_type()
                    .expect_function_literal()
                    .definition(&db);

            assert_eq!(
                KnownFunction::try_from_definition_and_name(
                    &db,
                    function_definition,
                    function_name
                ),
                Some(function),
                "The strum `EnumString` implementation appears to be incorrect for `{function_name}`"
            );
        }
    }
}
