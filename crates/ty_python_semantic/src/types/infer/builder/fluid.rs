//! fluid specializations
//!
//! a binding like `a = [1]` or `a = A(1)` creates a generic instance whose
//! specialization was inferred rather than declared. as long as the type
//! checker can see every observer of the value, later uses of the binding may
//! refine the inferred specialization instead of being checked against it:
//!
//! ```py
//! a = [1]          # list[int]
//! a[0]             # int — reads don't change anything
//! a.append("x")    # no error — the specialization widens
//! a[0]             # int | str
//! b = a            # the value escapes: lock — a and b are list[int | str]
//! ```
//!
//! the moment the value escapes to a context the checker can't analyze
//! (passed to a function whose parameter constrains the class typevars,
//! aliased to another name, stored in a container, ...), the specialization
//! is "locked": the escape's declared type context is adopted if there is
//! one, and later incompatible uses are errors again
//!
//! TODO(perf): element types are promoted (`a = [1]` is `list[int]`, not
//! `list[Literal[1]]`). retaining literals is the intended behavior, but
//! literal-parametrized generics blow up the cross-module constraint solver
//! (~40x, ecosystem timeouts), so precision is traded for performance until
//! the solver cost is addressed
//!
//! this is flow-sensitive: each use of the binding solves the specialization
//! from the creation-time constraints plus the constraining events that can
//! have executed before the use. the binding's public type (seen by nested
//! scopes and post-lock uses) is the solution at the lock (or at the end of
//! the scope), so the narrowing is only ever a refinement of the public type
//!
//! the index-side tracking of candidate bindings and their classified uses
//! lives in `ty_python_core::fluid`

use itertools::Itertools;
use ruff_db::diagnostic::Annotation;
use ruff_db::parsed::parsed_module;
use ruff_python_ast as ast;
use ruff_python_ast::helpers::TypeModifier;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};

use ty_python_core::ast_ids::ExpressionNodeKey;
use ty_python_core::definition::{Definition, DefinitionNodeKey};
use ty_python_core::fluid::{FluidUseRegion, FluidUseRole};
use ty_python_core::scope::ScopeKind;
use ty_python_core::semantic_index;

use super::TypeInferenceBuilder;
use crate::types::ProgramEnvironment;
use crate::types::any_over_type;
use crate::types::binding_type;
use crate::types::constraints::{CandidateTypeVarSolution, ConstraintSetBuilder};
use crate::types::diagnostic::INVALID_ARGUMENT_TYPE;
use crate::types::generics::{GenericContext, SpecializationBuilder, SpecializationError};
use crate::types::infer::{
    InferenceFlags, InferenceRegion, ScopeInference, StatementInference, TypeContextKind,
    infer_expression_types_in, infer_scope_types, infer_statement_types,
};
use crate::types::member::inherited_class_body_declaration;
use crate::types::{
    BoundTypeVarIdentity, BoundTypeVarInstance, ClassLiteral, KnownFunction, RestrictedType,
    Specialization, Type, TypeContext, TypeVarVariance,
};
use crate::{Db, FxIndexSet};

/// a requirement a use of a fluid candidate places on its specialization
#[derive(Clone, Copy, Debug)]
struct FluidConstraint<'db> {
    /// the candidate's class specialized as the use requires
    ty: Type<'db>,
    /// whether `ty` bounds the specialization from above, as the type a read is expected to give
    /// does, rather than from below, as a value a use puts in does
    upper: bool,
}

impl<'db> FluidConstraint<'db> {
    fn lower(ty: Type<'db>) -> Self {
        Self { ty, upper: false }
    }
}

/// solves a fluid candidate's specialization from the constraints its uses place on it
///
/// what the uses put in bounds each type parameter from below, and a parameter something is put
/// into is solved from that alone. the type a read is expected to give bounds the parameter it
/// gives from above, whatever the class's variance in it, and solves a parameter nothing is put
/// into: to the intersection of the bounds, so reads that expect a `str` and an `int` of the same
/// element leave it `Never`
///
/// what a use puts in bounds a parameter from below whatever its variance, so the values two uses
/// put in union. matching a use's specialization against the identity one as a subtype reads the
/// argument of a contravariant parameter as an upper bound instead, which would intersect `A[int]`
/// and `A[str]`, so a class with a contravariant parameter also reads every use with the opposite
/// polarity, and takes its contravariant parameters' lower bounds from that reading
struct FluidSolver<'db, 'c> {
    db: &'db dyn Db,
    env: &'c ProgramEnvironment<'db>,
    constraints: &'c ConstraintSetBuilder<'db>,
    generic_context: GenericContext<'db>,
    identity_instance: Type<'db>,
    lower: SpecializationBuilder<'db, 'c>,
    /// the opposite-polarity reading of what the uses put in, for a class with a contravariant
    /// parameter
    contravariant: Option<SpecializationBuilder<'db, 'c>>,
    upper: SpecializationBuilder<'db, 'c>,
    /// the type parameters some read bounds from above
    bounded: FxHashSet<BoundTypeVarInstance<'db>>,
}

impl<'db, 'c> FluidSolver<'db, 'c> {
    fn new(
        db: &'db dyn Db,
        env: &'c ProgramEnvironment<'db>,
        constraints: &'c ConstraintSetBuilder<'db>,
        generic_context: GenericContext<'db>,
        identity_instance: Type<'db>,
    ) -> Self {
        Self {
            db,
            env,
            constraints,
            generic_context,
            identity_instance,
            lower: SpecializationBuilder::new(db, env, constraints, generic_context),
            contravariant: generic_context
                .variables(db)
                .any(|typevar| is_contravariant_parameter(db, typevar))
                .then(|| SpecializationBuilder::new(db, env, constraints, generic_context)),
            upper: SpecializationBuilder::new(db, env, constraints, generic_context),
            bounded: FxHashSet::default(),
        }
    }

    /// a solver that has folded none of the constraints this one has
    fn fresh(&self) -> Self {
        Self::new(
            self.db,
            self.env,
            self.constraints,
            self.generic_context,
            self.identity_instance,
        )
    }

    fn infer(&mut self, constraint: FluidConstraint<'db>) -> Result<(), SpecializationError<'db>> {
        if !constraint.upper {
            self.lower.infer(self.identity_instance, constraint.ty)?;
            if let Some(contravariant) = &mut self.contravariant {
                contravariant.infer_with_polarity(
                    self.identity_instance,
                    constraint.ty,
                    TypeVarVariance::Contravariant,
                )?;
            }
            return Ok(());
        }
        let (db, env) = (self.db, self.env);
        // a read bounds a parameter with `Unknown` where its result doesn't name the parameter.
        // a bound of another class, as a descriptor's `__get__` can give for the attribute it is
        // bound to, says nothing of this one's parameters
        let (Some((class, parameters)), Some((bound_class, bounds))) = (
            self.identity_instance.class_specialization(db, env),
            constraint
                .ty
                .erase_restriction(db)
                .class_specialization(db, env),
        ) else {
            return Ok(());
        };
        if class != bound_class {
            return Ok(());
        }
        for (parameter, bound) in parameters.types(db).iter().zip(bounds.types(db)) {
            if bound.is_unknown() {
                continue;
            }
            let Some(typevar) = parameter.as_typevar() else {
                continue;
            };
            // a bound no earlier one leaves an element of, as an `int` is of what another read
            // expects to be a `str`, is the read's mistake, and the read is reported against the
            // bounds it is checked with rather than leaving the parameter `Never`
            if self.bounded.contains(&typevar)
                && let Some(earlier) = self.upper.build_merged_with(|_, _| None).get(db, typevar)
                && !bound.is_never()
                && earlier.is_disjoint_from(db, env, *bound)
            {
                continue;
            }
            self.bounded.insert(typevar);
            self.upper
                .infer_with_polarity(*parameter, *bound, TypeVarVariance::Contravariant)?;
        }
        Ok(())
    }

    /// the specialization `choose` makes of what each parameter is solved to: its lower bounds,
    /// or where it has none, its upper bounds, if a read gives it any
    fn build_merged_with(
        &mut self,
        mut choose: impl FnMut(BoundTypeVarInstance<'db>, Option<Type<'db>>) -> Option<Type<'db>>,
    ) -> Specialization<'db> {
        let db = self.db;
        let upper = (!self.bounded.is_empty()).then(|| self.upper.build_merged_with(|_, _| None));
        let contravariant = self.contravariant.as_mut().map(|contravariant| {
            contravariant.build_merged_with(|_, bounds| {
                bounds.and_then(CandidateTypeVarSolution::inference_lower)
            })
        });
        let bounded = &self.bounded;
        self.lower.build_merged_with(|typevar, bounds| {
            let put_in = match contravariant {
                Some(contravariant) if is_contravariant_parameter(db, typevar) => {
                    contravariant.get(db, typevar)
                }
                _ => bounds.and_then(CandidateTypeVarSolution::inference_lower),
            };
            let solved = put_in.or_else(|| {
                upper
                    .filter(|_| bounded.contains(&typevar))
                    .and_then(|upper| upper.get(db, typevar))
            });
            choose(typevar, solved)
        })
    }
}

/// the constraining and locking events of a fluid candidate binding that can
/// have executed before a given program point
struct FluidConstraints<'db> {
    /// constraints learned from widening uses and typed reads, in flow order
    constraints: Vec<FluidConstraint<'db>>,
    /// whether the specialization is locked at this point
    locked: bool,
    /// whether the lock promotes literal types: an escape promotes (the unknown
    /// observer sees the promoted type), while an adopting lock uses the observer's
    /// exact view, which is already part of `constraints`
    promote_on_lock: bool,
}

impl FluidConstraints<'_> {
    /// whether the specialization at this point is exactly the creation-time
    /// specialization, with literals retained
    fn is_creation(&self) -> bool {
        self.constraints.is_empty() && !self.locked
    }
}

/// the resolved event timeline of a fluid candidate binding, in flow order,
/// with cumulative solutions
///
/// resolving an event (reading its statement's inference, filtering and
/// promoting its constraints) and solving the fold are the expensive parts of
/// a fluid specialization. both are pure functions of the events, not of the
/// use observing them, so they are computed once — during the inference of the
/// candidate's assigned value — and stored here. a use then only re-applies
/// the per-use visibility rules to the recorded events: when the events it
/// includes form a prefix of the timeline (any use in straight-line code), its
/// type is a stored cumulative solution and no solving happens at all
#[derive(Debug, PartialEq, Eq, salsa::SalsaValue, get_size2::GetSize)]
pub(crate) struct FluidTimeline<'db> {
    /// the creation-time type as a constraint, if it binds the class typevars
    creation_constraint: Option<Type<'db>>,
    /// the resolved events, in flow order, ending at the first locking event
    events: Box<[FluidEvent<'db>]>,
}

#[derive(Debug, Clone, PartialEq, Eq, salsa::SalsaValue, get_size2::GetSize)]
struct FluidEvent<'db> {
    /// the use expression this event is anchored at: the use whose processing
    /// produced the event (for statement constraints, the first
    /// constraint-bearing use of the statement)
    anchor: ExpressionNodeKey,
    kind: FluidEventKind,
    /// the resolved constraint instance this event folds (`None` for an escape)
    constraint: Option<Type<'db>>,
    /// solution of the creation-time constraint plus the constraints of every
    /// event up to and including this one, literals retained. `None` once the
    /// fold failed
    solution: Option<Type<'db>>,
    /// the same solution with literal types promoted
    solution_promoted: Option<Type<'db>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, salsa::SalsaValue, get_size2::GetSize)]
enum FluidEventKind {
    /// a widening constraint
    Constrain,
    /// the type a read is expected to give, bounding the specialization from above
    Bound,
    /// a type-contextual use whose context adopts and locks the specialization
    AdoptLock,
    /// an escape to an unknown observer, locking the specialization
    EscapeLock,
}

impl<'db> FluidTimeline<'db> {
    /// whether an event before the first lock that folds a constraint is anchored at a use
    /// `is_from` accepts: a put, a typed read or an adopted declaration, rather than an escape
    pub(crate) fn has_constraint_from(
        &self,
        mut is_from: impl FnMut(ExpressionNodeKey) -> bool,
    ) -> bool {
        self.events
            .iter()
            .any(|event| event.constraint.is_some() && is_from(event.anchor))
    }

    fn solution(&self, index: usize, promote: bool) -> Option<Type<'db>> {
        let event = &self.events[index];
        if promote {
            event.solution_promoted
        } else {
            event.solution
        }
    }

    /// the lock state at the end of the timeline: `(locked, promote_on_lock)`
    fn lock_state(&self) -> (bool, bool) {
        match self.events.last().map(|event| event.kind) {
            Some(FluidEventKind::EscapeLock) => (true, true),
            Some(FluidEventKind::AdoptLock) => (true, false),
            Some(FluidEventKind::Constrain | FluidEventKind::Bound) | None => (false, false),
        }
    }

    /// normalize the timeline's types during cycle recovery. only types that are
    /// actually diverging are normalized — normalization is lossy (e.g. it drops
    /// materializations) — and a type says so either by carrying a divergent part or by
    /// nesting deeper than anything written by hand
    pub(crate) fn cycle_normalized(
        mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        previous: Option<&FluidTimeline<'db>>,
        cycle: &salsa::Cycle,
    ) -> Self {
        // an event list that shrank did not learn anything: a dependency answered with
        // its cycle-initial this time round, so the events it would have produced are
        // simply absent. replacing the longer list with it discards what the previous
        // iteration had settled, and the two then alternate forever — keeping the longer
        // one is what makes the timeline monotonic, for the same reason the
        // collection-use constraints are retained rather than replaced — including the
        // iteration gate, because an event resolved in the first couple of iterations
        // still says `Divergent` and pinning that would lose the answer for good
        if cycle.iteration() > crate::TAINTED_CYCLES
            && let Some(previous) = previous
            && previous.events.len() > self.events.len()
        {
            self.events.clone_from(&previous.events);
        }

        let matching_events = previous
            .filter(|previous| previous.events.len() == self.events.len())
            .map(|previous| &previous.events);

        let normalize = |ty: &mut Type<'db>, previous_ty: Option<Type<'db>>| {
            // a marker is one way a type says it is diverging; nesting a level deeper
            // every iteration is another, and one a type built entirely out of `Unknown`
            // never acquires a marker for. skipping either stores the value raw, which
            // un-widens whatever the last iteration had settled
            if !any_over_type(db, env, *ty, false, |inner| inner.is_divergent())
                && !ty.is_deeply_nested(db, env)
            {
                return;
            }
            *ty = match previous_ty {
                Some(previous_ty) => ty.cycle_normalized(db, env, previous_ty, cycle),
                None => ty.recursive_type_normalized(db, env, cycle),
            };
        };

        if let Some(creation_constraint) = &mut self.creation_constraint {
            normalize(
                creation_constraint,
                previous.and_then(|previous| previous.creation_constraint),
            );
        }
        for (index, event) in self.events.iter_mut().enumerate() {
            let previous_event = matching_events.map(|events| &events[index]);
            if let Some(constraint) = &mut event.constraint {
                normalize(
                    constraint,
                    previous_event.and_then(|event| event.constraint),
                );
            }
            if let Some(solution) = &mut event.solution {
                normalize(solution, previous_event.and_then(|event| event.solution));
            }
            if let Some(solution_promoted) = &mut event.solution_promoted {
                normalize(
                    solution_promoted,
                    previous_event.and_then(|event| event.solution_promoted),
                );
            }
        }

        self
    }
}

/// the view a particular use has of a fluid candidate's timeline
struct FluidView<'db> {
    gathered: FluidConstraints<'db>,
    /// when the events included in this view are exactly the timeline prefix
    /// `[0..=i]`, the index `i`: the stored cumulative solution applies and no
    /// re-solving is needed
    snapshot: Option<usize>,
}

/// the inference a use of a fluid candidate is read back from, see [`FluidUseRegion`]
enum FluidRegionInference<'db> {
    Statement(StatementInference<'db>),
    Scope(&'db ScopeInference<'db>),
}

impl<'db> FluidRegionInference<'db> {
    fn expression_type(&self, expression: ExpressionNodeKey) -> Type<'db> {
        match self {
            Self::Statement(inference) => inference.expression_type(expression),
            Self::Scope(inference) => inference.expression_type(expression),
        }
    }

    fn collection_use_constraints(
        &self,
        candidate_def: Definition<'db>,
    ) -> Option<&FxIndexSet<Type<'db>>> {
        match self {
            Self::Statement(inference) => inference.collection_use_constraints(candidate_def),
            Self::Scope(inference) => inference.collection_use_constraints(candidate_def),
        }
    }

    fn fluid_adoption(&self, use_expression: ExpressionNodeKey) -> Option<Type<'db>> {
        match self {
            Self::Statement(inference) => inference.fluid_adoption(use_expression),
            Self::Scope(inference) => inference.fluid_adoption(use_expression),
        }
    }
}

/// incrementally folds resolved constraint instances into one specialization,
/// snapshotting the cumulative solution after each event
struct FluidFold<'db, 'c> {
    candidate_def: Definition<'db>,
    builder: FluidSolver<'db, 'c>,
    /// the constraints folded into `builder`, so that a constraint the creation rules out can be
    /// taken back out of it
    folded: Vec<FluidConstraint<'db>>,
    /// the file being inferred, so a solved element type can honour `strict-float`
    file: ruff_db::files::File,
    /// whether an earlier constraint failed to fold: every solution from that
    /// point on is `None`, as it would be for a from-scratch solve
    poisoned: bool,
    events: Vec<FluidEvent<'db>>,
}

impl<'db> FluidFold<'db, '_> {
    fn record(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        anchor: ExpressionNodeKey,
        kind: FluidEventKind,
        constraint: Option<Type<'db>>,
    ) {
        let mut constraint = constraint;
        if let Some(ty) = constraint
            && !self.poisoned
        {
            let folded = FluidConstraint {
                ty,
                upper: kind == FluidEventKind::Bound,
            };
            self.poisoned = self.builder.infer(folded).is_err();
            if !self.poisoned
                && let Some(solution) = self.build(db, env, false)
                && !fluid_creation_admits(db, self.candidate_def, solution)
            {
                // a constraint whose view the value could not have been created as is taken back
                // out. a widening use in the binding's flow never records one, but an adoption and
                // a use that observes the public type record theirs whatever the view, and the
                // latter is then reported against the public type this leaves
                self.builder = self.builder.fresh();
                for earlier in &self.folded {
                    self.poisoned |= self.builder.infer(*earlier).is_err();
                }
                constraint = None;
            } else {
                self.folded.push(folded);
            }
        }
        let (solution, solution_promoted) = if self.poisoned {
            (None, None)
        } else {
            let solution = self.build(db, env, false);
            // a promoted view the creation doesn't admit keeps its literals, see
            // [`TypeInferenceBuilder::solve_admitted_fluid_specialization`]
            let solution_promoted = self.build(db, env, true).map(|promoted| match solution {
                Some(solution) if !fluid_creation_admits(db, self.candidate_def, promoted) => {
                    solution
                }
                _ => promoted,
            });
            self.poisoned = solution.is_none() || solution_promoted.is_none();
            (solution, solution_promoted)
        };
        self.events.push(FluidEvent {
            anchor,
            kind,
            constraint,
            solution,
            solution_promoted,
        });
    }

    /// build the cumulative solution, `None` once the constraints have none
    fn build(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        promote: bool,
    ) -> Option<Type<'db>> {
        build_fluid_solution(db, env, self.file, &mut self.builder, promote)
    }
}

/// whether the call that creates the fluid candidate `definition` could have created it as `view`
///
/// a use may move the binding only to a view the value could have been created as, so the call
/// has to give a `view` where `view` is its type context, as `x: view = Handler(takes_int)` would.
/// the creation's arguments bound the type parameters from both sides: `Bag(1)`, with `t: T`,
/// only says `T` holds an `int`, so `Bag[int | str]` is a view of it, while `Handler(takes_int)`,
/// with `f: Callable[[T], None]`, says `T` is at most `int`, and `Handler[int | str]` would hand
/// `takes_int` a `str`. an argument is read under the view, so `Box([])` can be a `Box[int]`
///
/// each of the view's type arguments is read at its greatest materialization: a gradual one, as an
/// adopted `Handler[Any]` gives `Handler[int | Any]`, would otherwise admit a view whose
/// parameter is anything, which the call rules out. a `ParamSpec`'s parameter list is greater
/// the more calls it accepts, which is a lesser callable, so its greatest materialization is the
/// bottom one: `(...)` accepts every call. a collection display's elements bound its parameters
/// only from below, so it admits every view a use widens it to
///
/// a view that depends on itself through the call, as `h = Handler(make(h))` can, starts out
/// admitted, and the fixpoint takes back what the call then rules out
#[salsa::tracked(
    returns(copy),
    cycle_initial=|_, _, _, _, _| true,
    heap_size=ruff_memory_usage::heap_size
)]
fn fluid_creation_admits<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    view: Type<'db>,
) -> bool {
    let program_file = definition.program_file(db);
    let index = semantic_index(db, program_file);
    let module = parsed_module(db, index.python_file).load(db);
    let Some(assignment) = definition.kind(db).as_unannotated_assignment() else {
        return true;
    };
    let value = assignment.value(&module);
    if !value.is_call_expr() {
        return true;
    }
    let env = ProgramEnvironment::from_scope(definition.scope(db));
    let Some((class_literal, specialization)) =
        view.erase_restriction(db).class_specialization(db, &env)
    else {
        return true;
    };
    let Some(generic_context) = class_literal.generic_context(db) else {
        return true;
    };
    let strict_arguments: Vec<_> = generic_context
        .variables(db)
        .map(|typevar| {
            specialization.get(db, typevar).map(|argument| {
                if typevar.is_paramspec(db) {
                    argument.bottom_materialization(db, &env)
                } else {
                    argument.top_materialization(db, &env)
                }
            })
        })
        .collect();
    let strict = Type::instance(db, &env, class_literal.identity_specialization(db))
        .apply_specialization(db, generic_context.specialize_partial(db, strict_arguments));

    let tcx = TypeContext::new(Some(strict), TypeContextKind::annotated_assignment());
    let as_written = fluid_creation_as_written(db, definition);
    let FluidCreationReread {
        created, failed, ..
    } = reread_fluid_creation(db, &env, definition, value, Some((tcx, as_written)));
    // a call whose arguments don't check gives a type it recovered to, which says nothing of what
    // the call could have given: `Pair([], zs)` is a `Pair[int | str]` even though `zs` is a
    // `list[int]` that `items: list[T]` rejects there. a call that fails as it is written, as
    // `Box([], len(1))` does, fails under every view, and its failure says nothing of the view
    (!failed || as_written.fails)
        && created
            .erase_restriction(db)
            .is_assignable_to(db, &env, strict)
}

/// the call that creates a fluid candidate, read again as it is written
#[derive(Debug, Default, PartialEq, Eq, salsa::SalsaValue, get_size2::GetSize)]
pub(super) struct FluidCreationAsWritten<'db> {
    /// whether any call in it fails
    fails: bool,
    /// the type each fluid binding the call is given is read as, keyed by the use that reads it
    bindings: Box<[(ExpressionNodeKey, Type<'db>)]>,
}

impl<'db> FluidCreationAsWritten<'db> {
    fn binding(&self, use_expr: ExpressionNodeKey) -> Option<Type<'db>> {
        self.bindings
            .iter()
            .find_map(|(key, ty)| (*key == use_expr).then_some(*ty))
    }
}

/// the call that creates the fluid candidate `definition` read again as it is written, with no view
/// to read it under
#[salsa::tracked(
    returns(ref),
    cycle_initial=|_, _, _, _| FluidCreationAsWritten::default(),
    heap_size=ruff_memory_usage::heap_size
)]
fn fluid_creation_as_written<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
) -> FluidCreationAsWritten<'db> {
    let program_file = definition.program_file(db);
    let index = semantic_index(db, program_file);
    let module = parsed_module(db, index.python_file).load(db);
    let Some(assignment) = definition.kind(db).as_unannotated_assignment() else {
        return FluidCreationAsWritten::default();
    };
    let env = ProgramEnvironment::from_scope(definition.scope(db));
    let reread = reread_fluid_creation(db, &env, definition, assignment.value(&module), None);
    FluidCreationAsWritten {
        fails: reread.failed,
        bindings: reread.bindings.into_boxed_slice(),
    }
}

/// what reading the call that creates a fluid candidate again gives
struct FluidCreationReread<'db> {
    /// the type the call gives
    created: Type<'db>,
    /// whether any call in it fails
    failed: bool,
    /// read as it is written, the type each fluid binding the call is given is read as
    bindings: Vec<(ExpressionNodeKey, Type<'db>)>,
}

/// reads the call `value` that creates the fluid candidate `definition` again, under `view` with
/// the call as it is written, or as it is written with none
///
/// the call is read as an ordinary call, which creates no fluid candidate, so reading it builds no
/// timeline. under a view, a fluid binding the call is given is read as the call reads it as it is
/// written: only the values the call creates, as `[]` in `Box([])`, are read under the view
fn reread_fluid_creation<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    value: &ast::Expr,
    view: Option<(TypeContext<'db>, &'db FluidCreationAsWritten<'db>)>,
) -> FluidCreationReread<'db> {
    let program_file = definition.program_file(db);
    let index = semantic_index(db, program_file);
    let module = parsed_module(db, index.python_file).load(db);
    let tcx = view.map(|(tcx, _)| tcx).unwrap_or_default();
    let standalone = index.try_expression(value);
    let region = match standalone {
        Some(expression) => InferenceRegion::Expression(expression, tcx),
        None => InferenceRegion::Definition(definition),
    };
    let mut builder = TypeInferenceBuilder::new(db, env, region, index, &module);
    builder.context.suppress_diagnostics();
    builder.context.inference_flags |= InferenceFlags::REREADING_FLUID_CREATION;
    builder.fluid_creation_as_written = view.map(|(_, as_written)| as_written);
    let created = if standalone.is_some() {
        builder.infer_region();
        builder.expression_type(value)
    } else {
        builder.infer_expression(value, tcx)
    };
    let failed = builder.context.has_failed_call();
    let mut bindings = Vec::new();
    if view.is_none() {
        let mut reads = FluidBindingReads {
            index,
            reads: Vec::new(),
        };
        reads.visit_expr(value);
        bindings.extend(reads.reads.into_iter().filter_map(|read| {
            let ty = builder.try_expression_type(read)?;
            Some((ExpressionNodeKey::from(read), ty))
        }));
    }
    builder.context.defuse();
    FluidCreationReread {
        created,
        failed,
        bindings,
    }
}

/// collects the reads of fluid bindings in an expression
struct FluidBindingReads<'db, 'a, 'ast> {
    index: &'a ty_python_core::SemanticIndex<'db>,
    reads: Vec<&'ast ast::Expr>,
}

impl<'ast> Visitor<'ast> for FluidBindingReads<'_, '_, 'ast> {
    fn visit_expr(&mut self, expr: &'ast ast::Expr) {
        if self.index.fluid_use(expr).is_some() {
            self.reads.push(expr);
        }
        walk_expr(self, expr);
    }
}

fn is_contravariant_parameter<'db>(db: &'db dyn Db, typevar: BoundTypeVarInstance<'db>) -> bool {
    typevar.variance(db) == TypeVarVariance::Contravariant
}

/// the fluid candidate's type the constraints folded into `builder` solve to, or `None` when they
/// have no solution
///
/// with `promote`, literal types are promoted as collection-literal inference does: in invariant
/// position, and singleton types to `T | Unknown` (e.g. `[None]` is inferred as
/// `list[None | Unknown]`). `promote_in` rather than `promote`: the solution *is* a container's
/// element type, which is what a layout is chosen from, so a module that asked for strict
/// numerics has to get one here too
fn build_fluid_solution<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ruff_db::files::File,
    builder: &mut FluidSolver<'db, '_>,
    promote: bool,
) -> Option<Type<'db>> {
    let identity_instance = builder.identity_instance;
    let mut has_solution = true;
    let specialization = builder.build_merged_with(|typevar, solved| {
        let lower = solved?;
        // a parameter list has no union: evidence for a `ParamSpec` that does not agree on one
        // parameter list leaves the specialization without a solution
        if typevar.is_paramspec(db) && lower.as_paramspec_value(db).is_none() {
            has_solution = false;
            return None;
        }
        Some(if promote && typevar.widens_literal_solutions(db) {
            lower
                .promote_in(db, env, file)
                .promote_singletons_recursively(db, env)
        } else {
            lower
        })
    });
    has_solution.then(|| identity_instance.apply_specialization(db, specialization))
}

impl<'db> TypeInferenceBuilder<'db, '_> {
    /// the inference the constraints learned at a use of a fluid candidate are read from
    fn fluid_region_inference(&self, region: FluidUseRegion<'db>) -> FluidRegionInference<'db> {
        let db = self.db();
        match region {
            FluidUseRegion::Statement(statement) => {
                FluidRegionInference::Statement(infer_statement_types(db, statement))
            }
            FluidUseRegion::Scope(scope) => FluidRegionInference::Scope(infer_scope_types(
                db,
                scope.to_scope_id(db, self.program_file()),
                TypeContext::default(),
            )),
        }
    }

    /// if the current region is the inference of a fluid candidate's assigned value —
    /// either the standalone inference of a collection literal, or the definition
    /// inference of a constructor-call assignment — returns the candidate definition
    pub(super) fn fluid_candidate_definition(
        &self,
        expr: ast::ExprRef<'_>,
    ) -> Option<Definition<'db>> {
        let candidate_def = match self.region {
            InferenceRegion::Expression(current_expr, _) => {
                if current_expr.node_ref(self.db()).index()
                    != *ruff_python_ast::HasNodeIndex::node_index(&expr)
                {
                    return None;
                }

                let assignment = current_expr.assigned_to(self.db())?;
                let candidate_def =
                    DefinitionNodeKey::from_assignment(assignment.node(self.module()))
                        .exactly_one()
                        .ok()?;
                self.index.try_definition(self.db(), candidate_def)?
            }
            InferenceRegion::Definition(definition) => {
                let assignment = definition.kind(self.db()).as_unannotated_assignment()?;
                if ExpressionNodeKey::from(assignment.value(self.module()))
                    != ExpressionNodeKey::from(expr)
                {
                    return None;
                }
                definition
            }
            _ => return None,
        };

        self.is_fluid_candidate(candidate_def)
            .then_some(candidate_def)
    }

    /// whether this definition can have a fluid specialization: a single unannotated
    /// assignment whose place has no declared type (a declared place has a declared
    /// specialization, which is never fluid)
    ///
    /// a class attribute a base class declares is declared too: `items = []` under an inherited
    /// `items: list[int]` is a `list[int]`, read through that declaration
    fn is_fluid_candidate(&self, candidate_def: Definition<'db>) -> bool {
        let db = self.db();

        if !self.fluid_specializations_enabled() {
            return false;
        }

        if candidate_def.kind(db).as_unannotated_assignment().is_none() {
            return false;
        }

        let scope = candidate_def.scope(db);
        let file_scope = scope.file_scope_id(db);
        if self
            .index
            .use_def_map(db, file_scope)
            .declarations_at_binding(candidate_def)
            .any(|declaration| declaration.declaration.definition().is_some())
        {
            return false;
        }

        // only a class body inherits declarations, and asking anywhere else would allocate an
        // inheritance query for every local variable
        self.index.scope(file_scope).kind() != ScopeKind::Class
            || candidate_def
                .place(db)
                .as_symbol()
                .is_none_or(|symbol| inherited_class_body_declaration(db, scope, symbol).is_none())
    }

    /// basedpython: take the use-site modifier off a fluid candidate's type
    ///
    /// a constructor call is inferred `final A` (exact construction), and the whole
    /// fluid machinery below asks what class an instance is and how it is
    /// specialized — questions the wrapper answers with "none of the above". the
    /// modifier is split off on the way in and put back on the way out, because
    /// widening only changes the specialization: a value built by `A()` is still
    /// exactly an `A` once its element type has widened
    fn split_fluid_restriction(&self, ty: Type<'db>) -> (Option<TypeModifier>, Type<'db>) {
        match ty {
            Type::Restricted(restricted) => (
                Some(restricted.modifier(self.db())),
                restricted.value_type(self.db()),
            ),
            _ => (None, ty),
        }
    }

    /// basedpython: the class and specialization of a type a fluid path is holding
    ///
    /// Every question the fluid machinery asks — which class is this, how is it
    /// specialized — is about the value, and a use-site modifier says nothing
    /// about either. In a basedpython file a constructor call is inferred
    /// `final A`, and an annotation may be written `final A[int]`, so asking
    /// [`Type::class_specialization`] directly would answer "not a class
    /// instance" for exactly the values this module exists to widen. Ask through
    /// here instead.
    pub(super) fn fluid_class_specialization(
        &self,
        ty: Type<'db>,
    ) -> Option<(ClassLiteral<'db>, Specialization<'db>)> {
        ty.erase_restriction(self.db())
            .class_specialization(self.db(), self.program_environment())
    }

    /// basedpython: whether the constraints this use of `candidate_def` forms are ever read
    ///
    /// they are read back only from a use the semantic index classified as contributing
    /// them, so a use it classified as an escape or a read has none worth solving. an
    /// augmented subscript store (`a[k] += v`) is such an escape, and solving one would
    /// infer the target's slice a second time, as an argument and again inside the target
    pub(super) fn fluid_use_contributes_constraints(
        &self,
        candidate_def: Definition<'db>,
        use_expression: &ast::Expr,
    ) -> bool {
        self.index
            .fluid_use(use_expression)
            .is_some_and(|(use_def, use_)| {
                use_def == candidate_def && use_.role.contributes_constraints()
            })
    }

    /// put back the modifier [`Self::split_fluid_restriction`] took off, replacing
    /// any modifier `ty` still carries rather than stacking a second one on it
    fn restore_fluid_restriction(
        &self,
        modifier: Option<TypeModifier>,
        ty: Type<'db>,
    ) -> Type<'db> {
        let Some(modifier) = modifier else {
            return ty;
        };
        let db = self.db();
        RestrictedType::from_type_expression(
            db,
            self.program_environment(),
            modifier,
            ty.erase_restriction(db),
        )
    }

    /// infer a constructor call that may be the assigned value of a fluid candidate:
    /// the inferred specialization retains literal types, and constraints from later
    /// uses of the binding are combined with it. only direct constructor calls
    /// qualify — a call to a function that returns a generic instance hands the value
    /// to another observer before the binding even exists
    pub(super) fn infer_fluid_constructor_call(
        &mut self,
        call_expr: &ast::ExprCall,
        callable_type: Type<'db>,
        tcx: TypeContext<'db>,
    ) -> Type<'db> {
        let env = self.program_environment();
        // a creation read again is read as an ordinary call, see `reread_fluid_creation`
        let fluid_def = if tcx.expected_type().is_none()
            && callable_type.is_class_literal()
            && !self
                .inference_flags()
                .contains(InferenceFlags::REREADING_FLUID_CREATION)
        {
            self.fluid_candidate_definition(ast::ExprRef::Call(call_expr))
        } else {
            None
        };

        // TODO(perf): fluid constructor calls promote their element types (`A(1)` is `A[int]`,
        // not `A[Literal[1]]`), matching fluid collection literals. Retaining literals is the
        // intended behavior but is too expensive in the cross-module constraint solver; see the
        // fluid-specialization performance investigation.
        let ty = self.infer_call_expression_impl(call_expr, callable_type, tcx);

        // the class and its generic context are read off the instance itself: in a
        // basedpython file `ty` is `final A`, and the restriction is put back by
        // `fluid_eventual_type`, which is handed the creation type as it stands
        let instance = ty.erase_restriction(self.db());

        if let Some(fluid_def) = fluid_def
            && let Some((class_literal, _)) = self.fluid_class_specialization(instance)
            && let Some(generic_context) = class_literal.generic_context(self.db())
        {
            let identity_instance = Type::instance(
                self.db(),
                env,
                class_literal.identity_specialization(self.db()),
            );
            return self.fluid_eventual_type(fluid_def, identity_instance, generic_context, ty);
        }

        ty
    }

    /// record adoption locks for fluid arguments of a call whose return type mentions
    /// the typevars solved from them: the returned value carries the argument's
    /// specialization, so capturing it creates a new observer
    /// (`xi = f(a)` with `def f[T](t: list[T]) -> list[T]` locks `a` to the solved
    /// parameter type)
    pub(super) fn record_fluid_return_observers(
        &mut self,
        arguments: &ast::Arguments,
        bindings: &mut crate::types::Bindings<'db>,
    ) {
        let env = self.program_environment();
        if !self.fluid_specializations_enabled() {
            return;
        }

        let db = self.db();

        // basedpython: a collection still being filled ends up as one type whichever alternative
        // of another argument the call is given, so the call is solved for all of them at once
        if arguments.iter_source_order().any(|argument| {
            let (ast::ArgOrKeyword::Arg(value)
            | ast::ArgOrKeyword::Keyword(ast::Keyword { value, .. })) = argument;
            self.index.fluid_use(value).is_some()
        }) {
            bindings.undistribute();
        }
        let is_distributed = bindings.is_distributed();

        // the specialization each matching overload's return type is solved with, by binding and
        // overload index: the call's own, until a covariant fluid argument puts its eventual
        // specialization in for the type variables it solves
        let mut observed_specializations: FxHashMap<(usize, usize), Specialization<'db>> =
            FxHashMap::default();
        // the type variables a parameter a fluid argument is matched to mentions, by binding and
        // overload index. the call solves them from the argument's type where the call is, which
        // is its creation type, as `list[Never]` for an `xs = []`, and not the type it ends up
        let fluid_typevars = self.fluid_argument_typevars(arguments, bindings);
        // those of them a covariant fluid argument has since solved from its eventual type
        let mut settled_typevars: FxHashMap<(usize, usize), FxHashSet<BoundTypeVarIdentity<'db>>> =
            FxHashMap::default();

        for (argument_index, argument) in arguments.iter_source_order().enumerate() {
            let argument_value = match argument {
                ast::ArgOrKeyword::Arg(expr) => expr,
                ast::ArgOrKeyword::Keyword(keyword) => &keyword.value,
            };

            let Some((candidate_def, fluid_use)) = self.index.fluid_use(argument_value) else {
                continue;
            };

            // If the statement discards the call's result, the returned observer does
            // not survive the call.
            if fluid_use.discarded_call_result {
                continue;
            }

            for (binding_index, callable_binding) in bindings.iter_deciding_mut().enumerate() {
                let receiver_offset = usize::from(callable_binding.bound_type.is_some());

                for (overload_index, overload) in callable_binding.matching_overloads_mut() {
                    // Checker intrinsics observe without becoming observers.
                    if overload
                        .callable_type
                        .as_function_literal()
                        .and_then(|function| function.known(db))
                        .is_some_and(|known| {
                            matches!(known, KnownFunction::RevealType | KnownFunction::AssertType)
                        })
                    {
                        continue;
                    }

                    let Some(specialization) = overload.merged_specialization(db, env) else {
                        continue;
                    };
                    let Some(matched) = overload
                        .argument_matches()
                        .get(argument_index + receiver_offset)
                    else {
                        continue;
                    };

                    // a constructor's result is the instance it constructs, which `Box(xs)` stores
                    // `xs` in, though its `__init__` returns `None`. a value read through an
                    // attribute (`self.xs`, `obj.xs`, `C.xs`) is read as the attribute's public
                    // type, which a lock of it would decide, so `self.b = Box(self.xs)` doesn't
                    // lock `self.xs`: the box is created from the type the attribute ends up, and
                    // its creation check keeps it from widening past it
                    let return_ty = if argument_value.is_attribute_expr() {
                        overload.signature.return_ty
                    } else {
                        overload.unspecialized_return_type(db)
                    };
                    let parameter_indices = matched.parameters.clone();

                    for matched_parameter in parameter_indices {
                        let parameters = overload.signature.parameters();
                        let Some(parameter) = parameters.get(matched_parameter.index) else {
                            continue;
                        };
                        let parameter_ty = parameter.annotated_type();

                        // The returned value observes the argument's specialization only
                        // if a typevar solved from this parameter occurs in the return
                        // type.
                        let shared_variance = std::cell::Cell::new(TypeVarVariance::Bivariant);
                        let shares_typevar = any_over_type(db, env, parameter_ty, false, |ty| {
                            ty.as_typevar().is_some_and(|typevar| {
                                let shared = std::cell::Cell::new(false);
                                return_ty.visit_specialization(db, env, |return_part, variance| {
                                    if return_part.as_typevar().is_some_and(|return_typevar| {
                                        return_typevar.identity(db) == typevar.identity(db)
                                    }) {
                                        shared.set(true);
                                        shared_variance.set(shared_variance.get().join(variance));
                                    }
                                });
                                shared.get()
                            })
                        });

                        if !shares_typevar {
                            continue;
                        }
                        let shared_variance = shared_variance.get();

                        // A returned observer that uses the typevars only covariantly
                        // never consumes from the value: its perspective stays valid
                        // under any future widening, as long as it is solved against
                        // the binding's eventual specialization. The binding stays
                        // fluid. This only applies to structured parameters — a bare
                        // typevar captures the whole instance invariantly.
                        if shared_variance == TypeVarVariance::Covariant
                            && parameter_ty.as_typevar().is_none()
                        {
                            if is_distributed && self.is_settled(argument_value, candidate_def) {
                                continue;
                            }
                            if let Some(signature_context) = overload.signature.generic_context {
                                let eventual = binding_type(db, candidate_def);
                                let constraints = ConstraintSetBuilder::new();
                                let mut builder = SpecializationBuilder::new(
                                    db,
                                    env,
                                    &constraints,
                                    signature_context,
                                );
                                if builder.infer(parameter_ty, eventual).is_ok() {
                                    // basedpython: the eventual specialization solves only the
                                    // type variables this parameter mentions. the others keep
                                    // the solution the return type has so far, so with a fluid
                                    // `xs`, `p("a", xs)` with `p(lookup: L, rows: list[T] | None)
                                    // -> tuple[L, T]` keeps `L` as `Literal["a"]`, where it was
                                    // left unsolved. one another fluid argument's parameter
                                    // mentions has a solution only once that argument's eventual
                                    // type gave it one: `p(xs, xs)` passes `lookup` the list
                                    // the call sees as `list[Never]`, which `L` is not
                                    let key = (binding_index, overload_index);
                                    let solved_with = *observed_specializations
                                        .entry(key)
                                        .or_insert(specialization);
                                    let unsettled = fluid_typevars.get(&key);
                                    let settled = settled_typevars.entry(key).or_default();
                                    let eventual_specialization =
                                        builder.build_merged_with(|typevar, bounds| match bounds {
                                            Some(bounds) => {
                                                settled.insert(typevar.identity(db));
                                                bounds.inference_lower()
                                            }
                                            None if unsettled.is_some_and(|typevars| {
                                                typevars.contains(&typevar.identity(db))
                                            }) && !settled
                                                .contains(&typevar.identity(db)) =>
                                            {
                                                None
                                            }
                                            None => solved_with.get(db, typevar),
                                        });
                                    observed_specializations.insert(
                                        (binding_index, overload_index),
                                        eventual_specialization,
                                    );
                                    overload.return_ty =
                                        return_ty.apply_specialization(db, eventual_specialization);
                                }
                            }
                            continue;
                        }

                        let adopted = parameter_ty.apply_specialization(db, specialization);
                        // unlike a declared context, the observer's view is solved, so a type
                        // argument the call left gradual is one it could not solve, and the
                        // observer relies on nothing there. so is one a cycle through the call
                        // hasn't settled, as `b = Lazy(xs, lambda: b.get())` with
                        // `f: Callable[[], T]` leaves `T`
                        if any_over_type(db, env, adopted, false, |ty| ty.is_divergent()) {
                            continue;
                        }
                        let Some((class_literal, _)) =
                            self.fluid_class_specialization(self.expression_type(argument_value))
                        else {
                            continue;
                        };
                        let Some(generic_context) = class_literal.generic_context(db) else {
                            continue;
                        };
                        let identity_instance =
                            Type::instance(db, env, class_literal.identity_specialization(db));
                        if !self.fluid_constraint_binds_typevars(
                            identity_instance,
                            generic_context,
                            adopted,
                        ) {
                            continue;
                        }
                        self.record_fluid_lock(
                            candidate_def,
                            ExpressionNodeKey::from(argument_value),
                            argument_value.range(),
                            adopted,
                        );
                    }
                }
            }
        }
    }

    /// whether no later use widens `argument`, a use of the fluid candidate `candidate`. where a
    /// call is solved for each alternative of such an argument, those solutions stand
    fn is_settled(&self, argument: &ast::Expr, candidate: Definition<'db>) -> bool {
        binding_type(self.db(), candidate) == self.expression_type(argument)
    }

    /// the type variables each matching overload of `bindings` has a parameter mention that one of
    /// `arguments` that uses a fluid candidate is matched to, by binding and overload index
    fn fluid_argument_typevars(
        &self,
        arguments: &ast::Arguments,
        bindings: &crate::types::Bindings<'db>,
    ) -> FxHashMap<(usize, usize), FxHashSet<BoundTypeVarIdentity<'db>>> {
        let db = self.db();
        let env = self.program_environment();
        let mut typevars: FxHashMap<(usize, usize), FxHashSet<BoundTypeVarIdentity<'db>>> =
            FxHashMap::default();
        for (argument_index, argument) in arguments.iter_source_order().enumerate() {
            let argument_value = match argument {
                ast::ArgOrKeyword::Arg(expr) => expr,
                ast::ArgOrKeyword::Keyword(keyword) => &keyword.value,
            };
            let Some((candidate_def, _)) = self.index.fluid_use(argument_value) else {
                continue;
            };
            if bindings.is_distributed() && self.is_settled(argument_value, candidate_def) {
                continue;
            }
            for (binding_index, callable_binding) in bindings.iter_deciding().enumerate() {
                let receiver_offset = usize::from(callable_binding.bound_type.is_some());
                for (overload_index, overload) in callable_binding.matching_overloads() {
                    let Some(matched) = overload
                        .argument_matches()
                        .get(argument_index + receiver_offset)
                    else {
                        continue;
                    };
                    let parameters = overload.signature.parameters();
                    for matched_parameter in &matched.parameters {
                        let Some(parameter) = parameters.get(matched_parameter.index) else {
                            continue;
                        };
                        let mentioned = std::cell::RefCell::new(FxHashSet::default());
                        any_over_type(db, env, parameter.annotated_type(), false, |ty| {
                            if let Some(typevar) = ty.as_typevar() {
                                mentioned.borrow_mut().insert(typevar.identity(db));
                            }
                            false
                        });
                        typevars
                            .entry((binding_index, overload_index))
                            .or_default()
                            .extend(mentioned.into_inner());
                    }
                }
            }
        }
        typevars
    }

    /// records that `expression`, a use of the fluid candidate `candidate_def` whose type is `ty`,
    /// adopts the declared type context `annotation` it is assignable to
    ///
    /// an adoption that fixes the binding's type is a lock, which is checked against the locks
    /// the other uses of the binding in the statement put on it, see [`Self::record_fluid_lock`]
    pub(super) fn record_fluid_context_adoption(
        &mut self,
        candidate_def: Definition<'db>,
        expression: &ast::Expr,
        ty: Type<'db>,
        annotation: Type<'db>,
    ) {
        let key = ExpressionNodeKey::from(expression);
        if self.fluid_adoption_locks(ty, annotation) {
            self.record_fluid_lock(candidate_def, key, expression.range(), annotation);
        } else {
            self.insert_fluid_adoption(candidate_def, key, annotation, None);
        }
    }

    /// whether a use of a fluid candidate of type `ty` that adopts `adopted` fixes the binding's
    /// type: `adopted` is fully static and decides each of the class's type parameters
    fn fluid_adoption_locks(&self, ty: Type<'db>, adopted: Type<'db>) -> bool {
        let db = self.db();
        let env = self.program_environment();
        if adopted.has_unspecialized_type_var(db, env) {
            return false;
        }
        let Some((class_literal, _)) = self.fluid_class_specialization(ty) else {
            return false;
        };
        let Some(generic_context) = class_literal.generic_context(db) else {
            return false;
        };
        let identity_instance = Type::instance(db, env, class_literal.identity_specialization(db));
        self.fluid_context_binds_typevars(identity_instance, generic_context, adopted)
    }

    /// records that the use `use_key` of the fluid candidate `candidate_def` fixes the binding's
    /// type to `locked`, unless another use of it in the statement fixes it to a different type,
    /// which is reported
    ///
    /// a lock the report rejects adopts nothing, as a value its context rejects doesn't, so an
    /// enclosing call doesn't report it again
    fn record_fluid_lock(
        &mut self,
        candidate_def: Definition<'db>,
        use_key: ExpressionNodeKey,
        use_range: TextRange,
        locked: Type<'db>,
    ) {
        let Some(position) = self.index.fluid_use_position(use_key) else {
            self.insert_fluid_adoption(candidate_def, use_key, locked, None);
            return;
        };
        match self.report_fluid_statement_lock_conflict(
            candidate_def,
            use_key,
            use_range,
            position,
            locked,
        ) {
            Some(RejectedFluidLock::This) => return,
            Some(RejectedFluidLock::Other(other)) => {
                self.fluid_adoptions.remove(&other);
                if let Some(locks) = self.fluid_locks.get_mut(&candidate_def) {
                    locks.retain(|lock| lock.key != other);
                }
            }
            None => {}
        }
        let lock = FluidStatementLock {
            key: use_key,
            position,
            range: use_range,
            ty: locked,
        };
        self.insert_fluid_adoption(candidate_def, use_key, locked, Some(lock));
    }

    /// records an adoption of the fluid candidate `candidate_def`, keeping the candidate's locks,
    /// in [`Self::fluid_locks`], in step with it
    fn insert_fluid_adoption(
        &mut self,
        candidate_def: Definition<'db>,
        key: ExpressionNodeKey,
        adopted: Type<'db>,
        lock: Option<FluidStatementLock<'db>>,
    ) {
        self.fluid_adoptions.insert(key, adopted);
        let locks = self.fluid_locks.entry(candidate_def).or_default();
        locks.retain(|existing| existing.key != key);
        if let Some(lock) = lock {
            let at = locks.partition_point(|existing| existing.position <= lock.position);
            locks.insert(at, lock);
        }
    }

    /// merges the adoptions an inference of part of this region recorded, checking each lock
    /// against the locks this region's other uses of the binding in the same statement put on it
    ///
    /// the part is read on its own, so its uses saw none of those: an assignment's target can be
    /// inferred before its value, which python evaluates first
    pub(super) fn merge_fluid_adoptions(
        &mut self,
        adoptions: &FxHashMap<ExpressionNodeKey, Type<'db>>,
    ) {
        let mut merged: Vec<_> = adoptions
            .iter()
            .filter(|(key, adopted)| self.fluid_adoptions.get(*key) != Some(*adopted))
            .map(|(key, adopted)| (self.index.fluid_use_position(*key), *key, *adopted))
            .collect();
        merged.sort_unstable_by_key(|(position, _, _)| *position);
        for (_, key, adopted) in merged {
            let Some((candidate_def, fluid_use)) = self.index.fluid_use(key) else {
                self.fluid_adoptions.insert(key, adopted);
                continue;
            };
            let locks = self
                .expressions
                .get(key)
                .is_some_and(|&use_ty| self.fluid_adoption_locks(use_ty, adopted));
            if locks {
                self.record_fluid_lock(candidate_def, key, fluid_use.range, adopted);
            } else {
                self.insert_fluid_adoption(candidate_def, key, adopted, None);
            }
        }
    }

    /// the locks the other uses of `candidate_def` in the statement of `use_key` put on the
    /// binding in this inference, in the order the binding's timeline takes them
    ///
    /// a statement's uses are typed against the binding as it is before the statement, so two of
    /// them can each fix its type. the one the timeline takes first fixes it, and a later one is
    /// checked against that, as it would be in a statement of its own
    fn fluid_statement_locks(
        &self,
        candidate_def: Definition<'db>,
        use_key: ExpressionNodeKey,
    ) -> impl Iterator<Item = &FluidStatementLock<'db>> {
        let this_use = self
            .index
            .fluid_use(use_key)
            .map(|(_, fluid_use)| fluid_use);
        self.fluid_locks
            .get(&candidate_def)
            .into_iter()
            .flatten()
            .filter(move |lock| {
                lock.key != use_key
                    && this_use.is_some_and(|this_use| {
                        self.index
                            .fluid_use(lock.key)
                            .is_some_and(|(_, other)| this_use.shares_statement_with(other))
                    })
            })
    }

    /// the type a use of `candidate_def` the timeline takes before `use_key`, in the same
    /// statement, fixed the binding to in this inference
    fn fluid_earlier_statement_lock(
        &self,
        candidate_def: Definition<'db>,
        use_key: ExpressionNodeKey,
    ) -> Option<Type<'db>> {
        let position = self.index.fluid_use_position(use_key)?;
        self.fluid_statement_locks(candidate_def, use_key)
            .take_while(|lock| lock.position < position)
            .next()
            .map(|lock| lock.ty)
    }

    /// reports a lock the use `use_key` puts on the fluid binding that another use of it in the
    /// statement fixes to a different type, at whichever of the two the timeline takes later, and
    /// returns which of the two locks the report rejects
    ///
    /// the call records its lock once its arguments are typed, so a use nested in them was
    /// typed without it: in `ident(xs, widen(xs))` with `def ident[T](a: list[T], b: None) ->
    /// list[T]`, `widen` adopted `list[int | str]` for a binding `ident` locks to `list[int]`
    fn report_fluid_statement_lock_conflict(
        &self,
        candidate_def: Definition<'db>,
        use_key: ExpressionNodeKey,
        use_range: TextRange,
        position: usize,
        locked: Type<'db>,
    ) -> Option<RejectedFluidLock> {
        let db = self.db();
        let env = self.program_environment();
        let other = self
            .fluid_statement_locks(candidate_def, use_key)
            .find(|lock| !lock.ty.is_equivalent_to(db, env, locked))?;
        let (site, earlier, expected, found, rejected) = if other.position < position {
            (
                use_range,
                other.range,
                locked,
                other.ty,
                RejectedFluidLock::This,
            )
        } else {
            (
                other.range,
                use_range,
                other.ty,
                locked,
                RejectedFluidLock::Other(other.key),
            )
        };
        if let Some(builder) = self.context.report_lint(&INVALID_ARGUMENT_TYPE, site) {
            let mut diagnostic = builder.into_diagnostic("Argument is incorrect");
            diagnostic.set_primary_annotation_message(format_args!(
                "Expected `{}`, found `{}`",
                expected.display(db, env),
                found.display(db, env)
            ));
            diagnostic.annotate(Annotation::secondary(self.context.span(earlier)).message(
                format_args!(
                    "an earlier use in the same statement fixes its type to `{}`",
                    found.display(db, env)
                ),
            ));
        }
        Some(rejected)
    }

    /// gather the constraining and locking events of a fluid candidate that can have
    /// executed before the given use, resolving them from statement inference
    ///
    /// constraints learned after the first locking event are not included: the
    /// specialization can no longer change once unknown observers exist
    ///
    /// this is the fallback for the rare views that [`Self::fluid_view_at`]
    /// cannot resolve from the recorded timeline
    ///
    /// with `before_own_statement`, a receiver does not see its own statement's
    /// events either: that is the view the statement widens
    fn gather_fluid_constraints(
        &self,
        candidate_def: Definition<'db>,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        creation_constraint: Option<Type<'db>>,
        upto: ExpressionNodeKey,
        before_own_statement: bool,
    ) -> FluidConstraints<'db> {
        let env = self.program_environment();
        let db = self.db();
        let uses = self.index.fluid_uses(candidate_def);

        let upto = uses.iter().find(|use_| use_.use_expression == upto);

        let mut constraints = Vec::new();
        let mut locked = false;
        let mut promote_on_lock = false;
        // Constraints are tracked per statement; only read each statement once.
        let mut seen_statements: FxHashSet<FluidUseRegion<'db>> = FxHashSet::default();

        for use_ in uses {
            if let Some(upto) = upto
                && !upto.may_follow(use_)
            {
                continue;
            }

            // Arguments are evaluated before a call mutates its receiver, so only
            // receiver-position uses observe the constraints recorded by their own
            // statement; every other use sees the pre-statement state. This also
            // breaks the self-reference of uses like `x.append(x)`, where the
            // argument's prefix would otherwise include the constraint formed from
            // the argument itself.
            if let Some(upto) = upto
                && (before_own_statement
                    || !matches!(
                        upto.role,
                        FluidUseRole::MethodReceiver
                            | FluidUseRole::SubscriptStore
                            | FluidUseRole::SubscriptLoad
                    ))
                && upto.shares_statement_with(use_)
                && use_.role.contributes_constraints()
            {
                continue;
            }

            match use_.role {
                FluidUseRole::Read => {}

                FluidUseRole::Escape => {
                    locked = true;
                    promote_on_lock = true;
                    break;
                }

                FluidUseRole::MethodReceiver
                | FluidUseRole::SubscriptStore
                | FluidUseRole::SubscriptLoad
                | FluidUseRole::TypeContextual => {
                    let Some(region) = use_.region else {
                        // Constraint-bearing roles always carry a region; be
                        // conservative if one is somehow missing.
                        locked = true;
                        promote_on_lock = true;
                        break;
                    };

                    let statement_use_types = self.fluid_region_inference(region);

                    if let Some(divergent) = statement_use_types
                        .expression_type(use_.use_expression)
                        .as_divergent()
                    {
                        // Infer `C[Divergent]` for the initial cycle result.
                        let divergent_specialization =
                            generic_context.repeat_specialization(db, Type::Divergent(divergent));
                        constraints.push(FluidConstraint::lower(
                            identity_instance.apply_specialization(db, divergent_specialization),
                        ));
                        continue;
                    }

                    // A type-contextual use whose bidirectional context constrains the
                    // class typevars hands the value to an observer that relies on
                    // that specialization: adopt it and lock. A context blind to the
                    // typevars (e.g. `print(a)`, `len(a)`) leaves the binding fluid.
                    if use_.role == FluidUseRole::TypeContextual {
                        if let Some(adoption) =
                            statement_use_types.fluid_adoption(use_.use_expression)
                            && !adoption.has_unspecialized_type_var(db, env)
                            && self.fluid_context_binds_typevars(
                                identity_instance,
                                generic_context,
                                adoption,
                            )
                        {
                            constraints.push(FluidConstraint::lower(adoption));
                            locked = true;
                            break;
                        }
                        continue;
                    }

                    if use_.role == FluidUseRole::SubscriptLoad
                        && let Some(bound) = statement_use_types.fluid_adoption(use_.use_expression)
                    {
                        constraints.push(FluidConstraint {
                            ty: bound,
                            upper: true,
                        });
                    }

                    let Some(use_constraints) =
                        statement_use_types.collection_use_constraints(candidate_def)
                    else {
                        // No constraints were learned at this use (e.g. a read-only
                        // method call); the binding stays fluid.
                        continue;
                    };

                    // A constraint is only a widening event if it actually binds the
                    // class typevars: a read-only method call (`a.pop()`) records an
                    // all-dynamic constraint, which must not promote the creation-time
                    // literals. Constraints are tracked per statement; only record
                    // each statement's constraints once.
                    if seen_statements.insert(region) {
                        constraints.extend(
                            use_constraints
                                .iter()
                                .filter_map(|constraint| {
                                    self.resolve_fluid_widening_constraint(
                                        candidate_def,
                                        identity_instance,
                                        generic_context,
                                        creation_constraint,
                                        *constraint,
                                    )
                                })
                                .map(FluidConstraint::lower),
                        );
                    }
                }
            }
        }

        FluidConstraints {
            constraints,
            locked,
            promote_on_lock,
        }
    }

    /// resolve the constraining and locking events of a fluid candidate — up to
    /// the first locking event — into a [`FluidTimeline`], folding each
    /// constraint into cumulative solutions as it goes
    ///
    /// this mirrors [`Self::gather_fluid_constraints`] with no `upto`, doing the
    /// expensive per-event work (statement inference reads, typevar-binding
    /// checks, solving) exactly once per event instead of once per use
    fn build_fluid_timeline(
        &self,
        candidate_def: Definition<'db>,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        creation: Type<'db>,
    ) -> FluidTimeline<'db> {
        let env = self.program_environment();
        let db = self.db();
        let uses = self.index.fluid_uses(candidate_def);

        let creation_constraint =
            self.fluid_creation_constraint(identity_instance, generic_context, creation);

        let constraint_sets = ConstraintSetBuilder::new();
        let mut fold = FluidFold {
            candidate_def,
            folded: Vec::new(),
            builder: FluidSolver::new(
                db,
                env,
                &constraint_sets,
                generic_context,
                identity_instance,
            ),
            file: self.file(),
            poisoned: false,
            events: Vec::new(),
        };
        if let Some(creation_constraint) = creation_constraint {
            let creation_constraint = FluidConstraint::lower(creation_constraint);
            fold.poisoned = fold.builder.infer(creation_constraint).is_err();
            fold.folded.push(creation_constraint);
        }

        // Constraints are tracked per statement; only read each statement once.
        let mut seen_statements: FxHashSet<FluidUseRegion<'db>> = FxHashSet::default();

        for use_ in uses {
            match use_.role {
                FluidUseRole::Read => {}

                FluidUseRole::Escape => {
                    fold.record(
                        db,
                        env,
                        use_.use_expression,
                        FluidEventKind::EscapeLock,
                        None,
                    );
                    break;
                }

                FluidUseRole::MethodReceiver
                | FluidUseRole::SubscriptStore
                | FluidUseRole::SubscriptLoad
                | FluidUseRole::TypeContextual => {
                    let Some(region) = use_.region else {
                        // Constraint-bearing roles always carry a region; be
                        // conservative if one is somehow missing.
                        fold.record(
                            db,
                            env,
                            use_.use_expression,
                            FluidEventKind::EscapeLock,
                            None,
                        );
                        break;
                    };

                    let statement_use_types = self.fluid_region_inference(region);

                    if let Some(divergent) = statement_use_types
                        .expression_type(use_.use_expression)
                        .as_divergent()
                    {
                        // Infer `C[Divergent]` for the initial cycle result.
                        let divergent_specialization =
                            generic_context.repeat_specialization(db, Type::Divergent(divergent));
                        fold.record(
                            db,
                            env,
                            use_.use_expression,
                            FluidEventKind::Constrain,
                            Some(
                                identity_instance
                                    .apply_specialization(db, divergent_specialization),
                            ),
                        );
                        continue;
                    }

                    // A type-contextual use whose bidirectional context constrains the
                    // class typevars hands the value to an observer that relies on
                    // that specialization: adopt it and lock. A context blind to the
                    // typevars (e.g. `print(a)`, `len(a)`) leaves the binding fluid.
                    if use_.role == FluidUseRole::TypeContextual {
                        if let Some(adoption) =
                            statement_use_types.fluid_adoption(use_.use_expression)
                            && !adoption.has_unspecialized_type_var(db, env)
                            && self.fluid_context_binds_typevars(
                                identity_instance,
                                generic_context,
                                adoption,
                            )
                        {
                            fold.record(
                                db,
                                env,
                                use_.use_expression,
                                FluidEventKind::AdoptLock,
                                Some(adoption),
                            );
                            break;
                        }
                        continue;
                    }

                    if use_.role == FluidUseRole::SubscriptLoad
                        && let Some(bound) = statement_use_types.fluid_adoption(use_.use_expression)
                    {
                        fold.record(
                            db,
                            env,
                            use_.use_expression,
                            FluidEventKind::Bound,
                            Some(bound),
                        );
                    }

                    let Some(use_constraints) =
                        statement_use_types.collection_use_constraints(candidate_def)
                    else {
                        // No constraints were learned at this use (e.g. a read-only
                        // method call); the binding stays fluid.
                        continue;
                    };

                    // A constraint is only a widening event if it actually binds the
                    // class typevars: a read-only method call (`a.pop()`) records an
                    // all-dynamic constraint, which must not promote the creation-time
                    // literals.
                    if seen_statements.insert(region) {
                        for constraint in use_constraints {
                            let Some(resolved) = self.resolve_fluid_widening_constraint(
                                candidate_def,
                                identity_instance,
                                generic_context,
                                creation_constraint,
                                *constraint,
                            ) else {
                                continue;
                            };
                            fold.record(
                                db,
                                env,
                                use_.use_expression,
                                FluidEventKind::Constrain,
                                Some(resolved),
                            );
                        }
                    }
                }
            }
        }

        FluidTimeline {
            creation_constraint,
            events: fold.events.into_boxed_slice(),
        }
    }

    /// re-apply the per-use visibility rules to the recorded timeline,
    /// determining which events can have executed before the given use — and,
    /// when those events form a timeline prefix, the index of the stored
    /// cumulative solution that already answers this view
    ///
    /// the visibility rules mirror [`Self::gather_fluid_constraints`]; unlike
    /// it, this reads no statement inference and solves nothing
    ///
    /// returns `None` when the view cannot be resolved from the timeline: the
    /// timeline ends at its first locking event, so a use that skips that lock
    /// (an argument-position use in the lock's own statement) may see later
    /// events that were never recorded
    ///
    /// `before_own_statement` is as for [`Self::gather_fluid_constraints`]
    fn fluid_view_at(
        &self,
        timeline: &FluidTimeline<'db>,
        candidate_def: Definition<'db>,
        upto: ExpressionNodeKey,
        before_own_statement: bool,
    ) -> Option<FluidView<'db>> {
        let uses = self.index.fluid_uses(candidate_def);
        let upto = uses.iter().find(|use_| use_.use_expression == upto);

        let events = &timeline.events;
        let mut cursor = 0;
        let mut constraints = Vec::new();
        let mut locked = false;
        let mut promote_on_lock = false;
        // the timeline index of the last included event, valid while the
        // included events are still exactly the timeline prefix ending there
        let mut chain = None;
        let mut excluded_any = false;
        let mut chain_broken = false;

        'uses: for use_ in uses {
            // consume this use's events whether or not the use is included
            let first_event = cursor;
            while cursor < events.len() && events[cursor].anchor == use_.use_expression {
                cursor += 1;
            }
            let use_events = &events[first_event..cursor];

            let visible = upto.is_none_or(|upto| upto.may_follow(use_));

            // Arguments are evaluated before a call mutates its receiver, so only
            // receiver-position uses observe the constraints recorded by their own
            // statement; every other use sees the pre-statement state. This also
            // breaks the self-reference of uses like `x.append(x)`, where the
            // argument's prefix would otherwise include the constraint formed from
            // the argument itself.
            let own_statement_skip = upto.is_some_and(|upto| {
                (before_own_statement
                    || !matches!(
                        upto.role,
                        FluidUseRole::MethodReceiver
                            | FluidUseRole::SubscriptStore
                            | FluidUseRole::SubscriptLoad
                    ))
                    && upto.shares_statement_with(use_)
                    && use_.role.contributes_constraints()
            });

            if !visible || own_statement_skip {
                if !use_events.is_empty() {
                    excluded_any = true;
                    if own_statement_skip
                        && use_events.iter().any(|event| {
                            !matches!(
                                event.kind,
                                FluidEventKind::Constrain | FluidEventKind::Bound
                            )
                        })
                    {
                        return None;
                    }
                }
                continue;
            }

            for (offset, event) in use_events.iter().enumerate() {
                if excluded_any {
                    chain_broken = true;
                }
                if !chain_broken {
                    chain = Some(first_event + offset);
                }
                constraints.extend(event.constraint.map(|ty| FluidConstraint {
                    ty,
                    upper: event.kind == FluidEventKind::Bound,
                }));
                match event.kind {
                    FluidEventKind::Constrain | FluidEventKind::Bound => {}
                    FluidEventKind::AdoptLock => {
                        locked = true;
                        break 'uses;
                    }
                    FluidEventKind::EscapeLock => {
                        locked = true;
                        promote_on_lock = true;
                        break 'uses;
                    }
                }
            }
        }

        Some(FluidView {
            gathered: FluidConstraints {
                constraints,
                locked,
                promote_on_lock,
            },
            snapshot: if chain_broken { None } else { chain },
        })
    }

    /// whether solving the candidate's identity specialization against this
    /// constraint binds any of the class typevars to a static type. contexts
    /// that are blind to the class typevars (e.g. `object`, `Sized`) place no
    /// requirements on the specialization and so don't lock the binding
    fn fluid_constraint_binds_typevars(
        &self,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        constraint: Type<'db>,
    ) -> bool {
        let env = self.program_environment();
        let db = self.db();
        let constraints = ConstraintSetBuilder::new();
        let mut builder =
            FluidSolver::new(db, env, &constraints, generic_context, identity_instance);

        if builder.infer(FluidConstraint::lower(constraint)).is_err() {
            // An incompatible context still hands the value to another observer.
            return true;
        }

        let specialization = builder.build_merged_with(|_, lower| lower);

        specialization
            .types(db)
            .iter()
            .any(|ty| !ty.is_dynamic() && !ty.is_never())
    }

    /// whether a declared type context the candidate's value is handed to constrains the class
    /// typevars: solving the identity specialization against it gives one of them a bound
    ///
    /// unlike [`Self::fluid_constraint_binds_typevars`], a gradual type argument counts. the
    /// context declares it: `def g(f: Future[Any])` is an observer that relies on `Future[Any]`
    /// as much as `def g(f: Future[int])` relies on `Future[int]`. a context blind to the class
    /// typevars (`object`, `Sized`) still gives them no bound
    fn fluid_context_binds_typevars(
        &self,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        context: Type<'db>,
    ) -> bool {
        let env = self.program_environment();
        let db = self.db();
        let constraints = ConstraintSetBuilder::new();
        let mut builder =
            FluidSolver::new(db, env, &constraints, generic_context, identity_instance);

        if builder.infer(FluidConstraint::lower(context)).is_err() {
            // an incompatible context still hands the value to another observer
            return true;
        }

        let mut gradual_lower_bound = false;
        let specialization = builder.build_merged_with(|_, lower| {
            gradual_lower_bound |= lower.is_some_and(|lower| lower.is_dynamic());
            None
        });
        gradual_lower_bound
            || specialization
                .types(db)
                .iter()
                .any(|ty| !ty.is_dynamic() && !ty.is_never())
    }

    /// the constraint a widening use folds into the candidate's specialization, or `None` when
    /// it places no requirement on the class typevars: a read-only method call (`a.pop()`)
    /// records an all-dynamic constraint, which must not promote the creation-time literals
    ///
    /// TODO(perf): widening events promote their literal types (`a.append("x")` widens to
    /// `str`, not `Literal["x"]`), so the element type stays promoted like the creation type.
    /// this also keeps self-feeding loops like `for n in nums: nums.add(n + 1)` convergent.
    /// retaining literals is the intended behavior but is too expensive in the cross-module
    /// constraint solver; see the fluid-specialization performance investigation
    ///
    /// the literals are kept where the creation of `candidate_def` doesn't admit the promoted
    /// type, see [`fluid_creation_admits`]: a pair created from a callback taking `Literal[1, 2]`
    /// and `1` widens by `put(2)` to the pair of `Literal[1, 2]`, which `int` would not be
    fn resolve_fluid_widening_constraint(
        &self,
        candidate_def: Definition<'db>,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        creation_constraint: Option<Type<'db>>,
        constraint: Type<'db>,
    ) -> Option<Type<'db>> {
        let db = self.db();
        if constraint.has_unspecialized_type_var(db, self.program_environment())
            || !self.fluid_constraint_binds_typevars(identity_instance, generic_context, constraint)
        {
            return None;
        }
        let Some(promoted) = self.solve_fluid_specialization(
            identity_instance,
            generic_context,
            std::iter::once(FluidConstraint::lower(constraint)),
            true,
        ) else {
            return Some(constraint);
        };
        let promotion_admitted = self
            .solve_fluid_specialization(
                identity_instance,
                generic_context,
                creation_constraint
                    .into_iter()
                    .chain([promoted])
                    .map(FluidConstraint::lower),
                false,
            )
            .is_some_and(|view| fluid_creation_admits(db, candidate_def, view));
        Some(if promotion_admitted {
            promoted
        } else {
            constraint
        })
    }

    /// [`Self::solve_fluid_specialization`] for a view of `candidate_def`, `None` where the
    /// creation doesn't admit it. a promoted view the creation doesn't admit keeps its literals,
    /// as a pair created from a callback taking `Literal[1, 2]` is never one of `int`
    fn solve_admitted_fluid_specialization(
        &self,
        candidate_def: Definition<'db>,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        constraints: &[FluidConstraint<'db>],
        promote: bool,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let solution = self
            .solve_fluid_specialization(
                identity_instance,
                generic_context,
                constraints.iter().copied(),
                false,
            )
            .filter(|solution| fluid_creation_admits(db, candidate_def, *solution))?;
        if !promote {
            return Some(solution);
        }
        Some(
            self.solve_fluid_specialization(
                identity_instance,
                generic_context,
                constraints.iter().copied(),
                true,
            )
            .filter(|promoted| fluid_creation_admits(db, candidate_def, *promoted))
            .unwrap_or(solution),
        )
    }

    /// solve the candidate's specialization from the given constraint instances.
    /// literal types are promoted only once the specialization is locked
    fn solve_fluid_specialization(
        &self,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        constraint_instances: impl IntoIterator<Item = FluidConstraint<'db>>,
        promote: bool,
    ) -> Option<Type<'db>> {
        let env = self.program_environment();
        let db = self.db();
        let constraints = ConstraintSetBuilder::new();
        let mut builder =
            FluidSolver::new(db, env, &constraints, generic_context, identity_instance);

        for constraint in constraint_instances {
            builder.infer(constraint).ok()?;
        }

        build_fluid_solution(db, env, self.file(), &mut builder, promote)
    }

    /// the public ("eventual") type of a fluid candidate: the solution of the
    /// creation-time constraints plus every constraining event up to the first
    /// lock. also records the creation-time type and the resolved event
    /// timeline so later uses can look up their own prefix of the events
    pub(super) fn fluid_eventual_type(
        &mut self,
        candidate_def: Definition<'db>,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        creation: Type<'db>,
    ) -> Type<'db> {
        let env = self.program_environment();
        self.fluid_creation = Some(creation);
        let (restriction, creation) = self.split_fluid_restriction(creation);

        let timeline =
            self.build_fluid_timeline(candidate_def, identity_instance, generic_context, creation);
        let (locked, promote_on_lock) = timeline.lock_state();
        let creation_constraint = timeline.creation_constraint;
        // The eventual type is the binding's public type: it is what nested scopes,
        // other modules, and uses with non-unique bindings observe. Those observers
        // are not flow-sensitively tracked, so the public type is promoted — unless
        // an adopting lock pinned the observer's exact view.
        let promote = !locked || promote_on_lock;
        let eventual = timeline
            .events
            .len()
            .checked_sub(1)
            .map(|last| timeline.solution(last, promote));
        self.fluid_timeline = Some(timeline);

        // With no events and nothing to promote, keep the creation type as-is: a
        // re-solve can lose structure that the constructor inference produced (e.g.
        // the `Top[...]` materialization of a ParamSpec specialization).
        if eventual.is_none()
            && !any_over_type(
                self.db(),
                self.program_environment(),
                creation,
                false,
                |ty| ty.as_literal_value().is_some() || ty.is_singleton(self.db(), env),
            )
        {
            // A fluid empty collection is `Never`-specialized, which is the precise type
            // for flow-sensitive uses (recorded above as `fluid_creation`). Its public
            // type — what untracked escapes such as multi-binding uses or other scopes
            // observe — must stay gradual, so present an empty collection as `Unknown`.
            let promoted =
                self.promote_empty_specialization(identity_instance, generic_context, creation);
            return self.restore_fluid_restriction(restriction, promoted);
        }

        let eventual = match eventual {
            Some(solution) => solution.unwrap_or(creation),
            None => self
                .solve_admitted_fluid_specialization(
                    candidate_def,
                    identity_instance,
                    generic_context,
                    &creation_constraint
                        .map(FluidConstraint::lower)
                        .into_iter()
                        .collect::<Vec<_>>(),
                    promote,
                )
                .unwrap_or(creation),
        };
        self.restore_fluid_restriction(restriction, eventual)
    }

    /// If `creation` is an empty collection — every element typevar solved to `Never`,
    /// as an empty literal like `[]` does in fluid mode — return its gradual
    /// `Unknown`-specialized form, suitable as a public type. Otherwise return `creation`
    /// unchanged.
    fn promote_empty_specialization(
        &self,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        creation: Type<'db>,
    ) -> Type<'db> {
        let db = self.db();
        let Some((_, specialization)) = self.fluid_class_specialization(creation) else {
            return creation;
        };
        if !specialization.types(db).iter().all(Type::is_never) {
            return creation;
        }
        identity_instance.apply_specialization(
            db,
            generic_context.repeat_specialization(db, Type::unknown()),
        )
    }

    /// the creation-time type as a constraint for re-solving the specialization, or
    /// `None` if it binds nothing (e.g. `list[Unknown]` from an empty literal, which
    /// must not leak `Unknown` into the widened solution)
    ///
    /// basedpython: a creation type built around the cycle's own divergence marker binds,
    /// even though the marker reads as gradual before it is materialized and as `Never`
    /// once it bottom-materializes — the two shapes this otherwise discards. the marker is
    /// neither: it stands for a type the fixed-point iteration has not finished computing,
    /// and it is the one thing cycle recovery cannot lose. dropping it leaves the re-solve
    /// with nothing to bind the element to, so a use observes `set[Unknown]` where creation
    /// said `set[Divergent]`, and with no marker left for `recursive_type_normalized` to
    /// fold on, a recursion read back through a parametric context
    ///
    /// ```python
    /// def h(n: int):
    ///     if n:
    ///         return "a"
    ///     t = {h(n)}
    ///     return "b" + next(iter(t))
    /// ```
    ///
    /// settles on `str | Unknown` rather than `str`. only a context parametric enough to
    /// re-solve reaches that path — `iter`'s `Iterable[T]`, not a subscript — which is why
    /// the same recursion read back with `t[0]` always settled
    ///
    /// this says nothing about whether the marker *locks* the binding, which is what the
    /// other callers of [`Self::fluid_constraint_binds_typevars`] ask. a marker that
    /// escapes into a nested scope must still be presented gradually rather than shown to
    /// a reader as `list[Divergent]`, so those keep reading it as the gradual type it
    /// materializes to
    fn fluid_creation_constraint(
        &self,
        identity_instance: Type<'db>,
        generic_context: GenericContext<'db>,
        creation: Type<'db>,
    ) -> Option<Type<'db>> {
        if any_over_type(
            self.db(),
            self.program_environment(),
            creation,
            false,
            |ty| ty.is_divergent(),
        ) {
            return Some(creation);
        }
        // the creation's own type arguments say what it binds. a `Never` argument is the fill for
        // a type parameter nothing solved, not evidence, and for a constrained type variable it
        // is no solution at all: re-solving from it settles on the first constraint
        if let Some((_, specialization)) = self.fluid_class_specialization(creation) {
            return specialization
                .types(self.db())
                .iter()
                .any(|ty| !ty.is_dynamic() && !ty.is_never())
                .then_some(creation);
        }
        self.fluid_constraint_binds_typevars(identity_instance, generic_context, creation)
            .then_some(creation)
    }

    /// what a use of a fluid candidate binding observes before it adopts anything: the
    /// creation-time constraint and the events that can have executed before the use. with
    /// `before_own_statement`, the events of the use's own statement are left out even for a
    /// receiver, which is the view that statement widens
    ///
    /// `None` when the use has no fluid view (not a candidate, or a cycle-recovery placeholder
    /// for the creation type)
    fn fluid_use_view(
        &self,
        candidate_def: Definition<'db>,
        use_expr: ast::ExprRef<'_>,
        before_own_statement: bool,
    ) -> Option<FluidUseView<'db>> {
        let env = self.program_environment();
        let db = self.db();

        if !self.is_fluid_candidate(candidate_def) {
            return None;
        }

        let assignment = candidate_def.kind(db).as_unannotated_assignment()?;
        let value = assignment.value(self.module());

        // Collection-literal candidates store their creation type and event timeline
        // on the standalone inference of the assigned value; constructor-call
        // candidates store them on the definition inference of the assignment.
        let (creation, timeline) = if let Some(expression) = self.index.try_expression(value) {
            let inference = infer_expression_types_in(
                db,
                self.program_environment(),
                expression,
                TypeContext::default(),
            );
            (inference.fluid_creation(), inference.fluid_timeline())
        } else {
            let inference = self.definition_inference(candidate_def);
            (inference.fluid_creation(), inference.fluid_timeline())
        };
        let (restriction, creation) = self.split_fluid_restriction(creation?);

        // The creation type contains a cycle-recovery placeholder; fall back until the
        // fixpoint converges.
        let (class_literal, _) = self.fluid_class_specialization(creation)?;
        let generic_context = class_literal.generic_context(db)?;
        let identity_instance = Type::instance(db, env, class_literal.identity_specialization(db));

        let use_key = ExpressionNodeKey::from(use_expr);
        let view = timeline.and_then(|timeline| {
            self.fluid_view_at(timeline, candidate_def, use_key, before_own_statement)
        });
        let creation_constraint = match timeline {
            Some(timeline) => timeline.creation_constraint,
            None => self.fluid_creation_constraint(identity_instance, generic_context, creation),
        };
        let (gathered, snapshot) = match view {
            Some(FluidView { gathered, snapshot }) => (gathered, snapshot),
            // The view extends past the recorded timeline (or the timeline is a
            // cycle-recovery placeholder): resolve it from statement inference.
            None => (
                self.gather_fluid_constraints(
                    candidate_def,
                    identity_instance,
                    generic_context,
                    creation_constraint,
                    use_key,
                    before_own_statement,
                ),
                None,
            ),
        };

        Some(FluidUseView {
            candidate_def,
            creation,
            restriction,
            identity_instance,
            generic_context,
            timeline,
            gathered,
            snapshot,
            creation_constraint,
        })
    }

    /// the view a use of a fluid candidate observes if it adopts `adopted` on top of the view
    /// it has, or `None` when the constraints have no common solution
    ///
    /// every use that changes the binding's view (a type-contextual use that adopts its context,
    /// a method call or subscript store that widens the specialization) is checked against this:
    /// it adopts the view only if the use is valid under it. otherwise it adopts nothing and is
    /// checked, and reported, against the view it already had. a view the value could not have
    /// been created as has no solution, see [`fluid_creation_admits`]
    fn fluid_view_adopting(
        &self,
        view: &FluidUseView<'db>,
        adopted: impl IntoIterator<Item = FluidConstraint<'db>>,
        promote: bool,
    ) -> Option<Type<'db>> {
        let constraints: Vec<_> = view
            .creation_constraint
            .map(FluidConstraint::lower)
            .into_iter()
            .chain(view.gathered.constraints.iter().copied())
            .chain(adopted)
            .collect();
        self.solve_admitted_fluid_specialization(
            view.candidate_def,
            view.identity_instance,
            view.generic_context,
            &constraints,
            promote,
        )
        .map(|solution| self.restore_fluid_restriction(view.restriction, solution))
    }

    /// the view a widening use (a method call on a fluid receiver, or a subscript store into
    /// one) adopts with the constraints it forms; the caller records the constraints only if the
    /// use is valid under [`FluidWidening::Widened`]
    pub(super) fn fluid_widening_at_use(
        &self,
        candidate_def: Definition<'db>,
        use_expr: ast::ExprRef<'_>,
        constraints: &[Type<'db>],
    ) -> FluidWidening<'db> {
        // a use that observes the public type widens it by whatever it adds, and is checked
        // against it
        if self.fluid_use_observes_public_type(candidate_def, use_expr.into()) {
            return FluidWidening::Untracked;
        }
        let Some(view) = self.fluid_use_view(candidate_def, use_expr, true) else {
            return FluidWidening::Untracked;
        };
        // the timeline ends at the first lock, so a use after it adopts nothing
        if view.gathered.locked {
            return FluidWidening::Untracked;
        }
        let resolved: Vec<_> = constraints
            .iter()
            .filter_map(|constraint| {
                self.resolve_fluid_widening_constraint(
                    candidate_def,
                    view.identity_instance,
                    view.generic_context,
                    view.creation_constraint,
                    *constraint,
                )
            })
            .collect();
        if resolved.is_empty() {
            return FluidWidening::Untracked;
        }
        match self.fluid_view_adopting(
            &view,
            resolved.into_iter().map(FluidConstraint::lower),
            false,
        ) {
            Some(widened) => FluidWidening::Widened(widened),
            None => FluidWidening::NoSolution,
        }
    }

    /// the view a subscript read of a fluid candidate adopts with the type it is expected to give,
    /// `bound`: the candidate's class specialized with that type where the read's result names a
    /// type parameter, and `Unknown` elsewhere. the caller records the bound only if the read
    /// gives what it is expected to under [`FluidWidening::Widened`]
    pub(super) fn fluid_bounding_at_use(
        &self,
        candidate_def: Definition<'db>,
        use_expr: ast::ExprRef<'_>,
        bound: Type<'db>,
    ) -> FluidWidening<'db> {
        if self.fluid_use_observes_public_type(candidate_def, use_expr.into()) {
            return FluidWidening::Untracked;
        }
        let Some(view) = self.fluid_use_view(candidate_def, use_expr, true) else {
            return FluidWidening::Untracked;
        };
        if view.gathered.locked {
            return FluidWidening::Untracked;
        }
        match self.fluid_view_adopting(
            &view,
            [FluidConstraint {
                ty: bound,
                upper: true,
            }],
            false,
        ) {
            Some(bounded) => FluidWidening::Widened(bounded),
            None => FluidWidening::NoSolution,
        }
    }

    /// whether a use of a fluid candidate is a deferred one: a use in a nested scope, or of an
    /// instance attribute in another method
    pub(super) fn is_deferred_fluid_use(
        &self,
        candidate_def: Definition<'db>,
        use_key: ExpressionNodeKey,
    ) -> bool {
        self.index
            .fluid_uses(candidate_def)
            .iter()
            .any(|use_| use_.use_expression == use_key && use_.is_deferred())
    }

    /// whether a use of a fluid candidate observes the binding's public type, as a deferred use
    /// does: it runs at no particular point of the binding's flow
    ///
    /// a deferred use whose statement also widens the binding (`a.append(a)` in a nested
    /// function) observes the view before that statement instead, as a use in the binding's own
    /// flow does, which keeps the widening from feeding on itself
    fn fluid_use_observes_public_type(
        &self,
        candidate_def: Definition<'db>,
        use_key: ExpressionNodeKey,
    ) -> bool {
        let uses = self.index.fluid_uses(candidate_def);
        let Some(use_) = uses.iter().find(|use_| use_.use_expression == use_key) else {
            return false;
        };
        use_.is_deferred()
            && !uses.iter().any(|event| {
                event.use_expression != use_key
                    && event.role.contributes_constraints()
                    && use_.shares_statement_with(event)
            })
    }

    /// the flow-sensitive type of a use of a fluid candidate binding: the
    /// solution of the creation-time constraints plus the constraining events
    /// that can have executed before this use (including events from the use's
    /// own statement, so that e.g. the receiver of `a.append("a")` is typed
    /// with the widened specialization)
    pub(super) fn fluid_type_at_use(
        &self,
        candidate_def: Definition<'db>,
        use_expr: ast::ExprRef<'_>,
        fallback: Type<'db>,
        tcx: TypeContext<'db>,
    ) -> Type<'db> {
        let env = self.program_environment();
        let db = self.db();

        if self.fluid_use_observes_public_type(candidate_def, use_expr.into()) {
            return fallback;
        }
        // a creation read again under a view solves its parameters from the view, which the
        // binding is never read as: `xs` in `Box(xs)` read as a `Box[int | str]` would adopt a
        // `list[int | str]`. it reads the binding as the call reads it as it is written
        if let Some(as_written) = self.fluid_creation_as_written {
            return as_written.binding(use_expr.into()).unwrap_or(fallback);
        }
        let Some(view) = self.fluid_use_view(candidate_def, use_expr, false) else {
            return fallback;
        };
        let restriction = view.restriction;

        // a use the timeline takes before this one in the statement fixed the binding's type, and
        // it is that type here, as in a statement of its own: `takes(xs, widen(xs))` hands `widen`
        // the `list[int]` that `takes` fixed
        if !view.gathered.locked
            && let Some(locked) = self.fluid_earlier_statement_lock(candidate_def, use_expr.into())
        {
            return self.restore_fluid_restriction(restriction, locked);
        }

        // A use with a bidirectional type context that constrains the specialization
        // adopts that context: this use is itself the locking event, and it observes
        // the adopted specialization. A parametric context (e.g. the `list[T]`
        // parameter of a generic function) adapts to any specialization and so never
        // locks one in — only a concrete declared type can share a perspective.
        // Parametric contexts solve their typevars from the argument, so the use
        // presents the promoted view of the specialization (what the binding would
        // eventually be), without locking it.
        if !view.gathered.locked
            && let Some(annotation) = tcx.expected_type()
        {
            // An unstructured typevar context (`def id[T](x: T)`, `reveal_type`)
            // places no requirement on the specialization and observes the narrow
            // type as-is; a structured one (`def f[T](t: list[T])`) solves its
            // typevars against the promoted view.
            //
            // A parameter is recognized as parametric before its typevars are solved.
            // By the time its context reaches the argument they have been, so an
            // annotation like `Wrapper[Callable[Concatenate[object, P], R]]` arrives
            // spelled out and would otherwise pass for a concrete declared type: the
            // binding would adopt exactly the shape the parameter asked for, and an
            // invariant `Wrapper` would accept a type argument that does not match it.
            // [`TypeContext::prescribes_type_arguments`] remembers what the parameter
            // looked like before it was solved.
            if tcx.prescribes_type_arguments()
                || (annotation.has_unspecialized_type_var(db, env)
                    && self.fluid_class_specialization(annotation).is_some())
            {
                if let (Some(timeline), Some(index)) = (view.timeline, view.snapshot) {
                    return timeline.solution(index, true).map_or(fallback, |solution| {
                        self.restore_fluid_restriction(restriction, solution)
                    });
                }
                return self
                    .fluid_view_adopting(&view, [], true)
                    .unwrap_or(fallback);
            }

            // the adopted view is the value the declared view shares, so a value that does not
            // fit the context even then shares nothing: the use is rejected, and the binding keeps
            // the view it had
            if self.fluid_context_binds_typevars(
                view.identity_instance,
                view.generic_context,
                annotation,
            ) && let Some(adopted) = self.fluid_view_adopting(
                &view,
                [FluidConstraint::lower(annotation)],
                view.gathered.promote_on_lock,
            ) && adopted.is_assignable_to(db, env, annotation)
            {
                return adopted;
            }
        }

        if view.gathered.is_creation() {
            return self.restore_fluid_restriction(restriction, view.creation);
        }

        // Literal types accumulate through widening events and are promoted once
        // the specialization escapes; an adopting lock uses the observer's exact
        // view instead.
        let promote = view.gathered.locked && view.gathered.promote_on_lock;
        if let (Some(timeline), Some(index)) = (view.timeline, view.snapshot) {
            return timeline
                .solution(index, promote)
                .map_or(fallback, |solution| {
                    self.restore_fluid_restriction(restriction, solution)
                });
        }
        self.fluid_view_adopting(&view, [], promote)
            .unwrap_or(fallback)
    }
}

/// a use of a fluid candidate that fixed the binding's type in the inference of its statement, see
/// [`TypeInferenceBuilder::fluid_statement_locks`]
#[derive(Debug, Clone)]
pub(super) struct FluidStatementLock<'db> {
    key: ExpressionNodeKey,
    /// the use's position among the candidate's uses
    position: usize,
    range: TextRange,
    ty: Type<'db>,
}

/// which of two locks of a fluid binding in one statement a conflict between them rejects, see
/// [`TypeInferenceBuilder::report_fluid_statement_lock_conflict`]
enum RejectedFluidLock {
    /// the lock being recorded
    This,
    /// the lock recorded at this use
    Other(ExpressionNodeKey),
}

/// what a use of a fluid candidate observes before adopting anything, see
/// [`TypeInferenceBuilder::fluid_use_view`]
struct FluidUseView<'db> {
    candidate_def: Definition<'db>,
    /// the creation-time type, with its use-site modifier split off
    creation: Type<'db>,
    restriction: Option<TypeModifier>,
    identity_instance: Type<'db>,
    generic_context: GenericContext<'db>,
    timeline: Option<&'db FluidTimeline<'db>>,
    gathered: FluidConstraints<'db>,
    /// the timeline index whose stored solution answers this view, see [`FluidView::snapshot`]
    snapshot: Option<usize>,
    creation_constraint: Option<Type<'db>>,
}

/// the view a widening use of a fluid candidate adopts, see
/// [`TypeInferenceBuilder::fluid_widening_at_use`]
pub(super) enum FluidWidening<'db> {
    /// the use's constraints change nothing a later use observes: the binding is locked
    /// before the use, it has no fluid view (yet), or the constraints bind none of its typevars
    Untracked,
    /// the view the use observes once it adopts its constraints
    Widened(Type<'db>),
    /// the constraints have no common solution with the view before the use
    NoSolution,
}
