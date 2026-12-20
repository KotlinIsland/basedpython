//! basedpython: whether a place can be rebound between a test of it, or an assignment to it, and
//! a later read.
//!
//! A test narrows the place it reads for the code it guards, which is sound only while the
//! place still holds the value the test saw. A local variable keeps it: nothing but the
//! function's own code assigns it. Other places can change behind the test's back:
//!
//! ```python
//! def f(a: A) -> int:
//!     if a.x is not None:
//!         reset(a)  # may set `a.x` back to `None`
//!         return a.x
//!     return 0
//! ```
//!
//! An assignment narrows the place it binds the same way, for the code after it, and `reset(a)`
//! would undo `a.x = 1` as it undoes the test above.
//!
//! [`place_stability`] says which kind of place a test or an assignment narrows, and the
//! [`NarrowUnstable`] setting says which kinds still narrow: [`narrows_place`] asks both.

use ruff_python_ast::name::Name;
use rustc_hash::FxHashSet;
use ty_python_core::place::PlaceExprRef;
use ty_python_core::scope::{FileScopeId, NodeWithScopeKind, ScopeId};
use ty_python_core::{ProgramFile, SemanticIndex, semantic_index, use_def_map};

use crate::place::{
    ConsideredDefinitions, RequiresExplicitReExport, place_by_id, place_from_declarations,
};
use crate::types::{Type, TypeQualifiers};
use crate::{Db, NarrowUnstable, ProgramEnvironment};

/// how a place's value can change between a test of it, or an assignment to it, and a later read
/// of it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaceStability {
    /// nothing but the code between the test and the read can rebind the place, and a
    /// rebinding there is a binding of its own: a local variable, read in its own scope or in a
    /// comprehension or class body there, a free variable that the enclosing function doesn't
    /// bind again after it defines the nested scope, nor in a loop, or a name declared `Final` or
    /// `let`
    Stable,
    /// a name bound at module level, which any function may rebind through `global`
    ModuleName,
    /// anything a call between the test and the read may change: an attribute, a subscript,
    /// a local a nested function rebinds through `nonlocal`, or a free variable its owner may
    /// rebind while the nested function runs
    Unstable,
}

/// whether `analysis.narrow-unstable` lets a test of `place`, or an assignment to it, narrow it
/// for a read in `scope`
pub(crate) fn narrows_place<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    place: PlaceExprRef<'_>,
) -> bool {
    let narrow_unstable = db.analysis_settings(scope.file(db)).narrow_unstable;
    narrow_unstable == NarrowUnstable::All
        || narrow_unstable.narrows(place_stability(db, env, scope, place))
}

/// how the place `place`, read in `scope`, can change between a test of it, or an assignment to
/// it, and a later read of it
fn place_stability<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    place: PlaceExprRef<'_>,
) -> PlaceStability {
    let PlaceExprRef::Symbol(symbol) = place else {
        return PlaceStability::Unstable;
    };
    let program_file = scope.program_file(db);
    let index = semantic_index(db, program_file);
    let file_scope = scope.file_scope_id(db);
    let name = symbol.name();
    let owner = owner_of_name_read_in(db, scope, name);
    let stability = if owner.is_global() {
        PlaceStability::ModuleName
    } else if nonlocal_rebound_names(db, program_file).contains(&(owner, name.clone()))
        || owner_may_rebind_while_nested_runs(index, file_scope, owner, name)
    {
        PlaceStability::Unstable
    } else {
        return PlaceStability::Stable;
    };
    // a name nothing may rebind is stable wherever it lives, whether it is declared `Final` where
    // it is bound or imported from where it is
    if let Some(owner_symbol) = index.place_table(owner).symbol_id(name) {
        let use_def = use_def_map(db, index.scope_id(owner));
        let declarations = use_def.end_of_scope_symbol_declarations(owner_symbol);
        if place_from_declarations(db, env, declarations)
            .with_imported_final(
                db,
                env,
                use_def.end_of_scope_imported_final_candidates(owner_symbol.into()),
            )
            .qualifiers()
            .contains(TypeQualifiers::FINAL)
        {
            return PlaceStability::Stable;
        }
    }
    stability
}

/// the type a read of `name` in `scope` gives where nothing may narrow it: the type the scope
/// that owns the name gives a read from another scope, which can't follow its flow either. that is
/// the type the name is declared with, or else every binding the owner makes of it, combined
///
/// ```python
/// count = 1
/// count = "a"
/// count  # under `narrow-unstable = "none"`, what a function reading `count` sees
/// ```
///
/// `None` where the owner has no record of the name, or can't give it a type
pub(crate) fn unnarrowed_name_type<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    name: &Name,
) -> Option<Type<'db>> {
    let index = semantic_index(db, scope.program_file(db));
    let owner = owner_of_name_read_in(db, scope, name);
    let symbol_id = index.place_table(owner).symbol_id(name)?;
    place_by_id(
        db,
        index.scope_id(owner),
        symbol_id.into(),
        RequiresExplicitReExport::No,
        ConsideredDefinitions::AllReachable,
    )
    .place
    .ignore_possibly_undefined()
}

/// the scope that owns the name `name` read in `scope`: the module for a global, the nearest
/// visible scope that binds it otherwise, past any that declare it `nonlocal`, and the module
/// where none binds it
fn owner_of_name_read_in(db: &dyn Db, scope: ScopeId<'_>, name: &Name) -> FileScopeId {
    let program_file = scope.program_file(db);
    let index = semantic_index(db, program_file);
    let file_scope = scope.file_scope_id(db);
    if index
        .place_table(file_scope)
        .symbol_id(name)
        .is_some_and(|symbol_id| index.symbol_resolves_to_global_scope(symbol_id, file_scope))
    {
        return FileScopeId::global();
    }
    let scopes = index
        .visible_ancestor_scopes(file_scope)
        .map(|(scope, _)| scope);
    owner_of_name(db, program_file, scopes, name).unwrap_or_else(FileScopeId::global)
}

impl NarrowUnstable {
    /// whether a test or an assignment narrows a place of `stability`
    const fn narrows(self, stability: PlaceStability) -> bool {
        match stability {
            PlaceStability::Stable => true,
            PlaceStability::ModuleName => !matches!(self, Self::None),
            PlaceStability::Unstable => matches!(self, Self::All),
        }
    }
}

/// whether `owner` may rebind `name` while `scope`, nested in it, reads the name: the owner may
/// be a generator or a coroutine that resumes, or run on another thread, while a function, a
/// lambda or a generator expression nested in it runs
///
/// a list, set or dict comprehension and a class body, and the type parameters of a generic
/// class, run to the end where they are written, so a read in one reads the owner's name as the
/// owner's own code does at that point. a nested scope that runs apart from the owner sees a
/// rebinding the owner makes after it defines that scope, or one in a loop, which runs again
/// after it; a binding before the definition, outside any loop, has run its last
///
/// ```python
/// def f(x: int | None):
///     if x is None:
///         x = 0
///     [x for _ in range(2)]  # `x` is `int` here, as on the line before
///     def inner():
///         return x  # `int` too: `f` binds `x` only before `inner`
///     g = (x for _ in range(2))
///     x = None  # `g` runs when it is iterated, and may see this
/// ```
fn owner_may_rebind_while_nested_runs(
    index: &SemanticIndex<'_>,
    scope: FileScopeId,
    owner: FileScopeId,
    name: &Name,
) -> bool {
    let mut runs_apart = index
        .ancestor_scopes(scope)
        .take_while(|(ancestor, _)| *ancestor != owner)
        .filter(|(_, ancestor)| {
            !matches!(
                ancestor.node(),
                NodeWithScopeKind::ListComprehension(_)
                    | NodeWithScopeKind::SetComprehension(_)
                    | NodeWithScopeKind::DictComprehension(_)
                    | NodeWithScopeKind::Class(_)
                    | NodeWithScopeKind::ClassTypeParameters(_)
            )
        })
        .map(|(ancestor, _)| ancestor)
        .peekable();
    if runs_apart.peek().is_none() {
        return false;
    }
    let table = index.place_table(owner);
    let Some(symbol_id) = table.symbol_id(name) else {
        return true;
    };
    let symbol = table.symbol(symbol_id);
    if symbol.is_bound_in_loop() {
        return true;
    }
    // the index records a rebinding after each nested scope that reads the name itself; where
    // none of these scopes does, any second binding counts
    runs_apart
        .find_map(|nested| index.rebinds_after_nested_scope(owner, name, nested))
        .unwrap_or_else(|| symbol.is_reassigned())
}

/// the first of `scopes` that binds `name`, passing over the ones whose `nonlocal` declaration
/// sends it further out, or `None` where none binds it
fn owner_of_name(
    db: &dyn Db,
    program_file: ProgramFile<'_>,
    scopes: impl Iterator<Item = FileScopeId>,
    name: &Name,
) -> Option<FileScopeId> {
    let index = semantic_index(db, program_file);
    for visible_scope in scopes {
        let table = index.place_table(visible_scope);
        let Some(symbol_id) = table.symbol_id(name) else {
            continue;
        };
        let symbol = table.symbol(symbol_id);
        if symbol.is_global() {
            return Some(FileScopeId::global());
        }
        if symbol.is_local() {
            return Some(visible_scope);
        }
    }
    None
}

/// each variable of the file that a scope other than its own rebinds through `nonlocal`, as the
/// scope that owns it and its name
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn nonlocal_rebound_names<'db>(
    db: &'db dyn Db,
    program_file: ProgramFile<'db>,
) -> FxHashSet<(FileScopeId, Name)> {
    let index = semantic_index(db, program_file);
    let mut rebound = FxHashSet::default();
    for scope_id in index.scope_ids() {
        let file_scope = scope_id.file_scope_id(db);
        for symbol in index.place_table(file_scope).symbols() {
            // a `nonlocal x` that only reads `x` leaves it as its owner bound it. `del x` is a
            // binding too
            if !symbol.is_nonlocal() || !symbol.is_bound() {
                continue;
            }
            // a `nonlocal x` names the `x` of the nearest enclosing function that has one. the
            // scopes visible from this one skip a class body, as python does: a method's
            // `nonlocal x` never names an attribute of its class
            let enclosing = index
                .visible_ancestor_scopes(file_scope)
                .skip(1)
                .map(|(scope, _)| scope);
            if let Some(owner) = owner_of_name(db, program_file, enclosing, symbol.name()) {
                rebound.insert((owner, symbol.name().clone()));
            }
        }
    }
    rebound.shrink_to_fit();
    rebound
}
