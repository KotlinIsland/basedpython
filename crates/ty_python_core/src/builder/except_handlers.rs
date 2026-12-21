use std::debug_assert_matches;

use crate::predicate::CheckpointCause;
use crate::reachability_constraints::ScopedReachabilityConstraintId;
use crate::use_def::{ExceptionCheckpointKey, ExceptionCheckpoints, UseDefMapBuilder};

use super::SemanticIndexBuilder;

/// Where control goes after a `finally` suite completes normally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Jump {
    Raise,
    Return,
    Break,
    Continue,
}

/// basedpython: the checkpoints an exception may leave a suite from, kept apart by what can
/// raise there.
///
/// Only a `with` context keeps causes apart, since whether its manager swallows an exception can
/// depend on which exception it is. Every other context records everything as
/// [`CheckpointCause::Anything`], so it holds at most one group.
#[derive(Debug, Default)]
struct CausedCheckpoints<'db> {
    groups: Vec<CheckpointGroup<'db>>,
}

#[derive(Debug)]
struct CheckpointGroup<'db> {
    cause: CheckpointCause<'db>,
    checkpoints: ExceptionCheckpoints,
    /// the key of the flow state last recorded in this group, so that a state is recorded once
    /// for each cause
    last_key: ExceptionCheckpointKey,
}

impl<'db> CausedCheckpoints<'db> {
    fn push(
        &mut self,
        use_def_map: &UseDefMapBuilder<'_>,
        cause: CheckpointCause<'db>,
        key: ExceptionCheckpointKey,
    ) {
        // a state already recorded as raising anything is entered under the predicate that
        // assumes the least, which a narrower cause at the same state adds nothing to
        if self.groups.iter().any(|group| {
            group.last_key == key
                && (group.cause == cause || group.cause == CheckpointCause::Anything)
        }) {
            return;
        }
        if let Some(group) = self.groups.iter_mut().find(|group| group.cause == cause) {
            group.checkpoints.push(use_def_map);
            group.last_key = key;
            return;
        }
        let mut checkpoints = ExceptionCheckpoints::default();
        checkpoints.push(use_def_map);
        self.groups.push(CheckpointGroup {
            cause,
            checkpoints,
            last_key: key,
        });
    }

    /// The checkpoints of a context that records no cause but [`CheckpointCause::Anything`].
    fn into_checkpoints(self) -> ExceptionCheckpoints {
        debug_assert!(self.groups.len() <= 1);
        self.groups
            .into_iter()
            .next()
            .map(|group| group.checkpoints)
            .unwrap_or_default()
    }

    /// The checkpoints of a `with` context, each kind of raise on its own.
    fn into_groups(self) -> Vec<(CheckpointCause<'db>, ExceptionCheckpoints)> {
        self.groups
            .into_iter()
            .map(|group| (group.cause, group.checkpoints))
            .collect()
    }
}

/// Maintains a separate [`ExceptionContextStack`] for each scope.
#[derive(Debug, Default)]
pub(super) struct ExceptionContextStackManager<'db> {
    stacks: Vec<ExceptionContextStack<'db>>,
    /// Number of `try` and `with` contexts still collecting exception checkpoints.
    active_handler_count: usize,
}

impl<'db> ExceptionContextStackManager<'db> {
    /// Push a new [`ExceptionContextStack`] onto the stack of stacks.
    ///
    /// Each [`ExceptionContextStack`] is only valid for a single scope.
    pub(super) fn enter_nested_scope(&mut self) {
        self.stacks.push(ExceptionContextStack::default());
    }

    /// Pop an [`ExceptionContextStack`] off the stack of stacks.
    ///
    /// Each [`ExceptionContextStack`] is only valid for a single scope.
    pub(super) fn exit_scope(&mut self) {
        let popped_context = self.stacks.pop();
        debug_assert!(
            popped_context.is_some(),
            "exit_scope() should never be called on an empty stack \
(this indicates an unbalanced `enter_nested_scope()`/`exit_scope()` pair of calls)"
        );
    }

    /// Starts collecting exceptions for the handlers of a `try` suite.
    pub(super) fn push_handlers(&mut self, catch_all: bool) {
        self.push_context(ExceptionContextKind::Except { catch_all });
    }

    /// Removes the handlers before visiting any of the `except` suites.
    pub(super) fn end_try_suite(&mut self) -> ExceptionCheckpoints {
        let context = self.pop_context();
        debug_assert_matches!(context.kind, ExceptionContextKind::Except { .. });
        context.checkpoints.into_checkpoints()
    }

    /// Registers a context manager after it enters but before its target is assigned.
    pub(super) fn push_context_manager_context(&mut self) {
        self.push_context(ExceptionContextKind::With);
    }

    /// Removes the innermost context manager and returns the exceptions it could suppress.
    ///
    /// Removing the context before its exit method runs prevents it from suppressing exceptions
    /// raised by its own exit method.
    ///
    /// basedpython: the checkpoints come apart by what can raise at them, since the manager may
    /// swallow one exception and not another.
    pub(super) fn finish_context_manager_context(
        &mut self,
    ) -> Vec<(CheckpointCause<'db>, ExceptionCheckpoints)> {
        let context = self.pop_context();
        debug_assert_matches!(context.kind, ExceptionContextKind::With);
        context.checkpoints.into_groups()
    }

    /// Collects exits from the entire `try` statement, including its `except` and `else` suites.
    pub(super) fn push_finally(&mut self) {
        self.push_context(ExceptionContextKind::Finally);
    }

    /// Takes the non-fallthrough paths that must run cleanup before resuming their jumps.
    pub(super) fn pop_finally(
        &mut self,
    ) -> impl Iterator<Item = (Jump, ExceptionCheckpoints)> + use<> {
        let context = self.pop_context();
        debug_assert_matches!(context.kind, ExceptionContextKind::Finally);
        context
            .jumps
            .into_iter()
            .chain([(Jump::Raise, context.checkpoints.into_checkpoints())])
    }

    /// Returns the number of active exception contexts in this scope.
    pub(super) fn depth(&self) -> usize {
        self.stacks.last().map_or(0, Vec::len)
    }

    /// Records a jump at the innermost `finally` between here and its destination, if any.
    pub(super) fn defer_jump(
        &mut self,
        jump: Jump,
        destination_depth: usize,
        use_def: &UseDefMapBuilder<'_>,
    ) -> bool {
        let Some(context) = self.current_exception_context_stack()[destination_depth..]
            .iter_mut()
            .rev()
            .find(|context| matches!(context.kind, ExceptionContextKind::Finally))
        else {
            return false;
        };
        if let Some((_, entries)) = context.jumps.iter_mut().find(|(kind, _)| *kind == jump) {
            entries.push(use_def);
        } else {
            let mut entries = ExceptionCheckpoints::default();
            entries.push(use_def);
            context.jumps.push((jump, entries));
        }
        true
    }

    fn push_context(&mut self, kind: ExceptionContextKind) {
        self.active_handler_count += 1;
        self.current_exception_context_stack()
            .push(ExceptionContext {
                kind,
                last_checkpoint_key: None,
                checkpoints: CausedCheckpoints::default(),
                jumps: Vec::new(),
            });
    }

    fn pop_context(&mut self) -> ExceptionContext<'db> {
        self.active_handler_count -= 1;
        self.current_exception_context_stack()
            .pop()
            .expect("Cannot pop an exception context off an empty stack")
    }

    /// Records a checkpoint for every active `try` or `with` context that could handle an
    /// exception raised at the current point in control flow.
    ///
    /// Crosses eager scopes, but stops at lazy scopes, unreachable flow, bare handlers, and pending cleanup.
    ///
    /// basedpython: `cause` says what can raise here, which only a `with` context keeps.
    pub(super) fn record_exception_checkpoint(
        &mut self,
        builder: &SemanticIndexBuilder,
        cause: CheckpointCause<'db>,
    ) {
        debug_assert_eq!(self.stacks.len(), builder.scope_stack.len());

        for (stack, scope) in self.stacks.iter_mut().zip(&builder.scope_stack).rev() {
            let use_def_map = &builder.use_def_maps[scope.file_scope_id];

            // Each scope has an independent flow state, so an enclosing scope can still be
            // reachable while we analyze an unreachable nested scope.
            if use_def_map.reachability == ScopedReachabilityConstraintId::ALWAYS_FALSE {
                break;
            }

            let key = use_def_map.exception_checkpoint_key();
            for context in stack.iter_mut().rev() {
                let cause = match context.kind {
                    ExceptionContextKind::With => cause,
                    ExceptionContextKind::Except { .. } | ExceptionContextKind::Finally => {
                        CheckpointCause::Anything
                    }
                };
                context.checkpoints.push(use_def_map, cause, key);
                context.last_checkpoint_key = Some(key);

                // A bare handler consumes the exception. A finally suite suspends it:
                // outer contexts see only the state *after* cleanup, if it completes.
                if matches!(
                    context.kind,
                    ExceptionContextKind::Except { catch_all: true }
                        | ExceptionContextKind::Finally
                ) {
                    return;
                }
            }

            if !builder.exception_checkpoint_crosses_scope_boundary(scope.file_scope_id) {
                break;
            }
        }
    }

    /// Returns whether an active `try` or `with` context can receive an exception from this scope.
    pub(super) fn has_active_exception_handler(&self, builder: &SemanticIndexBuilder) -> bool {
        if self.active_handler_count == 0 {
            return false;
        }

        debug_assert_eq!(self.stacks.len(), builder.scope_stack.len());

        for (stack, scope) in self.stacks.iter().zip(&builder.scope_stack).rev() {
            if !stack.is_empty() {
                return true;
            }

            if !builder.exception_checkpoint_crosses_scope_boundary(scope.file_scope_id) {
                return false;
            }
        }

        false
    }

    /// basedpython: whether a context manager in this scope is still collecting checkpoints.
    pub(super) fn in_context_manager(&self) -> bool {
        self.stacks.last().is_some_and(|stack| {
            stack
                .iter()
                .any(|context| matches!(context.kind, ExceptionContextKind::With))
        })
    }

    /// Returns whether an enclosing context manager has already seen an exception checkpoint.
    pub(super) fn has_context_manager_exception_checkpoint(&self) -> bool {
        self.stacks.last().is_some_and(|stack| {
            stack.iter().any(|context| {
                matches!(context.kind, ExceptionContextKind::With)
                    && context.last_checkpoint_key.is_some()
            })
        })
    }

    /// Retrieve the [`ExceptionContextStack`] that is relevant for the current scope.
    fn current_exception_context_stack(&mut self) -> &mut ExceptionContextStack<'db> {
        self.stacks
            .last_mut()
            .expect("There should always be at least one `ExceptionContextStack` on the stack")
    }
}

/// The contexts of nested `try` and `with` statements for a single scope.
type ExceptionContextStack<'db> = Vec<ExceptionContext<'db>>;

#[derive(Debug)]
enum ExceptionContextKind {
    Except { catch_all: bool },
    With,
    Finally,
}

/// Entry states for a group of handlers, a context manager, or a cleanup suite.
#[derive(Debug)]
struct ExceptionContext<'db> {
    kind: ExceptionContextKind,
    last_checkpoint_key: Option<ExceptionCheckpointKey>,
    checkpoints: CausedCheckpoints<'db>,
    /// Only `finally` intercepts non-exceptional jumps.
    jumps: Vec<(Jump, ExceptionCheckpoints)>,
}
