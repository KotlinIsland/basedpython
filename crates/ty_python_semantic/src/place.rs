pub(crate) mod definitions;

use crate::{Program, ProgramEnvironment};
use itertools::Either;
use ruff_index::IndexSlice;
use ruff_python_ast::visitor::source_order::{self, SourceOrderVisitor};
use ruff_python_ast::{self as ast, PythonVersion};
use rustc_hash::FxHashMap;
use ty_module_resolver::{
    KnownModule, Module, ModuleName, file_to_module, resolve_module_confident,
};

use crate::dunder_all::dunder_all_names;
use crate::place_load::{
    ImplicitPlaceLoad, PlaceLoadMode, PlaceLoadResolutionProcedure, PlaceLoadResolutionStep,
    PlaceLoadSource, PlaceLoadSourceKind,
};
use crate::reachability::{
    NarrowingProjector, PredicateEvaluator, ProjectionSharing, ReachabilityConstraintsExtension,
    ReachabilityEvaluationCache, evaluate_reachability_with_cache, reachability_by_readings,
};
use crate::types::check_order::InferredInCheckOrder;
use crate::types::stub_implementation::stub_declared_type;
use crate::types::{
    DeclaredType, KnownClass, MemberLookupPolicy, Type, TypeAndQualifiers, TypeQualifiers,
    UnionType, binding_type, inferred_declaration, is_discarded_dict_key_assignment,
    may_exist_at_runtime,
};
use crate::{Db, FxIndexSet, FxOrderSet};
use ruff_db::files::File;
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::definition::{Definition, DefinitionKind, DefinitionState};
use ty_python_core::narrowing_constraints::ScopedNarrowingConstraint;
use ty_python_core::place::{PlaceExpr, ScopedPlaceId};
use ty_python_core::predicate::{Predicate, ScopedPredicateId};
use ty_python_core::reachability_constraints::ReachabilityConstraints;
use ty_python_core::scope::{FileScopeId, ScopeId};
use ty_python_core::static_dunder_all::{ModuleGetAttr, static_dunder_all};
use ty_python_core::{
    BindingKind, BindingWithConstraints, BindingWithConstraintsIterator, BoundnessAnalysis,
    DeclarationSources, DeclarationWithConstraint, DeclarationsIterator,
    ImportedFinalCandidatesIterator, PlaceTable, ProgramFile, SemanticIndex, Truthiness,
    global_scope, place_table, semantic_index, use_def_map,
};

pub(crate) use implicit_globals::{
    GlobalDeclarations, module_type_implicit_global_declaration, module_type_implicit_global_symbol,
};

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, get_size2::GetSize)]
pub(crate) enum Definedness {
    AlwaysDefined,
    PossiblyUndefined,
}

impl Definedness {
    pub(crate) const fn max(self, other: Self) -> Self {
        match (self, other) {
            (Definedness::AlwaysDefined, _) | (_, Definedness::AlwaysDefined) => {
                Definedness::AlwaysDefined
            }
            (Definedness::PossiblyUndefined, Definedness::PossiblyUndefined) => {
                Definedness::PossiblyUndefined
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, get_size2::GetSize)]
pub(crate) enum TypeOrigin {
    Declared,
    Inferred,
}

impl TypeOrigin {
    pub(crate) const fn is_declared(self) -> bool {
        matches!(self, TypeOrigin::Declared)
    }

    pub(crate) const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (TypeOrigin::Declared, TypeOrigin::Declared) => TypeOrigin::Declared,
            _ => TypeOrigin::Inferred,
        }
    }
}

/// How a place's raw type should be adjusted when accessed publicly.
///
/// For undeclared public symbols (e.g., class attributes without type annotations),
/// we store the raw inferred type and lazily apply the public-type policy when
/// converting the place into a public lookup result.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Default, get_size2::GetSize)]
pub(crate) enum PublicTypePolicy {
    /// Public lookup should expose the raw stored type.
    #[default]
    Raw,
    /// Public lookup should expose the stored type, promoted as the module holding the place
    /// promotes it.
    Promote(File),
}

/// the type an undeclared place exposes publicly: what an instance reads back off a class-body
/// `x = 0` is `int`, not the literal the assignment stores
///
/// basedpython: this is also the type an untyped declaration declares, wherever something else
/// is held to it — see `OverloadLiteral::property_initialiser_type`
pub(crate) fn promote_undeclared<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    file: File,
) -> Type<'db> {
    ty.promote_numbers_in(db, env, file)
        .promote_singletons(db, env)
}

/// The source definition provenance for a place.
#[derive(
    Debug, Clone, Copy, Default, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue,
)]
pub(crate) enum Provenance<'db> {
    /// No source definition is known.
    #[default]
    Unknown,
    /// Exactly one source definition is known.
    SingleDefinition(Definition<'db>),
    /// Multiple distinct source definitions contribute to the place. Instead of storing all of
    /// them, or selecting one arbitrarily, we currently discard provenance information in this
    /// case.
    MultipleDefinitions,
}

impl<'db> Provenance<'db> {
    pub(crate) fn from_definition(definition: Option<Definition<'db>>) -> Self {
        definition.map_or(Self::Unknown, Self::SingleDefinition)
    }

    /// Merge the provenance from two places.
    pub(crate) fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, provenance) | (provenance, Self::Unknown) => provenance,
            (Self::MultipleDefinitions, _) | (_, Self::MultipleDefinitions) => {
                Self::MultipleDefinitions
            }
            (Self::SingleDefinition(left), Self::SingleDefinition(right)) if left == right => self,
            (Self::SingleDefinition(_), Self::SingleDefinition(_)) => Self::MultipleDefinitions,
        }
    }

    pub(crate) fn definition(self) -> Option<Definition<'db>> {
        match self {
            Self::SingleDefinition(definition) => Some(definition),
            Self::Unknown | Self::MultipleDefinitions => None,
        }
    }
}

/// A defined place with its raw type, origin, definedness, public-type policy, and provenance.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct DefinedPlace<'db, T = Type<'db>> {
    pub(crate) ty: T,
    pub(crate) origin: TypeOrigin,
    pub(crate) definedness: Definedness,
    pub(crate) public_type_policy: PublicTypePolicy,
    pub(crate) provenance: Provenance<'db>,
}

impl<'db, T> DefinedPlace<'db, T> {
    pub(crate) fn new(ty: T) -> Self {
        Self {
            ty,
            origin: TypeOrigin::Inferred,
            definedness: Definedness::AlwaysDefined,
            public_type_policy: PublicTypePolicy::Raw,
            provenance: Provenance::Unknown,
        }
    }

    fn with_origin(mut self, origin: TypeOrigin) -> Self {
        self.origin = origin;
        self
    }

    fn with_type<U>(self, ty: U) -> DefinedPlace<'db, U> {
        DefinedPlace {
            ty,
            origin: self.origin,
            definedness: self.definedness,
            public_type_policy: self.public_type_policy,
            provenance: self.provenance,
        }
    }

    pub(crate) fn with_definedness(mut self, definedness: Definedness) -> Self {
        self.definedness = definedness;
        self
    }

    fn with_public_type_policy(mut self, public_type_policy: PublicTypePolicy) -> Self {
        self.public_type_policy = public_type_policy;
        self
    }

    fn with_definition(mut self, definition: Definition<'db>) -> Self {
        self.provenance = Provenance::SingleDefinition(definition);
        self
    }

    fn with_provenance(mut self, provenance: Provenance<'db>) -> Self {
        self.provenance = provenance;
        self
    }

    pub(crate) const fn is_definitely_defined(&self) -> bool {
        matches!(self.definedness, Definedness::AlwaysDefined)
    }
}

impl<'db> DefinedPlace<'db> {
    pub(crate) fn public_type(self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self.public_type_policy {
            PublicTypePolicy::Raw => self.ty,
            PublicTypePolicy::Promote(file) => promote_undeclared(db, env, self.ty, file),
        }
    }
}

/// The result of a place lookup, which can either be a (possibly undefined) type
/// or a completely undefined place.
///
/// If a place has both a binding and a declaration, the result of the binding is used.
///
/// Consider this example:
/// ```py
/// bound = 1
/// declared: int
///
/// if flag:
///     possibly_unbound = 2
///     possibly_undeclared: int
///
/// if flag:
///     bound_or_declared = 1
/// else:
///     bound_or_declared: int
/// ```
///
/// If we look up places in this scope, we would get the following results:
/// ```rs
/// bound:               Place::Defined(DefinedPlace { ty: Literal[1], origin: TypeOrigin::Inferred, definedness: Definedness::AlwaysDefined, .. }),
/// declared:            Place::Defined(DefinedPlace { ty: int, origin: TypeOrigin::Declared, definedness: Definedness::AlwaysDefined, .. }),
/// possibly_unbound:    Place::Defined(DefinedPlace { ty: Literal[2], origin: TypeOrigin::Inferred, definedness: Definedness::PossiblyUndefined, .. }),
/// possibly_undeclared: Place::Defined(DefinedPlace { ty: int, origin: TypeOrigin::Declared, definedness: Definedness::PossiblyUndefined, .. }),
/// bound_or_declared:   Place::Defined(DefinedPlace { ty: Literal[1], origin: TypeOrigin::Inferred, definedness: Definedness::PossiblyUndefined, .. }),
/// non_existent:        Place::Undefined,
/// ```
#[derive(
    Debug, Clone, Copy, Default, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue,
)]
pub(crate) enum Place<'db> {
    Defined(DefinedPlace<'db>),
    #[default]
    Undefined,
}

impl<'db> Place<'db> {
    /// Constructor that creates a [`Place`] with type origin [`TypeOrigin::Inferred`] and definedness [`Definedness::AlwaysDefined`].
    pub(crate) fn bound(ty: impl Into<Type<'db>>) -> Self {
        Place::Defined(DefinedPlace::new(ty.into()))
    }

    /// Constructor that creates a [`Place`] with type origin [`TypeOrigin::Declared`] and definedness [`Definedness::AlwaysDefined`].
    pub(crate) fn declared(ty: impl Into<Type<'db>>) -> Self {
        Place::Defined(DefinedPlace::new(ty.into()).with_origin(TypeOrigin::Declared))
    }

    /// Returns this place with the given definition attached. A no-op for [`Place::Undefined`].
    #[must_use]
    pub(crate) fn with_definition(self, definition: Definition<'db>) -> Self {
        match self {
            Place::Defined(defined) => Place::Defined(defined.with_definition(definition)),
            Place::Undefined => Place::Undefined,
        }
    }

    /// Returns this place with the given provenance attached. A no-op for [`Place::Undefined`].
    #[must_use]
    pub(crate) fn with_provenance(self, provenance: Provenance<'db>) -> Self {
        match self {
            Place::Defined(defined) => Place::Defined(defined.with_provenance(provenance)),
            Place::Undefined => Place::Undefined,
        }
    }

    pub(crate) fn is_equal_ignoring_provenance(self, other: Self) -> bool {
        match (self, other) {
            (Place::Defined(left), Place::Defined(right)) => {
                left.ty == right.ty
                    && left.origin == right.origin
                    && left.definedness == right.definedness
                    && left.public_type_policy == right.public_type_policy
            }
            (Place::Undefined, Place::Undefined) => true,
            _ => false,
        }
    }

    pub(crate) fn is_undefined(&self) -> bool {
        matches!(self, Place::Undefined)
    }

    /// Returns the type of the place, ignoring possible undefinedness.
    ///
    /// If the place is *definitely* undefined, this function will return `None`. Otherwise,
    /// if there is at least one control-flow path where the place is defined, return the type.
    pub(crate) fn ignore_possibly_undefined(&self) -> Option<Type<'db>> {
        match self {
            Place::Defined(defined) => Some(defined.ty),
            Place::Undefined => None,
        }
    }

    /// Returns the raw stored type of the place.
    ///
    /// Any public-type adjustment is applied lazily when converting to `LookupResult`.
    pub(crate) fn raw_type(&self) -> Option<Type<'db>> {
        match self {
            Place::Defined(defined) => Some(defined.ty),
            Place::Undefined => None,
        }
    }

    #[cfg(test)]
    #[track_caller]
    pub(crate) fn expect_type(self) -> Type<'db> {
        self.ignore_possibly_undefined()
            .expect("Expected a (possibly undefined) type, not an undefined place")
    }

    #[must_use]
    fn map_type(self, f: impl FnOnce(Type<'db>) -> Type<'db>) -> Place<'db> {
        match self {
            Place::Defined(defined) => Place::Defined(DefinedPlace {
                ty: f(defined.ty),
                ..defined
            }),
            Place::Undefined => Place::Undefined,
        }
    }

    /// Set the public-type policy for this place.
    #[must_use]
    fn with_public_type_policy(self, new_public_type_policy: PublicTypePolicy) -> Place<'db> {
        match self {
            Place::Defined(defined) => {
                Place::Defined(defined.with_public_type_policy(new_public_type_policy))
            }
            Place::Undefined => Place::Undefined,
        }
    }

    #[must_use]
    pub(crate) fn with_qualifiers(self, qualifiers: TypeQualifiers) -> PlaceAndQualifiers<'db> {
        PlaceAndQualifiers {
            place: self,
            qualifiers,
        }
    }

    /// Try to call `__get__(None, owner)` on the type of this place (not on the meta type).
    /// If it succeeds, return the `__get__` return type. Otherwise, returns the original place.
    /// This is used to resolve (potential) descriptor attributes.
    pub(crate) fn try_call_dunder_get(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        owner: Type<'db>,
    ) -> Place<'db> {
        match self {
            Place::Defined(
                place @ DefinedPlace {
                    ty: Type::Union(union),
                    ..
                },
            ) => union.map_with_boundness(db, env, |elem| {
                Place::Defined(DefinedPlace { ty: *elem, ..place })
                    .try_call_dunder_get(db, env, owner)
            }),

            Place::Defined(
                place @ DefinedPlace {
                    ty: Type::Intersection(intersection),
                    ..
                },
            ) => intersection.map_with_boundness(db, env, |elem| {
                Place::Defined(DefinedPlace { ty: *elem, ..place })
                    .try_call_dunder_get(db, env, owner)
            }),

            Place::Defined(defined) => {
                let result = defined
                    .ty
                    .try_call_dunder_get(db, env, None, owner)
                    .unwrap_or_else(|error| Some(error.fallback()));
                if let Some(result) = result {
                    Place::Defined(DefinedPlace {
                        ty: result.return_type,
                        provenance: Provenance::Unknown,
                        ..defined
                    })
                } else {
                    self
                }
            }

            Place::Undefined => Place::Undefined,
        }
    }

    pub(crate) const fn is_definitely_bound(&self) -> bool {
        matches!(
            self,
            Place::Defined(DefinedPlace {
                definedness: Definedness::AlwaysDefined,
                ..
            })
        )
    }
}

impl<'db> From<LookupResult<'db>> for PlaceAndQualifiers<'db> {
    fn from(value: LookupResult<'db>) -> Self {
        match value {
            Ok(type_and_qualifiers) => Place::Defined(
                DefinedPlace::new(type_and_qualifiers.inner_type())
                    .with_origin(type_and_qualifiers.origin())
                    .with_provenance(type_and_qualifiers.provenance()),
            )
            .with_qualifiers(type_and_qualifiers.qualifiers()),
            Err(LookupError::Undefined(qualifiers)) => Place::Undefined.with_qualifiers(qualifiers),
            Err(LookupError::PossiblyUndefined(type_and_qualifiers)) => Place::Defined(
                DefinedPlace::new(type_and_qualifiers.inner_type())
                    .with_origin(type_and_qualifiers.origin())
                    .with_definedness(Definedness::PossiblyUndefined)
                    .with_provenance(type_and_qualifiers.provenance()),
            )
            .with_qualifiers(type_and_qualifiers.qualifiers()),
        }
    }
}

/// Possible ways in which a place lookup can (possibly or definitely) fail.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum LookupError<'db> {
    Undefined(TypeQualifiers),
    PossiblyUndefined(TypeAndQualifiers<'db>),
}

impl<'db> LookupError<'db> {
    /// Fallback (wholly or partially) to `fallback` to create a new [`LookupResult`].
    pub(crate) fn or_fall_back_to(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        fallback: PlaceAndQualifiers<'db>,
    ) -> LookupResult<'db> {
        let fallback = fallback.into_lookup_result(db, env);
        match (&self, &fallback) {
            (LookupError::Undefined(_), _) => fallback,
            (LookupError::PossiblyUndefined { .. }, Err(LookupError::Undefined(_))) => Err(self),
            (LookupError::PossiblyUndefined(ty), Ok(ty2)) => Ok(TypeAndQualifiers::new(
                UnionType::from_two_elements(db, env, ty.inner_type(), ty2.inner_type()),
                ty.origin().merge(ty2.origin()),
                ty.qualifiers().union(ty2.qualifiers()),
            )
            .with_provenance(ty.provenance().or(ty2.provenance()))),
            (LookupError::PossiblyUndefined(ty), Err(LookupError::PossiblyUndefined(ty2))) => {
                Err(LookupError::PossiblyUndefined(
                    TypeAndQualifiers::new(
                        UnionType::from_two_elements(db, env, ty.inner_type(), ty2.inner_type()),
                        ty.origin().merge(ty2.origin()),
                        ty.qualifiers().union(ty2.qualifiers()),
                    )
                    .with_provenance(ty.provenance().or(ty2.provenance())),
                ))
            }
        }
    }
}

/// A [`Result`] type in which the `Ok` variant represents a definitely bound place
/// and the `Err` variant represents a place that is either definitely or possibly unbound.
///
/// Note that this type is exactly isomorphic to [`Place`].
/// In the future, we could possibly consider removing `Place` and using this type everywhere instead.
pub(crate) type LookupResult<'db> = Result<TypeAndQualifiers<'db>, LookupError<'db>>;

/// Infer the public type of a symbol (its type as seen from outside its scope) in the given
/// `scope`.
#[allow(unused)]
pub(crate) fn symbol<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    name: &str,
    considered_definitions: ConsideredDefinitions,
) -> PlaceAndQualifiers<'db> {
    symbol_impl(
        db,
        scope,
        None,
        name,
        RequiresExplicitReExport::No,
        considered_definitions,
    )
}

/// Infers the public type of an explicit module-global symbol as seen from within the same file.
///
/// Note that all global scopes also include various "implicit globals" such as `__name__`,
/// `__doc__` and `__file__`. This function **does not** consider those symbols; it will return
/// `Place::Undefined` for them. Use the (currently test-only) `global_symbol` query to also include
/// those additional symbols.
///
/// Use [`imported_symbol`] to perform the lookup as seen from outside the file (e.g. via imports).
pub(crate) fn explicit_global_symbol<'db>(
    db: &'db dyn Db,
    index: &SemanticIndex<'db>,
    name: &str,
) -> PlaceAndQualifiers<'db> {
    let global = FileScopeId::global();
    symbol_impl(
        db,
        index.scope_id(global),
        Some(index.place_table(global)),
        name,
        RequiresExplicitReExport::No,
        ConsideredDefinitions::AllReachable,
    )
}

/// Infers the public type of an explicit module-global symbol as seen from within the same file.
///
/// Unlike [`explicit_global_symbol`], this function also considers various "implicit globals"
/// such as `__name__`, `__doc__` and `__file__`. These are looked up as attributes on `types.ModuleType`
/// rather than being looked up as symbols explicitly defined/declared in the global scope.
///
/// Use [`imported_symbol`] to perform the lookup as seen from outside the file (e.g. via imports).
#[allow(unused)]
pub(crate) fn global_symbol<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
) -> PlaceAndQualifiers<'db> {
    let env = ProgramEnvironment::from_file(file);
    explicit_global_symbol(db, semantic_index(db, file), name).or_fall_back_to(db, &env, || {
        module_type_implicit_global_symbol(db, file, name)
    })
}

/// basedpython: what a name the transpiled program reads holds when the program runs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeBinding {
    /// on every path to the read, a binding the program runs holds the name, and it is the
    /// binding the checker resolved
    Bound,
    /// on some path to the read nothing the program runs has bound the name: it is bound only
    /// under `if TYPE_CHECKING:`, only on some paths, or only further on
    Unbound,
    /// the program binds the name, but a binding the checker resolves never runs — it is made
    /// under `if TYPE_CHECKING:` — so the value read need not be what the checker resolved
    NotTheCheckers,
    /// a name a lowering writes for a module-level binding or a builtin, which a nearer binding
    /// hides where the lowering would write it
    Hidden,
}

impl RuntimeBinding {
    /// why a runtime check naming `name` cannot run here, for a diagnostic's message
    pub(crate) fn why_not_checkable(self, name: &str) -> String {
        match self {
            RuntimeBinding::Bound => format!("`{name}` is the class the checker resolved"),
            RuntimeBinding::Unbound => format!("`{name}` is not bound when it runs"),
            RuntimeBinding::NotTheCheckers => format!(
                "the `{name}` bound when it runs need not be the class the checker resolved"
            ),
            RuntimeBinding::Hidden => format!("`{name}` is hidden by a nearer binding of it"),
        }
    }

    /// why `name`, read where a lowering would write it, cannot be read there
    pub(crate) fn describe(self, name: &str) -> String {
        match self {
            RuntimeBinding::Bound => format!("`{name}` holds the binding the checker resolved"),
            RuntimeBinding::Unbound => format!(
                "`{name}` is not bound when this runs: it is bound only under \
                 `if TYPE_CHECKING:`, only on some paths, or further on"
            ),
            RuntimeBinding::NotTheCheckers => format!(
                "the `{name}` bound when this runs need not be the class the checker resolved: \
                 the checker reads a binding of `{name}` made under `if TYPE_CHECKING:`, which \
                 never runs"
            ),
            RuntimeBinding::Hidden => format!(
                "`{name}` here would read a nearer binding of it rather than the one the checker \
                 resolved"
            ),
        }
    }
}

/// a name the transpiled program reads, and where it reads it
#[derive(Clone, Copy)]
pub(crate) enum RuntimeRead<'a> {
    /// a name the source writes, read where it is written
    Written(ast::ExprRef<'a>),
    /// a module-level name a lowering writes into code at `range` of `scope`
    Global { name: &'a str, range: TextRange },
}

/// basedpython: what `read` holds when the transpiled program runs — the one question every
/// lowering that writes a name into code that runs asks first.
///
/// a name the source writes is read where it is written, and holds what ty resolves there. a
/// module-level name a lowering writes is read inside one of the module's own statements,
/// which the program runs in order; that statement may be a `def` or a `class` whose body runs
/// later, but which code runs it, and when, is not known here, so the name is asked about at
/// the point the statement itself runs. it is bound there if every binding of it is made above
/// that statement, and either, by the end of the module, every path has bound it and none has
/// unbound it — a `del`, a binding made only in one branch of a conditional expression — or
/// every binding of it is one a statement at the top of the module always makes once it
/// completes, which a module the checker finds never ends, one that stops with `sys.exit()`
/// say, needs. a binding made under `if TYPE_CHECKING:` never runs, which is how an import
/// cycle is broken
///
/// the answer reads the bindings the module makes after the read, and the conditions they
/// are made under, so it is asked only once the scopes around the read are inferred
/// ([`InferredInCheckOrder`]), never by inference itself: asked from inside the module's
/// inference, each later condition would be inferred inside the inference of the next.
/// inference records where to ask ([`crate::types::runtime_reads`])
pub(crate) fn runtime_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    read: RuntimeRead<'_>,
    inferred: InferredInCheckOrder<'db>,
) -> RuntimeBinding {
    // a question is asked of the file whose inference the proof is for, and of no other
    let file = inferred.file();
    let index = semantic_index(db, file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    match read {
        RuntimeRead::Written(expr) => written_runtime_binding(db, env, file, index, expr),
        RuntimeRead::Global { name, range, .. } => {
            let global = global_scope(db, file);
            let Some(symbol) = place_table(db, global).symbol_id(name) else {
                return RuntimeBinding::Unbound;
            };
            let Some(statement) = module
                .suite()
                .iter()
                .find(|statement| statement.range().contains_range(range))
            else {
                return RuntimeBinding::Unbound;
            };
            let use_def = use_def_map(db, global);
            match tally_bindings(db, env, index, use_def.end_of_scope_symbol_bindings(symbol))
                .runtime_binding()
            {
                RuntimeBinding::Bound => {}
                _ if made_by_completed_statements(db, file, &module, name) => {}
                other => return other,
            }
            let bindings = use_def.reachable_symbol_bindings(symbol);
            let predicates = bindings.predicates();
            let reachability_constraints = bindings.reachability_constraints();
            let above = bindings.into_iter().all(|binding| {
                let DefinitionState::Defined(definition) = binding.binding else {
                    return true;
                };
                evaluate_reachability_with_cache(
                    db,
                    env,
                    None,
                    reachability_constraints,
                    predicates,
                    binding.reachability_constraint,
                )
                .is_always_false()
                    || definition.full_range(db, &module).range().end() <= statement.start()
            });
            if above {
                RuntimeBinding::Bound
            } else {
                RuntimeBinding::Unbound
            }
        }
    }
}

/// basedpython: whether every binding `file` makes of the module-level `name` binds one and
/// the same class, so that whenever the program finds the name bound it holds that class. a
/// name that is not yet bound, or bound only on some paths, passes: what this answers is what
/// the name holds once it is there
pub(crate) fn binds_one_class_wherever_bound<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
) -> bool {
    let Some(bindings) = bindings_alone(db, file, name) else {
        return false;
    };
    let mut classes = bindings
        .into_iter()
        .map(|definition| binding_type(db, definition));
    let Some(Type::ClassLiteral(class)) = classes.next() else {
        return false;
    };
    classes.all(|bound| bound == Type::ClassLiteral(class))
}

/// whether every binding `file` makes of the module-level `name` is made by a statement at the
/// top of the module that always makes it once it completes — an import, a `class`, a `def`,
/// an assignment — rather than one inside an `if`, a `try` or an expression. the module runs
/// those statements in order, and one that raises stops it, so whatever runs below such a
/// binding runs after it was made
fn made_by_completed_statements<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    module: &ParsedModuleRef,
    name: &str,
) -> bool {
    bindings_alone(db, file, name).is_some_and(|bindings| {
        !bindings.is_empty()
            && bindings.into_iter().all(|definition| {
                let range = definition.full_range(db, module).range();
                let Some(statement) = module
                    .suite()
                    .iter()
                    .find(|statement| statement.range().contains_range(range))
                else {
                    return false;
                };
                matches!(
                    (definition.kind(db), statement),
                    (DefinitionKind::Import(_), ast::Stmt::Import(_))
                        | (DefinitionKind::ImportFrom(_), ast::Stmt::ImportFrom(_))
                        | (DefinitionKind::Class(_), ast::Stmt::ClassDef(_))
                        | (DefinitionKind::Function(_), ast::Stmt::FunctionDef(_))
                        | (DefinitionKind::TypeAlias(_), ast::Stmt::TypeAlias(_))
                        | (DefinitionKind::Assignment(_), ast::Stmt::Assign(_))
                        | (
                            DefinitionKind::AnnotatedAssignment(_),
                            ast::Stmt::AnnAssign(_)
                        )
                )
            })
    })
}

/// every binding `file`'s global scope makes of the module-level `name`, reached by the checker
/// or not, when nothing else changes what the name holds: none is made only for the checker,
/// nothing unbinds the name, and no other scope declares it `global`
fn bindings_alone<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
) -> Option<Vec<Definition<'db>>> {
    let global = global_scope(db, file);
    let symbol = place_table(db, global).symbol_id(name)?;
    if declared_global_elsewhere(db, file, name) {
        return None;
    }
    let use_def = use_def_map(db, global);
    let place = ScopedPlaceId::Symbol(symbol);
    if use_def.deletions().any(|(_, deleted)| deleted == place) {
        return None;
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    let in_stub = file.file(db).is_stub(db);
    let mut bindings = Vec::new();
    for (_, definition, _) in use_def.definitions_with_usage() {
        if definition.place(db) != place
            || !definition.kind(db).category(in_stub, &module).is_binding()
        {
            continue;
        }
        if made_only_for_the_checker(db, definition) {
            return None;
        }
        bindings.push(definition);
    }
    Some(bindings)
}

/// whether a scope of `file` other than its global one declares `name` `global`, which is how
/// a function rebinds a module-level name. the module's own bindings of it do not show that
fn declared_global_elsewhere(db: &dyn Db, file: ProgramFile<'_>, name: &str) -> bool {
    let global = global_scope(db, file).file_scope_id(db);
    semantic_index(db, file).scope_ids().any(|scope| {
        let table = place_table(db, scope);
        scope.file_scope_id(db) != global
            && table
                .symbol_id(name)
                .is_some_and(|id| table.symbol(id).is_global())
    })
}

/// [`runtime_binding`] of a name the source writes, resolved where it is written
fn written_runtime_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    index: &'db SemanticIndex<'db>,
    expr: ast::ExprRef<'_>,
) -> RuntimeBinding {
    // a name the index never saw (inside a string annotation, or a word basedpython reads
    // as syntax) is not one the program reads as a name
    let (Some(scope), Some(_)) = (index.try_expression_scope_id(&expr), index.try_use_id(expr))
    else {
        return RuntimeBinding::Bound;
    };
    let scope = scope.to_scope_id(db, file);
    let Some(place) = PlaceExpr::try_from_expr(expr) else {
        return RuntimeBinding::Bound;
    };
    let mut resolution = PlaceLoadResolutionProcedure::new(
        db,
        index,
        scope,
        &place,
        PlaceLoadMode::AtExpression(expr),
    );
    loop {
        match resolution.next() {
            Some(PlaceLoadResolutionStep::Source(source)) => {
                let tally = runtime_tally(db, env, index, source);
                if !tally.is_empty() {
                    return tally.runtime_binding();
                }
            }
            Some(PlaceLoadResolutionStep::MemberResolutionCondition(_)) => {}
            Some(PlaceLoadResolutionStep::Exhausted(_)) | None => break,
        }
    }
    // nothing binds it on the way here: either the program binds it only further on, or
    // no binding in the program supplies it — a name basedpython resolves itself, which the
    // transpiler makes available
    match is_forward_reference(db, env, file, expr) {
        Some(true) => RuntimeBinding::Unbound,
        Some(false) | None => RuntimeBinding::Bound,
    }
}

/// basedpython: whether `definition` may be made only for the checker: the checker reads
/// `typing.TYPE_CHECKING` as `True` and the program reads it as `False`, so a binding whose
/// making, or whose value, depends on the constant need not be one the program makes.
///
/// a binding depends on the constant when a condition deciding whether it is made reads it —
/// the test of an enclosing `if`, `elif` or `while` and those before it, the subject, patterns
/// and guards of an enclosing `match` case and those before it, or an expression around the
/// binding such as a conditional expression or `and` holding a walrus —
/// or when its value reads it, as `Foo = _F if TYPE_CHECKING else None` does. a condition
/// reads the constant when any name in it resolves to a binding that carries it: the
/// constant's declaration, imported under any name, or a binding whose value reads it. this
/// does not ask which way the condition goes: `if not TYPE_CHECKING:` counts, and so does
/// `if TYPE_CHECKING and x:`, whose body the program may never run either
#[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _| false, heap_size=ruff_memory_usage::heap_size)]
pub(crate) fn made_only_for_the_checker<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let file = definition.program_file(db);
    let index = semantic_index(db, file);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let range = definition.full_range(db, &module).range();
    if index.is_in_type_checking_block(definition.file_scope(db), range) {
        return true;
    }
    let reader = TypeCheckingReader { db, file };
    statements_check_only(&reader, module.suite(), range)
        || carries_type_checking(db, definition)
        || match definition.kind(db) {
            // a binding imported from another module is made only for the checker when the
            // binding it imports is
            DefinitionKind::Import(_)
            | DefinitionKind::ImportFrom(_)
            | DefinitionKind::StarImport(_) => {
                resolved_definitions(db, definition).any(|resolved| match resolved {
                    ResolvedTarget::Definition(resolved) => {
                        resolved != definition && made_only_for_the_checker(db, resolved)
                    }
                    ResolvedTarget::Module(_) => false,
                })
            }
            _ => false,
        }
}

/// whether `range`, inside one of `body`'s statements, is reached only past a condition that
/// reads the `TYPE_CHECKING` constant
fn statements_check_only(
    reader: &TypeCheckingReader<'_>,
    body: &[ast::Stmt],
    range: TextRange,
) -> bool {
    let Some(statement) = body
        .iter()
        .find(|statement| statement.range().contains_range(range))
    else {
        return false;
    };
    let holds = |body: &[ast::Stmt]| body.iter().any(|s| s.range().contains_range(range));
    // the conditions decided before `range` is reached, and the body holding it, if any
    let (guards, inner): (Vec<Guard>, Option<&[ast::Stmt]>) = match statement {
        ast::Stmt::If(node) => {
            let clauses = std::iter::once((Some(&*node.test), &node.body[..], node.test.start()))
                .chain(
                    node.elif_else_clauses
                        .iter()
                        .map(|clause| (clause.test.as_ref(), &clause.body[..], clause.start())),
                )
                .collect::<Vec<_>>();
            let taken = clauses
                .iter()
                .rposition(|(_, _, start)| *start <= range.start())
                .unwrap_or_default();
            let guards = clauses[..=taken]
                .iter()
                .filter_map(|(test, _, _)| test.map(Guard::Expr))
                .collect();
            let body = clauses[taken].1;
            (guards, holds(body).then_some(body))
        }
        ast::Stmt::While(node) => (
            vec![Guard::Expr(&node.test)],
            [&node.body[..], &node.orelse[..]]
                .into_iter()
                .find(|body| holds(body)),
        ),
        // the checker never takes the body of a `for` or an `except` clause to run for
        // certain, so a binding made only there is one it already finds possibly unbound
        ast::Stmt::For(node) => (
            Vec::new(),
            [&node.body[..], &node.orelse[..]]
                .into_iter()
                .find(|body| holds(body)),
        ),
        ast::Stmt::Try(node) => (
            Vec::new(),
            std::iter::once(&node.body[..])
                .chain(node.handlers.iter().map(|handler| match handler {
                    ast::ExceptHandler::ExceptHandler(handler) => &handler.body[..],
                }))
                .chain([&node.orelse[..], &node.finalbody[..]])
                .find(|body| holds(body)),
        ),
        ast::Stmt::Match(node) => {
            // a case is tried only once the subject is evaluated and every case before it
            // has failed to match
            let taken = node
                .cases
                .iter()
                .position(|case| case.range().contains_range(range));
            let tried = taken.map_or(0, |taken| taken + 1);
            let guards = std::iter::once(Guard::Expr(&node.subject))
                .chain(node.cases[..tried].iter().flat_map(|case| {
                    std::iter::once(Guard::Pattern(&case.pattern))
                        .chain(case.guard.as_deref().map(Guard::Expr))
                }))
                .collect();
            let body = taken.map(|taken| &node.cases[taken].body[..]);
            (guards, body.filter(|body| holds(body)))
        }
        ast::Stmt::With(node) => (Vec::new(), holds(&node.body).then_some(&node.body[..])),
        ast::Stmt::FunctionDef(node) => (Vec::new(), holds(&node.body).then_some(&node.body[..])),
        ast::Stmt::ClassDef(node) => (Vec::new(), holds(&node.body).then_some(&node.body[..])),
        _ => (Vec::new(), None),
    };
    if guards.into_iter().any(|guard| reader.reads(guard)) {
        return true;
    }
    match inner {
        Some(body) => statements_check_only(reader, body, range),
        // the binding is made in the statement itself, by an expression it may stand inside
        None => {
            let mut around = AroundBinding {
                reader,
                range,
                found: false,
            };
            source_order::walk_stmt(&mut around, statement);
            around.found
        }
    }
}

/// a condition deciding whether a binding is made
#[derive(Clone, Copy)]
enum Guard<'a> {
    Expr(&'a ast::Expr),
    Pattern(&'a ast::Pattern),
}

/// finds an expression standing around a binding's range that reads the `TYPE_CHECKING`
/// constant, without entering the statement's nested bodies
struct AroundBinding<'r, 'db> {
    reader: &'r TypeCheckingReader<'db>,
    range: TextRange,
    found: bool,
}

impl<'a> SourceOrderVisitor<'a> for AroundBinding<'_, '_> {
    fn visit_body(&mut self, _body: &'a [ast::Stmt]) {}

    fn visit_expr(&mut self, expr: &'a ast::Expr) {
        if self.found || !expr.range().contains_range(self.range) || expr.range() == self.range {
            return;
        }
        if self.reader.reads(Guard::Expr(expr)) {
            self.found = true;
        } else {
            source_order::walk_expr(self, expr);
        }
    }
}

/// answers whether an expression of `file` reads the `TYPE_CHECKING` constant
struct TypeCheckingReader<'db> {
    db: &'db dyn Db,
    file: ProgramFile<'db>,
}

impl<'db> TypeCheckingReader<'db> {
    fn reads(&self, guard: Guard<'_>) -> bool {
        let mut visitor = ReadsTypeChecking {
            reader: self,
            found: false,
        };
        match guard {
            Guard::Expr(expr) => visitor.visit_expr(expr),
            Guard::Pattern(pattern) => visitor.visit_pattern(pattern),
        }
        visitor.found
    }

    /// the bindings `expr` reads: those of a name that reach it, or the module members an
    /// attribute of a module names
    fn definitions(&self, expr: &ast::Expr) -> Vec<Definition<'db>> {
        match expr {
            ast::Expr::Name(_) => self.reaching_definitions(expr),
            ast::Expr::Attribute(attribute) => self
                .definitions(&attribute.value)
                .into_iter()
                .flat_map(|definition| resolved_definitions(self.db, definition))
                .collect::<Vec<_>>()
                .into_iter()
                .flat_map(|module| match module {
                    ResolvedTarget::Module(module) => {
                        crate::types::definition_resolution::find_symbol_in_scope(
                            self.db,
                            global_scope(self.db, module),
                            attribute.attr.as_str(),
                        )
                        .into_iter()
                        .collect()
                    }
                    ResolvedTarget::Definition(_) => Vec::new(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// the bindings of a name the program reads that reach it
    fn reaching_definitions(&self, expr: &ast::Expr) -> Vec<Definition<'db>> {
        let db = self.db;
        let index = semantic_index(db, self.file);
        let expr = ast::ExprRef::from(expr);
        let (Some(scope), Some(_)) = (index.try_expression_scope_id(&expr), index.try_use_id(expr))
        else {
            return Vec::new();
        };
        let Some(place) = PlaceExpr::try_from_expr(expr) else {
            return Vec::new();
        };
        let mut resolution = PlaceLoadResolutionProcedure::new(
            db,
            index,
            scope.to_scope_id(db, self.file),
            &place,
            PlaceLoadMode::AtExpression(expr),
        );
        loop {
            match resolution.next() {
                Some(PlaceLoadResolutionStep::Source(PlaceLoadSource {
                    kind: PlaceLoadSourceKind::Bindings(bindings),
                    ..
                })) => {
                    let predicates = bindings.predicates();
                    let reachability_constraints = bindings.reachability_constraints();
                    let definitions: Vec<Definition<'db>> = bindings
                        .filter(|binding| {
                            !reachability_constraints
                                .evaluate(db, predicates, binding.reachability_constraint)
                                .is_always_false()
                        })
                        .filter_map(|binding| match binding.binding {
                            DefinitionState::Defined(definition) => Some(definition),
                            DefinitionState::Undefined | DefinitionState::Deleted => None,
                        })
                        .collect();
                    if !definitions.is_empty() {
                        return definitions;
                    }
                }
                Some(
                    PlaceLoadResolutionStep::Source(_)
                    | PlaceLoadResolutionStep::MemberResolutionCondition(_),
                ) => {}
                Some(PlaceLoadResolutionStep::Exhausted(_)) | None => return Vec::new(),
            }
        }
    }
}

struct ReadsTypeChecking<'r, 'db> {
    reader: &'r TypeCheckingReader<'db>,
    found: bool,
}

impl<'a> SourceOrderVisitor<'a> for ReadsTypeChecking<'_, '_> {
    fn visit_expr(&mut self, expr: &'a ast::Expr) {
        if self.found {
            return;
        }
        if matches!(expr, ast::Expr::Name(_) | ast::Expr::Attribute(_))
            && self
                .reader
                .definitions(expr)
                .into_iter()
                .any(|definition| carries_type_checking(self.reader.db, definition))
        {
            self.found = true;
            return;
        }
        source_order::walk_expr(self, expr);
    }
}

/// what an import resolves to: a binding in the module it imports from, or a module
enum ResolvedTarget<'db> {
    Definition(Definition<'db>),
    Module(ProgramFile<'db>),
}

/// `definition`, or the bindings an import resolves to, through every alias
fn resolved_definitions<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> impl Iterator<Item = ResolvedTarget<'db>> + 'db {
    let env = ProgramEnvironment::from_file(definition.program_file(db));
    crate::types::definition_resolution::resolve_definition(
        db,
        &env,
        definition,
        None,
        crate::types::definition_resolution::ImportAliasResolution::ResolveAliases,
    )
    .into_iter()
    .filter_map(|resolved| match resolved {
        crate::types::definition_resolution::ResolvedDefinition::Definition(definition) => {
            Some(ResolvedTarget::Definition(definition))
        }
        crate::types::definition_resolution::ResolvedDefinition::Module(module) => {
            Some(ResolvedTarget::Module(module))
        }
        crate::types::definition_resolution::ResolvedDefinition::FileWithRange(_) => None,
    })
}

/// whether the value `definition` binds carries the `TYPE_CHECKING` constant: it is the
/// constant's declaration, reached through any import of it, or a binding computed from an
/// expression that reads the constant.
///
/// ty reads every binding named `TYPE_CHECKING` as `True`, the constant's own declaration in
/// `typing` among them, and a module that cannot import `typing` declares its own as `False`
#[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _| false, heap_size=ruff_memory_usage::heap_size)]
fn carries_type_checking<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    resolved_definitions(db, definition).any(|resolved| {
        let ResolvedTarget::Definition(resolved) = resolved else {
            return false;
        };
        let file = resolved.program_file(db);
        let module = parsed_module(db, file.python_file(db)).load(db);
        let reader = TypeCheckingReader { db, file };
        let reads = |expr: &ast::Expr| reader.reads(Guard::Expr(expr));
        let names_the_constant = |target: &ast::Expr| {
            target
                .as_name_expr()
                .is_some_and(|name| name.id == "TYPE_CHECKING")
        };
        match resolved.kind(db) {
            DefinitionKind::Assignment(assignment) => {
                names_the_constant(assignment.target(&module)) || reads(assignment.value(&module))
            }
            DefinitionKind::AnnotatedAssignment(assignment) => {
                names_the_constant(assignment.target(&module))
                    || assignment.value(&module).is_some_and(reads)
            }
            DefinitionKind::NamedExpression(named) => reads(&named.node(&module).value),
            DefinitionKind::AugmentedAssignment(assignment) => {
                reads(&assignment.node(&module).value)
            }
            _ => false,
        }
    })
}

/// Where the globals of an imported module come from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ModuleGlobals<'db> {
    /// The module's source or stub file.
    File(ProgramFile<'db>),
    /// A basedpython package with no initializer, which the build gives an empty one: it has
    /// only the attributes every module has.
    DirectoryPackage,
    /// A namespace package, which has no initializer at all.
    NamespacePackage,
}

impl<'db> ModuleGlobals<'db> {
    /// the globals of `module`, imported into `env`'s program
    pub(crate) fn of(db: &'db dyn Db, env: &ProgramEnvironment<'db>, module: Module<'db>) -> Self {
        match module.file(db) {
            Some(file) => Self::File(ProgramFile::new(db, file, env.program(db))),
            None if module.is_namespace_package() => Self::NamespacePackage,
            None => Self::DirectoryPackage,
        }
    }

    /// the type of the module's `__file__` when it does not assign one itself: a namespace
    /// package's is `None`, and a module run from a file's is that file's path
    pub(crate) fn dunder_file_type(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Type<'db> {
        match self {
            Self::NamespacePackage => Type::none(db, env),
            Self::File(_) | Self::DirectoryPackage => KnownClass::Str.to_instance(db, env),
        }
    }
}

/// Whether member lookup could call a module-level `__getattr__`.
///
/// Only an explicit global can supply this hook (see [`imported_symbol`]).
/// Checking the symbol table avoids inferring the hook or any of the module's exports.
pub(crate) fn module_may_define_getattr<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    module: Module<'db>,
) -> bool {
    let Some(file) = module.file(db) else {
        return false;
    };
    let file = ProgramFile::new(db, file, env.program(db));
    // We already looked for __all__ to expand the wildcard import. If that scan
    // ruled out the hook, we can skip building the imported module's semantic index.
    if static_dunder_all(db, file).is_some_and(|exports| exports.getattr == ModuleGetAttr::Absent) {
        return false;
    }
    place_table(db, global_scope(db, file))
        .symbol_id("__getattr__")
        .is_some()
}

/// Infers the public type of an imported symbol.
///
/// If `requires_explicit_reexport` is [`None`], it will be inferred from the file's source type.
/// For stub files, explicit re-export will be required, while for non-stub files, it will not.
pub(crate) fn imported_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    globals: ModuleGlobals<'db>,
    name: &str,
    requires_explicit_reexport: Option<RequiresExplicitReExport>,
) -> PlaceAndQualifiers<'db> {
    let file = match globals {
        ModuleGlobals::File(file) => {
            debug_assert_eq!(file.program(db), env.program(db).file_program(db));
            Some(file)
        }
        ModuleGlobals::DirectoryPackage | ModuleGlobals::NamespacePackage => None,
    };

    // If it's not found in the global scope, check if it's present as an instance on
    // `types.ModuleType` or `builtins.object`.
    //
    // We do a more limited version of this in `module_type_implicit_global_symbol`,
    // but there are two crucial differences here:
    // - If a member is looked up as an attribute, `__init__` is also available on the module, but
    //   it isn't available as a global from inside the module
    // - If a member is looked up as an attribute, members on `builtins.object` are also available
    //   (because `types.ModuleType` inherits from `object`); these attributes are also not
    //   available as globals from inside the module.
    //
    // The same way as in `module_type_implicit_global_symbol`, however, we need to be careful to
    // ignore `__getattr__`. Typeshed has a fake `__getattr__` on `types.ModuleType` to help out with
    // dynamic imports; we shouldn't use it for `ModuleLiteral` types where we know exactly which
    // module we're dealing with.
    file.map_or_default(|file| {
        let requires_explicit_reexport = requires_explicit_reexport.unwrap_or_else(|| {
            if file.file(db).is_stub(db) {
                RequiresExplicitReExport::Yes
            } else {
                RequiresExplicitReExport::No
            }
        });

        symbol_impl(
            db,
            global_scope(db, file),
            None,
            name,
            requires_explicit_reexport,
            ConsideredDefinitions::Imported,
        )
    })
    .or_fall_back_to(db, env, || {
        match name {
            "__file__" => {
                // We special-case `__file__` here because we know that for a successfully imported
                // non-namespace-package Python module, that hasn't been explicitly overridden it
                // is always a string, even though typeshed says `str | None`. For a namespace package,
                // meanwhile, it will always be `None`. A basedpython package with no initializer is
                // not a namespace package: the build gives it an empty `__init__.py`.
                //
                // Note that C-extension modules (stdlib examples include `sys`, `itertools`, etc.)
                //  may not have a `__file__` attribute at runtime at all, but that doesn't really
                // affect the *type* of the attribute, just the *boundness*. There's no way for us
                // to know right now whether a stub represents a C extension or not, so for now we
                // do not attempt to detect this; we just infer `str` still. This matches the
                // behaviour of other major type checkers.
                Place::bound(globals.dunder_file_type(db, env)).into()
            }
            "__getattr__" => Place::Undefined.into(),
            "__builtins__" => Place::bound(Type::any()).into(),
            _ => KnownClass::ModuleType
                .to_instance(db, env)
                .member_lookup_with_policy(db, env, name, MemberLookupPolicy::NO_GETATTR_LOOKUP),
        }
    })
}

/// Lookup the type of `symbol` in the builtins namespace.
///
/// Returns `Place::Undefined` if the `builtins` module isn't available for some reason.
///
/// Note that this function is only intended for use in the context of the builtins *namespace*
/// and should not be used when a symbol is being explicitly imported from the `builtins` module
/// (e.g. `from builtins import int`).
pub(crate) fn builtins_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    symbol: &str,
) -> PlaceAndQualifiers<'db> {
    builtins_symbol_impl(db, env, symbol, BuiltinVisibility::All)
        .map_or_default(|(_, symbol)| symbol)
}

/// Looks up `symbol` for implicit builtin fallback.
///
/// Private type-checking-only definitions are implementation details, but private runtime
/// definitions from either the standard or project-level builtins remain available.
///
/// ```python
/// # builtins.pyi
/// _T = TypeVar("_T")  # Not available as an implicit builtin.
///
/// # __builtins__.pyi
/// _custom: int  # Available as an implicit builtin.
/// ```
pub(crate) fn implicit_builtins_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    symbol: &str,
) -> PlaceAndQualifiers<'db> {
    builtins_symbol_impl(db, env, symbol, BuiltinVisibility::RuntimeOnly)
        .map_or_default(|(_, symbol)| symbol)
}

/// Returns the module scope that supplies `symbol` through implicit builtin fallback.
///
/// Uses the same visibility rules as [`implicit_builtins_symbol`] so IDE definition lookup cannot
/// resolve a private typing-only helper that type inference considers undefined.
pub(crate) fn implicit_builtins_symbol_scope<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    symbol: &str,
) -> Option<ScopeId<'db>> {
    builtins_symbol_impl(db, env, symbol, BuiltinVisibility::RuntimeOnly).map(|(scope, _)| scope)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BuiltinVisibility {
    All,
    RuntimeOnly,
}

/// Resolves project-level builtins before standard builtins and optionally hides typing-only names.
///
/// Returns the supplying module's scope together with the symbol so inference and IDE lookups can
/// share the same resolution and visibility policy.
fn builtins_symbol_impl<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    symbol: &str,
    visibility: BuiltinVisibility,
) -> Option<(ScopeId<'db>, PlaceAndQualifiers<'db>)> {
    let program = env.program(db);
    let resolver = |scope: ScopeId<'db>| {
        let found_symbol = symbol_impl(
            db,
            scope,
            None,
            symbol,
            RequiresExplicitReExport::Yes,
            ConsideredDefinitions::EndOfScope,
        )
        .or_fall_back_to(db, env, || {
            // We're looking up in the builtins namespace and not the module, so we should
            // do the normal lookup in `types.ModuleType` and not the special one as in
            // `imported_symbol`.
            module_type_implicit_global_symbol(db, scope.program_file(db), symbol)
        });
        found_symbol.ignore_possibly_undefined()?;

        if matches!(visibility, BuiltinVisibility::RuntimeOnly)
            && let Place::Defined(defined) = found_symbol.place
            && let Some(definition) = defined.provenance.definition()
            && !may_exist_at_runtime(db, definition)
        {
            return None;
        }

        Some((scope, found_symbol))
    };
    // If this symbol is not present in project-level builtins, search in the default ones.
    project_builtins_scope(db, program)
        .and_then(resolver)
        .or_else(|| standard_builtins_scope(db, program).and_then(resolver))
}

/// Resolves the optional `__builtins__` scope shared by builtin name lookups in this program.
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn project_builtins_scope<'db>(db: &'db dyn Db, program: Program<'db>) -> Option<ScopeId<'db>> {
    let module = resolve_module_confident(
        db,
        program.resolver_environment(db),
        &ModuleName::new_static("__builtins__").unwrap(),
    )?;
    Some(global_scope(
        db,
        ProgramFile::new(db, module.file(db)?, program),
    ))
}

/// Lookup the type of `symbol` in a given known module.
///
/// Returns `Place::Undefined` if the given known module cannot be resolved for some reason.
pub(crate) fn known_module_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    known_module: KnownModule,
    symbol: &str,
) -> PlaceAndQualifiers<'db> {
    resolve_module_confident(db, env.resolver_environment(db), &known_module.name())
        .and_then(|module| {
            let file = ProgramFile::new(db, module.file(db)?, env.program(db));
            Some(imported_symbol(
                db,
                env,
                ModuleGlobals::File(file),
                symbol,
                None,
            ))
        })
        .unwrap_or_default()
}

/// Lookup the type of `symbol` in the `typing` module namespace.
///
/// Returns `Place::Undefined` if the `typing` module isn't available for some reason.
///
/// Inference reaches `typing` through [`known_module_symbol`] — the basedpython
/// names that resolve there name their own modules — so only tests spell this
/// shorthand now.
#[cfg(test)]
#[inline]
pub(crate) fn typing_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    symbol: &str,
) -> PlaceAndQualifiers<'db> {
    known_module_symbol(db, env, KnownModule::Typing, symbol)
}

pub(crate) fn is_basedpython_implicit_typing_name(name: &str) -> bool {
    ruff_python_stdlib::basedpython::is_implicit_typing_name(name)
}

/// The Python version in which `name` was added to the `typing` module, or
/// `None` if python 3.9 already has it.
///
/// basedpython makes these names available regardless of the target Python
/// version. This is the single source of truth for that set: `by_transforms`'
/// `typing_redirect` pass rewrites `from typing import <name>` to
/// `from typing_extensions import <name>` when the name postdates the minimum
/// version, and the type checker mirrors that redirect when resolving imports
/// (see `infer_import_from_definition`).
pub fn basedpython_typing_added_in(name: &str) -> Option<PythonVersion> {
    match name {
        // 3.10
        "ParamSpec" | "ParamSpecArgs" | "ParamSpecKwargs" | "Concatenate" | "TypeAlias"
        | "TypeGuard" | "is_typeddict" => Some(PythonVersion::PY310),
        // 3.11
        "Never"
        | "assert_never"
        | "LiteralString"
        | "Required"
        | "NotRequired"
        | "Self"
        | "Unpack"
        | "TypeVarTuple"
        | "dataclass_transform"
        | "reveal_type"
        | "assert_type"
        | "get_overloads"
        | "clear_overloads" => Some(PythonVersion::PY311),
        // 3.12
        "override" | "TypeAliasType" => Some(PythonVersion::PY312),
        // 3.13
        "TypeIs" | "ReadOnly" | "get_protocol_members" | "is_protocol" | "NoDefault" => {
            Some(PythonVersion::PY313)
        }
        _ => None,
    }
}

/// The Python version in which `name` was added to the `warnings` module, or
/// `None`. See [`basedpython_typing_added_in`].
pub fn basedpython_warnings_added_in(name: &str) -> Option<PythonVersion> {
    match name {
        "deprecated" => Some(PythonVersion::PY313),
        _ => None,
    }
}

/// basedpython: the type of `name` in the `warnings` module namespace.
///
/// The native backend has to recognise `warnings.warn` by identity rather than by
/// spelling, because `warn` is a name plenty of other modules bind to something of
/// their own and `from warnings import warn as _warn` reaches the real one under a
/// name that is not its own. Resolved through the namespace rather than matched by
/// path for the reason `builtins` is: a path would have to know which extension the
/// stub carries and which typeshed it came from — and `warnings` re-exports `warn`
/// from `_warnings`, so the path the definition sits at is not the module's own.
pub fn basedpython_warnings_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
) -> Option<Type<'db>> {
    known_module_symbol(db, env, KnownModule::Warnings, name)
        .place
        .ignore_possibly_undefined()
}

/// basedpython: the type of `name` in the namespace of the module `module` names.
///
/// The native backend has to recognise a handful of frame-walking standard-library
/// functions by identity rather than by spelling, for the reason
/// [`basedpython_warnings_symbol`] gives. They are spread over `sys`, `inspect` and
/// `traceback`, and only two of those are [`KnownModule`]s — so the module is named
/// here instead, and the backend can add one to its list without the type checker
/// having to learn about it.
///
/// `None` where the module does not resolve, or does not bind the name. On a target
/// version that predates the name that is the right answer rather than a failure:
/// `sys._getframemodulename` arrived in 3.12, and below that there is nothing for the
/// backend to recognise because there is nothing to call.
pub fn basedpython_module_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    module: &str,
    name: &str,
) -> Option<Type<'db>> {
    let module = ModuleName::new(module)?;
    let module = resolve_module_confident(db, env.resolver_environment(db), &module)?;
    let file = ProgramFile::new(db, module.file(db)?, env.program(db));
    imported_symbol(db, env, ModuleGlobals::File(file), name, None)
        .place
        .ignore_possibly_undefined()
}

/// basedpython: the type of `name` in the `weakref` module namespace.
///
/// The native backend has to recognise `weakref.ref` and `weakref.proxy` by identity
/// rather than by spelling, for the same reason it recognises `warnings.warn` that way:
/// `ref` is a short name plenty of modules bind to something of their own, and
/// `from weakref import ref` reaches the real one under a name that is not its own.
pub fn basedpython_weakref_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
) -> Option<Type<'db>> {
    known_module_symbol(db, env, KnownModule::Weakref, name)
        .place
        .ignore_possibly_undefined()
}

/// Lookup the type of `symbol` in the `typing_extensions` module namespace.
///
/// Returns `Place::Undefined` if the `typing_extensions` module isn't available for some reason.
#[inline]
pub(crate) fn typing_extensions_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    symbol: &str,
) -> PlaceAndQualifiers<'db> {
    known_module_symbol(db, env, KnownModule::TypingExtensions, symbol)
}

/// Get the `builtins` module scope.
///
/// Can return `None` if a custom typeshed is used that is missing `builtins.pyi`.
pub(crate) fn builtins_module_scope<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
) -> Option<ScopeId<'db>> {
    standard_builtins_scope(db, env.program(db))
}

/// Resolves `builtins` separately so a name found in `__builtins__` does not
/// depend on the standard module's scope.
#[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
fn standard_builtins_scope<'db>(db: &'db dyn Db, program: Program<'db>) -> Option<ScopeId<'db>> {
    core_module_scope(
        db,
        &ProgramEnvironment::from_program(program),
        KnownModule::Builtins,
    )
}

/// Get the scope of a module ty resolves by name.
///
/// Can return `None` if the module can't be resolved — a custom typeshed missing
/// the stdlib module in question, say.
pub(crate) fn core_module_scope<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    core_module: KnownModule,
) -> Option<ScopeId<'db>> {
    let program = env.program(db);
    let module = resolve_module_confident(db, env.resolver_environment(db), &core_module.name())?;
    Some(global_scope(
        db,
        ProgramFile::new(db, module.file(db)?, program),
    ))
}

/// Infer the combined type from an iterator of bindings, and return it
/// together with boundness information in a [`Place`].
///
/// The type will be a union if there are multiple bindings with different types.
pub(super) fn place_from_bindings<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bindings_with_constraints: BindingWithConstraintsIterator<'_, 'db>,
) -> PlaceWithDefinition<'db> {
    place_from_bindings_impl(
        db,
        env,
        bindings_with_constraints,
        RequiresExplicitReExport::No,
        None,
    )
}

pub(super) fn place_from_bindings_with_reachability_cache<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bindings_with_constraints: BindingWithConstraintsIterator<'_, 'db>,
    reachability_cache: &ReachabilityEvaluationCache<'db>,
) -> PlaceWithDefinition<'db> {
    place_from_bindings_impl(
        db,
        env,
        bindings_with_constraints,
        RequiresExplicitReExport::No,
        Some(reachability_cache),
    )
}

/// Check whether a member prefix has a binding without inferring its value when possible.
pub(crate) fn has_bound_prefix<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bindings: BindingWithConstraintsIterator<'_, 'db>,
    cache: Option<&ReachabilityEvaluationCache<'db>>,
) -> bool {
    if let Some(row) = bindings.as_single() {
        match row.binding {
            DefinitionState::Undefined => return false,
            DefinitionState::Defined(_) if row.kind == BindingKind::Default => {
                // With no unbound or deleted alternative, even an unreachable binding gives
                // a defined place of type Never. Either way the outer prefix is shadowed.
                return true;
            }
            DefinitionState::Defined(_) | DefinitionState::Deleted => {}
        }
    }
    !place_from_bindings_impl(db, env, bindings, RequiresExplicitReExport::No, cache)
        .place
        .is_undefined()
}

/// Build a declared type from a [`DeclarationsIterator`].
///
/// If there is only one declaration, or all declarations declare the same type, returns
/// `Ok(..)`. If there are conflicting declarations, returns an `Err(..)` variant with
/// a union of the declared types as well as a list of all conflicting types.
///
/// This function also returns declaredness information (see [`Place`]) and a set of
/// [`TypeQualifiers`] that have been specified on the declaration(s).
pub(crate) fn place_from_declarations<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    declarations: DeclarationsIterator<'_, 'db>,
) -> PlaceFromDeclarationsResult<'db> {
    place_from_declarations_impl(db, env, declarations, RequiresExplicitReExport::No, None)
}

/// Resolve the declarations and imported qualifiers that constrain a binding.
/// An import replaces previous imports. For other bindings, an imported `Final`
/// can supply an expected type if there is no annotation.
pub(crate) fn place_from_binding_declarations<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    sources: DeclarationSources<'_, 'db>,
    is_import: bool,
    reachability_cache: &ReachabilityEvaluationCache<'db>,
) -> PlaceFromDeclarationsResult<'db> {
    let declared = place_from_declarations_impl(
        db,
        env,
        sources.declarations(),
        RequiresExplicitReExport::No,
        Some(reachability_cache),
    );
    if is_import {
        return declared;
    }
    declared.with_imported_final_impl(
        db,
        env,
        sources.imported_final_candidates(),
        RequiresExplicitReExport::No,
        Some(reachability_cache),
        true,
    )
}

type DeclaredTypeAndConflictingTypes<'db> = (
    DeclaredType<'db>,
    Option<Box<indexmap::set::Slice<Type<'db>>>>,
);

/// The result of looking up a declared type from declarations; see [`place_from_declarations`].
#[derive(Debug, Default)]
pub(crate) struct PlaceFromDeclarationsResult<'db> {
    /// A reachable declaration can supply qualifiers without specifying a type.
    place: Option<DefinedPlace<'db, Option<Type<'db>>>>,
    declared_qualifiers: TypeQualifiers,
    imported_qualifiers: TypeQualifiers,
    conflicting_types: Option<Box<indexmap::set::Slice<Type<'db>>>>,
    /// At least one reachable declaration supplies qualifiers without a type, even if other
    /// declarations of the same place specify a type.
    pub(crate) has_qualifier_only_declaration: bool,
    /// Contains the first reachable declaration for this place, if any.
    /// This field is used for backreferences in diagnostics.
    pub(crate) first_declaration: Option<Definition<'db>>,
}

impl<'db> PlaceFromDeclarationsResult<'db> {
    pub(crate) fn qualifiers(&self) -> TypeQualifiers {
        self.declared_qualifiers | self.imported_qualifiers
    }

    pub(crate) fn has_final_declaration(&self) -> bool {
        self.declared_qualifiers.contains(TypeQualifiers::FINAL)
    }

    pub(crate) fn is_qualifier_only(&self) -> bool {
        self.place.is_some_and(|place| place.ty.is_none())
    }

    /// Add any reachable imported `Final` qualifier without establishing a declared type.
    #[must_use]
    pub(crate) fn with_imported_final(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        candidates: ImportedFinalCandidatesIterator<'_, 'db>,
    ) -> Self {
        self.with_imported_final_impl(
            db,
            env,
            candidates,
            RequiresExplicitReExport::No,
            None,
            false,
        )
    }

    /// For a `global` or `nonlocal` assignment, keep qualifiers from both scopes.
    /// The owner supplies the type and any conflicting declarations. Fall back to
    /// the forwarding scope's type only when the owner has no declaration.
    #[must_use]
    pub(crate) fn with_forwarding_scope(self, local: &Self) -> Self {
        let source = if self.place.is_some() { &self } else { local };
        Self {
            place: source.place,
            first_declaration: source.first_declaration,
            has_qualifier_only_declaration: source.has_qualifier_only_declaration,
            declared_qualifiers: self.declared_qualifiers | local.declared_qualifiers,
            imported_qualifiers: self.imported_qualifiers | local.imported_qualifiers,
            conflicting_types: self.conflicting_types,
        }
    }

    /// This can be called cross-module, so resolve imports through semantic queries without
    /// reading AST nodes from the file containing the candidate definitions.
    fn with_imported_final_impl(
        mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        candidates: ImportedFinalCandidatesIterator<'_, 'db>,
        requires_explicit_reexport: RequiresExplicitReExport,
        reachability_cache: Option<&ReachabilityEvaluationCache<'db>>,
        fallback_to_imported_type: bool,
    ) -> Self {
        let predicates = candidates.predicates();
        let reachability_constraints = candidates.reachability_constraints();
        let fallback_to_imported_type = fallback_to_imported_type && self.place.is_none();

        let mut first_imported_type = None;
        let mut imported_type_builder: Option<PublicTypeBuilder<'db>> = None;
        let mut imported_provenance = Provenance::Unknown;
        let mut imported_reachability = Truthiness::AlwaysFalse;

        for candidate in candidates {
            let definition = candidate.definition;

            // A genuine stub annotation can export its symbol even when an import omits the
            // redundant alias normally required for re-export. The import itself remains private.
            // TODO: Preserve `Final` when a later public assignment re-exports a private import,
            // without leaking qualifiers from a private branch.
            if self.first_declaration.is_none()
                && is_non_exported(db, definition, requires_explicit_reexport)
            {
                continue;
            }

            let static_reachability = evaluate_reachability_with_cache(
                db,
                env,
                reachability_cache,
                reachability_constraints,
                predicates,
                candidate.reachability_constraint,
            );
            if static_reachability.is_always_false() {
                continue;
            }

            let Some(declared_type) = inferred_declaration(db, definition).declared() else {
                continue;
            };
            if !declared_type.qualifiers().contains(TypeQualifiers::FINAL) {
                continue;
            }

            self.imported_qualifiers.insert(TypeQualifiers::FINAL);

            // Public lookup must still regard this symbol as undeclared. Only assignment
            // inference without an annotation needs the imported source type as a constraint.
            if !fallback_to_imported_type {
                return self;
            }

            let Some(imported_type) = declared_type.inner_type() else {
                continue;
            };
            imported_reachability = imported_reachability.or(static_reachability);
            let source_provenance = match declared_type.provenance() {
                Provenance::Unknown => Provenance::SingleDefinition(definition),
                provenance => provenance,
            };
            imported_provenance = imported_provenance.or(source_provenance);

            if let Some(builder) = &mut imported_type_builder {
                builder.add(imported_type, static_reachability);
            } else if let Some((first, first_reachability)) = first_imported_type {
                let mut builder = PublicTypeBuilder::new(db, env);
                builder.add(first, first_reachability);
                builder.add(imported_type, static_reachability);
                imported_type_builder = Some(builder);
            } else {
                first_imported_type = Some((imported_type, static_reachability));
            }
        }

        if let Some((first, _)) = first_imported_type {
            let imported_type = imported_type_builder
                .map(PublicTypeBuilder::build)
                .unwrap_or(first);
            let definedness = if imported_reachability.is_always_true() {
                Definedness::AlwaysDefined
            } else {
                Definedness::PossiblyUndefined
            };
            self.place = Some(
                DefinedPlace::new(Some(imported_type))
                    .with_definedness(definedness)
                    .with_provenance(imported_provenance),
            );
        }

        self
    }

    pub(crate) fn ignore_conflicting_declarations(&self) -> PlaceAndQualifiers<'db> {
        self.place
            .map_or(Place::Undefined, |place| {
                Place::Defined(place.with_type(place.ty.unwrap_or_else(Type::unknown)))
            })
            .with_qualifiers(self.qualifiers())
    }

    pub(crate) fn into_place_and_conflicting_declarations(
        self,
    ) -> (
        PlaceAndQualifiers<'db>,
        Option<Box<indexmap::set::Slice<Type<'db>>>>,
    ) {
        (
            self.ignore_conflicting_declarations(),
            self.conflicting_types,
        )
    }
}

/// A type with declaredness information, and a set of type qualifiers.
///
/// This is used to represent the result of looking up the declared type. Consider this
/// example:
/// ```py
/// class C:
///     if flag:
///         variable: ClassVar[int]
/// ```
/// If we look up the declared type of `variable` in the scope of class `C`, we will get
/// the type `int`, a "declaredness" of [`Definedness::PossiblyUndefined`], and the information
/// that this comes with a [`CLASS_VAR`] type qualifier.
///
/// [`CLASS_VAR`]: crate::types::TypeQualifiers::CLASS_VAR
#[derive(
    Debug, Clone, Default, Copy, Hash, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue,
)]
pub(crate) struct PlaceAndQualifiers<'db> {
    pub(crate) place: Place<'db>,
    pub(crate) qualifiers: TypeQualifiers,
}

impl<'db> PlaceAndQualifiers<'db> {
    pub(crate) fn unbound() -> Self {
        Self::default()
    }

    pub(crate) fn is_undefined(&self) -> bool {
        self.place.is_undefined()
    }

    pub(crate) fn ignore_possibly_undefined(&self) -> Option<Type<'db>> {
        self.place.ignore_possibly_undefined()
    }

    /// Returns `true` if the place has a `ClassVar` type qualifier.
    pub(crate) fn is_class_var(&self) -> bool {
        self.qualifiers.contains(TypeQualifiers::CLASS_VAR)
    }

    /// Returns `true` if the place has a `InitVar` type qualifier.
    pub(crate) fn is_init_var(&self) -> bool {
        self.qualifiers.contains(TypeQualifiers::INIT_VAR)
    }

    /// Returns `true` if the place has a `Required` type qualifier.
    pub(crate) fn is_required(&self) -> bool {
        self.qualifiers.contains(TypeQualifiers::REQUIRED)
    }

    /// Returns `true` if the place has a `NotRequired` type qualifier.
    pub(crate) fn is_not_required(&self) -> bool {
        self.qualifiers.contains(TypeQualifiers::NOT_REQUIRED)
    }

    /// Returns `true` if the place has a `ReadOnly` qualifier or is a nested class.
    pub(crate) fn is_read_only(&self) -> bool {
        self.qualifiers
            .intersects(TypeQualifiers::READ_ONLY | TypeQualifiers::NESTED_CLASS)
    }

    #[must_use]
    pub(crate) fn map_type(
        self,
        f: impl FnOnce(Type<'db>) -> Type<'db>,
    ) -> PlaceAndQualifiers<'db> {
        PlaceAndQualifiers {
            place: self.place.map_type(f),
            qualifiers: self.qualifiers,
        }
    }

    /// Transform place and qualifiers into a [`LookupResult`],
    /// a [`Result`] type in which the `Ok` variant represents a definitely defined place
    /// and the `Err` variant represents a place that is either definitely or possibly undefined.
    ///
    /// For places whose public type differs from their raw stored type, this applies the
    /// public-type policy lazily during lookup.
    pub(crate) fn into_lookup_result(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> LookupResult<'db> {
        match self {
            PlaceAndQualifiers {
                place: Place::Defined(place),
                qualifiers,
            } => {
                let ty = place.public_type(db, env);
                let type_and_qualifiers = TypeAndQualifiers::new(ty, place.origin, qualifiers)
                    .with_provenance(place.provenance);
                match place.definedness {
                    Definedness::AlwaysDefined => Ok(type_and_qualifiers),
                    Definedness::PossiblyUndefined => {
                        Err(LookupError::PossiblyUndefined(type_and_qualifiers))
                    }
                }
            }
            PlaceAndQualifiers {
                place: Place::Undefined,
                qualifiers,
            } => Err(LookupError::Undefined(qualifiers)),
        }
    }

    /// Safely unwrap the place and the qualifiers into a [`TypeAndQualifiers`].
    ///
    /// If the place is definitely unbound or possibly unbound, it will be transformed into a
    /// [`LookupError`] and `diagnostic_fn` will be applied to the error value before returning
    /// the result of `diagnostic_fn` (which will be a [`TypeAndQualifiers`]). This allows the caller
    /// to ensure that a diagnostic is emitted if the place is possibly or definitely unbound.
    pub(crate) fn unwrap_with_diagnostic(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        diagnostic_fn: impl FnOnce(LookupError<'db>) -> TypeAndQualifiers<'db>,
    ) -> TypeAndQualifiers<'db> {
        self.into_lookup_result(db, env)
            .unwrap_or_else(diagnostic_fn)
    }

    /// Fallback (partially or fully) to another place if `self` is partially or fully unbound.
    ///
    /// 1. If `self` is definitely bound, return `self` without evaluating `fallback_fn()`.
    /// 2. Else, evaluate `fallback_fn()`:
    ///    1. If `self` is definitely unbound, return the result of `fallback_fn()`.
    ///    2. Else, if `fallback` is definitely unbound, return `self`.
    ///    3. Else, if `self` is possibly unbound and `fallback` is definitely bound,
    ///       return `Place(<union of self-type and fallback-type>, Definedness::AlwaysDefined)`
    ///    4. Else, if `self` is possibly unbound and `fallback` is possibly unbound,
    ///       return `Place(<union of self-type and fallback-type>, Definedness::PossiblyUndefined)`
    #[must_use]
    pub(crate) fn or_fall_back_to(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        fallback_fn: impl FnOnce() -> PlaceAndQualifiers<'db>,
    ) -> Self {
        self.into_lookup_result(db, env)
            .or_else(|lookup_error| lookup_error.or_fall_back_to(db, env, fallback_fn()))
            .into()
    }

    pub(crate) fn cycle_normalized(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous_place: Self,
        cycle: &salsa::Cycle,
    ) -> Self {
        let qualifiers = if cycle.iteration() <= 1 {
            self.qualifiers
        } else {
            previous_place.qualifiers.union(self.qualifiers)
        };
        let place = match (previous_place.place, self.place) {
            // In fixed-point iteration of type inference, the member result must be monotonically
            // widened and not "oscillate". The type component is widened by unioning the previous
            // iteration into the current result; after the first couple iterations, the same
            // applies to boundness and qualifiers.
            (Place::Defined(prev), Place::Defined(current)) => Place::Defined(DefinedPlace {
                ty: current.ty.cycle_normalized(db, env, prev.ty, cycle),
                definedness: if cycle.iteration() <= 1
                    || matches!(
                        (prev.definedness, current.definedness),
                        (Definedness::AlwaysDefined, Definedness::AlwaysDefined)
                    ) {
                    current.definedness
                } else {
                    Definedness::PossiblyUndefined
                },
                provenance: prev.provenance.or(current.provenance),
                ..current
            }),
            // If a `Place` in the current cycle is `Defined` but `Undefined` in the previous cycle,
            // that means that its definedness depends on the truthiness of the previous cycle value.
            // In this case, the definedness of the current cycle `Place` is set to `PossiblyUndefined`.
            // Actually, this branch is unreachable. We evaluate the truthiness of non-definitely-bound places as Ambiguous (see #19579),
            // so convergence is guaranteed without resorting to this handling.
            // However, the handling described above may reduce the exactness of reachability analysis,
            // so it may be better to remove it. In that case, this branch is necessary.
            (Place::Undefined, Place::Defined(current)) => Place::Defined(DefinedPlace {
                ty: current.ty.recursive_type_normalized(db, env, cycle),
                definedness: if cycle.iteration() <= 1 {
                    current.definedness
                } else {
                    Definedness::PossiblyUndefined
                },
                ..current
            }),
            // If a `Place` that was `Defined(Divergent)` in the previous cycle is actually found to be unreachable in the current cycle,
            // it is set to `Undefined` (because the cycle initial value does not include meaningful reachability information).
            (Place::Defined(prev), Place::Undefined) => {
                if cycle.head_ids().any(|id| prev.ty == Type::divergent(id)) {
                    Place::Undefined
                } else {
                    Place::Defined(DefinedPlace {
                        ty: prev.ty.recursive_type_normalized(db, env, cycle),
                        definedness: Definedness::PossiblyUndefined,
                        ..prev
                    })
                }
            }
            (Place::Undefined, Place::Undefined) => Place::Undefined,
        };
        PlaceAndQualifiers { place, qualifiers }
    }
}

impl<'db> From<Place<'db>> for PlaceAndQualifiers<'db> {
    fn from(place: Place<'db>) -> Self {
        place.with_qualifiers(TypeQualifiers::empty())
    }
}

#[salsa::tracked(
    returns(copy),
    cycle_initial=|_, id, _, _, _, _, _| Place::bound(Type::divergent(id)).into(),
    cycle_fn=|db, cycle, previous: &PlaceAndQualifiers<'db>, place: PlaceAndQualifiers<'db>, scope: ScopeId<'db>, _, _, _| {
        let env = ProgramEnvironment::from_scope(scope);
        place.cycle_normalized(db, &env, *previous, cycle)
    },
    heap_size=ruff_memory_usage::heap_size
)]
pub(crate) fn place_by_id<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    place_id: ScopedPlaceId,
    requires_explicit_reexport: RequiresExplicitReExport,
    considered_definitions: ConsideredDefinitions,
) -> PlaceAndQualifiers<'db> {
    let use_def = use_def_map(db, scope);
    let env = ProgramEnvironment::from_scope(scope);

    // If the place is declared, the public type is based on declarations; otherwise, it's based
    // on inference from bindings.

    let cache = match considered_definitions {
        ConsideredDefinitions::Imported => {
            ReachabilityEvaluationCache::for_import(db, scope, use_def)
        }
        ConsideredDefinitions::EndOfScope | ConsideredDefinitions::AllReachable => None,
    };
    let cache = cache.as_ref();
    let (declarations, imported_final) = match considered_definitions {
        ConsideredDefinitions::EndOfScope | ConsideredDefinitions::Imported => (
            use_def.end_of_scope_declarations(place_id),
            use_def.end_of_scope_imported_final_candidates(place_id),
        ),
        ConsideredDefinitions::AllReachable => (
            use_def.reachable_declarations(place_id),
            use_def.reachable_imported_final_candidates(place_id),
        ),
    };

    let declared =
        place_from_declarations_impl(db, &env, declarations, requires_explicit_reexport, cache)
            .with_imported_final_impl(
                db,
                &env,
                imported_final,
                requires_explicit_reexport,
                cache,
                false,
            );

    let all_considered_bindings = || match considered_definitions {
        ConsideredDefinitions::EndOfScope | ConsideredDefinitions::Imported => {
            use_def.end_of_scope_bindings(place_id)
        }
        ConsideredDefinitions::AllReachable => use_def.reachable_bindings(place_id),
    };

    let qualifiers = declared.qualifiers();
    match declared.place {
        Some(
            declaration @ DefinedPlace {
                ty: Some(ty),
                definedness: Definedness::AlwaysDefined,
                ..
            },
        ) => Place::Defined(declaration.with_type(ty)).with_qualifiers(qualifiers),
        // Place is possibly declared
        Some(DefinedPlace {
            ty: Some(declared_ty),
            origin,
            definedness: Definedness::PossiblyUndefined,
            provenance: declared_provenance,
            ..
        }) => {
            let bindings = all_considered_bindings();
            let boundness_analysis = bindings.boundness_analysis();
            let inferred =
                place_from_bindings_impl(db, &env, bindings, requires_explicit_reexport, cache);

            let place = match inferred.place {
                // Place is possibly undeclared and definitely unbound
                Place::Undefined => {
                    // TODO: We probably don't want to report `AlwaysDefined` here. This requires a bit of
                    // design work though as we might want a different behavior for stubs and for
                    // normal modules.
                    Place::Defined(DefinedPlace {
                        ty: declared_ty,
                        origin,
                        definedness: Definedness::AlwaysDefined,
                        public_type_policy: PublicTypePolicy::Raw,
                        provenance: declared_provenance,
                    })
                }
                // Place is possibly undeclared and (possibly) bound
                Place::Defined(DefinedPlace {
                    ty: inferred_ty,
                    origin,
                    definedness: boundness,
                    provenance: inferred_provenance,
                    ..
                }) => Place::Defined(DefinedPlace {
                    ty: UnionType::from_two_elements(db, &env, inferred_ty, declared_ty),
                    origin,
                    definedness: if boundness_analysis == BoundnessAnalysis::AssumeBound {
                        Definedness::AlwaysDefined
                    } else {
                        boundness
                    },
                    public_type_policy: PublicTypePolicy::Raw,
                    provenance: inferred_provenance.or(declared_provenance),
                }),
            };

            PlaceAndQualifiers { place, qualifiers }
        }
        // Without a declared type, infer the public type from bindings.
        declaration => {
            let bindings = all_considered_bindings();
            let boundness_analysis = bindings.boundness_analysis();
            let mut inferred =
                place_from_bindings_impl(db, &env, bindings, requires_explicit_reexport, cache)
                    .place;

            // basedpython: a module variable or class attribute the module's stub declares is
            // declared by the stub, wherever the module binds it. the stub index holds only
            // module and class scopes, so the scope's kind needs no asking, which would read the
            // whole semantic index and rerun this lookup on every edit of the module
            if declaration.is_none()
                && let Some(symbol_id) = place_id.as_symbol()
                && let Some(declared) =
                    stub_declared_type(db, scope, place_table(db, scope).symbol(symbol_id).name())
                && let Place::Defined(binding) = inferred
                && let Place::Defined(declared_place) = declared.place
            {
                let definedness = if boundness_analysis == BoundnessAnalysis::AssumeBound {
                    Definedness::AlwaysDefined
                } else {
                    binding.definedness
                };
                return Place::Defined(DefinedPlace {
                    ty: declared_place.ty,
                    origin: TypeOrigin::Declared,
                    definedness,
                    public_type_policy: PublicTypePolicy::Raw,
                    provenance: binding.provenance,
                })
                .with_qualifiers(qualifiers | declared.qualifiers);
            }

            if let Some(declaration) = declaration {
                if qualifiers.contains(TypeQualifiers::FINAL) {
                    // A bare `Final` keeps its inferred literal type.
                    return inferred.with_qualifiers(qualifiers);
                }
                // basedpython: a visibility keyword on an assignment states who may reach the
                // member and nothing about its type, so what the right-hand side infers is
                // what the declaration means — the same reasoning as the bare `Final` above.
                // the member stays writable, so what it exposes is the promoted view an
                // undeclared assignment exposes, not the literal the binding inferred. a bare
                // `ClassVar` keeps its own rule below
                if qualifiers.intersects(TypeQualifiers::PRIVATE | TypeQualifiers::PROTECTED)
                    && !qualifiers.contains(TypeQualifiers::CLASS_VAR)
                {
                    return inferred
                        .with_public_type_policy(PublicTypePolicy::Promote(scope.file(db)))
                        .with_qualifiers(qualifiers);
                }
                // A bare `ClassVar` can declare a member before any value is available.
                let Place::Defined(binding) = &mut inferred else {
                    return Place::Defined(declaration.with_type(Type::unknown()))
                        .with_qualifiers(qualifiers);
                };
                binding.provenance = binding.provenance.or(declaration.provenance);
            }

            if boundness_analysis == BoundnessAnalysis::AssumeBound {
                if let Place::Defined(defined) = inferred {
                    if defined.definedness == Definedness::PossiblyUndefined {
                        inferred =
                            Place::Defined(defined.with_definedness(Definedness::AlwaysDefined));
                    }
                }
            }

            // Module-level globals can be mutated externally, and strict application of the
            // gradual guarantee would suggest that if not annotated, all such external mutations
            // should be valid. However, external modifications (or modifications through `global`
            // statements) that would require a different public type are relatively rare. From a
            // practical perspective, we get a better user experience by trusting the inferred type
            // by default, and only requiring annotation for the rare case.
            if inferred.is_undefined() || scope.file_scope_id(db).is_global() {
                return inferred.with_qualifiers(qualifiers);
            }

            // Private scopes cannot be modified externally. We also trust undeclared places
            // in stubs and expose their raw type.
            if scope.scope(db).visibility().is_private() || scope.file(db).is_stub(db) {
                return inferred.with_qualifiers(qualifiers);
            }

            // `__slots__` is a symbol with special behavior in Python's runtime. It can be
            // modified externally, but those changes do not take effect. We therefore issue
            // a diagnostic if we see it being modified externally. In type inference, we
            // can assign a "narrow" type to it even if it is not *declared*. This means we do
            // not have to adjust its public type.
            //
            // `TYPE_CHECKING` is a special variable that should only be assigned `False`
            // at runtime, but is always considered `True` in type checking.
            // See mdtest/known_constants.md#user-defined-type_checking for details.
            let is_considered_non_modifiable = place_id.as_symbol().is_some_and(|symbol_id| {
                matches!(
                    place_table(db, scope).symbol(symbol_id).name().as_str(),
                    "__slots__" | "TYPE_CHECKING"
                )
            });

            if !is_considered_non_modifiable {
                // Public inferred types should expose a promoted view rather than their raw
                // inferred literal form. The adjustment is applied lazily when converting to
                // `LookupResult` via `into_lookup_result`.
                inferred =
                    inferred.with_public_type_policy(PublicTypePolicy::Promote(scope.file(db)));
            }

            inferred.with_qualifiers(qualifiers)
        }
    }

    // TODO (ticket: https://github.com/astral-sh/ruff/issues/14297) Our handling of boundness
    // currently only depends on bindings, and ignores declarations. This is inconsistent, since
    // we only look at bindings if the place may be undeclared. Consider the following example:
    // ```py
    // x: int
    //
    // if flag:
    //     y: int
    // else
    //     y = 3
    // ```
    // If we import from this module, we will currently report `x` as a definitely-bound place
    // (even though it has no bindings at all!) but report `y` as possibly-unbound (even though
    // every path has either a binding or a declaration for it.)
}

enum DeclarationsBoundnessEvaluator<'map, 'db> {
    AssumeBound,
    BasedOnUnboundVisibility {
        reachability_cache: Option<&'map ReachabilityEvaluationCache<'db>>,
        unbound_visibility: Option<DeclarationWithConstraint<'db>>,
        reachability_constraints: &'map ReachabilityConstraints,
        predicates: &'map IndexSlice<ScopedPredicateId, Predicate<'db>>,
        requires_explicit_reexport: RequiresExplicitReExport,
    },
}

impl<'db> DeclarationsBoundnessEvaluator<'_, 'db> {
    fn evaluate(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        all_declarations_definitely_reachable: bool,
    ) -> Definedness {
        match self {
            DeclarationsBoundnessEvaluator::AssumeBound => {
                if all_declarations_definitely_reachable {
                    Definedness::AlwaysDefined
                } else {
                    // For declarations, it is important to consider the possibility that they might only
                    // be bound in one control flow path, while the other path contains a binding. In order
                    // to even consider the bindings as well in `place_by_id`, we return `PossiblyUndefined`
                    // here.
                    Definedness::PossiblyUndefined
                }
            }
            DeclarationsBoundnessEvaluator::BasedOnUnboundVisibility {
                reachability_cache,
                reachability_constraints,
                unbound_visibility,
                predicates,
                requires_explicit_reexport,
            } => {
                let undeclared_reachability = match unbound_visibility {
                    Some(DeclarationWithConstraint {
                        declaration,
                        reachability_constraint,
                        ..
                    }) if declaration.is_undefined_or(|def| {
                        is_non_exported(db, def, requires_explicit_reexport)
                    }) =>
                    {
                        evaluate_reachability_with_cache(
                            db,
                            env,
                            reachability_cache,
                            reachability_constraints,
                            predicates,
                            reachability_constraint,
                        )
                    }
                    _ => Truthiness::AlwaysFalse,
                };
                match undeclared_reachability {
                    Truthiness::AlwaysTrue => {
                        unreachable!(
                            "If we have at least one declaration, the implicit `unbound` binding should not be definitely visible"
                        )
                    }
                    Truthiness::AlwaysFalse | Truthiness::Uninhabited => Definedness::AlwaysDefined,
                    Truthiness::Ambiguous => Definedness::PossiblyUndefined,
                }
            }
        }
    }
}

/// The type the place an expression loads was declared with, when the load read something
/// narrower than the declaration allows.
///
/// A load reads the value that reaches it, which is often more specific than what the place is
/// allowed to hold: `a` in `a: int = 1` reads `Literal[1]`, and an `int | str` parameter reads
/// `int` inside an `isinstance(…, int)` branch. The declared type is the second half of that
/// picture — the upper bound on everything the place can ever hold — which is worth showing
/// next to the value for a reader who asked what a name is.
///
/// Returns `None` unless the load resolves to a single declared place whose declared type is
/// wider than what was read. Nothing is reported for a place no annotation declares, for a load
/// that draws on sources that disagree, or for a load that already read the declared type.
pub(crate) fn declared_type_at_load<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    expr: ast::ExprRef<'_>,
    loaded_ty: Type<'db>,
) -> Option<Type<'db>> {
    let index = semantic_index(db, file);

    // an expression the index never saw belongs to no scope and records no use, so there are no
    // reaching definitions to resolve. a name parsed out of a string annotation is one such
    let scope = index.try_expression_scope_id(&expr)?.to_scope_id(db, file);
    index.try_use_id(expr)?;

    let place_expr = PlaceExpr::try_from_expr(expr)?;
    let mut resolution = PlaceLoadResolutionProcedure::new(
        db,
        index,
        scope,
        &place_expr,
        PlaceLoadMode::AtExpression(expr),
    );

    let declared = loop {
        match resolution.next()? {
            PlaceLoadResolutionStep::Source(source) => {
                match source_declaration(db, env, index, source) {
                    SourceDeclaration::Declared(declared) => break declared,
                    SourceDeclaration::Undeclared => return None,
                    SourceDeclaration::Empty => {}
                }
            }
            PlaceLoadResolutionStep::MemberResolutionCondition(_) => {}
            PlaceLoadResolutionStep::Exhausted(_) => return None,
        }
    };

    // a dynamic declaration bounds nothing, so reporting it would add a line that says less than
    // the revealed type already does. a bare `Final`, which declares no type at all, arrives here
    // as `Unknown`
    if declared.is_dynamic() {
        return None;
    }

    // a load that reads something the declaration does not allow means the two answers describe
    // different things, so pairing them would mislead rather than inform
    if !loaded_ty.is_assignable_to(db, env, declared) {
        return None;
    }

    (!declared.is_equivalent_to(db, env, loaded_ty)).then_some(declared)
}

/// What one source of a place load says about the place's declared type.
enum SourceDeclaration<'db> {
    /// The source supplies a value, and this type was declared for it.
    Declared(Type<'db>),
    /// The source supplies a value that no declaration bounds, or several values whose
    /// declarations disagree. Either way the load has no single declared type.
    Undeclared,
    /// The source supplies no value here, so resolution moves on to the next one.
    Empty,
}

fn source_declaration<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    index: &'db SemanticIndex<'db>,
    source: PlaceLoadSource<'db>,
) -> SourceDeclaration<'db> {
    match source.kind {
        PlaceLoadSourceKind::Bindings(bindings) => {
            let predicates = bindings.predicates();
            let reachability_constraints = bindings.reachability_constraints();
            let mut declared: Option<Type<'db>> = None;

            for binding_with_constraints in bindings {
                let DefinitionState::Defined(binding) = binding_with_constraints.binding else {
                    continue;
                };
                if evaluate_reachability_with_cache(
                    db,
                    env,
                    None,
                    reachability_constraints,
                    predicates,
                    binding_with_constraints.reachability_constraint,
                )
                .is_always_false()
                {
                    continue;
                }

                let Some(binding_declared) = declared_type_of_binding(db, env, index, binding)
                else {
                    return SourceDeclaration::Undeclared;
                };
                match declared {
                    None => declared = Some(binding_declared),
                    Some(previous) if previous.is_equivalent_to(db, env, binding_declared) => {}
                    Some(_) => return SourceDeclaration::Undeclared,
                }
            }

            declared.map_or(SourceDeclaration::Empty, SourceDeclaration::Declared)
        }
        PlaceLoadSourceKind::DefinitionsFromOwningScope { scope, id } => {
            declared_place(place_by_id(
                db,
                scope,
                id,
                RequiresExplicitReExport::No,
                ConsideredDefinitions::AllReachable,
            ))
        }
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::ExplicitGlobalSymbol { file, name }) => {
            declared_place(explicit_global_symbol(db, semantic_index(db, file), &name))
        }
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::ModuleImplicitGlobal { file, name }) => {
            declared_place(module_type_implicit_global_symbol(db, file, &name))
        }
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::Builtin(name)) => {
            declared_place(implicit_builtins_symbol(db, env, &name))
        }
        // a debugger's observation is a value with no declaration behind it, and the two implicit
        // class-body loads and the unimported `reveal_type` are synthesized rather than written,
        // so none has an annotation to report
        PlaceLoadSourceKind::Observed(_)
        | PlaceLoadSourceKind::Implicit(
            ImplicitPlaceLoad::DunderClass(_)
            | ImplicitPlaceLoad::ClassBodySymbol(_)
            | ImplicitPlaceLoad::UnimportedRevealType,
        ) => SourceDeclaration::Undeclared,
    }
}

/// Reads a whole-place lookup, which already answers with the declared type when the place has
/// one.
fn declared_place(place: PlaceAndQualifiers<'_>) -> SourceDeclaration<'_> {
    match place.place {
        Place::Defined(defined) if defined.origin.is_declared() => {
            SourceDeclaration::Declared(defined.ty)
        }
        Place::Defined(_) => SourceDeclaration::Undeclared,
        Place::Undefined => SourceDeclaration::Empty,
    }
}

/// basedpython: whether the name `expr` loads, read in an annotation, is a forward reference —
/// a name the program binds, but that python does not find bound when the annotation is
/// evaluated where it is written.
///
/// ty checks every annotation in a basedpython file as deferred, so a name in one resolves
/// against every binding its scope makes: `def f() -> Later` is fine with `class Later` further
/// down. Before 3.14 python evaluates annotations as the definition runs, and the same `Later`
/// raises `NameError` there, so this is how the transpiler learns which annotations it has to
/// defer. A binding made only under `if TYPE_CHECKING:` never runs, so a name only it binds is
/// a forward reference too.
///
/// A name no binding in the program supplies is not one: it is either a name basedpython
/// resolves itself (`dynamic`, an implicit `Any`), which the transpiler makes available, or an
/// error the checker reports already. A name unbound on only some paths is one, since deferring
/// it costs nothing. `None` when the index never saw `expr`, as for a name inside a string
/// annotation, which is deferred already.
pub(crate) fn is_forward_reference<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    expr: ast::ExprRef<'_>,
) -> Option<bool> {
    let index = semantic_index(db, file);
    let scope = index.try_expression_scope_id(&expr)?.to_scope_id(db, file);
    index.try_use_id(expr)?;

    let place_expr = PlaceExpr::try_from_expr(expr)?;
    let mut resolution = PlaceLoadResolutionProcedure::new(
        db,
        index,
        scope,
        &place_expr,
        PlaceLoadMode::AtExpression(expr),
    );
    let bound_where_written = loop {
        match resolution.next() {
            Some(PlaceLoadResolutionStep::Source(source)) => {
                match runtime_definedness(db, env, index, source) {
                    RuntimeDefinedness::Defined => break true,
                    RuntimeDefinedness::PossiblyUndefined => break false,
                    RuntimeDefinedness::Undefined => {}
                }
            }
            Some(PlaceLoadResolutionStep::MemberResolutionCondition(_)) => {}
            Some(PlaceLoadResolutionStep::Exhausted(_)) | None => break false,
        }
    };
    if bound_where_written {
        return Some(false);
    }

    // resolved as the checker resolves it, against every binding its scope makes: a binding
    // there means the program supplies the name, only not by the point the annotation runs
    let place_expr = PlaceExpr::try_from_expr(expr)?;
    let mut resolution =
        PlaceLoadResolutionProcedure::new(db, index, scope, &place_expr, PlaceLoadMode::Deferred);
    loop {
        match resolution.next() {
            Some(PlaceLoadResolutionStep::Source(source)) => {
                if source.is_post_lexical() {
                    return Some(false);
                }
                if lexical_binding_exists(db, source) {
                    return Some(true);
                }
            }
            Some(PlaceLoadResolutionStep::MemberResolutionCondition(_)) => {}
            Some(PlaceLoadResolutionStep::Exhausted(_)) | None => return Some(false),
        }
    }
}

/// Whether a lexical source of a place load holds any definition at all, run or not.
fn lexical_binding_exists<'db>(db: &'db dyn Db, source: PlaceLoadSource<'db>) -> bool {
    let any_defined = |bindings: BindingWithConstraintsIterator<'_, 'db>| {
        bindings
            .into_iter()
            .any(|binding| matches!(binding.binding, DefinitionState::Defined(_)))
    };
    match source.kind {
        PlaceLoadSourceKind::Bindings(bindings) => any_defined(bindings),
        PlaceLoadSourceKind::DefinitionsFromOwningScope { scope, id } => {
            any_defined(use_def_map(db, scope).end_of_scope_bindings(id))
        }
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::ExplicitGlobalSymbol { file, name }) => {
            let global = global_scope(db, file);
            place_table(db, global)
                .symbol_id(&name)
                .is_some_and(|symbol| {
                    any_defined(use_def_map(db, global).end_of_scope_symbol_bindings(symbol))
                })
        }
        PlaceLoadSourceKind::Observed(_) | PlaceLoadSourceKind::Implicit(_) => false,
    }
}

/// what the bindings of one source of a place load hold once the program is running
#[derive(Default, Clone, Copy)]
struct BindingTally {
    /// a binding the program runs holds a value on some path
    runs: bool,
    /// on some path nothing holds a value
    unbound: bool,
    /// a binding the checker sees is made under `if TYPE_CHECKING:`, and never runs
    checker_only: bool,
}

impl BindingTally {
    fn is_empty(self) -> bool {
        !self.runs && !self.checker_only
    }

    fn definedness(self) -> RuntimeDefinedness {
        match (self.runs, self.unbound || self.checker_only) {
            (true, false) => RuntimeDefinedness::Defined,
            (true, true) => RuntimeDefinedness::PossiblyUndefined,
            (false, _) => RuntimeDefinedness::Undefined,
        }
    }

    fn runtime_binding(self) -> RuntimeBinding {
        match (self.runs, self.unbound, self.checker_only) {
            (true, false, false) => RuntimeBinding::Bound,
            (true, _, true) => RuntimeBinding::NotTheCheckers,
            _ => RuntimeBinding::Unbound,
        }
    }
}

/// Whether one source of a place load holds a value once the program is running.
enum RuntimeDefinedness {
    Defined,
    /// the source holds a value on some paths to the load and not on others
    PossiblyUndefined,
    /// the source holds no value here, so resolution moves on to the next one
    Undefined,
}

fn runtime_definedness<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    index: &'db SemanticIndex<'db>,
    source: PlaceLoadSource<'db>,
) -> RuntimeDefinedness {
    runtime_tally(db, env, index, source).definedness()
}

fn runtime_tally<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    index: &'db SemanticIndex<'db>,
    source: PlaceLoadSource<'db>,
) -> BindingTally {
    match source.kind {
        PlaceLoadSourceKind::Bindings(bindings) => tally_bindings(db, env, index, bindings),
        // a lazy scope reads the owner's value when it runs, by which point the owner has made
        // every binding it is going to
        PlaceLoadSourceKind::DefinitionsFromOwningScope { scope, id } => tally_bindings(
            db,
            env,
            index,
            use_def_map(db, scope).end_of_scope_bindings(id),
        ),
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::ExplicitGlobalSymbol { file, name }) => {
            let global = global_scope(db, file);
            match place_table(db, global).symbol_id(&name) {
                Some(symbol) => tally_bindings(
                    db,
                    env,
                    index,
                    use_def_map(db, global).end_of_scope_symbol_bindings(symbol),
                ),
                None => BindingTally::default(),
            }
        }
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::Builtin(name)) => {
            defined_if(implicit_builtins_symbol(db, env, &name))
        }
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::ClassBodySymbol(name)) => {
            defined_if(class_body_implicit_symbol(db, env, &name))
        }
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::ModuleImplicitGlobal { file, name }) => {
            defined_if(module_type_implicit_global_symbol(db, file, &name))
        }
        PlaceLoadSourceKind::Observed(_)
        | PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::DunderClass(_)) => BindingTally {
            runs: true,
            ..BindingTally::default()
        },
        // the checker's own stand-in for a `reveal_type` nothing imports: no program defines it
        PlaceLoadSourceKind::Implicit(ImplicitPlaceLoad::UnimportedRevealType) => {
            BindingTally::default()
        }
    }
}

/// an implicit source holds a value only where its lookup finds one
fn defined_if(place: PlaceAndQualifiers<'_>) -> BindingTally {
    BindingTally {
        runs: place.place.is_definitely_bound(),
        ..BindingTally::default()
    }
}

fn tally_bindings<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    index: &'db SemanticIndex<'db>,
    bindings: BindingWithConstraintsIterator<'_, 'db>,
) -> BindingTally {
    let predicates = bindings.predicates();
    let reachability_constraints = bindings.reachability_constraints();
    let mut tally = BindingTally::default();
    let mut checker_only_place = None;
    for binding in bindings {
        if evaluate_reachability_with_cache(
            db,
            env,
            None,
            reachability_constraints,
            predicates,
            binding.reachability_constraint,
        )
        .is_always_false()
        {
            continue;
        }
        match binding.binding {
            DefinitionState::Defined(definition) if made_only_for_the_checker(db, definition) => {
                tally.checker_only = true;
                checker_only_place = Some((definition.file_scope(db), definition.place(db)));
            }
            DefinitionState::Defined(_) => tally.runs = true,
            DefinitionState::Undefined | DefinitionState::Deleted => tally.unbound = true,
        }
    }
    // the checker reads every `if TYPE_CHECKING:` block as taken, so a binding the program
    // makes in its `else:` instead is one it never sees reach anything. the program still
    // makes it, so the name holds something when it runs — not what the checker resolved
    if !tally.runs
        && let Some((scope, place)) = checker_only_place
    {
        tally.runs = binds_where_the_checker_does_not_look(db, env, index, scope, place);
    }
    tally
}

/// whether `scope` binds `place` anywhere the checker does not vouch for as unmade: outside
/// every branch made only for the checker, or in one the checker never reaches. the checker
/// reads every `if TYPE_CHECKING:` block as taken, so a binding in its `else:` is one the
/// checker sees reach nothing, and one the program makes
fn binds_where_the_checker_does_not_look<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    index: &'db SemanticIndex<'db>,
    scope: FileScopeId,
    place: ScopedPlaceId,
) -> bool {
    let bindings = index.use_def_map(db, scope).reachable_bindings(place);
    let predicates = bindings.predicates();
    let reachability_constraints = bindings.reachability_constraints();
    bindings.into_iter().any(|binding| {
        let DefinitionState::Defined(definition) = binding.binding else {
            return false;
        };
        !made_only_for_the_checker(db, definition)
            || evaluate_reachability_with_cache(
                db,
                env,
                None,
                reachability_constraints,
                predicates,
                binding.reachability_constraint,
            )
            .is_always_false()
    })
}

/// The type declared for the place a binding writes to.
///
/// The binding may carry the annotation itself, as `a: int = 1` does, or a separate statement may
/// have declared the place that a plain `a = 1` writes to.
fn declared_type_of_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    index: &SemanticIndex<'db>,
    binding: Definition<'db>,
) -> Option<Type<'db>> {
    // a bare qualifier (`x: Final = 1`) declares the place without giving it a type
    if let Some(declared) = inferred_declaration(db, binding).declared() {
        return declared.inner_type();
    }

    place_from_declarations(
        db,
        env,
        index
            .use_def_map(db, binding.file_scope(db))
            .declarations_at_binding(binding),
    )
    .ignore_conflicting_declarations()
    .place
    .ignore_possibly_undefined()
}

/// Implementation of [`symbol`].
fn symbol_impl<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    table: Option<&PlaceTable>,
    name: &str,
    requires_explicit_reexport: RequiresExplicitReExport,
    considered_definitions: ConsideredDefinitions,
) -> PlaceAndQualifiers<'db> {
    let _span = tracing::trace_span!("symbol", ?name).entered();

    let is_known_module = |known_module| {
        file_to_module(db, scope.program_file(db).resolver_file(db))
            .is_some_and(|module| module.is_known(db, known_module))
    };

    // Check the symbol name first to avoid a module-resolution query for every symbol lookup.
    if matches!(name, "version_info" | "platform") && is_known_module(KnownModule::Sys) {
        match name {
            "version_info" => {
                return Place::bound(Type::sys_version_info()).into();
            }
            "platform" => match scope.program(db).python_platform(db) {
                crate::PythonPlatform::Identifier(platform) => {
                    return Place::bound(Type::string_literal(db, platform.as_str())).into();
                }
                crate::PythonPlatform::All => {
                    // Fall through to the looked up type
                }
            },
            _ => {}
        }
    }

    if name == "name" && is_known_module(KnownModule::Os) {
        match scope.program(db).python_platform(db) {
            crate::PythonPlatform::Identifier(platform) => {
                // In CPython, `os.name` is `"nt"` on Windows and `"posix"` otherwise.
                let os_name = if platform == "win32" { "nt" } else { "posix" };
                return Place::bound(Type::string_literal(db, os_name)).into();
            }
            crate::PythonPlatform::All => {
                // Fall through to the looked up type
            }
        }
    }

    table
        .unwrap_or_else(|| place_table(db, scope))
        .symbol_id(name)
        .map_or_default(|symbol| {
            place_by_id(
                db,
                scope,
                symbol.into(),
                requires_explicit_reexport,
                considered_definitions,
            )
        })
}

/// Pre-computed reachability analysis for loop-back bindings in a loop header.
#[salsa::tracked(
    returns(clone),
    cycle_initial=|db, _, _, definition: Definition<'db>| {
        let env = ProgramEnvironment::from_definition(definition);
        loop_header_reachability_impl(db, &env, definition, Some(&mut FxHashMap::default()))
    },
    cycle_fn=loop_header_reachability_cycle_recover,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn loop_header_reachability<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> LoopHeaderReachability<'db> {
    let env = ProgramEnvironment::from_definition(definition);
    loop_header_reachability_impl(db, &env, definition, None)
}

/// [`loop_header_reachability`] in the creation reading the loop header's region is read in
#[salsa::tracked(
    returns(clone),
    cycle_initial=|db, _, _, definition: Definition<'db>| {
        let env = creation_definition_env(db, definition);
        loop_header_reachability_impl(db, &env, definition, Some(&mut FxHashMap::default()))
    },
    cycle_fn=loop_header_reachability_cycle_recover,
    heap_size = ruff_memory_usage::heap_size,
)]
fn creation_loop_header_reachability<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> LoopHeaderReachability<'db> {
    let env = creation_definition_env(db, definition);
    loop_header_reachability_impl(db, &env, definition, None)
}

/// the environment of the creation reading `definition`'s region is read in
fn creation_definition_env<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> ProgramEnvironment<'db> {
    crate::types::creation::reading_env(
        db,
        definition.program(db),
        crate::types::creation::definition_reading(db, definition),
    )
}

/// [`loop_header_reachability`] as the reading of `env` reads it, see
/// [`crate::types::creation::reads_own`]
pub(crate) fn loop_header_reachability_in<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
) -> LoopHeaderReachability<'db> {
    if crate::types::creation::reads_own(db, env, || {
        crate::types::creation::definition_reading(db, definition)
    }) {
        creation_loop_header_reachability(db, definition)
    } else {
        loop_header_reachability(db, definition)
    }
}

fn loop_header_reachability_cycle_recover<'db>(
    _db: &'db dyn Db,
    cycle: &salsa::Cycle,
    previous: &LoopHeaderReachability<'db>,
    result: LoopHeaderReachability<'db>,
    _definition: Definition<'db>,
) -> LoopHeaderReachability<'db> {
    result.cycle_normalized(previous, cycle)
}

fn loop_header_reachability_impl<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    mut cycle_initial_cache: Option<&mut FxHashMap<Definition<'db>, Truthiness>>,
) -> LoopHeaderReachability<'db> {
    // This cutoff was chosen by benchmarking real isort to keep loop analysis
    // overhead minimal while preserving diagnostics.
    const MAX_EXACT_LOOP_HEADER_REACHABILITY_NODES: usize = 2048;

    let DefinitionKind::LoopHeader(loop_header_definition) = definition.kind(db) else {
        unreachable!("`loop_header_reachability` called with non-loop-header definition");
    };

    let scope = definition.scope(db);
    let use_def = use_def_map(db, scope);
    let loop_header = use_def.loop_header(loop_header_definition.loop_header_id());
    let place = loop_header_definition.place();

    let mut deleted_reachability = Truthiness::AlwaysFalse;
    let mut deleted_narrowing_constraints = FxIndexSet::default();
    let mut reachable_bindings = FxIndexSet::default();
    let live_bindings: Vec<_> = loop_header.bindings_for_place(place).collect();
    let use_exact_reachability = use_def.reachability_constraints().used_interiors().len()
        <= MAX_EXACT_LOOP_HEADER_REACHABILITY_NODES;
    for live_binding in live_bindings {
        let reachability = if cycle_initial_cache.is_none() && use_exact_reachability {
            evaluate_reachability_with_cache(
                db,
                env,
                None,
                use_def.reachability_constraints(),
                use_def.predicates(),
                live_binding.reachability_constraint(),
            )
        } else {
            reachability_by_readings(
                use_def.reachability_constraints(),
                use_def.predicates(),
                live_binding.reachability_constraint(),
            )
        };
        // Skip unreachable bindings.
        if reachability.is_always_false() {
            continue;
        }

        match use_def.definition(live_binding.binding()) {
            // Assignment validity can depend on this header, so avoid inferring it while
            // initializing a cycle.
            DefinitionState::Defined(def)
                if cycle_initial_cache.is_some() || !is_discarded_dict_key_assignment(db, def) =>
            {
                debug_assert_ne!(
                    def, definition,
                    "loop headers only include bindings from within the loop"
                );
                if def.kind(db).is_loop_header() {
                    // An inner loop can reach a `break` with a header binding that carries a
                    // deletion from an earlier iteration. That deletion also affects boundness
                    // in the enclosing loop.
                    let nested_deleted_reachability =
                        if let Some(cache) = cycle_initial_cache.as_deref_mut() {
                            // Cycle initialization cannot evaluate predicates that could re-enter
                            // the cycle. Memoize this structural walk because a descendant header
                            // can be reached through several containing headers.
                            cache.get(&def).copied().unwrap_or_else(|| {
                                let deleted_reachability =
                                    loop_header_reachability_impl(db, env, def, Some(cache))
                                        .deleted_reachability;
                                cache.insert(def, deleted_reachability);
                                deleted_reachability
                            })
                        } else {
                            loop_header_reachability_in(db, env, def).deleted_reachability
                        };
                    // This binding is reachable, but a conditional loop-back path can make a
                    // definitely reachable nested deletion only possibly reachable here.
                    deleted_reachability =
                        deleted_reachability.or(match nested_deleted_reachability {
                            Truthiness::AlwaysTrue => reachability,
                            other => other,
                        });
                }
                reachable_bindings.insert(ReachableLoopBinding {
                    definition: def,
                    narrowing_constraint: live_binding.narrowing_constraint(),
                });
            }
            // `del` in the loop body is always visible to code after the loop via the
            // normal control flow merge. Updating `deleted_reachability` here is
            // necessary for prior uses in the loop to see it.
            // Discarded dictionary-key bindings also require a fallback to the receiver's
            // value type instead of contributing their assigned value.
            DefinitionState::Defined(_) | DefinitionState::Deleted => {
                deleted_reachability = deleted_reachability.or(reachability);
                deleted_narrowing_constraints.insert(live_binding.narrowing_constraint());
            }
            DefinitionState::Undefined => {
                unreachable!("loop headers only include bindings from within the loop")
            }
        }
    }

    LoopHeaderReachability {
        deleted_reachability,
        deleted_narrowing_constraints: deleted_narrowing_constraints.into_iter().collect(),
        reachable_bindings,
    }
}

/// Result of [`loop_header_reachability`]: pre-computed reachability info for loop-back bindings.
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct LoopHeaderReachability<'db> {
    /// Reachability of deletions, including those carried by nested loop headers.
    pub(crate) deleted_reachability: Truthiness,
    /// Constraints established after a deletion, member invalidation, or discarded key assignment.
    /// These still narrow the fallback type of the member on the next iteration.
    pub(crate) deleted_narrowing_constraints: Box<[ScopedNarrowingConstraint]>,
    /// Reachable loop-back bindings whose values contribute to inferred types.
    pub(crate) reachable_bindings: FxIndexSet<ReachableLoopBinding<'db>>,
}

impl<'db> LoopHeaderReachability<'db> {
    fn cycle_normalized(
        self,
        previous: &LoopHeaderReachability<'db>,
        cycle: &salsa::Cycle,
    ) -> LoopHeaderReachability<'db> {
        // Avoid losing precision for cycles that are soon to converge.
        // See [`Type::cycle_normalized`] for more details.
        if cycle.iteration() <= crate::TAINTED_CYCLES {
            return self;
        }

        let mut reachable_bindings: FxIndexSet<_> = previous
            .reachable_bindings
            .iter()
            .copied()
            .chain(self.reachable_bindings)
            .collect();
        reachable_bindings.shrink_to_fit();
        let deleted_narrowing_constraints: FxIndexSet<_> = previous
            .deleted_narrowing_constraints
            .iter()
            .copied()
            .chain(self.deleted_narrowing_constraints)
            .collect();

        LoopHeaderReachability {
            deleted_reachability: self.deleted_reachability,
            deleted_narrowing_constraints: deleted_narrowing_constraints.into_iter().collect(),
            reachable_bindings,
        }
    }
}

/// A single reachable loop-back binding with its narrowing constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct ReachableLoopBinding<'db> {
    pub(crate) definition: Definition<'db>,
    pub(crate) narrowing_constraint: ScopedNarrowingConstraint,
}

/// Implementation of [`place_from_bindings`].
///
/// ## Implementation Note
/// This function gets called cross-module. It, therefore, shouldn't
/// access any AST nodes from the file containing the declarations.
fn place_from_bindings_impl<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bindings_with_constraints: BindingWithConstraintsIterator<'_, 'db>,
    requires_explicit_reexport: RequiresExplicitReExport,
    reachability_cache: Option<&ReachabilityEvaluationCache<'db>>,
) -> PlaceWithDefinition<'db> {
    if bindings_with_constraints.is_unbound() {
        return PlaceWithDefinition {
            place: Place::Undefined,
            first_definition: None,
        };
    }
    if !requires_explicit_reexport.is_yes()
        && let Some(binding) = bindings_with_constraints.single_unconstrained_binding()
    {
        return PlaceWithDefinition {
            place: Place::bound(crate::types::creation::binding_type_in(db, env, binding))
                .with_definition(binding),
            first_definition: Some(binding),
        };
    }

    let predicates = bindings_with_constraints.predicates();
    let reachability_constraints = bindings_with_constraints.reachability_constraints();
    let boundness_analysis = bindings_with_constraints.boundness_analysis();
    let sharing = if bindings_with_constraints.as_single().is_some() {
        ProjectionSharing::Isolated
    } else {
        ProjectionSharing::Shared
    };
    let mut bindings_with_constraints = bindings_with_constraints.peekable();

    let is_non_exported = |binding: Definition<'db>| {
        requires_explicit_reexport.is_yes() && !is_reexported(db, binding)
    };

    let unbound_reachability_constraint = match bindings_with_constraints.peek() {
        Some(BindingWithConstraints {
            binding,
            reachability_constraint,
            ..
        }) if binding.is_undefined_or(is_non_exported) => Some(*reachability_constraint),
        _ => None,
    };
    let mut deleted_reachability = Truthiness::AlwaysFalse;

    // Evaluate this lazily because we don't always need it (for example, if there are no visible
    // bindings at all, we don't need it), and it can cause us to evaluate reachability constraint
    // expressions, which is extra work and can lead to cycles.
    let unbound_visibility = || {
        unbound_reachability_constraint.map(|reachability_constraint| {
            evaluate_reachability_with_cache(
                db,
                env,
                reachability_cache,
                reachability_constraints,
                predicates,
                reachability_constraint,
            )
        })
    };

    let mut first_definition = None;
    let mut provenance = Provenance::Unknown;
    // special handling for synthetic loop header definitions and nested bindings definitions
    let mut only_non_shadowing_bindings = true;
    let mut narrowing_projector = None;

    let mut types = bindings_with_constraints.filter_map(
        |BindingWithConstraints {
             binding,
             kind,
             narrowing_constraint,
             reachability_constraint,
             ..
         }| {
            let binding = match binding {
                DefinitionState::Defined(binding)
                    if kind == BindingKind::DictKeyAssignment
                        && is_discarded_dict_key_assignment(db, binding) =>
                {
                    // This synthesized `d[key] = value` binding was derived from an assignment such
                    // as `d = {key: value}`. If the RHS is not known to be stored unchanged, discard
                    // the binding so that lookup of `d[key]` can fall back to `d`.
                    return None;
                }
                DefinitionState::Defined(binding) => binding,
                DefinitionState::Undefined => {
                    return None;
                }
                DefinitionState::Deleted => {
                    deleted_reachability = deleted_reachability.or_else(|| {
                        evaluate_reachability_with_cache(
                            db,
                            env,
                            reachability_cache,
                            reachability_constraints,
                            predicates,
                            reachability_constraint,
                        )
                    });
                    return None;
                }
            };

            if is_non_exported(binding) {
                return None;
            }

            let static_reachability = evaluate_reachability_with_cache(
                db,
                env,
                reachability_cache,
                reachability_constraints,
                predicates,
                reachability_constraint,
            );

            if static_reachability.is_always_false() {
                // If the static reachability evaluates to false, the binding is either not reachable
                // from the start of the scope, or there is no control flow path from that binding to
                // the use of the place that we are investigating. There are three interesting cases
                // to consider:
                //
                // ```py
                // def f1():
                //     if False:
                //         x = 1
                //     use(x)
                //
                // def f2():
                //     y = 1
                //     return
                //     use(y)
                //
                // def f3(flag: bool):
                //     if flag:
                //         z = 1
                //     else:
                //         z = 2
                //         return
                //     use(z)
                // ```
                //
                // In the first case, there is a single binding for `x`, but it is not reachable from
                // the start of the scope. However, the use of `x` is reachable (`unbound_reachability`
                // is not always-false). This means that `x` is unbound and we should return `None`.
                //
                // In the second case, the binding of `y` is reachable, but there is no control flow
                // path from the beginning of the scope, through that binding, to the use of `y` that
                // we are investigating. There is also no control flow path from the start of the
                // scope, through the implicit `y = <unbound>` binding, to the use of `y`. This means
                // that `unbound_reachability` is always false. Since there are no other bindings, no
                // control flow path can reach this use of `y`, implying that we are in unreachable
                // section of code. We return `Never` in order to silence the `unresolve-reference`
                // diagnostic that would otherwise be emitted at the use of `y`.
                //
                // In the third case, we have two bindings for `z`. The first one is visible (there
                // is a path of control flow from the start of the scope, through that binding, to
                // the use of `z`). So we consider the case that we now encounter the second binding
                // `z = 2`, which is not visible due to the early return. The `z = <unbound>` binding
                // is not live (shadowed by the other bindings), so `unbound_reachability` is `None`.
                // Here, we are *not* in an unreachable section of code. However, it is still okay to
                // return `Never` in this case, because we will union the types of all bindings, and
                // `Never` will be eliminated automatically.

                if unbound_visibility().is_none_or(Truthiness::is_always_false) {
                    return Some((Type::Never, static_reachability));
                }
                return None;
            }

            // We need to "look through" loop header definitions to do boundness analysis. The
            // actual type is computed by `infer_loop_header_definition` via `binding_type` below,
            // like all other bindings, so that it can participate in fixpoint iteration.
            if kind == BindingKind::LoopHeader {
                let loop_header = loop_header_reachability_in(db, env, binding);
                deleted_reachability = deleted_reachability.or(loop_header.deleted_reachability);
                // If all the bindings in the loop are in statically false branches, it might be
                // that none of them loop-back. In that case short-circuit, so that we don't
                // produce an `Unknown` fallback type, and so that `Place::Undefined` is still a
                // possibility below.
                if loop_header.reachable_bindings.is_empty() {
                    return None;
                }
            } else if kind == BindingKind::NestedBindings {
                // Nested bindings definitions similar to loop header definitions, synthetic
                // bindings with special shadowing behavior. They can also coexist with `UNBOUND`.
            } else {
                only_non_shadowing_bindings = false;
            }

            first_definition.get_or_insert(binding);
            provenance = provenance.or(Provenance::SingleDefinition(binding));
            let binding_ty = crate::types::creation::binding_type_in(db, env, binding);
            let narrowed = match narrowing_constraint.constraint() {
                ScopedNarrowingConstraint::ALWAYS_TRUE => binding_ty,
                ScopedNarrowingConstraint::ALWAYS_FALSE => Type::Never,
                constraint => narrowing_projector
                    .get_or_insert_with(|| {
                        NarrowingProjector::new(
                            db,
                            env,
                            narrowing_constraint.narrowing_constraints(),
                            PredicateEvaluator::for_graph(
                                predicates,
                                reachability_constraints,
                                reachability_cache,
                            ),
                            narrowing_constraint.predicate_narrowing_targets(),
                            binding.place(db),
                            binding_ty,
                        )
                    })
                    .narrow(constraint, binding_ty, sharing),
            };
            Some((narrowed, static_reachability))
        },
    );

    let place = if let Some((first, first_reachability)) = types.next() {
        let ty = if let Some((second, second_reachability)) = types.next() {
            let mut builder = PublicTypeBuilder::new(db, env);
            builder.add(first, first_reachability);
            builder.add(second, second_reachability);

            for (ty, reachability) in types {
                builder.add(ty, reachability);
            }

            builder.build()
        } else {
            first
        };

        let boundness = match boundness_analysis {
            BoundnessAnalysis::AssumeBound => Definedness::AlwaysDefined,
            BoundnessAnalysis::BasedOnUnboundVisibility => match unbound_visibility() {
                Some(Truthiness::AlwaysTrue) if only_non_shadowing_bindings => {
                    // Loop header and nested binding definitions don't shadow prior bindings, so
                    // UNBOUND can still be definitely-visible alongside them. See "Use with loop
                    // header and also `UNBOUND` definitely visible" in `while_loop.md`.
                    Definedness::PossiblyUndefined
                }
                Some(Truthiness::AlwaysTrue) => {
                    unreachable!(
                        "If we have at least one binding, the implicit `unbound` binding should not be definitely visible"
                    )
                }
                Some(Truthiness::AlwaysFalse | Truthiness::Uninhabited) | None => {
                    Definedness::AlwaysDefined
                }
                Some(Truthiness::Ambiguous) => Definedness::PossiblyUndefined,
            },
        };

        match deleted_reachability {
            Truthiness::AlwaysFalse | Truthiness::Uninhabited => Place::Defined(
                DefinedPlace::new(ty)
                    .with_definedness(boundness)
                    .with_provenance(provenance),
            ),
            Truthiness::AlwaysTrue => Place::Undefined,
            Truthiness::Ambiguous => Place::Defined(
                DefinedPlace::new(ty)
                    .with_definedness(Definedness::PossiblyUndefined)
                    .with_provenance(provenance),
            ),
        }
    } else {
        Place::Undefined
    };

    PlaceWithDefinition {
        place,
        first_definition,
    }
}

pub(super) struct PlaceWithDefinition<'db> {
    pub(super) place: Place<'db>,
    pub(super) first_definition: Option<Definition<'db>>,
}

/// Accumulates types from multiple bindings or declarations, and eventually builds a
/// union type from them.
///
/// `@overload`ed function literal types are discarded if they are definitely followed
/// by their implementation. This is to ensure that we do not merge all of them into the
/// union type. The last one will include the other overloads already.
struct PublicTypeBuilder<'db> {
    db: &'db dyn Db,
    queue: Option<Type<'db>>,
    env: ProgramEnvironment<'db>,
    elements: smallvec::SmallVec<[Type<'db>; 2]>,
}

impl<'db> PublicTypeBuilder<'db> {
    fn new(db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
        PublicTypeBuilder {
            db,
            queue: None,
            env: env.clone(),
            elements: smallvec::SmallVec::new(),
        }
    }

    fn drain_queue(&mut self) {
        if let Some(queued_element) = self.queue.take() {
            self.elements.push(queued_element);
        }
    }

    fn add(&mut self, element: Type<'db>, reachability: Truthiness) -> bool {
        let db = self.db;
        match element {
            Type::FunctionLiteral(function) => {
                let last_definition = function.literal(db).last_definition;
                if last_definition.is_overload(db) {
                    // Distinct overloaded function values can be assigned to the same public
                    // symbol in separate branches. Preserve the queued value unless the next
                    // overload belongs to the same place.
                    if !self.queue.is_some_and(|queued| {
                        let Type::FunctionLiteral(queued_function) = queued else {
                            return false;
                        };
                        function.has_same_place_as(db, queued_function)
                    }) {
                        self.drain_queue();
                    }

                    self.queue = Some(element);
                    false
                } else {
                    // An unconditional implementation shadows preceding overload definitions. A
                    // conditional definition, however, can be only one public possibility among
                    // several, so keep any unrelated queued overloaded function in the union.
                    if reachability.is_always_true()
                        || self.queue.is_some_and(|queued| {
                            let Type::FunctionLiteral(queued_function) = queued else {
                                return false;
                            };
                            let queued_definition = queued_function.last_definition(db);
                            function.contains_definition(db, queued_definition)
                        })
                    {
                        self.queue = None;
                    } else {
                        self.drain_queue();
                    }
                    self.elements.push(element);
                    true
                }
            }
            _ => {
                self.drain_queue();
                self.elements.push(element);
                true
            }
        }
    }

    fn build(mut self) -> Type<'db> {
        self.drain_queue();
        UnionType::normalize_place_types(self.db, &self.env, &self.elements)
    }
}

/// Accumulates multiple (potentially conflicting) declared types and type qualifiers,
/// and eventually builds a union from them.
#[derive(Default)]
struct DeclaredTypeBuilder<'db> {
    inner: Option<PublicTypeBuilder<'db>>,
    qualifiers: TypeQualifiers,
    first_type: Option<Type<'db>>,
    conflicting_types: FxOrderSet<Type<'db>>,
}

impl<'db> DeclaredTypeBuilder<'db> {
    fn add(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        element: DeclaredType<'db>,
        reachability: Truthiness,
    ) {
        self.qualifiers |= element.qualifiers();
        let Some(element_ty) = element.inner_type() else {
            return;
        };
        let inner = self
            .inner
            .get_or_insert_with(|| PublicTypeBuilder::new(db, env));
        debug_assert!(std::ptr::eq(db, inner.db));
        if inner.add(element_ty, reachability) {
            if let Some(first_ty) = self.first_type {
                if !first_ty.is_equivalent_to(db, env, element_ty) {
                    self.conflicting_types.insert(element_ty);
                }
            } else {
                self.first_type = Some(element_ty);
            }
        }
    }

    fn build(mut self) -> DeclaredTypeAndConflictingTypes<'db> {
        let ty = self.inner.map(PublicTypeBuilder::build);
        let ty = DeclaredType::new(ty, TypeOrigin::Declared, self.qualifiers);
        if self.conflicting_types.is_empty() {
            (ty, None)
        } else {
            self.conflicting_types.insert_before(
                0,
                self.first_type
                    .expect("there must be a first type if there are conflicting types"),
            );
            (ty, Some(self.conflicting_types.into_boxed_slice()))
        }
    }
}

/// Implementation of [`place_from_declarations`].
///
/// ## Implementation Note
/// This function gets called cross-module. It, therefore, shouldn't
/// access any AST nodes from the file containing the declarations.
fn place_from_declarations_impl<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    declarations_iterator: DeclarationsIterator<'_, 'db>,
    requires_explicit_reexport: RequiresExplicitReExport,
    reachability_cache: Option<&ReachabilityEvaluationCache<'db>>,
) -> PlaceFromDeclarationsResult<'db> {
    let predicates = declarations_iterator.predicates();
    let reachability_constraints = declarations_iterator.reachability_constraints();
    let boundness_analysis = declarations_iterator.boundness_analysis();

    let declarations;

    let boundness_evaluator = match boundness_analysis {
        BoundnessAnalysis::AssumeBound => {
            declarations = Either::Left(declarations_iterator);
            DeclarationsBoundnessEvaluator::AssumeBound
        }
        BoundnessAnalysis::BasedOnUnboundVisibility => {
            let mut declarations_iterator = declarations_iterator.peekable();
            let unbound_visibility = declarations_iterator.peek().cloned();
            declarations = Either::Right(declarations_iterator);
            DeclarationsBoundnessEvaluator::BasedOnUnboundVisibility {
                reachability_cache,
                unbound_visibility,
                predicates,
                reachability_constraints,
                requires_explicit_reexport,
            }
        }
    };

    let mut first_declaration = None;
    let mut provenance = Provenance::Unknown;
    let mut all_declarations_definitely_reachable = true;
    let mut has_qualifier_only_declaration = false;

    let mut types = declarations.filter_map(|declaration_with_constraint| {
        let DeclarationWithConstraint {
            declaration,
            reachability_constraint,
            ..
        } = declaration_with_constraint;

        let DefinitionState::Defined(declaration) = declaration else {
            return None;
        };

        if is_non_exported(db, declaration, requires_explicit_reexport) {
            return None;
        }

        let static_reachability = evaluate_reachability_with_cache(
            db,
            env,
            reachability_cache,
            reachability_constraints,
            predicates,
            reachability_constraint,
        );

        if static_reachability.is_always_false() {
            None
        } else {
            let declared_type = inferred_declaration(db, declaration).declared()?;
            has_qualifier_only_declaration |= declared_type.inner_type().is_none();
            first_declaration.get_or_insert(declaration);
            provenance = provenance.or(Provenance::SingleDefinition(declaration));
            all_declarations_definitely_reachable =
                all_declarations_definitely_reachable && static_reachability.is_always_true();

            Some((declared_type, static_reachability))
        }
    });

    if let Some((first, first_reachability)) = types.next() {
        let (declared, conflicting) = if let Some((second, second_reachability)) = types.next() {
            let mut builder = DeclaredTypeBuilder::default();
            builder.add(db, env, first, first_reachability);
            builder.add(db, env, second, second_reachability);
            for (element, reachability) in types {
                builder.add(db, env, element, reachability);
            }
            builder.build()
        } else {
            (first, None)
        };

        // When only some paths declare a type, public lookup also considers the inferred
        // type of the bindings, just as it would for paths with no annotation at all.
        let boundness = if has_qualifier_only_declaration && declared.inner_type().is_some() {
            Definedness::PossiblyUndefined
        } else {
            boundness_evaluator.evaluate(db, env, all_declarations_definitely_reachable)
        };

        PlaceFromDeclarationsResult {
            place: Some(
                DefinedPlace::new(declared.inner_type())
                    .with_origin(TypeOrigin::Declared)
                    .with_definedness(boundness)
                    .with_provenance(provenance),
            ),
            declared_qualifiers: declared.qualifiers(),
            imported_qualifiers: TypeQualifiers::empty(),
            conflicting_types: conflicting,
            has_qualifier_only_declaration,
            first_declaration,
        }
    } else {
        PlaceFromDeclarationsResult::default()
    }
}

fn is_non_exported<'db>(
    db: &'db dyn Db,
    declaration: Definition<'db>,
    requires_explicit_reexport: RequiresExplicitReExport,
) -> bool {
    requires_explicit_reexport.is_yes() && !is_reexported(db, declaration)
}

// Returns `true` if the `definition` is re-exported.
//
// This will first check if the definition is using the "redundant alias" pattern like `import foo
// as foo` or `from foo import bar as bar`. If it's not, it will check whether the symbol is being
// exported via `__all__`.
fn is_reexported(db: &dyn Db, definition: Definition<'_>) -> bool {
    // This information is computed by the semantic index builder.
    if definition.is_reexported(db) {
        return true;
    }
    // At this point, the definition should either be an `import` or `from ... import` statement.
    // This is because the default value of `is_reexported` is `true` for any other kind of
    // definition.
    let Some(all_names) = dunder_all_names(db, definition.program_file(db)) else {
        return false;
    };
    let table = place_table(db, definition.scope(db));
    let symbol_id = definition.place(db).expect_symbol();
    let symbol_name = table.symbol(symbol_id).name();
    all_names.contains(symbol_name)
}

pub(crate) mod implicit_globals {
    use ruff_db::parsed::parsed_module;
    use ruff_python_ast as ast;
    use ruff_python_ast::name::Name;
    use ty_module_resolver::KnownModule;

    use crate::db::Db;
    use crate::module_docstring;
    use crate::place::{Definedness, PlaceAndQualifiers};
    use crate::reachability::evaluate_reachability;
    use crate::types::{KnownClass, MemberLookupPolicy, Parameter, Parameters, Signature, Type};
    use crate::{Program, ProgramEnvironment};
    use ruff_python_ast::PythonVersion;
    use ty_python_core::definition::{DefinitionKind, DefinitionState};
    use ty_python_core::scope::{NodeWithScopeRef, ScopeId};
    use ty_python_core::symbol::Symbol;
    use ty_python_core::{ProgramFile, place_table, semantic_index, use_def_map};

    use super::{DefinedPlace, Place, core_module_scope, is_reexported, place_from_declarations};

    /// Returns the body scope when all reachable, exported definitions of `name`
    /// in a vendored module are the same direct class definition.
    ///
    /// This can be used as a fast-path to avoid query cycles.
    fn try_vendored_class_scope<'db>(
        db: &'db dyn Db,
        module_scope: ScopeId<'db>,
        name: &str,
    ) -> Option<ScopeId<'db>> {
        let program_file = module_scope.program_file(db);
        let file = program_file.file(db);
        if !file.path(db).is_vendored_path() {
            return None;
        }
        let symbol_id = place_table(db, module_scope).symbol_id(name)?;
        let use_def = use_def_map(db, module_scope);
        let module = parsed_module(db, program_file.python_file(db)).load(db);
        let index = semantic_index(db, program_file);
        let mut body_scope = None;

        for binding in use_def.end_of_scope_symbol_bindings(symbol_id) {
            let DefinitionState::Defined(definition) = binding.binding else {
                continue;
            };
            if file.is_stub(db) && !is_reexported(db, definition) {
                continue;
            }
            if evaluate_reachability(db, use_def, binding.reachability_constraint).is_always_false()
            {
                continue;
            }

            let DefinitionKind::Class(class) = definition.kind(db) else {
                return None;
            };
            let class_scope = index
                .node_scope(NodeWithScopeRef::Class(class.node(&module)))
                .to_scope_id(db, program_file);
            if body_scope.is_some_and(|body_scope| body_scope != class_scope) {
                return None;
            }
            body_scope = Some(class_scope);
        }

        body_scope
    }

    /// Return the body scope of the canonical `types.ModuleType` class.
    fn module_type_body_scope<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<ScopeId<'db>> {
        module_type_body_scope_inner(db, env.program(db))
    }

    #[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
    fn module_type_body_scope_inner<'db>(
        db: &'db dyn Db,
        program: Program<'db>,
    ) -> Option<ScopeId<'db>> {
        let env = ProgramEnvironment::from_program(program);
        let module_scope = core_module_scope(db, &env, KnownModule::Types)?;
        try_vendored_class_scope(db, module_scope, "ModuleType").or_else(|| {
            KnownClass::ModuleType
                .try_to_class_literal(db, &env)
                .map(|class| class.body_scope(db))
        })
    }

    /// Checks for potential declarations of module globals without inferring their types.
    pub(crate) struct GlobalDeclarations<'db> {
        implicit: &'db [Name],
    }

    impl<'db> GlobalDeclarations<'db> {
        pub(crate) fn new(db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Self {
            Self {
                implicit: module_type_symbols(db, env),
            }
        }

        /// Includes explicit declarations even if they don't reach a particular binding.
        pub(crate) fn may_declare(&self, symbol: &Symbol) -> bool {
            symbol.is_declared() || self.implicitly_declares(symbol.name())
        }

        fn implicitly_declares(&self, name: &str) -> bool {
            self.implicit.iter().any(|member| member == name)
        }
    }

    pub(crate) fn module_type_implicit_global_declaration<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        name: &str,
    ) -> PlaceAndQualifiers<'db> {
        if !GlobalDeclarations::new(db, env).implicitly_declares(name) {
            return Place::Undefined.into();
        }
        let Some(module_type_scope) = module_type_body_scope(db, env) else {
            return Place::Undefined.into();
        };
        let place_table = place_table(db, module_type_scope);
        let Some(symbol_id) = place_table.symbol_id(name) else {
            return Place::Undefined.into();
        };
        place_from_declarations(
            db,
            env,
            use_def_map(db, module_type_scope).end_of_scope_symbol_declarations(symbol_id),
        )
        .ignore_conflicting_declarations()
    }

    /// Looks up the type of an "implicit global symbol". Returns [`Place::Undefined`] if
    /// `name` is not present as an implicit symbol in module-global namespaces.
    ///
    /// Implicit global symbols are symbols such as `__doc__`, `__name__`, and `__file__`
    /// that are implicitly defined in every module's global scope. Because their type is
    /// always the same, we simply look these up as instance attributes on `types.ModuleType`.
    ///
    /// Note that this function should only be used as a fallback if a symbol is being looked
    /// up in the global scope **from within the same file**. If the symbol is being looked up
    /// from outside the file (e.g. via imports), use [`super::imported_symbol`] (or fallback logic
    /// like the logic used in that function) instead. The reason is that this function returns
    /// [`Place::Undefined`] for `__init__` and `__dict__` (which cannot be found in globals if
    /// the lookup is being done from the same file) -- but these symbols *are* available in the
    /// global scope if they're being imported **from a different file**.
    pub(crate) fn module_type_implicit_global_symbol<'db>(
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        name: &str,
    ) -> PlaceAndQualifiers<'db> {
        let env = ProgramEnvironment::from_file(file);
        match name {
            // We special-case `__file__` here because we know that for an internal implicit global
            // lookup in a Python module, it is always a string, even though typeshed says `str |
            // None`.
            "__file__" => Place::bound(KnownClass::Str.to_instance(db, &env)).into(),

            // We special-case `__doc__` because a module with a literal docstring has `__doc__`
            // set to that string at runtime. We only narrow when a docstring is present: `__doc__`
            // may be set dynamically, so we fall back to the typeshed's `str | None`.
            "__doc__" if module_docstring(db, file.python_file(db)).is_some() => {
                // Docstrings are stripped in `-OO` optimized mode, but here we assume that the
                // existence of an actual docstring AND the usage of `__doc__` is reason enough to
                // believe that it will exist at runtime.
                Place::bound(KnownClass::Str.to_instance(db, &env)).into()
            }

            "__builtins__" => Place::bound(Type::any()).into(),

            "__debug__" => Place::bound(KnownClass::Bool.to_instance(db, &env)).into(),

            // Created lazily by the warnings machinery; may be absent.
            // Model as possibly-unbound to avoid false negatives.
            "__warningregistry__" => Place::Defined(
                DefinedPlace::new(KnownClass::Dict.to_specialized_instance(
                    db,
                    &env,
                    &[Type::any(), KnownClass::Int.to_instance(db, &env)],
                ))
                .with_definedness(Definedness::PossiblyUndefined),
            )
            .into(),

            // Marked as possibly-unbound as it is only present in the module namespace
            // if at least one global symbol is annotated in the module.
            "__annotate__" if env.python_version(db) >= PythonVersion::PY314 => {
                let signature = Signature::new(
                    Parameters::standard([Parameter::positional_only(Some(Name::new_static(
                        "format",
                    )))
                    .with_annotated_type(KnownClass::Int.to_instance(db, &env))]),
                    KnownClass::Dict.to_specialized_instance(
                        db,
                        &env,
                        &[KnownClass::Str.to_instance(db, &env), Type::any()],
                    ),
                );
                Place::Defined(
                    DefinedPlace::new(Type::function_like_callable(db, signature))
                        .with_definedness(Definedness::PossiblyUndefined),
                )
                .into()
            }

            // In general we wouldn't check to see whether a symbol exists on a class before doing the
            // `.member()` call on the instance type -- we'd just do the `.member`() call on the instance
            // type, since it has the same end result. The reason to only call `.member()` on `ModuleType`
            // when absolutely necessary is that this function is used in a very hot path (name resolution
            // in `infer.rs`). We use less idiomatic (and much more verbose) code here as a micro-optimisation.
            _ => {
                if !GlobalDeclarations::new(db, &env).implicitly_declares(name) {
                    return Place::Undefined.into();
                }
                KnownClass::ModuleType
                    .to_instance(db, &env)
                    .member_lookup_with_policy(
                        db,
                        &env,
                        name,
                        MemberLookupPolicy::NO_GETATTR_LOOKUP,
                    )
            }
        }
    }

    /// An internal micro-optimisation for `module_type_implicit_global_symbol`.
    ///
    /// This function returns a list of the symbols that typeshed declares in the
    /// body scope of the stub for the class `types.ModuleType`.
    ///
    /// The returned list excludes the attributes `__dict__` and `__init__`. These are very
    /// special members that can be accessed as attributes on the module when imported,
    /// but cannot be accessed as globals *inside* the module.
    ///
    /// The list also excludes `__getattr__`. `__getattr__` is even more special: it doesn't
    /// exist at runtime, but typeshed includes it to reduce false positives associated with
    /// functions that dynamically import modules and return `Instance(types.ModuleType)`.
    /// We should ignore it for any known module-literal type.
    ///
    /// Conceptually this function could be a `Set` rather than a list,
    /// but the number of symbols declared in this scope is likely to be very small,
    /// so the cost of hashing the names is likely to be more expensive than it's worth.
    fn module_type_symbols_from_scope(
        db: &dyn Db,
        module_type_scope: ScopeId<'_>,
    ) -> smallvec::SmallVec<[ast::name::Name; 8]> {
        let module_type_symbol_table = place_table(db, module_type_scope);

        module_type_symbol_table
            .symbols()
            .filter(|symbol| symbol.is_declared())
            .map(Symbol::name)
            .filter(|symbol_name| {
                !matches!(
                    symbol_name.as_str(),
                    "__dict__" | "__getattr__" | "__init__"
                )
            })
            .cloned()
            .collect()
    }

    fn module_type_symbols<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> &'db [ast::name::Name] {
        module_type_symbols_inner(db, env.program(db))
    }

    #[salsa::tracked(
        returns(deref),
        cycle_initial=|_, _, _, _| smallvec::SmallVec::default(),
        heap_size=ruff_memory_usage::heap_size
    )]
    fn module_type_symbols_inner<'db>(
        db: &'db dyn Db,
        program: Program<'db>,
    ) -> smallvec::SmallVec<[ast::name::Name; 8]> {
        let env = ProgramEnvironment::from_program(program);
        let Some(module_type_scope) = module_type_body_scope(db, &env) else {
            // The most likely way we get here is if a user specified a `--custom-typeshed-dir`
            // without a resolvable `ModuleType` class in the `stdlib/types.pyi` stub.
            return smallvec::SmallVec::default();
        };
        module_type_symbols_from_scope(db, module_type_scope)
    }

    /// Returns an iterator over all implicit module global symbols and their types.
    ///
    /// This is used for completions in the global scope of a module. It returns
    /// the correct types for special-cased symbols like `__file__` (which is `str`
    /// for the current module, not `str | None`).
    pub(crate) fn all_implicit_module_globals<'db>(
        db: &'db dyn Db,
        file: ProgramFile<'db>,
    ) -> impl Iterator<Item = (Name, Type<'db>)> + 'db {
        // Special-cased implicit globals that are not in `module_type_symbols`
        let special_cased = ["__builtins__", "__debug__", "__warningregistry__"]
            .into_iter()
            .map(Name::new_static);

        // All symbols from ModuleType (already includes `__file__`, `__name__`, etc.)
        let env = ProgramEnvironment::from_file(file);
        let module_type_syms = module_type_symbols(db, &env).iter().cloned();

        // Combine and map to (name, type) pairs
        special_cased
            .chain(module_type_syms)
            .filter_map(move |name| {
                let place = module_type_implicit_global_symbol(db, file, name.as_str());
                // Only include bound symbols
                place.place.ignore_possibly_undefined().map(|ty| (name, ty))
            })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::db::tests::setup_db;

        #[test]
        fn module_type_symbols_includes_declared_types_but_not_referenced_types() {
            let db = setup_db();
            let db = &db;
            let env = db.program_environment();
            let symbol_names = module_type_symbols(db, &env);

            let dunder_name_symbol_name = ast::name::Name::new_static("__name__");
            assert!(symbol_names.contains(&dunder_name_symbol_name));

            let property_symbol_name = ast::name::Name::new_static("property");
            assert!(!symbol_names.contains(&property_symbol_name));
        }
    }
}

/// Looks up the type of an "implicit class body symbol". Returns [`Place::Undefined`] if
/// `name` is not present as an implicit symbol in class bodies.
///
/// Implicit class body symbols are symbols such as `__qualname__`, `__module__`, `__doc__`,
/// and `__firstlineno__` that Python implicitly makes available inside a class body during
/// class creation.
///
/// See <https://docs.python.org/3/reference/datamodel.html#creating-the-class-object>
pub(crate) fn class_body_implicit_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    name: &str,
) -> PlaceAndQualifiers<'db> {
    match name {
        "__qualname__" => Place::bound(KnownClass::Str.to_instance(db, env)).into(),
        "__module__" => Place::bound(KnownClass::Str.to_instance(db, env)).into(),
        // __doc__ is `str` if there's a docstring, `None` if there isn't
        "__doc__" => Place::bound(UnionType::from_two_elements(
            db,
            env,
            KnownClass::Str.to_instance(db, env),
            Type::none(db, env),
        ))
        .into(),
        // __firstlineno__ was added in Python 3.13
        "__firstlineno__" if env.python_version(db) >= PythonVersion::PY313 => {
            Place::bound(KnownClass::Int.to_instance(db, env)).into()
        }
        _ => Place::Undefined.into(),
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RequiresExplicitReExport {
    Yes,
    No,
}

impl RequiresExplicitReExport {
    const fn is_yes(self) -> bool {
        matches!(self, RequiresExplicitReExport::Yes)
    }
}

/// Specifies which definitions should be considered when looking up a place.
///
/// In the example below, the `EndOfScope` variant would consider the `x = 2` and `x = 3` definitions,
/// while the `AllReachable` variant would also consider the `x = 1` definition.
/// ```py
/// def _():
///     x = 1
///
///     x = 2
///
///     if flag():
///         x = 3
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ConsideredDefinitions {
    /// Consider only the definitions that are "live" at the end of the scope, i.e. those
    /// that have not been shadowed or deleted.
    EndOfScope,
    /// Consider the definitions live at module exit, assuming initialization succeeded.
    Imported,
    /// Consider all definitions that are reachable from the start of the scope.
    AllReachable,
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;
    use crate::db::tests::{TestDb, setup_db};

    #[test]
    fn test_symbol_or_fall_back_to() {
        use Definedness::{AlwaysDefined, PossiblyUndefined};
        use TypeOrigin::Inferred;

        let db = setup_db();
        let db = &db;
        let env = db.program_environment();
        let ty1 = Type::int_literal(1);
        let ty2 = Type::int_literal(2);

        let unbound = || PlaceAndQualifiers::default();

        let possibly_unbound_ty1 = || {
            Place::Defined(DefinedPlace {
                ty: ty1,
                origin: Inferred,
                definedness: PossiblyUndefined,
                public_type_policy: PublicTypePolicy::Raw,
                provenance: Provenance::Unknown,
            })
            .with_qualifiers(TypeQualifiers::empty())
        };
        let possibly_unbound_ty2 = || {
            Place::Defined(DefinedPlace {
                ty: ty2,
                origin: Inferred,
                definedness: PossiblyUndefined,
                public_type_policy: PublicTypePolicy::Raw,
                provenance: Provenance::Unknown,
            })
            .with_qualifiers(TypeQualifiers::empty())
        };

        let bound_ty1 = || {
            Place::Defined(DefinedPlace {
                ty: ty1,
                origin: Inferred,
                definedness: AlwaysDefined,
                public_type_policy: PublicTypePolicy::Raw,
                provenance: Provenance::Unknown,
            })
            .with_qualifiers(TypeQualifiers::empty())
        };
        let bound_ty2 = || {
            Place::Defined(DefinedPlace {
                ty: ty2,
                origin: Inferred,
                definedness: AlwaysDefined,
                public_type_policy: PublicTypePolicy::Raw,
                provenance: Provenance::Unknown,
            })
            .with_qualifiers(TypeQualifiers::empty())
        };

        // Start from an unbound symbol
        assert_eq!(unbound().or_fall_back_to(db, &env, unbound), unbound());
        assert_eq!(
            unbound().or_fall_back_to(db, &env, possibly_unbound_ty1),
            possibly_unbound_ty1()
        );
        assert_eq!(unbound().or_fall_back_to(db, &env, bound_ty1), bound_ty1());

        // Start from a possibly unbound symbol
        assert_eq!(
            possibly_unbound_ty1().or_fall_back_to(db, &env, unbound),
            possibly_unbound_ty1()
        );
        assert_eq!(
            possibly_unbound_ty1().or_fall_back_to(db, &env, possibly_unbound_ty2),
            Place::Defined(DefinedPlace {
                ty: UnionType::from_elements(db, &env, [ty1, ty2]),
                origin: Inferred,
                definedness: PossiblyUndefined,
                public_type_policy: PublicTypePolicy::Raw,
                provenance: Provenance::Unknown,
            })
            .into()
        );
        assert_eq!(
            possibly_unbound_ty1().or_fall_back_to(db, &env, bound_ty2),
            Place::Defined(DefinedPlace {
                ty: UnionType::from_elements(db, &env, [ty1, ty2]),
                origin: Inferred,
                definedness: AlwaysDefined,
                public_type_policy: PublicTypePolicy::Raw,
                provenance: Provenance::Unknown,
            })
            .into()
        );

        // Start from a definitely bound symbol
        assert_eq!(bound_ty1().or_fall_back_to(db, &env, unbound), bound_ty1());
        assert_eq!(
            bound_ty1().or_fall_back_to(db, &env, possibly_unbound_ty2),
            bound_ty1()
        );
        assert_eq!(
            bound_ty1().or_fall_back_to(db, &env, bound_ty2),
            bound_ty1()
        );
    }

    #[track_caller]
    fn assert_bound_string_symbol<'db>(db: &'db TestDb, symbol: Place<'db>) {
        assert_matches!(
            symbol,
            Place::Defined(DefinedPlace {
                ty: Type::NominalInstance(_),
                definedness: Definedness::AlwaysDefined,
                ..
            })
        );
        assert_eq!(
            symbol.expect_type(),
            KnownClass::Str.to_instance(db, &db.program_environment())
        );
    }

    #[test]
    fn implicit_builtin_globals() {
        let db = setup_db();
        assert_bound_string_symbol(
            &db,
            builtins_symbol(&db, &db.program_environment(), "__name__").place,
        );
    }

    #[test]
    fn implicit_typing_globals() {
        let db = setup_db();
        assert_bound_string_symbol(
            &db,
            typing_symbol(&db, &db.program_environment(), "__name__").place,
        );
    }

    #[test]
    fn implicit_typing_extensions_globals() {
        let db = setup_db();
        assert_bound_string_symbol(
            &db,
            typing_extensions_symbol(&db, &db.program_environment(), "__name__").place,
        );
    }

    #[test]
    fn implicit_sys_globals() {
        let db = setup_db();
        assert_bound_string_symbol(
            &db,
            known_module_symbol(&db, &db.program_environment(), KnownModule::Sys, "__name__").place,
        );
    }
}
