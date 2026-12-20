//! basedpython: whether a place can be rebound between a test of it and a later read.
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
//! [`place_stability`] says which kind of place a test narrows, and the
//! [`NarrowUnstable`] setting says which kinds still narrow.

use ruff_python_ast::name::Name;
use rustc_hash::FxHashSet;
use ty_python_core::place::ScopedPlaceId;
use ty_python_core::scope::{FileScopeId, ScopeId};
use ty_python_core::{ProgramFile, SemanticIndex, semantic_index, use_def_map};

use crate::place::place_from_declarations;
use crate::types::TypeQualifiers;
use crate::{Db, NarrowUnstable, ProgramEnvironment};

/// how a place's value can change between a test of it and a later read of it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaceStability {
    /// nothing but the code between the test and the read can rebind the place, and a
    /// rebinding there is a binding of its own: a local variable, a free variable an enclosing
    /// function binds once outside any loop, or a name declared `Final` or `let`
    Stable,
    /// a name bound at module level, which any function may rebind through `global`
    ModuleName,
    /// anything a call between the test and the read may change: an attribute, a subscript,
    /// a local a nested function rebinds through `nonlocal`, or a free variable its owner may
    /// rebind while the nested function runs
    Unstable,
}

/// how the place `place` of `scope` can change between a test of it and a later read of it
pub(crate) fn place_stability<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
    place: ScopedPlaceId,
) -> PlaceStability {
    let ScopedPlaceId::Symbol(symbol_id) = place else {
        return PlaceStability::Unstable;
    };
    let program_file = scope.program_file(db);
    let index = semantic_index(db, program_file);
    let file_scope = scope.file_scope_id(db);
    let name = index.place_table(file_scope).symbol(symbol_id).name();
    let owner = if index.symbol_resolves_to_global_scope(symbol_id, file_scope) {
        FileScopeId::global()
    } else {
        let scopes = index
            .visible_ancestor_scopes(file_scope)
            .map(|(scope, _)| scope);
        owner_of_name(db, program_file, scopes, name).unwrap_or_else(FileScopeId::global)
    };
    let stability = if owner.is_global() {
        PlaceStability::ModuleName
    } else if nonlocal_rebound_names(db, program_file).contains(&(owner, name.clone()))
        || (owner != file_scope && owner_may_rebind(index, owner, name))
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

impl NarrowUnstable {
    /// whether a test narrows a place of `stability`
    pub(super) const fn narrows(self, stability: PlaceStability) -> bool {
        match stability {
            PlaceStability::Stable => true,
            PlaceStability::ModuleName => !matches!(self, Self::None),
            PlaceStability::Unstable => matches!(self, Self::All),
        }
    }
}

/// whether the scope `owner` may rebind `name` once it has given it a value, which a function
/// nested in it can see happen while it runs: the owner may be a generator or a coroutine that
/// resumes, or run on another thread
///
/// ```python
/// def outer(items: list[int | None]):
///     x = None
///     for item in items:
///         x = item  # one binding, run once per item
///         start_thread(inner)
/// ```
///
/// a name the owner binds once, outside any loop, keeps the value a nested function first sees
fn owner_may_rebind(index: &SemanticIndex<'_>, owner: FileScopeId, name: &Name) -> bool {
    let table = index.place_table(owner);
    table.symbol_id(name).is_none_or(|symbol_id| {
        let symbol = table.symbol(symbol_id);
        symbol.is_reassigned() || symbol.is_bound_in_loop()
    })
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
