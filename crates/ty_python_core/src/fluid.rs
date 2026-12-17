//! tracking for "fluid specialization" candidate bindings
//!
//! a binding like `a = [1]` or `a = A(1)` creates a generic instance whose
//! specialization was inferred rather than declared. while no other observer
//! of the value exists, later uses of the binding are allowed to refine
//! ("widen") the inferred specialization instead of being checked against it.
//! the semantic index records every use of such a candidate binding together
//! with a syntactic classification of the use; type inference later turns the
//! classified uses into widening and locking events
//!
//! this generalizes the original full-scope inference for unconstrained
//! (empty) collection literals to non-empty collection literals and
//! constructor calls

use ruff_text_size::{TextRange, TextSize};

use crate::ast_ids::ExpressionNodeKey;
use crate::scope::FileScopeId;
use crate::statement::Statement;

/// how a use of a fluid candidate binding interacts with its specialization
#[derive(Clone, Copy, Debug, PartialEq, Eq, salsa::SalsaValue, get_size2::GetSize)]
pub enum FluidUseRole {
    /// receiver of a bound-method call `a.m(...)` — the call's arguments can
    /// constrain the specialization
    MethodReceiver,
    /// object of a subscript store `a[k] = v` — the key and value can
    /// constrain the specialization
    SubscriptStore,
    /// object of a subscript read `a[k]` that is a `return`'s value or an
    /// annotated assignment's — the type it is declared to give bounds the
    /// specialization from above
    SubscriptLoad,
    /// a read that can neither constrain nor leak the specialization
    /// (any other `a[k]`, `if a:`, `for x in a:`, a bare expression statement)
    Read,
    /// a use inferred with bidirectional type context (call argument, return
    /// value, annotated assignment) — adopts the contextual specialization
    /// and locks the binding if the context constrains the class typevars
    TypeContextual,
    /// any other use — the value escapes to unknown observers, locking the
    /// specialization
    Escape,
}

impl FluidUseRole {
    /// the role a use that contributes constraints takes in the header of a compound statement
    /// (`if a.pop():`), whose constraints can't be read back: a read still only reads, and any
    /// other use is opaque
    #[must_use]
    pub(crate) fn outside_simple_statement(self) -> Self {
        match self {
            FluidUseRole::SubscriptLoad | FluidUseRole::Read => FluidUseRole::Read,
            FluidUseRole::MethodReceiver
            | FluidUseRole::SubscriptStore
            | FluidUseRole::TypeContextual
            | FluidUseRole::Escape => FluidUseRole::Escape,
        }
    }

    /// whether constraints learned at this use must be read back from the
    /// containing statement's inference
    pub fn contributes_constraints(self) -> bool {
        matches!(
            self,
            FluidUseRole::MethodReceiver
                | FluidUseRole::SubscriptStore
                | FluidUseRole::SubscriptLoad
                | FluidUseRole::TypeContextual
        )
    }
}

/// a single use of a fluid candidate binding, in source order
#[derive(Clone, Debug, PartialEq, Eq, salsa::SalsaValue, get_size2::GetSize)]
pub struct FluidUse<'db> {
    /// the use expression
    pub use_expression: ExpressionNodeKey,
    /// the range of the use expression
    pub range: TextRange,
    /// how the use interacts with the fluid specialization
    pub role: FluidUseRole,
    /// whether the use is an argument of a call whose result is discarded — a
    /// returned observer of the specialization would not survive such a call
    pub discarded_call_result: bool,
    /// the range of the containing statement
    pub statement_range: TextRange,
    /// ranges of enclosing loop statements, outermost first. a use and an
    /// event that share an enclosing loop can execute in either order
    /// regardless of their source positions. for a deferred use, the loops
    /// around the point its nested scope is created at
    pub loops: Box<[TextRange]>,
    /// when the use can execute relative to the other uses
    pub timing: FluidUseTiming,
    /// where the constraints learned at the use are read back from, for roles
    /// that contribute constraints
    pub region: Option<FluidUseRegion<'db>>,
}

impl FluidUse<'_> {
    /// whether `event` belongs to the statement this use is in, in the sense that
    /// the statement's arguments are evaluated before the statement's event: they
    /// share the statement, and run in the same scope. a nested scope inside the
    /// statement runs after the statement's own flow uses, and in no particular
    /// order with another nested scope
    pub fn shares_statement_with(&self, event: &FluidUse) -> bool {
        self.statement_range == event.statement_range
            && match (self.timing, event.timing) {
                (FluidUseTiming::Flow, _) => true,
                (FluidUseTiming::Deferred { .. }, FluidUseTiming::Flow) => false,
                (
                    FluidUseTiming::Deferred { scope, .. },
                    FluidUseTiming::Deferred {
                        scope: event_scope, ..
                    },
                ) => scope == event_scope,
            }
    }

    pub fn is_deferred(&self) -> bool {
        matches!(self.timing, FluidUseTiming::Deferred { .. })
    }

    /// whether `event` can have executed before this use: it appears earlier
    /// in the source, or shares an enclosing loop with this use. a deferred use
    /// can execute after every other use, and a deferred event as soon as its
    /// nested scope is created
    pub fn may_follow(&self, event: &FluidUse) -> bool {
        if self.is_deferred() {
            return true;
        }
        let event_start = match event.timing {
            FluidUseTiming::Flow => event.range.start(),
            FluidUseTiming::Deferred { creation, .. } => creation,
        };
        event_start <= self.range.start()
            || self
                .loops
                .iter()
                .any(|loop_range| event.loops.contains(loop_range))
    }
}

/// when a use of a fluid candidate binding can execute
#[derive(Clone, Copy, Debug, PartialEq, Eq, salsa::SalsaValue, get_size2::GetSize)]
pub enum FluidUseTiming {
    /// in the flow of the binding's own scope, at the use's position
    Flow,
    /// in a scope nested in the binding's scope (a function, a lambda, a
    /// comprehension or a class body): at any time after the outermost such
    /// scope is created, any number of times. `creation` is where that scope's
    /// code can start running, and `scope` is the scope the use is in
    Deferred {
        creation: TextSize,
        scope: FileScopeId,
    },
}

/// the inference a use of a fluid candidate binding is read back from
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, salsa::SalsaValue, get_size2::GetSize)]
pub enum FluidUseRegion<'db> {
    /// the standalone inference of the use's statement
    Statement(Statement<'db>),
    /// the inference of the lambda or comprehension scope the use is in, whose
    /// statement belongs to an enclosing scope
    Scope(FileScopeId),
}
