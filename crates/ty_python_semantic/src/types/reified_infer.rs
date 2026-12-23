//! inference of reified specializations at bare call sites (basedpython)
//!
//! a reified generic called without explicit `f[...]` is still legal when
//! every type parameter solves — from the call's arguments or its pep 696
//! default — to a type with a *runtime spelling*. the transpiler injects that
//! spelling at the call site (`f(1)` → `f[int](1)`), so the checker's
//! acceptance and the transpiler's injection must agree exactly: both sides
//! call [`inferred_call_type_arguments`] with the call's already-inferred
//! argument types, never their own private notion of the solution
//!
//! a spelling is only produced when evaluating it at the call site would
//! yield the intended runtime object. the solution is spelled as the checker
//! reports it, so where the checker keeps a literal the runtime records one
//! (`Literal[1]` → `_by_lit(1)`), and a class name is used only if the bare
//! name resolves in the module's globals (or builtins) to that same class.
//! anything else — unsolved parameters, dynamic types, scope-local
//! classes, exotic type forms — has no spelling and the bare call stays an
//! error

use std::cell::RefCell;
use std::fmt::Write as _;

use itertools::Itertools;
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::helpers::is_dunder;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, PythonVersion, name::Name};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{KnownModule, SearchPath, file_to_module};
use ty_python_core::definition::{Definition, DefinitionKind, ParameterDefinitionNodeKind};
use ty_python_core::scope::{FileScopeId, NodeWithScopeKind, NodeWithScopeRef, ScopeId, ScopeKind};
use ty_python_core::symbol::Symbol;
use ty_python_core::{ProgramFile, semantic_index};

use crate::Db;
use crate::place::{RuntimeBinding, RuntimeRead, builtins_symbol, global_symbol, runtime_binding};
use crate::reified::is_synthesized_type_param;
use crate::semantic_model::{HasType, SemanticModel};
use crate::types::ProgramEnvironment;
use crate::types::call::{Argument, CallArguments, CalledFunction, SolvedCallee, SolvedRow};
use crate::types::check_order::InferredInCheckOrder;
use crate::types::class::{ClassLiteral, ClassType, GenericAlias};
use crate::types::class_base::ClassBase;
use crate::types::constraints::ConstraintSetBuilder;
use crate::types::exceptions::CallSolution;
use crate::types::function::FunctionType;
use crate::types::generics::{AliasPolicy, Specialization, combine_use_site_projections};
use crate::types::known_instance::{KnownInstanceType, SentinelInstance};
use crate::types::literal::{LiteralValueType, LiteralValueTypeKind};
use crate::types::newtype::NewType;
use crate::types::protocol_class::ReifiedMember;
use crate::types::runtime_reads::GenericUse;
use crate::types::runtime_spelling::{RuntimeSite, RuntimeSpelling, SpellingHelper};
use crate::types::signatures::Signature;
use crate::types::told_classes::{told_classes_of_class, told_classes_of_type};
use crate::types::tuple::Tuple;
use crate::types::type_arguments::empty_slice_spells_an_empty_run;
use crate::types::typevar::{
    BindingContext, BoundTypeVarInstance, TypeVarBoundOrConstraints, TypeVarKind,
};
use crate::types::variance::TypeVarVariance;
use crate::types::visitor::any_over_type;
use crate::types::{
    CallableType, IntersectionType, KnownClass, MemberLookupPolicy, Type, TypeContext,
    TypeModifier, UnionType, binding_type,
};

/// why a bare call of a reified generic cannot be accepted
pub(crate) enum ReifiedInferenceError<'db> {
    /// the type parameter has no solution from the arguments and no default
    Unsolved(Name),
    /// solved, but the solution has no runtime spelling at this call site
    Unspellable(Name, Type<'db>),
    /// solved and spelled, but the spelling reads a name that does not hold, where the call
    /// runs, the binding the checker resolved
    NotAtRuntime(Name, RuntimeBinding),
    /// the callable's specialization could not be derived at all (no unique
    /// matching overload, or the arguments do not bind)
    NoBinding,
    /// the call solves differently for each alternative of a union argument, and no runtime
    /// test tells whether a value is this one
    Untestable(Type<'db>),
    /// as [`Self::Untestable`], where a test would tell if the type could be written in one
    UnspellableAlternative(Type<'db>),
    /// the call may run one of several functions, and solves their type parameters differently
    DifferentPerCallee,
}

/// The rendered type arguments for the bare call `call`, or the reason none exist.
pub(crate) fn inferred_call_type_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    call: &BareGenericCall<'_, 'db>,
    site: Option<RuntimeSite<'db>>,
    cells: TypeParamCells<'_, 'db>,
) -> Result<Vec<TypeArgument>, ReifiedInferenceError<'db>> {
    let written_in = cells;
    let min_version = match written_in {
        TypeParamCells::Lowered(min_version) => min_version,
        _ => None,
    };
    let cells = match call.scope {
        Some((file, scope)) => TypeParamCells::Visible {
            cells: &written_in,
            file,
            scope,
        },
        None => written_in,
    };
    call.type_arguments(db, env, file, site, min_version, cells)
}

/// what each plain type parameter of each function a bare call may run holds at runtime, as far as
/// anything is solved: a default included, and promoted as [`inferred_call_type_arguments`] writes
/// it
pub(crate) fn solved_type_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    call: &BareGenericCall<'_, 'db>,
    cells: TypeParamCells<'_, 'db>,
) -> Vec<(FunctionType<'db>, Vec<(Name, Type<'db>)>)> {
    let solved = |(called, solution): &(CalledFunction<'db>, Option<CallSolution<'db>>)| {
        let function = called.function?;
        let solutions = match solution {
            Some(CallSolution::Distributed(solution)) => solution
                .rows(db)
                .iter()
                .map(|row| resolved_parameters(db, env, function, row.specialization, cells))
                .collect(),
            _ => vec![call.resolved_parameters(db, env, called.callee, function, *solution, cells)],
        };
        let arguments = solutions
            .into_iter()
            .filter_map(Result::ok)
            .flat_map(|(resolved, _)| resolved)
            .filter(|parameter| parameter.kind == ParameterKind::Single)
            .filter_map(|parameter| {
                let ty = parameter.value?.promote_keeping_literals_in(db, env, file);
                Some((parameter.name.clone(), ty))
            })
            .collect();
        Some((function, arguments))
    };
    call.callees.iter().filter_map(solved).collect()
}

/// whether a call of `function` gives it type arguments: its body reifies them, or forwards them
/// and `min_version` can give it the cells to hold them. without a version, any target can
fn takes_type_arguments<'db>(
    db: &'db dyn Db,
    function: FunctionType<'db>,
    min_version: Option<PythonVersion>,
) -> bool {
    function.is_unspecialized_reified(db)
        || function.is_unspecialized_forwarding(db)
            && min_version.is_none_or(|min_version| function.can_forward_at(db, min_version))
}

/// [`inferred_call_type_arguments`] for callers outside the `types` module:
/// arguments arrive as plain types (positional, then keyword), and the result
/// is the *source text* of the specialization step to splice in after the
/// callee — `[int, str]`, or the `.__getitem__(…)` call form when a
/// keyword-variadic pack contributes fields, since a subscript takes no
/// keywords. any failure collapses to `None` — the checker reports those, the
/// caller just skips injection
pub(crate) fn injectable_call_specialization<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    bare_call: &BareGenericCall<'_, 'db>,
    site: Option<RuntimeSite<'db>>,
    min_version: PythonVersion,
) -> Option<CallSpecialization> {
    let rendered = inferred_call_type_arguments(
        db,
        env,
        file,
        bare_call,
        site,
        TypeParamCells::Lowered(Some(min_version)),
    )
    .ok()?;
    bare_call.specialized(db, file, &rendered)
}

/// what the transpiler splices around the callee of a bare call of a generic function
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSpecialization {
    /// the callee is written as the first argument of the `_by_specialized` runtime helper
    pub through_helper: bool,
    /// the text that follows the callee: `[int]`, `.__getitem__(int, a=str)`, or the rest of
    /// the helper's arguments
    pub suffix: RuntimeSpelling,
}

/// one of the alternatives a distributed call runs by: the callee it calls where the arguments
/// satisfy every one of `tests`
#[derive(Debug, Clone)]
pub struct DistributedRow {
    /// how each argument that decides the row is tested, by its position among the positional
    /// arguments and then the keyword arguments
    pub tests: Vec<(usize, AlternativeTest)>,
    pub callee: DistributedCallee,
}

/// how a [`DistributedRow`] tells that an argument is its alternative
#[derive(Debug, Clone)]
pub enum AlternativeTest {
    /// the argument is tested, as an `is` tests it
    Value(ParametricIsPlan),
    /// the argument is typed by the type parameter `parameter`, whose type argument says which
    /// alternative it is: a `list[T]` is a `list[int]` where `T == int`
    TypeArgument {
        parameter: Name,
        argument: RuntimeSpelling,
    },
}

impl AlternativeTest {
    pub(crate) fn spellings(&self) -> Vec<&RuntimeSpelling> {
        match self {
            Self::Value(plan) => plan.spellings(),
            Self::TypeArgument { argument, .. } => vec![argument],
        }
    }
}

#[derive(Debug, Clone)]
pub enum DistributedCallee {
    /// one of the specializations written in `A[int] & A[str]`, by its position
    Operand(usize),
    /// the callee given type arguments, or as it is written where they all default
    Specialized(Option<CallSpecialization>),
}

/// the specializations a callee written `A[int] & A[str]` names
fn specialization_operands(callee: &ast::Expr) -> Vec<&ast::Expr> {
    match callee {
        ast::Expr::BinOp(binary) if binary.op == ast::Operator::BitAnd => {
            let mut operands = specialization_operands(&binary.left);
            operands.push(&binary.right);
            operands
        }
        _ => vec![callee],
    }
}

/// how a value is tested against one alternative of the union it is typed as, or the reason no
/// runtime test tells
fn alternative_test<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value: Type<'db>,
    alternative: Type<'db>,
) -> Result<AlternativeTest, ReifiedInferenceError<'db>> {
    if !matches!(value, Type::Union(_))
        && let Some((typevar, constraints)) = value.first_constrained_typevar(db, env)
        && is_reified_function_typevar(db, typevar)
    {
        return constraints
            .iter()
            .find(|constraint| {
                value.substitute_one_typevar(db, env, typevar, **constraint, AliasPolicy::Expand)
                    == alternative
            })
            .and_then(|constraint| runtime_spelling(db, env, file, *constraint))
            .map(|argument| AlternativeTest::TypeArgument {
                parameter: typevar.name(db).clone(),
                argument,
            })
            .ok_or(ReifiedInferenceError::UnspellableAlternative(alternative));
    }
    // what an earlier test ruled out of every alternative needs no test here: in
    // `if x: f(x)`, a truthy `x: int | str` is the `int` it is if it is an `int` at all
    let tested = match alternative {
        Type::Intersection(narrowed) if !narrowed.negative(db).is_empty() => {
            let unnarrowed =
                IntersectionType::from_elements(db, env, narrowed.positive(db).iter().copied());
            if IntersectionType::from_two_elements(db, env, value, unnarrowed).is_subtype_of(
                db,
                env,
                alternative,
            ) {
                unnarrowed
            } else {
                alternative
            }
        }
        _ => alternative,
    };
    let plan = type_test_plan(db, env, file, value, tested, None).for_type_test();
    match untestable_part(&plan) {
        None => Ok(AlternativeTest::Value(plan)),
        Some(ParametricIsPlan::ErasedTarget(ErasedTargetReason::Unspellable)) => {
            Err(ReifiedInferenceError::UnspellableAlternative(alternative))
        }
        Some(_) => Err(ReifiedInferenceError::Untestable(alternative)),
    }
}

/// the part of `plan` that has no test at runtime, if there is one
fn untestable_part(plan: &ParametricIsPlan) -> Option<&ParametricIsPlan> {
    match plan {
        ParametricIsPlan::ErasedTarget(_) | ParametricIsPlan::Unresolved => Some(plan),
        ParametricIsPlan::Union(arms) => arms.iter().find_map(untestable_part),
        _ => None,
    }
}

/// whether the solution of a call holds where the parameter `rows` pass at `index` is told which
/// alternative it is by the type parameter the lowering declares for it, as
/// [`erased_union_parameter`] describes. that type parameter stands for the one argument the
/// alternatives differ in, so each of the callee's is either solved without it, or solved to it
/// or to the parameter's own type
fn holds_for_erased_union<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    declared: Type<'db>,
    rows: &[SolvedRow<'db>],
    index: usize,
) -> bool {
    let Some(erased) = ErasedArms::of(db, env, declared) else {
        return false;
    };
    let mut solved = Vec::with_capacity(rows.len());
    for row in rows {
        let Some((_, alternative)) = row.arguments.iter().find(|(at, _)| *at == index) else {
            return false;
        };
        let Some(differing) = erased.differing_argument(db, env, *alternative) else {
            return false;
        };
        let Some(specialization) = row.specialization.or_else(|| {
            let instance = row.return_type.as_nominal_instance()?;
            instance
                .class(db, env)
                .class_literal_and_specialization(db)
                .1
        }) else {
            return false;
        };
        let others = Vec::from_iter(row.arguments.iter().filter(|(at, _)| *at != index));
        solved.push((*alternative, differing, others, specialization.types(db)));
    }
    let Some((.., first)) = solved.first() else {
        return false;
    };
    (0..first.len()).all(|parameter| {
        solved
            .iter()
            .all(|(alternative, .., types)| types.get(parameter) == Some(alternative))
            || solved
                .iter()
                .all(|(_, differing, _, types)| types.get(parameter) == Some(differing))
            || solved.iter().array_combinations().all(|[left, right]| {
                left.2 != right.2 || left.3.get(parameter) == right.3.get(parameter)
            })
    })
}

/// whether a runtime test tells each alternative of `union` from the others
pub(crate) fn can_test_alternatives<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: Option<File>,
    union: UnionType<'db>,
) -> bool {
    file.is_some_and(|file| {
        union.elements(db).iter().all(|alternative| {
            alternative_test(db, env, file, Type::Union(union), *alternative).is_ok()
        })
    })
}

/// the rows `call` runs by, if it was solved once for each alternative of its union arguments
/// or its callee names the specializations to choose from. `None` for any other call, and for
/// one whose callee is not given type arguments, which runs the same for every row
pub(crate) fn distributed_call_rows<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: &SemanticModel<'db>,
    call: &ast::ExprCall,
    site: Option<RuntimeSite<'db>>,
    written_in: TypeParamCells<'_, 'db>,
) -> Option<Result<Vec<DistributedRow>, ReifiedInferenceError<'db>>> {
    let Some(CallSolution::Distributed(solution)) = model.call_solution(call) else {
        return None;
    };
    let file = model.file();
    let cells = written_in.visible_to(model, call);
    let holds_at_site = |spelling: &RuntimeSpelling| match site
        .and_then(|site| spelling.unbound_read(db, env, site))
    {
        Some((name, binding)) => Err(ReifiedInferenceError::NotAtRuntime(name, binding)),
        None => Ok(()),
    };

    let operands = specialization_operands(&call.func);
    let bare_call = BareGenericCall::of(db, model, call);
    let class = model.chain_receiver_type(&call.func)?.as_class_literal();
    if operands.len() == 1 {
        let min_version = match written_in {
            TypeParamCells::Lowered(min_version) => min_version,
            _ => None,
        };
        let takes_type_arguments = match &bare_call {
            Some(bare_call) => bare_call.takes_type_arguments(db, min_version),
            None => class.is_some(),
        };
        if !takes_type_arguments {
            return None;
        }
    }

    let argument_at = |index: usize| {
        let arguments = &call.arguments;
        arguments.args.get(index).or_else(|| {
            arguments
                .keywords
                .get(index.checked_sub(arguments.args.len())?)
                .map(|keyword| &keyword.value)
        })
    };
    let unpacks = call.arguments.args.iter().any(ast::Expr::is_starred_expr)
        || call
            .arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none());

    let row = |solved: &SolvedRow<'db>| {
        let callee = if operands.len() > 1 {
            let position = operands.iter().position(|operand| {
                operand
                    .inferred_type(model)
                    .is_some_and(|operand| match solved.callee {
                        SolvedCallee::Function(function) => operand == function,
                        SolvedCallee::Constructor(instance) => {
                            operand.to_instance_approximation(db, env) == Some(instance)
                        }
                    })
            });
            DistributedCallee::Operand(position.ok_or(ReifiedInferenceError::NoBinding)?)
        } else if let Some(bare_call) = &bare_call {
            let function = bare_call
                .functions()
                .exactly_one()
                .map_err(|_| ReifiedInferenceError::NoBinding)?;
            let (resolved, last_solved) =
                resolved_parameters(db, env, function, solved.specialization, cells)?;
            let rendered =
                rendered_type_arguments(db, env, file, &resolved, last_solved, site, cells)?;
            DistributedCallee::Specialized(bare_call.specialized(db, file, &rendered))
        } else {
            let class = class.ok_or(ReifiedInferenceError::NoBinding)?;
            let mut suffix = RuntimeSpelling::text("[");
            suffix.push(&constructor_specialization(
                db,
                env,
                file,
                class,
                solved.return_type,
                site,
                cells,
            )?);
            suffix.push_str("]");
            DistributedCallee::Specialized(Some(CallSpecialization {
                through_helper: false,
                suffix,
            }))
        };
        let tests = solved
            .arguments
            .iter()
            .map(|(index, alternative)| {
                let argument = argument_at(*index).ok_or(ReifiedInferenceError::NoBinding)?;
                let value = argument
                    .inferred_type(model)
                    .ok_or(ReifiedInferenceError::NoBinding)?;
                // the call this parameter is given by says which alternative it is, through a
                // type parameter the lowering declares for it
                if let Some(declared) = erased_union_parameter(db, env, file, argument) {
                    return if operands.len() > 1
                        || holds_for_erased_union(db, env, declared, solution.rows(db), *index)
                    {
                        Ok((*index, AlternativeTest::Value(ParametricIsPlan::Fold(true))))
                    } else {
                        Err(ReifiedInferenceError::Untestable(*alternative))
                    };
                }
                let plan = alternative_test(db, env, file, value, *alternative)?;
                for spelling in plan.spellings() {
                    holds_at_site(spelling)?;
                }
                Ok((*index, plan))
            })
            .collect::<Result<_, _>>()?;
        Ok(DistributedRow { tests, callee })
    };

    // every specialization of a function that erases its type arguments is the function
    if operands.len() > 1
        && let Some(Type::FunctionLiteral(function)) = operands[0].inferred_type(model)
        && !function.is_reified(db)
        && (function.forwarded_type_params(db).names.is_empty()
            || matches!(written_in, TypeParamCells::Lowered(Some(min_version))
                if !function.can_forward_at(db, min_version)))
    {
        return Some(Ok(vec![DistributedRow {
            tests: Vec::new(),
            callee: DistributedCallee::Operand(0),
        }]));
    }
    if unpacks && solution.rows(db).len() > 1 {
        return Some(Err(ReifiedInferenceError::NoBinding));
    }
    Some(solution.rows(db).iter().map(row).collect())
}

/// a call of generic functions that names no specialization, with its arguments as the inference
/// of the module left them
pub(crate) struct BareGenericCall<'a, 'db> {
    /// each callable the call may run, with what it was solved to where that is recorded for each
    callees: Vec<(CalledFunction<'db>, Option<CallSolution<'db>>)>,
    /// `None` when an argument is unpacked, so that which parameters it fills is not known
    pub(crate) arguments: Option<CallArguments<'a, 'db>>,
    /// the callee is looked up on something, a receiver or a module
    through_attribute: bool,
    /// the code the call is written in, which is what a spelling of it reads names from
    scope: Option<(ProgramFile<'db>, FileScopeId)>,
}

impl<'a, 'db> BareGenericCall<'a, 'db> {
    /// `call`, if it is a bare call of a function with its own type parameters. a classmethod
    /// is not one: its binding hides the function a specialization would be given to
    pub(crate) fn of(
        db: &'db dyn Db,
        model: &SemanticModel<'db>,
        call: &'a ast::ExprCall,
    ) -> Option<Self> {
        if names_type_arguments(db, model, &call.func) {
            return None;
        }
        let callee = model.chain_receiver_type(&call.func)?;
        let solution = model.call_solution(call);
        let callees = match (callee, solution) {
            (Type::ClassLiteral(_), _) => return None,
            (_, Some(CallSolution::PerCallee(solutions))) => solutions
                .callees(db)
                .iter()
                .map(|(called, specialization)| (*called, specialization.map(CallSolution::Solved)))
                .collect(),
            (Type::FunctionLiteral(_) | Type::BoundMethod(_), _) => {
                vec![(CalledFunction::direct(db, callee), solution)]
            }
            _ => callee
                .bindings(db, &model.program_environment())
                .called_functions(db)
                .into_iter()
                .map(|called| (called, solution))
                .collect(),
        };
        if callees.iter().all(|(called, _)| called.function.is_none()) {
            return None;
        }
        Some(Self {
            callees,
            arguments: Self::arguments(model, call),
            through_attribute: call.func.is_attribute_expr(),
            scope: semantic_index(db, model.program_file())
                .try_expression_scope_id(&*call.func)
                .map(|scope| (model.program_file(), scope)),
        })
    }

    pub(crate) fn functions(&self) -> impl Iterator<Item = FunctionType<'db>> {
        self.callees
            .iter()
            .filter_map(|(called, _)| called.function)
    }

    /// whether the call runs a function whose body needs its type arguments. one that only
    /// writes them into what it builds runs without them, and records none
    pub(crate) fn requires_type_arguments(&self, db: &'db dyn Db) -> bool {
        self.functions().any(|function| {
            function.is_unspecialized_reified(db)
                || function.is_unspecialized_forwarding(db)
                    && !function.forwarded_type_params(db).required.is_empty()
        })
    }

    /// whether the call runs a function that is given type arguments, see
    /// [`takes_type_arguments`]
    fn takes_type_arguments(&self, db: &'db dyn Db, min_version: Option<PythonVersion>) -> bool {
        self.functions()
            .any(|function| takes_type_arguments(db, function, min_version))
    }

    /// the type arguments the call gives whichever function it runs
    ///
    /// nothing in the call says which function that is, so they have to be the same for each that
    /// takes any
    fn type_arguments(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: File,
        site: Option<RuntimeSite<'db>>,
        min_version: Option<PythonVersion>,
        cells: TypeParamCells<'_, 'db>,
    ) -> Result<Vec<TypeArgument>, ReifiedInferenceError<'db>> {
        let mut given: Option<Vec<TypeArgument>> = None;
        for (called, solution) in &self.callees {
            let Some(function) = called
                .function
                .filter(|function| takes_type_arguments(db, *function, min_version))
            else {
                continue;
            };
            let (resolved, last_solved) =
                self.resolved_parameters(db, env, called.callee, function, *solution, cells)?;
            let rendered =
                rendered_type_arguments(db, env, file, &resolved, last_solved, site, cells)?;
            match &given {
                Some(given) if *given != rendered => {
                    return Err(ReifiedInferenceError::DifferentPerCallee);
                }
                _ => given = Some(rendered),
            }
        }
        Ok(given.unwrap_or_default())
    }

    /// the callee given the type arguments `rendered`, or `None` where everything defaults, so
    /// that the bare call is already correct
    fn specialized(
        &self,
        db: &'db dyn Db,
        file: File,
        rendered: &[TypeArgument],
    ) -> Option<CallSpecialization> {
        if rendered.is_empty() {
            return None;
        }
        // keyword fields are spelled after the positional arguments whatever their
        // declaration order: the wrapper binds them by name, not by slot
        let (fields, positional): (Vec<&TypeArgument>, Vec<&TypeArgument>) =
            rendered.iter().partition(|argument| argument.keyword);
        let parts = RuntimeSpelling::join(
            positional
                .into_iter()
                .chain(fields.iter().copied())
                .map(|argument| argument.text.clone()),
            ", ",
        );
        let through_instance = self
            .callees
            .iter()
            .all(|(called, _)| called.through_instance);
        // a method that only forwards is not bound to be what the receiver runs: an override may
        // forward nothing, and so be a plain method that takes no specialization. a function of
        // another file may be plain too: its `.py` was built on its own terms, for a target that
        // can't hold the cell or by a `by` that didn't forward. a reified callee has neither, which
        // `reified_override_error` and its own file's build reject. a type parameter the
        // transpiler made is one nobody wrote, so there an override is not checked for it either.
        // one of several callees may take no type arguments, or be called another way
        let through_helper = self.callees.iter().any(|(called, _)| {
            called.through_instance != through_instance
                || called.function.is_none_or(|function| {
                    let required = function.reified_type_params_requiring_argument(db);
                    (!function.is_unspecialized_reified(db)
                        || (!required.is_empty()
                            && required.iter().all(|name| is_synthesized_type_param(name))))
                        && (self.callees.len() > 1
                            || self.through_attribute
                            || through_instance
                            || function.file(db) != file)
                })
        });
        let (open, close) = if through_helper {
            (", ", ")")
        } else if fields.is_empty() {
            ("[", "]")
        } else {
            (".__getitem__(", ")")
        };
        let mut injected = RuntimeSpelling::default();
        if through_instance && !through_helper {
            injected.push_str(".__call__");
        }
        injected.push_str(open);
        injected.push(&parts);
        injected.push_str(close);
        Some(CallSpecialization {
            through_helper,
            suffix: injected,
        })
    }

    /// what the call solves the type parameters of `function` to, which it runs through `callee`
    fn resolved_parameters(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        callee: Type<'db>,
        function: FunctionType<'db>,
        solution: Option<CallSolution<'db>>,
        cells: TypeParamCells<'_, 'db>,
    ) -> Result<(Vec<ResolvedParameter<'db, 'db>>, Option<usize>), ReifiedInferenceError<'db>> {
        let arguments = self
            .arguments
            .as_ref()
            .ok_or(ReifiedInferenceError::NoBinding)?;
        // what inference solved the call to, the expected type included, is what the rest of the
        // program takes the value to be: `y: Box[object] = make(1)` is a `make[object]`. inference
        // leaves out a solution that substitutes nothing, so only the arguments can say more
        let specialization = match solution {
            Some(CallSolution::Solved(specialization)) => Some(specialization),
            Some(CallSolution::Distributed(_)) => return Err(ReifiedInferenceError::NoBinding),
            // binding the call again rejects an argument that is converted, as the `1` of
            // `kind(1)` for `def kind[T](t: T?)` is, which is not assignable to `1??`. the
            // solution is read from the one overload either way, as the conversion's own parameter
            // types are (see `conversions::call_parameter_types`), and a call the checker rejects
            // is never run
            Some(CallSolution::PerCallee(_) | CallSolution::Unbound) | None => {
                let mut bindings = callee.bindings(db, env);
                // a call in the body of the function it calls solves an occurrence of its own
                if let Some((file, scope)) = self.scope {
                    bindings = bindings.with_call_site_scope(scope.to_scope_id(db, file));
                }
                let checked = bindings.match_parameters(db, env, arguments).check_types(
                    db,
                    env,
                    &ConstraintSetBuilder::new(),
                    arguments,
                    TypeContext::default(),
                    &[],
                );
                let bindings = match checked {
                    Ok(bindings) => bindings,
                    Err(error) => error.into_bindings(),
                };
                bindings
                    .single_element()
                    .and_then(|callable| callable.overloads().iter().exactly_one().ok())
                    .ok_or(ReifiedInferenceError::NoBinding)?
                    .merged_specialization(db, env)
            }
        };
        resolved_parameters(db, env, function, specialization, cells)
    }

    fn arguments(
        model: &SemanticModel<'db>,
        call: &'a ast::ExprCall,
    ) -> Option<CallArguments<'a, 'db>> {
        let positional = call.arguments.args.iter().map(|argument| {
            (!argument.is_starred_expr())
                .then(|| Some((Argument::Positional, Some(argument.inferred_type(model)?))))
                .flatten()
        });
        let keywords = call.arguments.keywords.iter().map(|keyword| {
            let name = keyword.arg.as_ref()?;
            Some((
                Argument::Keyword(name.as_str()),
                Some(keyword.value.inferred_type(model)?),
            ))
        });
        // the call is written in the source, so it is read as the checker read it: a
        // conversion at one of its arguments solves the type variables the same way
        positional
            .chain(keywords)
            .collect::<Option<CallArguments<'a, 'db>>>()
            .map(|arguments| arguments.read_from(model.file()))
    }
}

/// whether `callee` is written with its type arguments, as `f[int]` is. a subscript of a value that
/// is not itself generic, `handlers[0]`, is where the callee is found
pub(crate) fn names_type_arguments<'db>(
    db: &'db dyn Db,
    model: &SemanticModel<'db>,
    callee: &ast::Expr,
) -> bool {
    matches!(callee, ast::Expr::Subscript(subscript)
        if model
            .chain_receiver_type(&subscript.value)
            .is_some_and(|value| GenericUse::of(db, value).is_some()))
}

/// the function a call of `callee` runs, if a specialization could be given to it
pub(crate) fn generic_call_target<'db>(
    db: &'db dyn Db,
    callee: Type<'db>,
) -> Option<FunctionType<'db>> {
    match callee {
        Type::FunctionLiteral(function) => (!function.is_classmethod(db)).then_some(function),
        Type::BoundMethod(method) if !method.binds_classmethod(db) => method.function(db),
        _ => None,
    }
}

/// whether calling a value of type `ty` runs a reified function that is still to be given its type
/// arguments, so that the value is not a callable to code that does not know of them
pub(crate) fn awaits_type_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    match ty {
        Type::FunctionLiteral(_) | Type::BoundMethod(_) => generic_call_target(db, ty)
            .is_some_and(|function| function.is_unspecialized_reified(db)),
        Type::NominalInstance(_) | Type::ProtocolInstance(_) | Type::NewTypeInstance(_) => ty
            .member_lookup_with_policy(
                db,
                env,
                "__call__",
                MemberLookupPolicy::NO_INSTANCE_FALLBACK,
            )
            .place
            .ignore_possibly_undefined()
            .is_some_and(|call| {
                matches!(call, Type::FunctionLiteral(_) | Type::BoundMethod(_))
                    && awaits_type_arguments(db, env, call)
            }),
        Type::TypeVar(typevar) => match typevar.typevar(db).bound_or_constraints(db, env) {
            Some(TypeVarBoundOrConstraints::UpperBound(bound)) => {
                awaits_type_arguments(db, env, bound)
            }
            Some(TypeVarBoundOrConstraints::Constraints(constraints)) => constraints
                .elements(db)
                .iter()
                .any(|constraint| awaits_type_arguments(db, env, *constraint)),
            None => false,
        },
        _ => false,
    }
}

/// which function type parameters a spelling may name, as the runtime cell holding the type
/// argument
#[derive(Clone, Copy)]
pub(crate) enum TypeParamCells<'a, 'db> {
    /// those the function's source reifies, which is all there is to ask about while the
    /// module is being inferred: what a body forwards is decided from that inference
    Written,
    /// those the lowering makes cells of, a type parameter the body forwards included. at a
    /// target version, only where that target can hold the cell; without one, wherever the
    /// program ends up being lowered for
    Lowered(Option<PythonVersion>),
    /// every function type parameter, recording each one read. this is how
    /// [`forwarded_type_params`] finds what a call would need
    Assumed(&'a RefCell<Vec<BoundTypeVarInstance<'db>>>),
    /// those of `cells` that the code in `scope` can read: a spelling names a cell by its
    /// name, so a nearer binding of that name is what it would read instead
    ///
    /// ```by
    /// def f[T](t: T) -> object:
    ///     def inner(T: int) -> object:
    ///         return Box(t)  # `Box[T]` here would be a `Box[<the int>]`
    ///     return inner(1)
    /// ```
    Visible {
        cells: &'a TypeParamCells<'a, 'db>,
        file: ProgramFile<'db>,
        scope: FileScopeId,
    },
    /// those the source reifies, in a spelling of a type written in place of a name in the code
    /// of `scope`. a class is read by what names it there, rather than by a name of the module's
    /// own ([`spell_class_name`]). with the version the program runs for, a subscript the runtime
    /// may refuse goes through the helper that asks it. a test has answered that already, and
    /// has no version to ask with
    WrittenIn {
        file: ProgramFile<'db>,
        scope: FileScopeId,
        min_version: Option<PythonVersion>,
    },
}

impl<'a, 'db> TypeParamCells<'a, 'db> {
    fn has_cell(self, db: &'db dyn Db, bound_typevar: BoundTypeVarInstance<'db>) -> bool {
        match self {
            Self::Written => is_reified_function_typevar(db, bound_typevar),
            Self::Lowered(min_version) => {
                is_reified_function_typevar(db, bound_typevar)
                    || typevar_function_scope(db, bound_typevar).is_some_and(|scope| {
                        forwarded_type_params(db, scope)
                            .names
                            .contains(bound_typevar.name(db))
                            && min_version
                                .is_none_or(|version| target_can_forward(db, scope, version))
                    })
            }
            Self::Assumed(reads) => {
                let is_function_parameter = matches!(
                    bound_typevar.binding_context(db),
                    BindingContext::Definition(definition)
                        if matches!(definition.kind(db), DefinitionKind::Function(_))
                );
                if is_function_parameter {
                    reads.borrow_mut().push(bound_typevar);
                }
                is_function_parameter
            }
            Self::Visible { cells, file, scope } => {
                !type_param_hidden_at(db, bound_typevar, file, scope)
                    && cells.has_cell(db, bound_typevar)
            }
            Self::WrittenIn { file, scope, .. } => {
                !type_param_hidden_at(db, bound_typevar, file, scope)
                    && is_reified_function_typevar(db, bound_typevar)
            }
        }
    }

    /// these cells, as the code `call` is written in can read them
    fn visible_to(&'a self, model: &SemanticModel<'db>, call: &ast::ExprCall) -> Self {
        let file = model.program_file();
        match semantic_index(model.db(), file).try_expression_scope_id(&*call.func) {
            Some(scope) => Self::Visible {
                cells: self,
                file,
                scope,
            },
            None => *self,
        }
    }
}

/// whether the name of `bound_typevar` reads something other than its type parameter in the
/// code of `scope`
fn type_param_hidden_at<'db>(
    db: &'db dyn Db,
    bound_typevar: BoundTypeVarInstance<'db>,
    file: ProgramFile<'db>,
    scope: FileScopeId,
) -> bool {
    let Some(body) = typevar_function_scope(db, bound_typevar) else {
        return false;
    };
    let index = semantic_index(db, file);
    let own_scope = index.parent_scope_id(body.file_scope_id(db));
    let name = bound_typevar.name(db);
    index
        .ancestor_scopes(scope)
        // a class body's bindings are seen by the code written directly in it, and by nothing
        // nested inside that
        .filter(|(id, ancestor)| *id == scope || ancestor.kind() != ScopeKind::Class)
        .find(|(id, _)| {
            index
                .place_table(*id)
                .symbol_by_name(name)
                .is_some_and(Symbol::is_bound)
        })
        .is_some_and(|(id, _)| Some(id) != own_scope)
}

/// the body scope of the function that binds `bound_typevar`
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn typevar_function_scope<'db>(
    db: &'db dyn Db,
    bound_typevar: BoundTypeVarInstance<'db>,
) -> Option<ScopeId<'db>> {
    let BindingContext::Definition(definition) = bound_typevar.binding_context(db) else {
        return None;
    };
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return None;
    };
    let file = definition.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    Some(
        semantic_index(db, file)
            .node_scope(NodeWithScopeRef::Function(function.node(&module)))
            .to_scope_id(db, file),
    )
}

/// a forwarded type parameter is a pep 695 closure cell, so the generated python keeps the
/// native parameter list of the function with this body: python 3.12's syntax, or 3.13's when
/// a parameter has a default. a declared `reified` is a hard error below those; a forwarded
/// parameter is best-effort, and the function just stays erased
pub(crate) fn target_can_forward<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
    min_version: PythonVersion,
) -> bool {
    min_version
        >= if type_params_have_default(db, scope) {
            PythonVersion::PY313
        } else {
            PythonVersion::PY312
        }
}

/// whether a type parameter of the function with this body scope has a pep 696 default
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn type_params_have_default<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> bool {
    let module = parsed_module(db, scope.python_file(db)).load(db);
    scope
        .node(db)
        .expect_function()
        .node(&module)
        .type_params
        .as_deref()
        .is_some_and(|params| params.iter().any(|param| param.default().is_some()))
}

/// the type parameters of a function that nothing in its source reifies but that its body
/// forwards: a construction or a bare call in it solves to a specialization mentioning one, so
/// the value that specialization is recorded on, or the callee it is handed to, needs the type
/// argument at runtime
///
/// ```by
/// def f[T](t: T) -> object:
///     return A(t)          # `A[T](t)`, which needs `T`'s value
/// ```
///
/// this reads the inference of the body, so nothing inference asks may depend on it. that is
/// the reason for `TypeParamCells`, and the reason a bare call and a reified construction
/// are checked in `runtime_reads` instead of as they are inferred. it is a
/// fixed point over the call graph, starting from nothing: a parameter is added only by
/// what a callee already forwards, so it only grows
#[derive(Debug, Default, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub struct ForwardedTypeParams {
    /// every one, in declaration order
    pub names: Box<[Name]>,
    /// those whose value something *reads*, rather than only records: a reified class, or a
    /// callee that requires it. a call must then supply them, as it must for a declared
    /// `reified`. the rest are best-effort, as a bare construction is: a call the solver has
    /// no spelling for leaves the parameter's cell as it was and records nothing useful
    pub required: Box<[Name]>,
}

impl ForwardedTypeParams {
    fn requires(&self, name: &Name) -> bool {
        self.required.contains(name)
    }

    /// the parameters a call may leave out
    pub fn optional(&self) -> impl Iterator<Item = &Name> {
        self.names.iter().filter(|name| !self.requires(name))
    }
}

#[salsa::tracked(
    returns(ref),
    cycle_initial=|_, _, _, _| ForwardedTypeParams::default(),
    heap_size=ruff_memory_usage::heap_size
)]
pub(crate) fn forwarded_type_params<'db>(
    db: &'db dyn Db,
    scope: ScopeId<'db>,
) -> ForwardedTypeParams {
    let source_type = scope.file(db).source_type(db);
    if !source_type.is_basedpython() || source_type.is_stub() {
        return ForwardedTypeParams::default();
    }
    let module = parsed_module(db, scope.python_file(db)).load(db);
    let NodeWithScopeKind::Function(function) = scope.node(db) else {
        return ForwardedTypeParams::default();
    };
    let function = function.node(&module);
    let candidates = crate::reified::forwardable_type_param_names(function);
    if candidates.is_empty() {
        return ForwardedTypeParams::default();
    }
    let written = crate::reified::reified_type_param_names(source_type, function);
    let file = scope.program_file(db);
    let definition = semantic_index(db, file).expect_single_definition(db, function);
    let model = SemanticModel::new(db, file);
    let env = ProgramEnvironment::from_file(file);
    let mut forwarded = ForwardedCalls {
        db,
        env: &env,
        file: scope.file(db),
        model: &model,
        definition,
        names: FxHashSet::default(),
        required: FxHashSet::default(),
    };
    forwarded.visit_body(&function.body);
    let of = |set: &FxHashSet<Name>| {
        candidates
            .iter()
            .filter(|name| set.contains(*name) && !written.contains(*name))
            .cloned()
            .collect()
    };
    ForwardedTypeParams {
        names: of(&forwarded.names),
        required: of(&forwarded.required),
    }
}

/// walks a function's body for what its calls need of its own type parameters
struct ForwardedCalls<'a, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    file: File,
    model: &'a SemanticModel<'db>,
    definition: Definition<'db>,
    names: FxHashSet<Name>,
    required: FxHashSet<Name>,
}

impl ForwardedCalls<'_, '_> {
    fn call(&mut self, call: &ast::ExprCall) {
        let (db, env, file, model) = (self.db, self.env, self.file, self.model);
        let reads = RefCell::new(Vec::new());
        let cells = TypeParamCells::Assumed(&reads);
        let Some(callee) = model.chain_receiver_type(&call.func) else {
            return;
        };
        let distributed =
            distributed_call_rows(db, env, model, call, None, cells).map(|rows| rows.is_ok());
        let required = if let Some(class_literal) = callee.as_class_literal() {
            let Some(constructed) = call.inferred_type(model) else {
                return;
            };
            let visible = cells.visible_to(model, call);
            if !distributed.unwrap_or_else(|| {
                constructor_specialization(db, env, file, class_literal, constructed, None, visible)
                    .is_ok()
            }) {
                return;
            }
            class_literal
                .as_static()
                .is_some_and(|class| class.inherits_reification(db))
        } else if let Some(bare_call) = BareGenericCall::of(db, model, call) {
            if !bare_call.takes_type_arguments(db, None) {
                return;
            }
            if !distributed.unwrap_or_else(|| {
                inferred_call_type_arguments(db, env, file, &bare_call, None, cells).is_ok()
            }) {
                return;
            }
            bare_call.requires_type_arguments(db)
        } else {
            return;
        };
        for bound_typevar in reads.into_inner() {
            if matches!(
                bound_typevar.binding_context(db),
                BindingContext::Definition(definition) if definition == self.definition
            ) {
                let name = bound_typevar.name(db);
                self.names.insert(name.clone());
                if required {
                    self.required.insert(name.clone());
                }
            }
        }
    }
}

impl<'ast> Visitor<'ast> for ForwardedCalls<'_, '_> {
    fn visit_annotation(&mut self, _expr: &'ast ast::Expr) {}
    fn visit_type_params(&mut self, _type_params: &'ast ast::TypeParams) {}

    fn visit_stmt(&mut self, stmt: &'ast ast::Stmt) {
        if !matches!(stmt, ast::Stmt::TypeAlias(_)) {
            walk_stmt(self, stmt);
        }
    }

    fn visit_expr(&mut self, expr: &'ast ast::Expr) {
        if let ast::Expr::Call(call) = expr
            && !names_type_arguments(self.db, self.model, &call.func)
        {
            self.call(call);
        }
        walk_expr(self, expr);
    }
}

/// each type parameter `function` declares with the value the call's solved `specialization` gives it,
/// and the position of the last one the arguments solved
fn resolved_parameters<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
    specialization: Option<Specialization<'db>>,
    cells: TypeParamCells<'_, 'db>,
) -> Result<(Vec<ResolvedParameter<'db, 'db>>, Option<usize>), ReifiedInferenceError<'db>> {
    let signature = function.signature(db);
    let generic_context = signature
        .overloads
        .first()
        .and_then(|overload| overload.generic_context)
        .ok_or(ReifiedInferenceError::NoBinding)?;

    let mut last_solved = None;
    let mut resolved: Vec<ResolvedParameter<'db, 'db>> =
        Vec::with_capacity(generic_context.len(db));
    let written = generic_context
        .variables(db)
        .enumerate()
        .filter(|(_, bound_typevar)| bound_typevar.typevar(db).takes_type_argument(db));
    for (index, bound_typevar) in written {
        let typevar = bound_typevar.typevar(db);
        // the receiver's type is one of the signature's type variables, and none of the type
        // parameters the function declares
        if typevar.is_self(db) {
            continue;
        }
        let kind = ParameterKind::of(typevar.kind(db));
        let solution = specialization
            .and_then(|specialization| specialization.get_same_parameter(db, bound_typevar))
            .filter(|ty| kind.is_solution(db, env, *ty, cells));
        if solution.is_some() {
            last_solved = Some(resolved.len());
        }
        resolved.push(ResolvedParameter {
            name: typevar.name(db),
            value: solution.or_else(|| typevar.default_type(db, env)),
            kind,
            keyword_only: generic_context.type_param_kind(db, index)
                == ast::TypeParamKind::KeywordOnly,
        });
    }

    // a parameter may stay valueless only when nothing depends on it: an
    // erased parameter outside the injected prefix. a reified parameter
    // without a default always needs a value, and a hole inside the prefix
    // cannot be spelled positionally
    let must_have_value = function.reified_type_params_requiring_argument(db);
    let forwarded = function.forwarded_type_params(db);
    for (index, parameter) in resolved.iter().enumerate() {
        if parameter.value.is_none()
            && (last_solved.is_some_and(|last| index < last)
                || must_have_value.contains(parameter.name)
                || forwarded.requires(parameter.name))
        {
            return Err(ReifiedInferenceError::Unsolved(parameter.name.clone()));
        }
    }
    Ok((resolved, last_solved))
}

/// The rendered runtime spellings to inject, in declaration order, from what the
/// call solved its parameters to.
///
/// Only the prefix up to the *last argument-solved* type parameter is
/// rendered: trailing parameters that fall back to their pep 696 default
/// need no injection — the wrapper reads defaults off `__type_params__` at
/// runtime — so their defaults never need a spelling. An empty result means
/// the bare call is legal exactly as written (everything defaults).
fn rendered_type_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    resolved: &[ResolvedParameter<'db, 'db>],
    last_solved: Option<usize>,
    site: Option<RuntimeSite<'db>>,
    cells: TypeParamCells<'_, 'db>,
) -> Result<Vec<TypeArgument>, ReifiedInferenceError<'db>> {
    let Some(last_solved) = last_solved else {
        return Ok(Vec::new());
    };

    resolved[..=last_solved]
        .iter()
        .map(|parameter| {
            let ty = parameter
                .value
                .ok_or_else(|| ReifiedInferenceError::Unsolved(parameter.name.clone()))?;
            let solution = ty.promote_keeping_literals_in(db, env, file);
            let text = parameter
                .kind
                .spelling(db, env, file, solution, cells)
                .ok_or_else(|| {
                    ReifiedInferenceError::Unspellable(parameter.name.clone(), solution)
                })?;
            if let Some(site) = site
                && let Some((name, binding)) = text.unbound_read(db, env, site)
            {
                return Err(ReifiedInferenceError::NotAtRuntime(name, binding));
            }
            // a keyword-only parameter is given by name, which an override keeps where it may
            // move it
            if parameter.keyword_only && !text.is_empty() {
                let mut named = RuntimeSpelling::text(format!("{}=", parameter.name));
                named.push(&text);
                return Ok(TypeArgument {
                    text: named,
                    keyword: true,
                });
            }
            Ok(TypeArgument {
                text,
                keyword: parameter.kind == ParameterKind::KeywordPack,
            })
        })
        // a variadic or pack that absorbed nothing spells as nothing — it
        // occupies no slot in the injected list, exactly as the wrapper binds it
        .filter(|argument| !matches!(argument, Ok(argument) if argument.text.is_empty()))
        .collect()
}

/// one rendered argument of an injected specialization
#[derive(PartialEq, Eq)]
pub(crate) struct TypeArgument {
    /// the spelling of this argument — `int`, the comma-joined run of a
    /// `*Ts`, or the `foo=int, bar=str` fields of a `**Kwargs` pack
    text: RuntimeSpelling,
    /// whether the text is keyword-spelled, and so cannot go in a subscript
    keyword: bool,
}

/// a type parameter paired with the value the call solved it to
struct ResolvedParameter<'db, 'name> {
    name: &'name Name,
    value: Option<Type<'db>>,
    kind: ParameterKind,
    /// written after a bare `*`, so it is given by name
    keyword_only: bool,
}

/// how many arguments a type parameter stands for, and how they are spelled
#[derive(Clone, Copy, Eq, PartialEq)]
enum ParameterKind {
    /// a plain `T` — exactly one positional argument
    Single,
    /// a `*Ts` — the run of positional arguments it absorbs
    Variadic,
    /// a `**Kwargs` — the keyword fields it binds
    KeywordPack,
}

impl ParameterKind {
    fn of(kind: TypeVarKind) -> Self {
        if kind.is_typevartuple() {
            Self::Variadic
        } else if kind.is_keyword_variadic() {
            Self::KeywordPack
        } else {
            Self::Single
        }
    }

    /// whether the solver's answer for a parameter of this kind is one the
    /// call site can be specialized with. a run or a pack whose shape is not
    /// statically known is what the solver leaves behind when it could not
    /// determine it at all, which is "unsolved", not "solved to anything"
    fn is_solution<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
        cells: TypeParamCells<'_, 'db>,
    ) -> bool {
        match self {
            Self::Single => is_solution(db, ty, cells),
            Self::Variadic => variadic_elements(db, env, ty).is_some(),
            Self::KeywordPack => ty.keyword_pack_fields(db).is_some(),
        }
    }

    /// the spelling of this parameter's value, or the empty spelling when it
    /// stands for no arguments at all
    fn spelling<'db>(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: File,
        ty: Type<'db>,
        cells: TypeParamCells<'_, 'db>,
    ) -> Option<RuntimeSpelling> {
        let fields = match self {
            Self::Single => return spell_type(db, env, file, ty, cells),
            Self::Variadic => {
                let spellings = variadic_elements(db, env, ty)?
                    .into_iter()
                    .map(|element| {
                        spell_type(
                            db,
                            env,
                            file,
                            element.promote_keeping_literals_in(db, env, file),
                            cells,
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                return Some(RuntimeSpelling::join(spellings, ", "));
            }
            Self::KeywordPack => ty.keyword_pack_fields(db)?,
        };
        let spellings = fields
            .into_iter()
            .map(|(name, field)| {
                let mut spelling = RuntimeSpelling::text(format!("{name}="));
                spelling.push(&spell_type(
                    db,
                    env,
                    file,
                    field.promote_keeping_literals_in(db, env, file),
                    cells,
                )?);
                Some(spelling)
            })
            .collect::<Option<Vec<_>>>()?;
        Some(RuntimeSpelling::join(spellings, ", "))
    }
}

/// the run of type arguments a `*Ts` parameter stands for — the elements of
/// the tuple that is its value
fn variadic_elements<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<Vec<Type<'db>>> {
    let Type::NominalInstance(instance) = ty else {
        return None;
    };
    match instance.tuple_spec(db, env)?.into_owned() {
        Tuple::Fixed(elements) => Some(elements.elements_slice().to_vec()),
        Tuple::Variable(_) => None,
    }
}

/// whether the solver produced an actual answer for a type parameter — a
/// dynamic type means "nothing to reify", and so does a typevar with no
/// runtime cell behind it. a *reified* typevar does have one, so it counts
fn is_solution<'db>(db: &'db dyn Db, ty: Type<'db>, cells: TypeParamCells<'_, 'db>) -> bool {
    match ty {
        Type::Dynamic(_) | Type::Never => false,
        // a reified type parameter is a live runtime cell holding its type
        // argument, so a call that solves to one is answerable by forwarding
        // that cell (`f(data)` inside a reified caller becomes `f[T](data)`).
        // the cell is in scope by construction: the solver only reaches it
        // through an argument whose type mentions it
        Type::TypeVar(bound_typevar) => cells.has_cell(db, bound_typevar),
        _ => true,
    }
}

/// A python expression that evaluates, in `file`'s module scope, to the
/// runtime object denoted by `ty` — or `None` when there is no such spelling.
fn runtime_spelling<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<RuntimeSpelling> {
    spell_type(db, env, file, ty, TypeParamCells::Written)
}

/// [`runtime_spelling`], reading the type parameters `cells` holds
fn spell_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
    cells: TypeParamCells<'_, 'db>,
) -> Option<RuntimeSpelling> {
    if ty.is_none(db) {
        return Some(RuntimeSpelling::text("None"));
    }
    match ty {
        Type::NominalInstance(instance) => {
            spell_class_with(db, env, file, instance.class(db, env), cells)
        }
        // a reified type parameter spells as its own name: pep 695 compiles it
        // into the enclosing function's closure, and the `generic` wrapper fills
        // that cell with the type argument, so the name evaluates to the type
        Type::TypeVar(bound_typevar) if cells.has_cell(db, bound_typevar) => {
            Some(RuntimeSpelling::text(bound_typevar.name(db).as_str()))
        }
        Type::Restricted(restricted) if restricted.modifier(db) == TypeModifier::Final => {
            spell_type(db, env, file, restricted.type_argument(db), cells)
        }
        Type::LiteralValue(literal) => {
            match literal_value_spelling(db, env, file, literal, cells) {
                LiteralValueSpelling::Value(value) => Some(
                    RuntimeSpelling::literal(&value).telling(told_classes_of_type(db, env, ty)),
                ),
                LiteralValueSpelling::Type(spelling) => {
                    Some(spelling.telling(told_classes_of_type(db, env, ty)))
                }
                LiteralValueSpelling::Unknown => None,
                LiteralValueSpelling::NotRecordable => {
                    spell_type(db, env, file, literal.fallback_instance(db, env), cells)
                }
            }
        }
        Type::Union(union) => Some(RuntimeSpelling::join(
            union
                .elements(db)
                .iter()
                .map(|element| spell_type(db, env, file, *element, cells))
                .collect::<Option<Vec<_>>>()?,
            " | ",
        )),
        Type::NewTypeInstance(newtype) => Some(
            spell_new_type_name(db, env, file, newtype, cells)?
                .telling(told_classes_of_type(db, env, ty)),
        ),
        Type::KnownInstance(KnownInstanceType::Sentinel(sentinel)) => {
            spell_sentinel_name(db, env, file, sentinel, cells)
        }
        _ => None,
    }
}

/// the name that holds the object `NewType(...)` made where `cells` says the spelling is written,
/// a `NewType` having no module path a class would be found by
fn spell_new_type_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    newtype: NewType<'db>,
    cells: TypeParamCells<'_, 'db>,
) -> Option<RuntimeSpelling> {
    spell_name_holding(db, env, file, newtype.name(db), cells, |ty| {
        matches!(
            ty,
            Type::KnownInstance(KnownInstanceType::NewType(held))
                if held.definition(db) == newtype.definition(db)
        )
    })
}

/// the name that holds the sentinel where `cells` says the spelling is written, a sentinel, like
/// a `NewType`, being an object its module binds to a name rather than a class
fn spell_sentinel_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    sentinel: SentinelInstance<'db>,
    cells: TypeParamCells<'_, 'db>,
) -> Option<RuntimeSpelling> {
    spell_name_holding(db, env, file, sentinel.name(db), cells, |ty| {
        matches!(
            ty,
            Type::KnownInstance(KnownInstanceType::Sentinel(held))
                if held.is_same_sentinel(db, sentinel)
        )
    })
}

/// `name`, provided that where `cells` says the spelling is written it is bound to an object
/// `holds_it` accepts: the module global of that name where no scope is given
fn spell_name_holding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    name: &Name,
    cells: TypeParamCells<'_, 'db>,
    holds_it: impl Fn(Type<'db>) -> bool,
) -> Option<RuntimeSpelling> {
    if let TypeParamCells::WrittenIn {
        file: written_in,
        scope,
        ..
    } = cells
    {
        let bound = name_bound_at(db, written_in, scope, name)?;
        return holds_it(bound.ty).then(|| {
            if bound.in_global_scope {
                RuntimeSpelling::global(db, file, name)
            } else {
                RuntimeSpelling::text(name.as_str())
            }
        });
    }
    let global = global_symbol(db, env.program_file_of(db, file), name)
        .place
        .ignore_possibly_undefined()?;
    holds_it(global).then(|| RuntimeSpelling::global(db, file, name))
}

/// what the runtime can say about the value a literal type holds
enum LiteralValueSpelling {
    /// the value, as a python expression
    Value(RuntimeSpelling),
    /// a literal type of more than one value that the runtime has an object for, as the python
    /// expression that makes it: a range is `_by_int_range(start, stop)`
    Type(RuntimeSpelling),
    /// an enum member whose class has no spelling where the expression is written
    Unknown,
    /// a type the runtime has no way of telling apart from its class: a `float` or `complex`,
    /// whose equality does not decide the type (`0.0 == -0.0`), or `LiteralString` and a
    /// template literal type, which are not one value at all
    NotRecordable,
}

fn literal_value_spelling<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    literal: LiteralValueType<'db>,
    cells: TypeParamCells<'_, 'db>,
) -> LiteralValueSpelling {
    LiteralValueSpelling::Value(match literal.kind() {
        LiteralValueTypeKind::Bool(value) => {
            RuntimeSpelling::text(if value { "True" } else { "False" })
        }
        LiteralValueTypeKind::Int(value) => RuntimeSpelling::text(value.as_i64().to_string()),
        LiteralValueTypeKind::String(value) => RuntimeSpelling::string(value.value(db)),
        LiteralValueTypeKind::Bytes(value) => RuntimeSpelling::bytes(value.value(db)),
        LiteralValueTypeKind::Enum(member) => {
            let Some(mut class) = spell_class_name(db, env, file, member.enum_class(db), cells)
            else {
                return LiteralValueSpelling::Unknown;
            };
            class.push_str(&format!(".{}", member.name(db)));
            class
        }
        LiteralValueTypeKind::LiteralString
        | LiteralValueTypeKind::Float(_)
        | LiteralValueTypeKind::Complex(_)
        | LiteralValueTypeKind::Template(_) => return LiteralValueSpelling::NotRecordable,
        LiteralValueTypeKind::IntRange(range) => {
            let interval = range.interval(db);
            return LiteralValueSpelling::Type(RuntimeSpelling::int_range(
                interval.lower(),
                interval.stop(),
            ));
        }
    })
}

fn spell_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    class: ClassType<'db>,
) -> Option<RuntimeSpelling> {
    spell_class_with(db, env, file, class, TypeParamCells::Written)
}

fn spell_class_with<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    class: ClassType<'db>,
    cells: TypeParamCells<'_, 'db>,
) -> Option<RuntimeSpelling> {
    match class {
        ClassType::NonGeneric(literal) => spell_class_name(db, env, file, literal, cells),
        ClassType::Generic(alias) => {
            let origin = alias.origin(db);
            let name = spell_class_name(db, env, file, origin, cells)?;
            spell_specialization_of(db, env, file, name, alias, cells)
        }
    }
}

/// the specialization `alias` of the class the expression `name` evaluates to
fn spell_specialization_of<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    mut name: RuntimeSpelling,
    alias: GenericAlias<'db>,
    cells: TypeParamCells<'_, 'db>,
) -> Option<RuntimeSpelling> {
    let origin = alias.origin(db);
    // a protocol member typed `range`, or a type argument solved to it, is `range[int]`, and is
    // spelled `range`. a subscript of it written as a type is lowered to the class too
    // (`ClassSubscriptPass`), so a value and a test agree however each was written
    if is_its_unsubscriptable_class(db, env, alias) {
        return Some(name);
    }
    let mut arguments =
        spell_specialization_arguments(db, env, file, origin, alias.specialization(db), cells)
            .ok()?;
    // `V[()]` with `class V[*Ts]` takes no arguments at all, which a subscript writes as the
    // empty tuple: python reads `V[()]` as a subscript of no arguments
    if arguments.is_empty() {
        if !origin
            .generic_context(db)
            .is_some_and(|context| empty_slice_spells_an_empty_run(db, context))
        {
            return None;
        }
        arguments = RuntimeSpelling::text("()");
    }
    let class = Type::ClassLiteral(origin);
    if crate::types::subscript::subscript_calls_the_class(db, env, class) {
        return Some(RuntimeSpelling::helper_subscript(
            SpellingHelper::Specialization,
            &name,
            &arguments,
        ));
    }
    if let TypeParamCells::WrittenIn {
        min_version: Some(min_version),
        ..
    } = cells
        && class_subscript_is_unattested(db, env, class, min_version)
    {
        return Some(RuntimeSpelling::helper_subscript(
            SpellingHelper::Subscript,
            &name,
            &arguments,
        ));
    }
    name.push_str("[");
    name.push(&arguments);
    name.push_str("]");
    Some(name)
}

/// the expression that evaluates to `literal` where `cells` says the spelling is written
fn spell_class_name<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    literal: ClassLiteral<'db>,
    cells: TypeParamCells<'_, 'db>,
) -> Option<RuntimeSpelling> {
    let TypeParamCells::WrittenIn {
        file: written_in,
        scope,
        ..
    } = cells
    else {
        return spell_class_literal(db, env, file, literal);
    };
    let name = literal.name(db);
    match name_bound_at(db, written_in, scope, name) {
        Some(bound) => {
            if bound.ty.as_class_literal() == Some(literal) {
                return Some(if bound.in_global_scope {
                    RuntimeSpelling::global(db, file, name)
                } else {
                    RuntimeSpelling::text(name.as_str())
                });
            }
        }
        None => {
            if builtins_symbol(db, env, name)
                .place
                .ignore_possibly_undefined()
                .and_then(Type::as_class_literal)
                == Some(literal)
            {
                return Some(RuntimeSpelling::builtin(name));
            }
        }
    }
    spell_class_path(db, env, written_in, literal)
}

/// what the nearest scope around `scope` that binds `name` binds it to, every binding of it there
/// counted: where a scope ends says nothing of a function that ends by returning
struct NameBoundAt<'db> {
    ty: Type<'db>,
    in_global_scope: bool,
}

fn name_bound_at<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    scope: FileScopeId,
    name: &str,
) -> Option<NameBoundAt<'db>> {
    let index = semantic_index(db, file);
    let (found, _) = index.visible_ancestor_scopes(scope).find(|(ancestor, _)| {
        ty_python_core::place_table(db, ancestor.to_scope_id(db, file))
            .symbol_by_name(name)
            .is_some_and(Symbol::is_bound)
    })?;
    let scope = found.to_scope_id(db, file);
    Some(NameBoundAt {
        ty: crate::place::symbol(
            db,
            scope,
            name,
            crate::place::ConsideredDefinitions::AllReachable,
        )
        .place
        .ignore_possibly_undefined()?,
        in_global_scope: found == FileScopeId::global(),
    })
}

/// `literal` as reached from the top of the file it is in, or through the module it is in when
/// that is another file, which the program has already imported if it holds a type made of it.
/// a class local to a function has no such path, and a `private` one of another module is emitted
/// under a name that module decides. what a stub declares may be in no module at runtime
fn spell_class_path<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    written_in: ProgramFile<'db>,
    literal: ClassLiteral<'db>,
) -> Option<RuntimeSpelling> {
    let qualified = literal.qualified_name(db);
    let mut path = qualified.components_within_file();
    if !path
        .iter()
        .all(|component| ruff_python_stdlib::identifiers::is_identifier(component))
    {
        return None;
    }
    path.push(literal.name(db).to_string());
    let class_file = literal.file(db);
    if class_file == written_in.file(db) {
        let (root, rest) = path.split_first()?;
        let mut spelling = RuntimeSpelling::global(db, class_file, &Name::new(root));
        spelling.push_str(&format!(".{}", rest.join(".")));
        return (!rest.is_empty()).then_some(spelling);
    }
    if class_file.source_type(db).is_stub()
        || is_private_to_another_file(db, written_in.file(db), literal)
    {
        return None;
    }
    let module = crate::types::display::importable_module_of(db, env, literal)?;
    Some(RuntimeSpelling::in_module(&module, &path.join(".")))
}

/// what a name or attribute standing as a type argument in the code of `scope` is read as when
/// what it evaluates to says less. a generic class whose parameters its defaults solve is the
/// specialization the checker reads, while the class itself is every specialization of it, so
/// the runtime has to be told the arguments. the name may be another for the class, or for a
/// larger type holding it, and `read` is what it reads as. `written_class` is the class the
/// written expression evaluates to, if it evaluates to one, with that expression, which then
/// spells it whatever else names it there. a `type` statement's alias is written with the
/// arguments in its value, and evaluates to them
#[expect(
    clippy::too_many_arguments,
    reason = "each is a separate fact about the site"
)]
pub(crate) fn bare_type_argument_spelling<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    read: Type<'db>,
    written_class: Option<(ClassLiteral<'db>, RuntimeSpelling)>,
    node: &ast::Expr,
    site: RuntimeSite<'db>,
    written_in: (ProgramFile<'db>, FileScopeId),
    min_version: PythonVersion,
) -> Option<RuntimeSpelling> {
    fn solved_by_defaults<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        read: Type<'db>,
    ) -> bool {
        match read {
            Type::Union(union) => union
                .elements(db)
                .iter()
                .any(|element| solved_by_defaults(db, env, *element)),
            Type::NominalInstance(instance) => {
                let ClassType::Generic(alias) = instance.class(db, env) else {
                    return false;
                };
                alias.origin(db).default_specialization(db) == ClassType::Generic(alias)
                    || alias
                        .specialization(db)
                        .types(db)
                        .iter()
                        .any(|argument| solved_by_defaults(db, env, *argument))
            }
            _ => false,
        }
    }

    if !solved_by_defaults(db, env, read) {
        return None;
    }
    let cells = TypeParamCells::WrittenIn {
        file: written_in.0,
        scope: written_in.1,
        min_version: Some(min_version),
    };
    if let Some((class, written)) = written_class
        && let Type::NominalInstance(instance) = read
        && let ClassType::Generic(alias) = instance.class(db, env)
        && alias.origin(db) == class
    {
        return written_unbound_read(db, env, node, site.inferred())
            .is_none()
            .then(|| spell_specialization_of(db, env, file, written, alias, cells))?;
    }
    let spelling = spell_type(db, env, file, read, cells)?;
    spelling
        .unbound_read(db, env, site)
        .is_none()
        .then_some(spelling)
}

/// the class the name or dotted name `node`, read in the code of `scope`, evaluates to, if it
/// evaluates to one, with the name to write it by
pub(crate) fn written_class_at<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    scope: FileScopeId,
    node: &ast::Expr,
) -> Option<(ClassLiteral<'db>, RuntimeSpelling)> {
    fn value_at<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: ProgramFile<'db>,
        scope: FileScopeId,
        node: &ast::Expr,
    ) -> Option<Type<'db>> {
        match node {
            ast::Expr::Name(name) => Some(name_bound_at(db, file, scope, name.id.as_str())?.ty),
            ast::Expr::Attribute(attribute) => value_at(db, env, file, scope, &attribute.value)?
                .member(db, env, attribute.attr.as_str())
                .place
                .ignore_possibly_undefined(),
            _ => None,
        }
    }
    let class = value_at(db, env, file, scope, node)?.as_class_literal()?;
    let dotted = ast::name::UnqualifiedName::from_expr(node)?;
    let (root, path) = dotted.segments().split_first()?;
    // written where the source wrote it, it holds there what the source's does. a `private` name
    // is emitted under another
    let mut name = if name_bound_at(db, file, scope, root)?.in_global_scope {
        RuntimeSpelling::global_private(db, file.file(db), root)
    } else {
        RuntimeSpelling::text(*root)
    };
    for segment in path {
        name.push_str(&format!(".{segment}"));
    }
    Some((class, name))
}

/// the spelling of `class`, the target of a test or a part of one, when no name of the module's
/// own spells it, as what names it where the test is written. what the source wrote is better
/// than any of these wherever it evaluates to the target, being in scope by construction
fn spell_target_at<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    class: ClassType<'db>,
    written: WrittenTarget<'_, 'db>,
) -> Option<RuntimeSpelling> {
    let (written_in, scope) = written.scope(db, env, file)?;
    let cells = TypeParamCells::WrittenIn {
        file: written_in,
        scope,
        min_version: None,
    };
    match (class, written.node()) {
        // a name that evaluates to the class has to be told what its defaults solve
        (ClassType::Generic(alias), Some(node)) => {
            let (origin, name) = written_class_at(db, env, written_in, scope, node)?;
            if origin != alias.origin(db)
                || written_unbound_read(db, env, node, written.inferred?).is_some()
            {
                return None;
            }
            spell_specialization_of(db, env, file, name, alias, cells)
        }
        (_, Some(_)) => None,
        (_, None) => spell_class_with(db, env, file, class, cells),
    }
}

/// what is known about whether `origin[…]` *evaluates* at runtime rather than
/// raising `TypeError`
///
/// cpython makes a class subscriptable through pep 560's `__class_getitem__`.
/// a class written in python gets one by inheriting `typing.Generic`, which
/// every `class A[T]` does, so being generic and being subscriptable are the
/// same thing for it. a c type has to define the method by hand, and many never
/// did — `zip`, `map`, `filter`, `reversed` and `itertools.count` are all
/// generic to a type checker and all raise when subscripted — while others
/// gained one years later: `list` in 3.9, `array.array` in 3.12, `memoryview`
/// in 3.14
///
/// two things in a stub carry the fact. an explicit `__class_getitem__`, which
/// typeshed writes — behind a `sys.version_info` gate where it matters — for
/// each class whose runtime has one without inheriting `Generic`. and a base
/// the class spells out, which brings the base's own `__class_getitem__` with
/// it. neither is airtight on its own: a stub's bases are a typing fiction by
/// design, so they have to be read *after* the gate, or `memoryview` (spelled
/// as a `Sequence` subclass it does not inherit at runtime) would come out
/// subscriptable on a version where it is not
#[derive(Clone, Copy, PartialEq, Eq)]
enum RuntimeSubscript {
    /// the class object has a `__class_getitem__` at the target version; or it
    /// declares a specialized base, which supplies one; or its real definition
    /// is in view and it is generic, which at runtime is the same thing
    Supported,
    /// a `__class_getitem__` is written for this class, but not for the version
    /// being targeted — the runtime gained it in a later release
    Unsupported,
    /// nothing in view settles it: a stub class with no `__class_getitem__` anywhere in its
    /// mro, no specialized base of its own to inherit one from, and no `Generic` underneath.
    /// that is `zip`, `map`, `filter`, `reversed`, nearly all of `itertools`, and plenty of
    /// python classes the stubs alone make generic (`weakref.finalize`), which all raise.
    /// a third-party stub class lands here too, and that one usually subscripts
    Unknown,
}

fn runtime_subscript<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    origin: ClassLiteral<'db>,
) -> RuntimeSubscript {
    // a class whose real definition is in view needs no attestation: there a
    // type-parameter list or a `Generic` base is the runtime's own
    if !origin.file(db).source_type(db).is_stub() {
        return RuntimeSubscript::Supported;
    }
    // a member only *some* branch declares is no attestation: the emitted
    // subscript has to evaluate on every run. one declared `Never` is one no read
    // of ever gives a value: `range` declares it so, being a `Sequence` only by
    // registration and so inheriting no `__class_getitem__`, whose read raises
    // `AttributeError`
    if let crate::place::Place::Defined(defined) = origin
        .class_member(db, env, "__class_getitem__", MemberLookupPolicy::default())
        .place
        && defined.is_definitely_defined()
    {
        return if defined.ty.is_never() {
            RuntimeSubscript::Unsupported
        } else {
            RuntimeSubscript::Supported
        };
    }
    if mro_mentions_class_getitem(db, origin) {
        return RuntimeSubscript::Unsupported;
    }
    // a stub class that reaches `Generic` through a base it *spells out* is one
    // whose stub author claimed it really is that base's subclass, and a real
    // base brings the real `__class_getitem__` with it — `collections.ChainMap`
    // declares none of its own but inherits `MutableMapping[Key, Value]`, and
    // `ChainMap[str, int]` evaluates. the c types that raise are the ones with
    // no such claim to make: `zip`, `map`, `filter` and nearly all of
    // `itertools` come out of the pep 695 conversion with an empty base list
    //
    // the claim is not always true — typeshed's `memoryview` is spelled as a
    // `Sequence` subclass it does not inherit at runtime — which is why this
    // comes *after* the version-gated arm above, the one that catches it
    if origin.explicit_bases(db).iter().any(Type::is_generic_alias) {
        return RuntimeSubscript::Supported;
    }
    // the pep 695 conversion drops a `Generic[…]` or `Protocol[…]` base, but `Generic` is
    // still what a protocol, and every generic class `typing` defines, is built on
    if origin.is_protocol(db)
        || file_to_module(
            db,
            crate::types::context::chosen_resolver_file(db, origin.file(db)),
        )
        .is_some_and(|module| module.is_known(db, KnownModule::Typing))
    {
        return RuntimeSubscript::Supported;
    }
    RuntimeSubscript::Unknown
}

/// whether `ty` is a generic class whose subscript is not attested to evaluate. a source
/// that subscripts one is asking for its specialization all the same, so the lowering has
/// the runtime settle it
pub(crate) fn class_subscript_is_unattested<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    min_version: PythonVersion,
) -> bool {
    ty.as_class_literal().is_some_and(|origin| {
        origin.generic_context(db).is_some()
            && (runtime_subscript(db, env, origin) != RuntimeSubscript::Supported
                || class_getitem_needs_newer_than(db, origin, min_version))
    })
}

/// whether the `__class_getitem__` that makes `origin` subscriptable is one its stub only
/// declares for a python newer than `min_version`. the checker reads a stub at the version it
/// analyses the module at, which need not be the one the module is written for
fn class_getitem_needs_newer_than<'db>(
    db: &'db dyn Db,
    origin: ClassLiteral<'db>,
    min_version: PythonVersion,
) -> bool {
    origin.iter_mro(db).any(|base| {
        let ClassBase::Class(class) = base else {
            return false;
        };
        let ClassLiteral::Static(literal) = class.class_literal(db) else {
            return false;
        };
        literal.file(db).source_type(db).is_stub()
            && class_getitem_version_gate(db, literal.body_scope(db))
                .is_some_and(|gate| gate > min_version)
    })
}

/// the version the `__class_getitem__` of the stub class with this body scope is declared from,
/// if it is written under a gate: `if sys.version_info >= (3, 14):`
#[salsa::tracked(returns(copy), heap_size = ruff_memory_usage::heap_size)]
fn class_getitem_version_gate<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> Option<PythonVersion> {
    fn declares_class_getitem(body: &[ast::Stmt]) -> bool {
        body.iter().any(|statement| {
            matches!(statement, ast::Stmt::FunctionDef(function)
                if function.name.as_str() == "__class_getitem__")
        })
    }
    fn gated_from(test: &ast::Expr) -> Option<PythonVersion> {
        let compare = test.as_compare_expr()?;
        let ([ast::CmpOp::GtE], [ast::Expr::Attribute(attribute), ast::Expr::Tuple(version)]) =
            (&*compare.ops, &*compare.operands)
        else {
            return None;
        };
        if attribute.attr.as_str() != "version_info" {
            return None;
        }
        let [major, minor, ..] = &*version.elts else {
            return None;
        };
        let number =
            |element: &ast::Expr| element.as_number_literal_expr()?.value.as_int()?.as_u8();
        Some(PythonVersion {
            major: number(major)?,
            minor: number(minor)?,
        })
    }
    let module = parsed_module(db, scope.python_file(db)).load(db);
    let class = scope.node(db).as_class()?.node(&module);
    class.body.iter().find_map(|statement| {
        let ast::Stmt::If(gate) = statement else {
            return None;
        };
        declares_class_getitem(&gate.body)
            .then(|| gated_from(&gate.test))
            .flatten()
    })
}

/// whether the runtime refuses to subscript `ty`, as far as can be told: a generic class of
/// the standard library that nothing attests is one, which is what the bucket
/// [`RuntimeSubscript::Unknown`] comes to there. a third-party stub says nothing either way
/// and its runtime is left to answer
pub(crate) fn class_subscript_is_refused<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    ty.as_class_literal().is_some_and(|origin| {
        origin.generic_context(db).is_some()
            && match runtime_subscript(db, env, origin) {
                RuntimeSubscript::Supported => false,
                RuntimeSubscript::Unsupported => true,
                RuntimeSubscript::Unknown => file_to_module(
                    db,
                    crate::types::context::chosen_resolver_file(db, origin.file(db)),
                )
                .is_some_and(|module| {
                    module
                        .search_path(db)
                        .is_some_and(SearchPath::is_standard_library)
                }),
            }
    })
}

/// whether any class in `origin`'s mro writes a `__class_getitem__` in its body
/// — even in a `sys.version_info` branch this target version does not take
///
/// a version gate around the declaration is how typeshed records *when* the
/// runtime gained the method. reading the class body's symbols rather than
/// resolving the member is deliberate: resolution answers for the target
/// version, and this question is about every version
fn mro_mentions_class_getitem<'db>(db: &'db dyn Db, origin: ClassLiteral<'db>) -> bool {
    origin.iter_mro(db).any(|base| {
        let ClassBase::Class(class) = base else {
            return false;
        };
        let ClassLiteral::Static(literal) = class.class_literal(db) else {
            return false;
        };
        ty_python_core::place_table(db, literal.body_scope(db))
            .symbol_by_name("__class_getitem__")
            .is_some()
    })
}

/// the comma-joined runtime spellings of a specialization's type arguments —
/// what goes inside a class's `[...]` — or the reason there are none.
///
/// each parameter spells by its own kind, the way a function's do: a `*Ts`
/// flattens into the run of arguments it stands for, because that is what the
/// runtime binding reads back out of the subscript. tuples carry their precise
/// element shape out-of-band; spell it rather than the class's single typevar
fn spell_specialization_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    origin: ClassLiteral<'db>,
    specialization: Specialization<'db>,
    cells: TypeParamCells<'_, 'db>,
) -> Result<RuntimeSpelling, ReifiedInferenceError<'db>> {
    // the caller may be about to *invent* an `origin[…]` the source never wrote,
    // so it fires only on positive evidence. a wrong yes kills the program at
    // import; a wrong no costs the specialization nothing else can observe. a spelling
    // written in place of a name asks the runtime through the helper instead
    if runtime_subscript(db, env, origin) != RuntimeSubscript::Supported
        && !matches!(
            cells,
            TypeParamCells::WrittenIn {
                min_version: Some(_),
                ..
            }
        )
    {
        return Err(ReifiedInferenceError::NoBinding);
    }
    if origin.is_known(db, KnownClass::Tuple) {
        let Some(Tuple::Fixed(fixed)) = specialization.tuple(db) else {
            return Err(ReifiedInferenceError::NoBinding);
        };
        let elements = fixed
            .elements_slice()
            .iter()
            .map(|element| {
                spell_type(
                    db,
                    env,
                    file,
                    element.promote_keeping_literals_in(db, env, file),
                    cells,
                )
            })
            .collect::<Option<Vec<_>>>()
            .ok_or(ReifiedInferenceError::NoBinding)?;
        return Ok(if elements.is_empty() {
            RuntimeSpelling::text("()")
        } else {
            RuntimeSpelling::join(elements, ", ")
        });
    }
    let Some(generic_context) = origin.generic_context(db) else {
        return Err(ReifiedInferenceError::NoBinding);
    };
    let mut arguments = Vec::new();
    for (bound_typevar, argument) in generic_context.variables(db).zip(specialization.types(db)) {
        let typevar = bound_typevar.typevar(db);
        let kind = ParameterKind::of(typevar.kind(db));
        // a class writes its specialization as a subscript, and a subscript
        // takes no keyword arguments, so a pack's fields cannot be spelled the
        // way a function's are — a class never reifies one for the same reason
        if matches!(kind, ParameterKind::KeywordPack) {
            return Err(ReifiedInferenceError::NoBinding);
        }
        // each argument is promoted on its own, outside the class's variance, under the
        // numeric model of the module it is written into. a literal stays: whether one
        // widens is the checker's to say, and it already has (`B(1)` is a `B[1]`, `A(1)` an
        // `A[int]`), so what the runtime records is what the checker reports
        let promoted = argument.promote_keeping_literals_in(db, env, file);
        // an unsolved parameter reads as `Never`, and one solved from something
        // the checker cannot see reads as `Unknown`. neither is an argument
        // anybody wrote down, so both say the same thing: name one
        if matches!(kind, ParameterKind::Single) && (promoted.is_never() || promoted.is_dynamic()) {
            return Err(ReifiedInferenceError::Unsolved(typevar.name(db).clone()));
        }
        let Some(mut spelling) = kind.spelling(db, env, file, promoted, cells) else {
            return Err(ReifiedInferenceError::Unspellable(
                typevar.name(db).clone(),
                promoted,
            ));
        };
        if let Some(projection) = specialization.projection_for(db, bound_typevar) {
            spelling = RuntimeSpelling::projected(spelling, projection);
        }
        // an empty run stands for no arguments at all, which is what the runtime
        // binding fills in for an unsupplied variadic
        if !spelling.is_empty() {
            arguments.push(spelling);
        }
    }
    Ok(RuntimeSpelling::join(arguments, ", "))
}

/// whether a bare construction of `class`, written in basedpython, is lowered to one that names
/// its specialization
pub(crate) fn records_type_arguments<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassLiteral<'db>,
) -> bool {
    // nothing in the standard library reads its type arguments, so a call of one of its classes
    // reads as written. a stub of anything else can sit over a class that does
    let is_standard_library = file_to_module(
        db,
        crate::types::context::chosen_resolver_file(db, class.file(db)),
    )
    .is_some_and(|module| {
        module
            .search_path(db)
            .is_some_and(SearchPath::is_standard_library)
    });
    // the specialization is written as a subscript of the class where it is called, and a class
    // that answers a subscript for itself would answer that one too
    !is_standard_library
        && !crate::types::subscript::subscript_calls_the_class(db, env, Type::ClassLiteral(class))
}

/// The specialization a construction of `class_literal` builds, or the reason
/// it has none.
///
/// Read from the (already inferred) type of the constructed
/// instance, so the answer always matches the checker's solved specialization —
/// including PEP 696 defaults and any usage-based widening. This is the single
/// decision behind both directions: [`constructor_specialization_display`] is
/// the transpiler's injection and the checker reports a reified class's
/// construction this rejects, so the two cannot disagree about which
/// constructions are legal.
///
/// at a `site`, every name the spelling reads must hold there the binding the
/// checker resolved. inference asks without one, and the names are checked once
/// the module is inferred ([`crate::types::runtime_reads`])
pub(crate) fn constructor_specialization<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    class_literal: ClassLiteral<'db>,
    constructed: Type<'db>,
    site: Option<RuntimeSite<'db>>,
    cells: TypeParamCells<'_, 'db>,
) -> Result<RuntimeSpelling, ReifiedInferenceError<'db>> {
    let Type::NominalInstance(instance) = constructed.promote_keeping_literals_in(db, env, file)
    else {
        return Err(ReifiedInferenceError::NoBinding);
    };
    let ClassType::Generic(alias) = instance.class(db, env) else {
        return Err(ReifiedInferenceError::NoBinding);
    };
    let origin = alias.origin(db);
    if origin != class_literal || !records_type_arguments(db, env, origin) {
        return Err(ReifiedInferenceError::NoBinding);
    }
    let mut spelling =
        spell_specialization_arguments(db, env, file, origin, alias.specialization(db), cells)?;
    // `V()` with `class V[*Ts]` solving `Ts` to nothing is `V[()]()`, as python reads a subscript
    // of no arguments
    if spelling.is_empty() {
        if !origin
            .generic_context(db)
            .is_some_and(|context| empty_slice_spells_an_empty_run(db, context))
        {
            return Err(ReifiedInferenceError::NoBinding);
        }
        spelling = RuntimeSpelling::text("()");
    }
    if let Some(site) = site
        && let Some((name, binding)) = spelling.unbound_read(db, env, site)
    {
        return Err(ReifiedInferenceError::NotAtRuntime(name, binding));
    }
    Ok(spelling)
}

/// The bracketed type-argument spelling to inject at a bare constructor call
/// of the generic class `class_literal` (`A(1)` → `"int"`).
///
/// `None` when the construction has no writable specialization; unlike a bare
/// reified-generic call this is never an error on its own — the call simply
/// stays bare, and the checker reports it only when the class reifies
/// something.
pub(crate) fn constructor_specialization_display<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    class_literal: ClassLiteral<'db>,
    constructed: Type<'db>,
    site: Option<RuntimeSite<'db>>,
    min_version: PythonVersion,
) -> Option<RuntimeSpelling> {
    constructor_specialization(
        db,
        env,
        file,
        class_literal,
        constructed,
        site,
        TypeParamCells::Lowered(Some(min_version)),
    )
    .ok()
}

/// the class's bare name, provided that name resolves — in the module's
/// globals, else builtins — to this very class, so the injected expression
/// evaluates to the intended type object. a module-level `private` class is
/// emitted under a name of the transpiler's, so its name is kept apart for the
/// transpiler to write ([`RuntimeSpelling::global`])
///
/// whether the name holds that class where the expression is written is the
/// writer's to ask ([`RuntimeSpelling::unbound_read`])
fn spell_class_literal<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    literal: ClassLiteral<'db>,
) -> Option<RuntimeSpelling> {
    let name = literal.name(db);
    if let Some(global) = global_symbol(db, ProgramFile::new(db, file, env.program(db)), name)
        .place
        .ignore_possibly_undefined()
    {
        return (global.as_class_literal()? == literal).then(|| {
            RuntimeSpelling::global(db, file, name).telling(told_classes_of_class(db, literal))
        });
    }
    let builtin = builtins_symbol(db, env, name)
        .place
        .ignore_possibly_undefined()?;
    (builtin.as_class_literal()? == literal)
        .then(|| RuntimeSpelling::builtin(name).telling(told_classes_of_class(db, literal)))
}

/// How a parametric type test (`x is C[args]`, keyword form) resolves.
///
/// A test means `type(value) <: C[args]` (isinstance-with-parameters
/// semantics, so it respects `C`'s declared variance). It is answered at run
/// time from the value it is given, never from the value's static type: an
/// equality check of reified type-param cells or a variance-aware
/// `__orig_class__` probe. The probe only works when the target's instances
/// carry `__orig_class__` — a user-defined generic. Against a builtin
/// collection, whose instances erase their type arguments, no sound runtime
/// answer exists and the test is an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParametricIsPlan {
    /// decided by the target alone: every value has it (`object`) or none does
    /// (`Never`), so the test lowers to a constant
    Fold(bool),
    /// conjunction of runtime equality checks of reified type-param cells
    /// against target arguments, each spelled by its source range in the rhs,
    /// after an `isinstance` check of the value against `class` where the
    /// value's type is a specialization of it rather than the parameter itself
    TokenEq {
        class: Option<RuntimeSpelling>,
        tokens: Vec<(Name, TextRange)>,
    },
    /// the target is a user-defined generic whose instances carry
    /// `__orig_class__` — probe it at runtime,
    /// matching each argument by the target's effective variance (one entry
    /// per type parameter). a legitimate, unwarned runtime test
    Probe {
        /// the target's runtime spelling (`A[int]`), or `None` when the source
        /// already spells it and should be passed through — which is the more
        /// robust of the two, since a name the source wrote is in scope by
        /// construction while a rebuilt spelling needs the origin class to be
        /// nameable where the test is written. `Some` where nothing in the
        /// source spells this target on its own: one arm of a union
        target: TargetSpelling,
        variances: Box<[ArgVariance]>,
        /// the target is a builtin collection's specialization, whose instances can't hold the
        /// record the probe reads: a plain `list` answers `False` to `list[int]`. a cast doesn't
        /// hold arguments the runtime can't see against the value, so it probes all the same,
        /// and an `is` test rejects it (`ParametricIsPlan::for_type_test`)
        holds_no_record: bool,
    },
    /// basedpython: the target is a protocol — but every data member's
    /// specialized type has a runtime spelling, so the value's reified
    /// annotations can be checked structurally against the protocol's members.
    /// one entry per member to verify
    ProtocolStructural(Box<[ProtocolMemberCheck]>),
    /// the target's instances never carry a usable `__orig_class__`, so no
    /// sound runtime probe exists — the test is an error. the reason picks the
    /// diagnostic wording
    ErasedTarget(ErasedTargetReason),
    /// `isinstance(value, <spelling>)` — the target is a plain class, which is
    /// exactly what `isinstance` was built to answer. `None` where the source
    /// spells the target itself and should be passed through, which names even
    /// a class no module global does (an enum's `Shape.Circle`)
    Isinstance(TargetSpelling),
    /// `_by_cell_is(value, <cell>)` — the target is a reified type parameter, which holds
    /// whatever type argument the call supplied. that may be something `isinstance` refuses
    /// (`Literal[1]`, `list[int]`), and only the runtime knows which
    Cell(RuntimeSpelling),
    /// `callable(value)` — a `Callable` with no signature, which asks only what
    /// the runtime records
    IsCallable,
    /// `value is None`. `None` is a value, not a class, so `isinstance` cannot
    /// take it, and identity is the whole test — there is only one `None`
    IsNone,
    /// `type(value) is <class> and value == <value>` — a literal target such as
    /// `Literal[3]`, whose type holds exactly one value. the class guard is not
    /// redundant: python's `1 == True` would otherwise let a `bool` satisfy
    /// `Literal[1]`
    Equality {
        /// the builtin class the value has, by its name in `builtins`, which the lowering
        /// reads under a name of its own where the module binds that one
        class: String,
        /// the value to compare against. the source's own literal where it
        /// wrote one — which is already spelled correctly for wherever it sits,
        /// including inside an f-string on a python that forbids reusing the
        /// outer quote
        value: TargetSpelling,
    },
    /// `value is <spelling>` — an enum member, which is a singleton, so
    /// identity is both exact and what the runtime compares anyway. `None`
    /// passes the source through, as for [`Self::Isinstance`]
    Identity(TargetSpelling),
    /// `isinstance(value, type) and issubclass(value, <spelling>)` — a
    /// `type[C]` target, which the runtime can check in full. `None` passes the
    /// source through, as for [`Self::Isinstance`]
    Subclass(TargetSpelling),
    /// a template literal type: the value must be a `str` matching this
    /// regular expression, which spells the same language `matches_str` decides
    Pattern(String),
    /// basedpython: `type(value) is int and <lower> <= value <= <upper>` — a range target,
    /// `LiteralRange[0, 10]`, which holds exactly the ints between its inclusive ends. an open end
    /// is left out of the test
    IntRange {
        lower: Option<i64>,
        upper: Option<i64>,
    },
    /// the target is an interface something in scope visibly *conforms* to, so
    /// the conformance registry answers the test. a conforming type is not a
    /// subclass, so `isinstance` could never see the relationship
    Conformance {
        /// how the interface is written into the emitted python
        target: TargetSpelling,
        /// the interface's required member names, for the runtime check to look
        /// for on a value nothing registered
        members: Vec<String>,
        /// the modules declaring the conformances to the interface that are visible
        /// here. the test is answered from the registry only because one is, so the
        /// import making each one visible is relied on
        declared_in: Vec<File>,
    },
    /// nothing is known about the target — an error elsewhere left `Unknown`
    /// behind. the test is lowered as the plain `isinstance` the source spells
    /// and reported by whatever produced the `Unknown`, which is the sharper
    /// report and the only one
    Unresolved,
    /// the disjunction of these plans — the target is a union, and a value
    /// satisfies it as soon as one arm holds. the arms are carried as plans of
    /// their own because a union's arms need not be spelled in the source: a
    /// PEP 695 alias names one with a single identifier
    Union(Box<[ParametricIsPlan]>),
}

impl ParametricIsPlan {
    /// whether a `False` from this test proves the value does *not* have the
    /// type, so the negative branch may narrow.
    ///
    /// An exact check answers the question the type asks. The parametric ones
    /// do not: a runtime probe reads the arguments a value happens to record,
    /// and a value that records none answers `False` even where the static
    /// types say it is a match — narrowing on that would remove a type the
    /// value really has.
    ///
    /// narrowing asks this of the plan inference makes, without asking what the names the
    /// target is written with hold where the test runs ([`WrittenTarget::unchecked`]): a test
    /// whose target the program does not bind there is reported once the file is inferred,
    /// and narrows as the test it would be
    pub(crate) fn narrows_negatively(&self) -> bool {
        match self {
            Self::Fold(_)
            | Self::Isinstance(_)
            | Self::IsCallable
            | Self::IsNone
            | Self::Equality { .. }
            | Self::Identity(_)
            | Self::Subclass(_)
            | Self::Pattern(_)
            | Self::IntRange { .. } => true,
            Self::Union(arms) => arms.iter().all(Self::narrows_negatively),
            // a cell holds whatever it was given, and a value that records no arguments isn't one
            // of `list[int]` as far as a test can tell, in the cell as in place
            Self::Cell(_)
            | Self::TokenEq { .. }
            | Self::Probe { .. }
            | Self::ProtocolStructural(_)
            | Self::Conformance { .. }
            | Self::Unresolved
            | Self::ErasedTarget(_) => false,
        }
    }

    /// the plan an `is` test runs: a probe whose target's instances can't hold the record it
    /// reads is rejected, since a value made without one answers `False` though it has the type.
    /// a union with such an arm is rejected whole, as one with any other rejected arm is: the
    /// other arms holding doesn't make that arm's answer right
    fn for_type_test(self) -> Self {
        match self {
            Self::Probe {
                holds_no_record: true,
                ..
            } => Self::ErasedTarget(ErasedTargetReason::BuiltinCollection),
            Self::Union(arms) => {
                let arms: Vec<Self> = arms.into_iter().map(Self::for_type_test).collect();
                match arms.iter().find(|arm| matches!(arm, Self::ErasedTarget(_))) {
                    Some(rejected) => rejected.clone(),
                    None => Self::Union(arms.into_boxed_slice()),
                }
            }
            plan => plan,
        }
    }

    /// every spelling the plan writes, in any arm
    pub(crate) fn spellings(&self) -> Vec<&RuntimeSpelling> {
        fn rebuilt(target: &TargetSpelling) -> Option<&RuntimeSpelling> {
            match target {
                TargetSpelling::Rebuilt(spelling) => Some(spelling),
                TargetSpelling::Written => None,
            }
        }
        match self {
            Self::Cell(cell) => vec![cell],
            Self::TokenEq { class, .. } => class.iter().collect(),
            Self::Probe { target, .. }
            | Self::Isinstance(target)
            | Self::Identity(target)
            | Self::Subclass(target)
            | Self::Conformance { target, .. }
            | Self::Equality { value: target, .. } => rebuilt(target).into_iter().collect(),
            Self::ProtocolStructural(checks) => checks
                .iter()
                .flat_map(|check| match check {
                    ProtocolMemberCheck::Attribute { expected, .. } => vec![expected],
                    ProtocolMemberCheck::Method { params, ret, .. } => params
                        .iter()
                        .chain(ret)
                        .map(|(spelling, _)| spelling)
                        .collect(),
                })
                .collect(),
            Self::Union(arms) => arms.iter().flat_map(Self::spellings).collect(),
            Self::Fold(_)
            | Self::ErasedTarget(_)
            | Self::IsCallable
            | Self::IsNone
            | Self::Pattern(_)
            | Self::IntRange { .. }
            | Self::Unresolved => Vec::new(),
        }
    }

    /// whether the plan reads a type parameter's cell as the thing to test against, in any arm
    pub(crate) fn tests_cell(&self) -> bool {
        match self {
            Self::Cell(_) => true,
            Self::Union(arms) => arms.iter().any(Self::tests_cell),
            _ => false,
        }
    }

    /// every module whose conformance this plan answers from, in any arm
    pub(crate) fn conformance_modules(&self) -> Vec<File> {
        match self {
            Self::Conformance { declared_in, .. } => declared_in.clone(),
            Self::Union(arms) => arms.iter().flat_map(Self::conformance_modules).collect(),
            Self::Fold(_)
            | Self::TokenEq { .. }
            | Self::Probe { .. }
            | Self::ProtocolStructural(_)
            | Self::ErasedTarget(_)
            | Self::Isinstance(_)
            | Self::Cell(_)
            | Self::IsCallable
            | Self::IsNone
            | Self::Equality { .. }
            | Self::Identity(_)
            | Self::Subclass(_)
            | Self::Pattern(_)
            | Self::IntRange { .. }
            | Self::Unresolved => Vec::new(),
        }
    }
}

/// basedpython: how a type test's target is written into the emitted python
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetSpelling {
    /// the source spells the target itself, so its own text is passed through.
    /// this is the more robust of the two: a name the source wrote is in scope
    /// by construction, while a rebuilt spelling needs the class to be nameable
    /// where the test is written
    Written,
    /// nothing in the source spells this target on its own — one arm of a union
    /// the source named with a single word — so it is rebuilt
    Rebuilt(RuntimeSpelling),
}

/// basedpython: one protocol member a parametric `is`-test checks structurally
/// at runtime, against the value's reified annotations for that member
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolMemberCheck {
    /// a data member: the value's class annotation for `name` must relate to
    /// `expected` per `variance` — an invariant (read-write) member demands
    /// equality, a read-only member a subtype, a write-only member a supertype
    Attribute {
        name: String,
        /// a python expression evaluating, in the checked module's scope, to the
        /// member's specialized type (`int`, `list[str]`)
        expected: RuntimeSpelling,
        variance: ArgVariance,
    },
    /// a method member: each declared positional parameter (contravariant) and,
    /// when the method declares a meaningful return, the return type (covariant)
    /// checked against the value method's reified parameter/return annotations
    Method {
        name: String,
        /// per-parameter `(specialized type spelling, variance)`, in declaration
        /// order after `self` — always contravariant
        params: Vec<(RuntimeSpelling, ArgVariance)>,
        /// the return `(specialized type spelling, variance)` — covariant, or
        /// `None` when the method declares no meaningful return to check
        ret: Option<(RuntimeSpelling, ArgVariance)>,
    },
}

/// why a type test's target cannot be checked at runtime
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErasedTargetReason {
    /// the target says nothing a runtime check could look for — `Any` and
    /// `Unknown` admit every value, so the test has no content
    Dynamic,
    /// a callable type: the runtime sees that a value is callable and nothing
    /// more, so its parameter and return types would be assumed rather than
    /// checked
    Callable,
    /// a `TypedDict`: its instances are plain dicts, so a runtime check can
    /// only ask whether the value is a `dict` and would assume every key
    TypedDict,
    /// an intersection of types has no single runtime form to test against
    Intersection,
    /// a protocol that is not `@runtime_checkable` and has a member with no
    /// runtime spelling, so neither python's presence check nor a structural
    /// one against the value's reified annotations can answer it
    NonRuntimeCheckableProtocol,
    /// a `type[…]` whose argument `issubclass` cannot take — `Any`, or a
    /// protocol with a data member
    Subclass,
    /// a literal whose value the runtime cannot be asked to compare: a `float`
    /// or `complex`, whose equality does not decide the type (`0.0 == -0.0`),
    /// or `LiteralString`, which is a property of how a value was written and
    /// not of the value
    UncomparableLiteral,
    /// the target has no runtime spelling at all — a type the checker can name
    /// but the emitted python cannot evaluate
    Unspellable,
    /// the target names something that does not hold, where the test runs, the binding
    /// the checker resolved — a class imported only under `if TYPE_CHECKING:`, or declared
    /// further on
    NotAtRuntime(Name, RuntimeBinding),
    /// a builtin collection (`list` / `dict` / `set` / `frozenset` / `tuple`)
    /// erases its type arguments — its C-level instances reject
    /// `__orig_class__` entirely
    BuiltinCollection,
    /// a protocol's instances record their own concrete class in
    /// `__orig_class__`, never the protocol, so a probe could never match it;
    /// and a structural `isinstance` check sees no type arguments (and raises
    /// outright unless the protocol is `@runtime_checkable`)
    Protocol,
    /// the target class cannot be subscripted at runtime (`memoryview[int]`),
    /// so the runtime residue — which writes the target as spelled — has no
    /// expression to evaluate. a parameter with a default makes the class ask for a specialization
    /// even written bare, so a bare test is no way out of it: this names the class for one that does
    NotSubscriptable { asks_even_bare: Option<Name> },
}

/// a type whose arms are specializations of one *erased* origin, differing in
/// a single type argument — `list[int] | list[str]`. the runtime cannot tell
/// those arms apart, so a value of this type carries no record of which one it
/// is; the specialization has to travel with the call instead
pub struct ErasedUnion {
    /// the shared origin's runtime spelling — `list`
    pub origin: RuntimeSpelling,
    /// which type-argument position the arms differ in
    pub position: usize,
    /// the differing argument of each arm, in declaration order — `int`, `str`
    pub arms: Vec<RuntimeSpelling>,
    /// the arguments the arms agree on, by position, so the rewritten
    /// annotation can put them back (`dict[str, int] | dict[str, bool]` keeps
    /// `str` in position 0)
    pub fixed: Vec<(usize, RuntimeSpelling)>,
}

/// how the `is` test `value is target` is tested, where `value` is the expression the test reads:
/// a test on a parameter declared with an [`ErasedUnion`] is answered from the call
/// ([`erased_union_parameter_plan`]), and any other by [`type_test_plan`], with a probe that
/// can't be answered rejected ([`ParametricIsPlan::for_type_test`])
pub(crate) fn type_test_plan_of<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value: &ast::Expr,
    value_ty: Type<'db>,
    target: Type<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
) -> ParametricIsPlan {
    erased_union_parameter(db, env, file, value)
        .and_then(|declared| erased_union_parameter_plan(db, env, file, declared, target, written))
        .unwrap_or_else(|| type_test_plan(db, env, file, value_ty, target, written).for_type_test())
}

/// the declared type of the parameter `value` reads, when it reads a parameter of a function
/// whose annotation is an [`ErasedUnion`], which the transpiler answers type tests on from the
/// call. the call hands the function a pep 695 closure cell, so python older than 3.12 has none,
/// and the union is left as it is written
///
/// the read has to see the parameter's own binding, which the cell describes: the function binds
/// the name nowhere else, nothing nested rebinds it through `nonlocal`, and every scope between
/// the read and the function, a comprehension or a nested function, only reads it
///
/// ```by
/// def f(data: list[int] | list[str], other: list[int] | list[str]):
///     [data is list[int]]  # the cell answers
///     data = other
///     data is list[int]  # `data` may hold `other`, which the cell says nothing about
/// ```
fn erased_union_parameter<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value: &ast::Expr,
) -> Option<Type<'db>> {
    let ast::Expr::Name(name) = value else {
        return None;
    };
    if env.python_version(db) < PythonVersion::PY312 {
        return None;
    }
    let program_file = ProgramFile::new(db, file, env.program(db));
    let index = semantic_index(db, program_file);
    let read_scope = index.try_expression_scope_id(value)?;
    let (owner, symbol_id) =
        index
            .visible_ancestor_scopes(read_scope)
            .find_map(|(scope_id, _)| {
                let table = index.place_table(scope_id);
                let symbol_id = table.symbol_id(&name.id)?;
                let symbol = table.symbol(symbol_id);
                (symbol.is_bound()
                    || symbol.is_declared()
                    || symbol.is_global()
                    || symbol.is_nonlocal())
                .then_some((scope_id, symbol_id))
            })?;
    let NodeWithScopeKind::Function(function) = index.scope(owner).node() else {
        return None;
    };
    if !calls_give_type_arguments(db, index.expect_single_definition(db, function)) {
        return None;
    }
    let symbol = index.place_table(owner).symbol(symbol_id);
    if !symbol.is_local()
        || !symbol.is_declared()
        || symbol.is_reassigned()
        || symbol.is_bound_in_loop()
        || super::place_stability::nonlocal_rebound_names(db, program_file)
            .contains(&(owner, name.id.clone()))
    {
        return None;
    }
    let use_def = index.use_def_map(db, owner);
    let parameter = use_def
        .end_of_scope_symbol_bindings(symbol_id)
        .find_map(|binding| binding.binding.definition())?;
    if !matches!(
        parameter.kind(db),
        DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(..))
    ) {
        return None;
    }
    let declared = binding_type(db, parameter);
    erased_union(db, env, file, declared)
        .is_some()
        .then_some(declared)
}

/// whether a call of the function `definition` declares can give it type arguments. it can't where
/// a decorator leaves something else in its place, as `property` or `cache` does, or where a call
/// is made to one of its overloads, which declare parameters of their own. nor can it where python
/// makes the call: `A(x)` runs `A.__init__`, and `a + x` runs `A.__add__`, with no place to write
/// one. `a(x)` can be written `a.__call__[int](x)`
pub(crate) fn calls_give_type_arguments<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let Type::FunctionLiteral(function) = binding_type(db, definition) else {
        return false;
    };
    let name = function.name(db);
    !function.is_classmethod(db)
        && function.overloads_and_implementation(db).0.is_empty()
        && (name == "__call__" || !is_dunder(name))
}

/// how `value is target` is tested where `value` reads a parameter declared with the
/// [`ErasedUnion`] `declared`, if the test is one the parameter's cell answers
///
/// the transpiler makes such a parameter generic over the argument its arms differ in and
/// reifies that type parameter, so each call hands the function the arm its argument was
/// written as. a target of the union's own class is then answered from that cell, as a test on a
/// type parameter's own value is. the cell is the transpiler's and has no name in the source, so
/// the plan compares no cell the checker could name: it says only that the class is asked of the
/// value and the arguments of the cell
///
/// ```by
/// def f(data: list[int] | list[str]):
///     if data is list[int]: ...   # `isinstance(data, list) and __by_erased_0 == int`
/// ```
fn erased_union_parameter_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    declared: Type<'db>,
    target: Type<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
) -> Option<ParametricIsPlan> {
    let Type::Union(union) = declared else {
        return None;
    };
    let origin = union.elements(db).iter().find_map(|element| {
        let Type::NominalInstance(instance) = element else {
            return None;
        };
        let ClassType::Generic(alias) = instance.class(db, env) else {
            return None;
        };
        Some(alias.origin(db))
    })?;
    let Type::NominalInstance(target_instance) = target else {
        return None;
    };
    let ClassType::Generic(target_alias) = target_instance.class(db, env) else {
        return None;
    };
    if target_alias.origin(db) != origin {
        return None;
    }
    Some(match class_guard(db, env, file, origin, written) {
        Ok(class) => ParametricIsPlan::TokenEq {
            class: Some(class),
            tokens: Vec::new(),
        },
        Err(reason) => ParametricIsPlan::ErasedTarget(reason),
    })
}

/// the arms of an [`ErasedUnion`], as types
struct ErasedArms<'db> {
    origin: ClassLiteral<'db>,
    /// the type arguments of each arm
    rows: Vec<Vec<Type<'db>>>,
    /// which type argument the arms differ in
    position: usize,
}

impl<'db> ErasedArms<'db> {
    /// the class a value of `arm` is an instance of, and its type arguments
    fn arguments(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        arm: Type<'db>,
    ) -> Option<(ClassLiteral<'db>, Vec<Type<'db>>)> {
        let instance = arm.as_nominal_instance()?;
        let ClassType::Generic(alias) = instance.class(db, env) else {
            return None;
        };
        // a tuple's one type parameter covers all of its elements, and `tuple[…]` lists each
        let arguments = match instance.tuple_spec(db, env) {
            Some(spec) => spec.as_fixed_length()?.elements_slice().to_vec(),
            None => alias.specialization(db).types(db).to_vec(),
        };
        Some((alias.origin(db), arguments))
    }

    fn of(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> Option<Self> {
        let mut arms = ty
            .as_union()?
            .elements(db)
            .iter()
            .map(|arm| Self::arguments(db, env, *arm));
        let (origin, first) = arms.next()??;
        if !matches!(
            erased_target_reason(db, origin),
            Some(ErasedTargetReason::BuiltinCollection)
        ) {
            return None;
        }
        let mut rows = vec![first];
        for arm in arms {
            let (arm_origin, arguments) = arm?;
            if arm_origin != origin || arguments.len() != rows[0].len() {
                return None;
            }
            rows.push(arguments);
        }

        // exactly one position may vary; the rest must agree across every arm, or
        // no single type parameter can stand for the difference
        let position = (0..rows[0].len())
            .filter(|position| !rows.iter().map(|row| row[*position]).all_equal())
            .exactly_one()
            .ok()?;
        // the arms must be pairwise distinct at that position, else two of them are
        // the same specialization and the test could not tell them apart anyway
        rows.iter()
            .map(|row| row[position])
            .all_unique()
            .then_some(Self {
                origin,
                rows,
                position,
            })
    }

    /// the type argument `arm` has where the arms differ
    fn differing_argument(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        arm: Type<'db>,
    ) -> Option<Type<'db>> {
        Self::arguments(db, env, arm)?.1.get(self.position).copied()
    }
}

/// classify `ty` as an [`ErasedUnion`], or `None` when it is anything else.
///
/// every arm must be a specialization of the *same* builtin-collection origin
/// and every argument must have a runtime spelling — an unspellable argument
/// (a scope-local class, a dynamic type) disqualifies the whole union rather
/// than producing a rewrite that cannot be spelled back out
pub(crate) fn erased_union<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<ErasedUnion> {
    let ErasedArms {
        origin,
        rows,
        position,
    } = ErasedArms::of(db, env, ty)?;

    let arms = rows
        .iter()
        .map(|row| runtime_spelling(db, env, file, row[position].promote_in(db, env, file)))
        .collect::<Option<Vec<_>>>()?;
    let fixed = (0..rows.first()?.len())
        .filter(|index| *index != position)
        .map(|index| {
            runtime_spelling(db, env, file, rows[0][index].promote_in(db, env, file))
                .map(|text| (index, text))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ErasedUnion {
        origin: spell_class_literal(db, env, file, origin)?,
        position,
        arms,
        fixed,
    })
}

/// how the runtime probe matches one type argument of the reified
/// specialization against the target's, per the target's declared variance
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgVariance {
    /// exact match required
    Invariant,
    /// reified argument must be a subtype of the target's (`out T`)
    Covariant,
    /// target argument must be a subtype of the reified's (`in T`)
    Contravariant,
    /// matches either way
    Bivariant,
}

impl ArgVariance {
    fn of(variance: TypeVarVariance) -> Self {
        match variance {
            TypeVarVariance::Invariant => Self::Invariant,
            TypeVarVariance::Covariant => Self::Covariant,
            TypeVarVariance::Contravariant => Self::Contravariant,
            TypeVarVariance::Bivariant => Self::Bivariant,
        }
    }

    /// the code the runtime reads this variance as
    pub const fn code(self) -> u8 {
        match self {
            Self::Invariant => 0,
            Self::Covariant => 1,
            Self::Contravariant => 2,
            Self::Bivariant => 3,
        }
    }
}

/// the variance of each type parameter of `class`, when one of them varies. the runtime takes a
/// parameter it was told nothing about for an invariant one
pub(crate) fn class_variances<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
) -> Option<Box<[ArgVariance]>> {
    let variances: Box<[ArgVariance]> = class
        .generic_context(db)?
        .variables(db)
        .map(|bound_typevar| ArgVariance::of(bound_typevar.variance(db)))
        .collect();
    variances
        .iter()
        .any(|variance| *variance != ArgVariance::Invariant)
        .then_some(variances)
}

/// why the target class can't back a runtime `__orig_class__` probe, or
/// `None` when it can. the builtin collections are C types that erase their
/// type arguments and reject the attribute; a protocol's instances record
/// their concrete class rather than the protocol; every other user-defined
/// generic carries a matching `__orig_class__` (set by
/// `types.GenericAlias.__call__` after construction)
fn erased_target_reason<'db>(
    db: &'db dyn Db,
    origin: ClassLiteral<'db>,
) -> Option<ErasedTargetReason> {
    if matches!(
        origin.known(db),
        Some(
            KnownClass::List
                | KnownClass::Dict
                | KnownClass::Set
                | KnownClass::FrozenSet
                | KnownClass::Tuple
        )
    ) {
        return Some(ErasedTargetReason::BuiltinCollection);
    }
    if origin.is_protocol(db) {
        return Some(ErasedTargetReason::Protocol);
    }
    None
}

/// whether a tuple's element tested against `target` would have to be answered from a record the
/// element can't hold: a builtin collection's specialization other than a tuple's, which the probe
/// asks of the element as a value, as part of a union or of a tuple inside it
fn element_needs_record<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    target: Type<'db>,
) -> bool {
    match target {
        Type::Union(union) => union
            .elements(db)
            .iter()
            .any(|element| element_needs_record(db, env, *element)),
        // `tuple[X]` with `type X = list[int]` asks the element for a `list[int]`
        Type::TypeAlias(alias) => element_needs_record(db, env, alias.value_type(db)),
        Type::NominalInstance(instance) => {
            let ClassType::Generic(alias) = instance.class(db, env) else {
                return false;
            };
            let origin = alias.origin(db);
            if origin.is_known(db, KnownClass::Tuple) {
                return alias.specialization(db).tuple(db).is_some_and(|tuple| {
                    tuple
                        .iter_element_types(db)
                        .any(|element| element_needs_record(db, env, element))
                });
            }
            matches!(
                erased_target_reason(db, origin),
                Some(ErasedTargetReason::BuiltinCollection)
            )
        }
        _ => false,
    }
}

/// The target specialization a parametric `is` test is checking against, drawn
/// from the inferred type of the rhs. It is a `GenericAlias` when the rhs is a
/// subscripted generic (`list[int]`) or an implicit alias bound to one
/// (`X = list[int]`); a PEP 695 `type` alias is unwrapped to the same. `None`
/// when the rhs is not a specialization — a bare class or value — so the caller
/// keeps the ordinary `isinstance` lowering.
fn parametric_is_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    rhs_ty: Type<'db>,
) -> Option<GenericAlias<'db>> {
    match rhs_ty {
        Type::GenericAlias(alias) => Some(alias),
        _ => {
            let value = rhs_ty.as_type_alias()?.value_type(db);
            match value {
                Type::GenericAlias(alias) => Some(alias),
                Type::NominalInstance(instance) => match instance.class(db, env) {
                    ClassType::Generic(alias) => Some(alias),
                    ClassType::NonGeneric(_) => None,
                },
                _ => None,
            }
        }
    }
}

/// [`parametric_is_target`] for a target written in *type position* — a checked
/// cast's `cast T` operand, which ty infers as the instance type rather than the
/// class object an `is`-rhs evaluates to. This is the only difference between
/// the two forms; both then classify through [`classify_parametric_is`].
pub(crate) fn parametric_cast_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    target_ty: Type<'db>,
) -> Option<GenericAlias<'db>> {
    match target_ty {
        Type::NominalInstance(instance) => match instance.class(db, env) {
            ClassType::Generic(alias) => Some(alias),
            ClassType::NonGeneric(_) => None,
        },
        Type::ProtocolInstance(instance) => match *instance.runtime_test_class(db)? {
            ClassType::Generic(alias) => Some(alias),
            ClassType::NonGeneric(_) => None,
        },
        // an alias name still resolves through the value-position rules
        _ => parametric_is_target(db, env, target_ty),
    }
}

/// Classify how `lhs is rhs` (keyword form) resolves, from the already-inferred
/// static type of the lhs. `rhs` evaluates to `rhs_alias` — it may be spelled
/// directly (`list[int]`), through an alias name whose value is that
/// specialization (`X = list[int]; … is X`), or through a PEP 695 alias.
///
/// Only a directly-subscripted target exposes its type arguments as syntax, so
/// the reified-cell token-equality path (which spells `T == <arg>`) is
/// available for a subscript rhs but not for an alias name; an alias name falls
/// back to the runtime probe.
pub(crate) fn classify_parametric_is<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    lhs_ty: Type<'db>,
    rhs_alias: crate::types::class::GenericAlias<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
) -> ParametricIsPlan {
    let target_origin = rhs_alias.origin(db);
    let target_args_ast: Vec<&ast::Expr> = match written.and_then(WrittenTarget::node) {
        Some(ast::Expr::Subscript(subscript)) => match subscript.slice.as_ref() {
            ast::Expr::Tuple(tuple) => tuple.elts.iter().collect(),
            single => vec![single],
        },
        _ => Vec::new(),
    };
    let mut plan = classify_value(
        db,
        env,
        file,
        lhs_ty.promote_numbers_in(db, env, file),
        rhs_alias,
        &target_args_ast,
        written,
    );
    // a protocol's instances never record the protocol, so `__orig_class__` can't answer it, but
    // basedpython reifies class attribute annotations, so a protocol whose members can all be
    // spelled is checked structurally against those. the protocol itself is not written in that
    // check, so one with no spelling, as `Data` in `Data | None` has none, is checked too
    if matches!(
        plan,
        ParametricIsPlan::Probe { .. } | ParametricIsPlan::ErasedTarget(_)
    ) && matches!(
        erased_target_reason(db, target_origin),
        Some(ErasedTargetReason::Protocol)
    ) {
        return protocol_structural_members(db, env, file, ClassType::Generic(rhs_alias))
            .map(|checks| ParametricIsPlan::ProtocolStructural(checks.into_boxed_slice()))
            .unwrap_or(ParametricIsPlan::ErasedTarget(ErasedTargetReason::Protocol));
    }
    // a builtin collection's instances can't hold the record the probe reads, so a plain list
    // answers `False` to `list[int]`, and an `is` test could only be right where it was never
    // needed
    if let ParametricIsPlan::Probe {
        holds_no_record, ..
    } = &mut plan
    {
        match erased_target_reason(db, target_origin) {
            // a tuple records nothing either, but it can't change, so the probe asks its
            // elements, each against its own target. an element target only a record answers is
            // the same dead end one level down
            Some(ErasedTargetReason::BuiltinCollection)
                if target_origin.is_known(db, KnownClass::Tuple) =>
            {
                *holds_no_record = rhs_alias.specialization(db).tuple(db).is_some_and(|tuple| {
                    tuple
                        .iter_element_types(db)
                        .any(|element| element_needs_record(db, env, element))
                });
            }
            Some(ErasedTargetReason::BuiltinCollection) => *holds_no_record = true,
            Some(reason) => return ParametricIsPlan::ErasedTarget(reason),
            None => {}
        }
    }
    // both remaining runtime residues write the target *as spelled* into the
    // emitted python — `_parametric_is(x, list[int], …)` and `T == list[int]` —
    // so a target the runtime refuses to subscript leaves nothing to evaluate
    //
    // here the target is the source's own type expression rather than something
    // invented, so the threshold is the opposite one: reject only on positive
    // evidence *against*. rejecting an unsettled target would turn
    // `x is Sequence[int]` — which runs perfectly well — into an error
    if matches!(
        plan,
        ParametricIsPlan::Probe { .. } | ParametricIsPlan::TokenEq { .. }
    ) && runtime_subscript(db, env, target_origin) == RuntimeSubscript::Unsupported
    {
        // what a bare test reads the class as decides whether it is a test of the class alone,
        // which `class_target_plan` answers with `isinstance`
        let bare = target_origin.default_specialization(db);
        let asks_even_bare = !matches!(bare, ClassType::Generic(alias)
            if asks_only_about_class(db, env, alias));
        return ParametricIsPlan::ErasedTarget(ErasedTargetReason::NotSubscriptable {
            asks_even_bare: asks_even_bare.then(|| target_origin.name(db).clone()),
        });
    }
    plan
}

/// basedpython: how a type test — `value is Target` — resolves, for *any*
/// target type.
///
/// The right-hand side of a type test is a type expression, so an unusable
/// target has already been reported as `invalid-type-form` by the time this
/// runs. What is left is a narrower question: does the type it named have a
/// runtime form? A test must *earn* its `True` — it narrows — so a target the
/// runtime can only partly check is rejected rather than approximated. That
/// rules out a `TypedDict` (its instances are plain dicts), a callable type
/// (the runtime sees only that a value is callable), and `Any`.
///
/// `written` is the source the target was written as, which the specialization plans use to
/// spell type arguments back out. checked where the test runs
/// ([`WrittenTarget::checked`]), every name a spelling reads must hold there the binding the
/// checker resolved ([`runtime_binding`]), and a target whose names do not is
/// [`ErasedTargetReason::NotAtRuntime`]. inference plans with an unchecked target
///
/// `value_ty` is taken exactly as the value has it — a construction's `final A`
/// is disjoint from an unrelated class in a way a plain `A` is not, and that is
/// the whole point of tracking it. Only the specialization path widens, where a
/// literal argument would otherwise decide a test the runtime cannot.
pub(crate) fn type_test_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value_ty: Type<'db>,
    target: Type<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
) -> ParametricIsPlan {
    // nothing at runtime can say what a type isn't, however deep in the target it is asked
    if any_over_type(
        db,
        env,
        target,
        false,
        |part| matches!(part, Type::Intersection(intersection) if !intersection.negative(db).is_empty()),
    ) {
        return ParametricIsPlan::ErasedTarget(ErasedTargetReason::Intersection);
    }
    let plan = type_test_plan_seen(db, env, file, value_ty, target, written, &mut Vec::new());
    // each spelling the plan rebuilds is written where the test is: one for a union's arm
    // has no node of its own to have been asked about
    if let Some(site) = written.and_then(|written| written.site(db))
        && let Some((name, binding)) = plan
            .spellings()
            .into_iter()
            .find_map(|spelling| spelling.unbound_read(db, env, site))
    {
        return ParametricIsPlan::ErasedTarget(ErasedTargetReason::NotAtRuntime(name, binding));
    }
    plan
}

/// what the types settle the answer of `value is target` to, where `plan` is how it is tested:
/// `Some(false)` where the value can't have the target, `Some(true)` where it always does and
/// the runtime test says so of every such value, and `None` where the value has to be asked
///
/// a test answered by what a value records says `False` of a value made where nothing recorded
/// it, though the value has the type, so the types settle such a test only as `False`. the
/// lowering never folds on this: the value's type is the checker's claim about it, and the test
/// is what checks the claim
pub(crate) fn settled_type_test<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value_ty: Type<'db>,
    target: Type<'db>,
    plan: &ParametricIsPlan,
) -> Option<bool> {
    if let ParametricIsPlan::Fold(holds) = plan {
        return Some(*holds);
    }
    // an `Unknown` target is not evidence of anything: every value is a subtype of it
    if target.is_dynamic() {
        return None;
    }
    // the type of a parameter written without one is what the body asks of it, and this test is
    // among what it asks: `def f(x): assert x is int` makes `x` an `int` by the assertion alone
    if any_over_type(db, env, value_ty, false, |part| {
        matches!(
            part,
            Type::TypeVar(typevar)
                if typevar.typevar(db).kind(db) == TypeVarKind::InferredParameter
        )
    }) {
        return None;
    }
    if value_ty.is_subtype_of(db, env, target) {
        return plan.narrows_negatively().then_some(true);
    }
    value_ty.is_disjoint_from(db, env, target).then_some(false)
}

/// why a value cannot be tested against `ty` through a type parameter holding it, if it cannot:
/// the answer [`type_test_plan`] gives for `value is ty` written in place, for a test that reads
/// `ty` out of the parameter rather than spelling it. a union is tested arm by arm, and a type
/// parameter of the code around it holds its own argument, which is that parameter's to answer for
///
/// this reads what a body forwards, so it is asked once the file is inferred
pub(crate) fn untestable_type_argument<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
    written: &ast::Expr,
) -> Option<ErasedTargetReason> {
    // a name that evaluates to the class itself spells it, in place as much as in a cell, whatever
    // the module that defines it calls it. a name for a union has no such word for its arms
    let spelled =
        class_tested_against(db, env, ty).is_some() && evaluates_to_its_target(written, false);
    untestable_type(db, env, file, ty, spelled, &mut Vec::new())
}

/// [`untestable_type_argument`] for a type argument the checker solved rather than one the source
/// wrote. it has a spelling, or the call has been refused for that, and the question is about what
/// that spelling holds: a `1.5` is written as `float`, which a value can be tested against, while
/// a `NewType` is written as itself, which no value can
pub(crate) fn untestable_solved_type_argument<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<ErasedTargetReason> {
    untestable_type(
        db,
        env,
        file,
        type_argument_as_written(db, env, file, ty),
        false,
        &mut Vec::new(),
    )
}

/// the type [`spell_type`] writes for `ty`, which is `ty` but for a literal the runtime has no way
/// of recording
fn type_argument_as_written<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Type<'db> {
    match ty {
        Type::LiteralValue(literal)
            if matches!(
                literal_value_spelling(db, env, file, literal, TypeParamCells::Written),
                LiteralValueSpelling::NotRecordable
            ) =>
        {
            literal.fallback_instance(db, env)
        }
        Type::Union(union) => union.map(db, env, |element| {
            type_argument_as_written(db, env, file, *element)
        }),
        _ => ty,
    }
}

fn untestable_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
    spelled: bool,
    open: &mut Vec<Type<'db>>,
) -> Option<ErasedTargetReason> {
    match ty {
        Type::TypeAlias(alias) => {
            if open.contains(&ty) {
                return None;
            }
            open.push(ty);
            let reason = untestable_type(db, env, file, alias.value_type(db), spelled, open);
            open.pop();
            reason
        }
        Type::Restricted(restricted) => {
            untestable_type(db, env, file, restricted.value_type(db), spelled, open)
        }
        Type::Union(union) => union
            .elements(db)
            .iter()
            .find_map(|element| untestable_type(db, env, file, *element, spelled, open)),
        Type::TypeVar(bound_typevar) if holds_type_argument(db, bound_typevar) => None,
        // the type parameter holds a value the other module made, under a name it decides,
        // and a test in place has no way to name the class either
        _ if !spelled
            && class_tested_against(db, env, ty)
                .is_some_and(|class| is_private_to_another_file(db, file, class)) =>
        {
            Some(ErasedTargetReason::Unspellable)
        }
        _ => {
            let plan = type_test_plan(
                db,
                env,
                file,
                Type::object(),
                ty,
                Some(WrittenTarget::held()),
            );
            match plan {
                ParametricIsPlan::ErasedTarget(reason) => Some(reason),
                _ => None,
            }
        }
    }
}

/// the class a test against `ty` is about, whatever form it asks about it in
fn class_tested_against<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<ClassLiteral<'db>> {
    match ty {
        Type::SubclassOf(subclass) => subclass
            .subclass_of()
            .into_class(db, env)
            .map(|class| class.class_literal(db)),
        Type::LiteralValue(literal) => literal.as_enum().map(|member| member.enum_class(db)),
        _ => target_class(db, env, ty).map(|class| class.class_literal(db)),
    }
}

/// whether `literal` is, or is nested in, a `private` symbol of a file other than `file`, which
/// that file emits under a name of its own
fn is_private_to_another_file<'db>(
    db: &'db dyn Db,
    file: File,
    literal: ClassLiteral<'db>,
) -> bool {
    let class_file = literal.file(db);
    let within = literal.qualified_name(db).components_within_file();
    let name = within
        .first()
        .map_or(literal.name(db).as_str(), String::as_str);
    class_file != file && crate::types::visibility::private_symbols(db, class_file).contains(name)
}

/// whether the code around `bound_typevar` has its type argument at runtime: a function holds one
/// it reifies or forwards, and a class one that it or a base reads
fn holds_type_argument<'db>(db: &'db dyn Db, bound_typevar: BoundTypeVarInstance<'db>) -> bool {
    if TypeParamCells::Lowered(None).has_cell(db, bound_typevar) {
        return true;
    }
    let BindingContext::Definition(definition) = bound_typevar.binding_context(db) else {
        return false;
    };
    binding_type(db, definition)
        .as_class_literal()
        .and_then(ClassLiteral::as_static)
        .is_some_and(|class| class.inherits_reification(db))
}

/// [`type_test_plan`] carrying the aliases already opened on the way here.
///
/// A `type` alias may name itself — `type A = int | B` with `type B = str | A`
/// — and the plan for one is the plan for its value, so following that without
/// a record would not terminate.
fn type_test_plan_seen<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value_ty: Type<'db>,
    target: Type<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
    open: &mut Vec<Type<'db>>,
) -> ParametricIsPlan {
    // an `Unknown` target is not evidence of anything: every value is a subtype
    // of it, and folding on that would answer `True` for a test the source got
    // wrong somewhere else
    if target.is_dynamic() {
        return runtime_test_plan(db, env, file, value_ty, target, written, open);
    }
    // a test is answered by the value it is given, never by the value's static type: that type
    // is the checker's claim, which may rest on a narrowing a call has since undone. a target
    // every value has, or none does, is answered by the target alone, which keeps a target
    // the runtime has no form of working: `x is Never` is `False` without the runtime ever
    // seeing `Never`
    let every_value = Type::object();
    if every_value.is_subtype_of(db, env, target) {
        return ParametricIsPlan::Fold(true);
    }
    if every_value.is_disjoint_from(db, env, target) {
        return ParametricIsPlan::Fold(false);
    }
    runtime_test_plan(db, env, file, value_ty, target, written, open)
}

/// The runtime residue of a type test whose answer the static types do not
/// already give. Split from [`type_test_plan`] so a union arm can be planned
/// without re-asking the static question the whole test already answered.
fn runtime_test_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value_ty: Type<'db>,
    target: Type<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
    open: &mut Vec<Type<'db>>,
) -> ParametricIsPlan {
    if target.is_none(db) {
        return ParametricIsPlan::IsNone;
    }
    match target {
        // an alias stands for its value, and a use-site modifier (`final T`)
        // constrains how the value may be used rather than what it is at
        // runtime — neither adds anything a runtime check could look for
        Type::TypeAlias(alias) => {
            // an alias that names itself has no value to resolve to, and the
            // definition is reported where it is written
            if open.contains(&target) {
                return ParametricIsPlan::Unresolved;
            }
            open.push(target);
            let plan = runtime_test_plan(
                db,
                env,
                file,
                value_ty,
                alias.value_type(db),
                written.map(WrittenTarget::part),
                open,
            );
            open.pop();
            plan
        }
        // a use-site modifier is not python, so the source no longer spells
        // what is left once it is dropped
        Type::Restricted(restricted) => runtime_test_plan(
            db,
            env,
            file,
            value_ty,
            restricted.value_type(db),
            written.map(WrittenTarget::part),
            open,
        ),

        // a value satisfies a union as soon as it satisfies one arm. the arms
        // are planned separately because a union need not be spelled as one:
        // `type AU = int | str` names it with a single identifier, and
        // `isinstance` cannot take the alias object that identifier evaluates to
        Type::Union(union) => {
            let mut arms = Vec::with_capacity(union.elements(db).len());
            for element in union.elements(db) {
                // the source spells the union, not this arm, so the arm's own
                // plan may not read type arguments back out of it
                let arm = type_test_plan_seen(
                    db,
                    env,
                    file,
                    value_ty,
                    *element,
                    written.map(WrittenTarget::part),
                    open,
                );
                // one unusable arm makes the whole disjunction unusable: it may
                // not quietly fold to `False`, since that would answer `False`
                // for a value the arm would have accepted
                if let ParametricIsPlan::ErasedTarget(reason) = arm {
                    return ParametricIsPlan::ErasedTarget(reason);
                }
                // an arm the checker could not read has no spelling of its own,
                // and the source spells the union rather than the arm — so the
                // whole test falls back to what the source wrote
                if matches!(arm, ParametricIsPlan::Unresolved) {
                    return ParametricIsPlan::Unresolved;
                }
                arms.push(arm);
            }
            ParametricIsPlan::Union(arms.into_boxed_slice())
        }

        // a predicate's result is a `bool` at run time, whatever it says of its argument, so a
        // test written against one asks for a `bool`. a type parameter holding one holds the
        // `typing` form, which no runtime test takes
        Type::TypeIs(_) | Type::TypeGuard(_)
            if written.is_some_and(|written| !written.is_held()) =>
        {
            runtime_test_plan(
                db,
                env,
                file,
                value_ty,
                KnownClass::Bool.to_instance(db, env),
                written.map(WrittenTarget::part),
                open,
            )
        }

        // a literal type holds exactly the values equal to it, which is what
        // the runtime compares. an enum member is a literal too, and its
        // equality is identity
        Type::LiteralValue(literal) => literal_target_plan(db, env, file, literal, written),

        // a sentinel is the one value of its type, so identity is exact, as for an enum member
        Type::KnownInstance(KnownInstanceType::Sentinel(sentinel)) => {
            match written_or_spelled(db, env, written, false, || {
                spell_sentinel_name(db, env, file, sentinel, TypeParamCells::Written)
            }) {
                Ok(spelling) => ParametricIsPlan::Identity(spelling),
                Err(reason) => ParametricIsPlan::ErasedTarget(reason),
            }
        }

        // `type[C]`: the runtime can check this one in full — the value must be
        // a class, and a subclass of `C`
        Type::SubclassOf(subclass) => match subclass.subclass_of().into_class(db, env) {
            // `type[C]` is written as a subscript, so the source spells the
            // subscript rather than `C` — the spelling has to be rebuilt
            Some(class) => match spell_class(db, env, file, class) {
                Some(spelling) => ParametricIsPlan::Subclass(TargetSpelling::Rebuilt(spelling)),
                None if written.is_some_and(WrittenTarget::is_held) => {
                    ParametricIsPlan::Subclass(TargetSpelling::Written)
                }
                None => ParametricIsPlan::ErasedTarget(ErasedTargetReason::Unspellable),
            },
            // `type[Any]`, or `type[<protocol>]` — the value must be a class,
            // and `issubclass` has nothing it can ask beyond that
            None => ParametricIsPlan::ErasedTarget(ErasedTargetReason::Subclass),
        },

        Type::NominalInstance(_) | Type::ProtocolInstance(_) => {
            class_target_plan(db, env, file, value_ty, target, written)
        }

        // the value's type is carried by a reified type parameter on the
        // *target* side — `x is T` where `T` is reified spells `T` itself. a function's holds it
        // in its closure and a class's is read through the method's receiver, which the lowering
        // of a reified class's read binds under the parameter's name
        Type::TypeVar(bound_typevar)
            if is_reified_function_typevar(db, bound_typevar)
                || bound_typevar.is_reified_class_typevar(db) =>
        {
            ParametricIsPlan::Cell(RuntimeSpelling::text(bound_typevar.name(db).as_str()))
        }

        // `Any` really does admit every value and is worth rejecting. `Unknown`
        // is what an already-reported error leaves behind, and a second report
        // on the same target would only repeat it
        Type::Dynamic(crate::types::DynamicType::Any) => {
            ParametricIsPlan::ErasedTarget(ErasedTargetReason::Dynamic)
        }
        Type::Dynamic(_) => ParametricIsPlan::Unresolved,
        // a bare `Callable` is exactly what `callable()` answers; only a
        // *signature* asks for something the value does not record
        Type::Callable(callable)
            if callable.signatures(db).iter().all(is_unannotated_signature) =>
        {
            ParametricIsPlan::IsCallable
        }
        Type::Callable(_) => ParametricIsPlan::ErasedTarget(ErasedTargetReason::Callable),
        Type::Intersection(_) => ParametricIsPlan::ErasedTarget(ErasedTargetReason::Intersection),
        // a `TypedDict`'s inhabitants are plain dicts: nothing at runtime
        // records which one a dict was built as
        Type::TypedDict(_) => ParametricIsPlan::ErasedTarget(ErasedTargetReason::TypedDict),
        _ => ParametricIsPlan::ErasedTarget(ErasedTargetReason::Unspellable),
    }
}

/// The runtime test for a literal target. A `TypedDict`-like erasure is not
/// good enough here: the type holds exactly the values equal to the literal, so
/// the check is that equality.
fn literal_target_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    literal: crate::types::LiteralValueType<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
) -> ParametricIsPlan {
    let unspellable = ParametricIsPlan::ErasedTarget(ErasedTargetReason::Unspellable);
    // the guard names a builtin, and the value is the source's own literal where it wrote
    // one
    let literal_written = written
        .and_then(WrittenTarget::node)
        .is_some_and(|node| node.is_literal_expr() || matches!(node, ast::Expr::UnaryOp(_)));
    let equality = |class: &str, value: String| ParametricIsPlan::Equality {
        class: class.to_owned(),
        value: if literal_written {
            TargetSpelling::Written
        } else {
            TargetSpelling::Rebuilt(RuntimeSpelling::text(value))
        },
    };
    match literal.kind() {
        // a pattern is a set of strings, and the regular expression that spells
        // it decides exactly the language `matches_str` decides
        LiteralValueTypeKind::Template(template) => match template_pattern(db, env, template) {
            Some(pattern) => ParametricIsPlan::Pattern(pattern),
            None => unspellable,
        },
        // a range is the exact ints between its ends, which the class guard and two
        // comparisons decide
        LiteralValueTypeKind::IntRange(range) => {
            let interval = range.interval(db);
            ParametricIsPlan::IntRange {
                lower: interval.lower(),
                upper: interval.upper(),
            }
        }
        LiteralValueTypeKind::Bool(value) => {
            equality("bool", (if value { "True" } else { "False" }).to_owned())
        }
        LiteralValueTypeKind::Int(value) => equality("int", value.as_i64().to_string()),
        LiteralValueTypeKind::String(value) => equality("str", python_str_literal(value.value(db))),
        LiteralValueTypeKind::Bytes(value) => {
            equality("bytes", python_bytes_literal(value.value(db)))
        }
        // an enum member is a singleton, so identity is exact — and it is the
        // comparison `Enum.__eq__` performs anyway
        LiteralValueTypeKind::Enum(member) => {
            match written_or_spelled(db, env, written, false, || {
                spell_class_literal(db, env, file, member.enum_class(db)).map(|mut class| {
                    class.push_str(&format!(".{}", member.name(db)));
                    class
                })
            }) {
                Ok(spelling) => ParametricIsPlan::Identity(spelling),
                Err(reason) => ParametricIsPlan::ErasedTarget(reason),
            }
        }
        // `LiteralString` is the *property* of having been written as a literal,
        // which nothing about a value at runtime records; `float` and `complex`
        // literals are values the checker tracks but does not promise are
        // distinguishable from equal ones
        LiteralValueTypeKind::LiteralString
        | LiteralValueTypeKind::Float(_)
        | LiteralValueTypeKind::Complex(_) => {
            ParametricIsPlan::ErasedTarget(ErasedTargetReason::UncomparableLiteral)
        }
    }
}

/// a type test's target as the source wrote it, and whether what the names it is written with
/// hold where the test runs is asked
#[derive(Clone, Copy)]
pub(crate) struct WrittenTarget<'a, 'db> {
    /// `None` when nothing writes the target, because the runtime already holds it as a value
    node: Option<&'a ast::Expr>,
    /// present once the scopes around the test are inferred, which the question needs
    inferred: Option<InferredInCheckOrder<'db>>,
    /// whether the target is a part of what `node` writes, an arm of its union or the value of
    /// its alias, which `node` is the place of and does not spell
    part: bool,
}

impl<'a, 'db> WrittenTarget<'a, 'db> {
    /// a target whose names are not asked about, as inference plans a test: what they hold
    /// where it runs is asked once the file is inferred ([`crate::types::runtime_reads`])
    pub(crate) fn unchecked(node: &'a ast::Expr) -> Self {
        Self {
            node: Some(node),
            inferred: None,
            part: false,
        }
    }

    /// a target a type parameter holds: the test reads the value out of the parameter, so no
    /// name has to spell it where the test is written
    fn held() -> Self {
        Self {
            node: None,
            inferred: None,
            part: false,
        }
    }

    /// a part of this target, written where this one is
    fn part(self) -> Self {
        Self { part: true, ..self }
    }

    fn is_held(self) -> bool {
        self.node.is_none()
    }

    /// a target whose names must hold, where the test runs, the bindings the checker resolved
    pub(crate) fn checked(node: &'a ast::Expr, inferred: InferredInCheckOrder<'db>) -> Self {
        Self {
            node: Some(node),
            inferred: Some(inferred),
            part: false,
        }
    }

    /// what spells the target, which a part of one has nothing of
    fn node(self) -> Option<&'a ast::Expr> {
        self.node.filter(|_| !self.part)
    }

    /// the code the test is written in, once it is inferred
    fn scope(
        self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        file: File,
    ) -> Option<(ProgramFile<'db>, FileScopeId)> {
        self.inferred?;
        let program_file = env.program_file_of(db, file);
        let scope = semantic_index(db, program_file).try_expression_scope_id(self.node?)?;
        Some((program_file, scope))
    }

    fn site(self, db: &'db dyn Db) -> Option<RuntimeSite<'db>> {
        Some(RuntimeSite::at(db, self.node?, self.inferred?))
    }
}

/// how a target is written into the emitted python: the spelling rebuilt from
/// the type, or the source's own text where that is what the runtime evaluates.
///
/// The rebuilt spelling is preferred, because the source names a *type* and the
/// emitted check needs a *value*, and the two part company far more often than
/// they look like they do: a PEP 695 alias evaluates to a `TypeAliasType`,
/// `Literal[…]` and `Annotated[…]` to special forms, `list[Any]` to a
/// subscripted generic — none of which `isinstance` will take. Falling back to
/// the source is for the one case rebuilding cannot express: a class the
/// emitting module cannot name as a global, such as an enum's attached variant
/// or a class imported under another name. Only a plain dotted name qualifies,
/// and only a [`Probe`](ParametricIsPlan::Probe) also accepts a subscript,
/// whose value is the specialization it unwinds.
///
/// the written node is evaluated where it stands, and a rebuilt spelling where the test is
/// written, so at a `site` each has to read names that hold there the bindings the checker
/// resolved ([`runtime_binding`]): a class imported under `if TYPE_CHECKING:` is one the
/// checker resolves and the program does not have. without a site neither is asked, and the
/// rebuilt spelling is taken wherever there is one
fn written_or_spelled<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
    subscript_evaluates: bool,
    spell: impl FnOnce() -> Option<RuntimeSpelling>,
) -> Result<TargetSpelling, ErasedTargetReason> {
    let site = written.and_then(|written| written.site(db));
    let mut unbound = None;
    if let Some(spelling) = spell() {
        match site.and_then(|site| spelling.unbound_read(db, env, site)) {
            None => return Ok(TargetSpelling::Rebuilt(spelling)),
            Some(read) => unbound = Some(read),
        }
    }
    if written.is_some_and(WrittenTarget::is_held) {
        return Ok(TargetSpelling::Written);
    }
    // what names a part of a target where the test is written is asked once the file is
    // inferred. inference takes it that something does, and the question reports if not
    if written.is_some_and(|written| written.part && written.inferred.is_none()) {
        return Ok(TargetSpelling::Written);
    }
    let Some(node) = written
        .and_then(WrittenTarget::node)
        .filter(|node| evaluates_to_its_target(node, subscript_evaluates))
    else {
        return Err(
            unbound.map_or(ErasedTargetReason::Unspellable, |(name, binding)| {
                ErasedTargetReason::NotAtRuntime(name, binding)
            }),
        );
    };
    let Some(site) = site else {
        return Ok(TargetSpelling::Written);
    };
    match written_unbound_read(db, env, node, site.inferred()) {
        None => Ok(TargetSpelling::Written),
        Some((name, binding)) => Err(ErasedTargetReason::NotAtRuntime(name, binding)),
    }
}

/// the first name the written expression `node` reads that does not hold, where `node` is
/// written, the binding the checker resolved — with what it holds instead. the same question
/// [`RuntimeSpelling::unbound_read`] asks of a spelling the checker writes, asked of one the
/// source wrote
pub(crate) fn written_unbound_read<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    node: &ast::Expr,
    inferred: InferredInCheckOrder<'db>,
) -> Option<(Name, RuntimeBinding)> {
    struct Names<'a, 'db> {
        db: &'db dyn Db,
        env: &'a ProgramEnvironment<'db>,
        inferred: InferredInCheckOrder<'db>,
        found: Option<(Name, RuntimeBinding)>,
    }
    impl<'ast> ast::visitor::Visitor<'ast> for Names<'_, '_> {
        fn visit_expr(&mut self, expr: &'ast ast::Expr) {
            if self.found.is_some() {
                return;
            }
            if let ast::Expr::Name(name) = expr {
                let binding = runtime_binding(
                    self.db,
                    self.env,
                    RuntimeRead::Written(ast::ExprRef::from(expr)),
                    self.inferred,
                );
                if binding != RuntimeBinding::Bound {
                    self.found = Some((name.id.clone(), binding));
                }
                return;
            }
            ast::visitor::walk_expr(self, expr);
        }
    }
    let mut names = Names {
        db,
        env,
        inferred,
        found: None,
    };
    ast::visitor::Visitor::visit_expr(&mut names, node);
    names.found
}

/// whether the runtime value of `node` is the thing the type it names denotes
fn evaluates_to_its_target(node: &ast::Expr, subscript_evaluates: bool) -> bool {
    match node {
        ast::Expr::Name(_) => true,
        ast::Expr::Attribute(attribute) => evaluates_to_its_target(&attribute.value, false),
        ast::Expr::Subscript(subscript) if subscript_evaluates => {
            evaluates_to_its_target(&subscript.value, false)
        }
        _ => false,
    }
}

/// a python string literal for `value`, escaped so the emitted source reads it
/// back character for character.
pub fn python_str_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ch if ch.is_control() || ch == '"' => push_escaped_char(ch, &mut out),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// a python bytes literal for `value`, written one `\xNN` escape per byte so
/// every byte round-trips whatever it is
pub fn python_bytes_literal(value: &[u8]) -> String {
    let mut out = String::with_capacity(value.len() * 4 + 3);
    out.push_str("b\"");
    for byte in value {
        let _ = write!(out, "\\x{byte:02x}");
    }
    out.push('"');
    out
}

/// whether `alias` is tested at runtime by its class alone, as a bare generic class is
///
/// a specialization with only dynamic arguments means every specialization, which is the class.
/// so does the one the class on its own means in a type expression: `tuple` is `(*: object)`,
/// which every tuple is, and `frozenset` is `frozenset[Hashable]`. so does one every instance of
/// the class holds, such as `range[int]`: `range`'s one parameter is covariant and bounded by
/// `int`, so every range is a `range[int]`. that one is taken as its class only where the runtime
/// cannot subscript the class, and so the specialization has no spelling a probe or a record could
/// carry: a class the runtime can subscript keeps the parametric engine every other specialization
/// of it has, which answers alike whatever form the test is written in
pub(crate) fn asks_only_about_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    alias: GenericAlias<'db>,
) -> bool {
    let is_protocol = alias.origin(db).is_protocol(db);
    let arguments = alias.specialization(db).types(db);
    // an open parameter list says nothing of a protocol's other members, which are checked one
    // by one
    if is_protocol
        && arguments
            .iter()
            .any(|argument| matches!(argument, Type::Callable(_)))
    {
        return false;
    }
    arguments
        .iter()
        .all(|argument| is_open_argument(db, *argument))
        || is_its_bare_class(db, env, alias)
        || is_its_unsubscriptable_class(db, env, alias)
}

/// whether `argument`, a type argument of a type test's target, holds for every argument a value
/// has in its place: `*` and `dynamic`, and for a `ParamSpec` also `...`, which leaves the
/// parameter list as open as `dynamic` leaves the type of a type variable
fn is_open_argument<'db>(db: &'db dyn Db, argument: Type<'db>) -> bool {
    match argument {
        Type::Callable(callable) => callable.is_gradual_paramspec_value(db),
        _ => argument.is_dynamic(),
    }
}

/// whether `alias` is what its class means written on its own in a type expression
fn is_its_bare_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    alias: GenericAlias<'db>,
) -> bool {
    Type::instance(db, env, alias.origin(db).top_materialization(db))
        == Type::instance(db, env, ClassType::Generic(alias))
}

/// whether `alias` is a specialization every instance holds of a class the runtime cannot
/// subscript, as `range[int]` is. it has no spelling of its own, and needs none: the class says
/// all it does, so it is spelled, recorded and checked as the class
pub(crate) fn is_its_unsubscriptable_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    alias: GenericAlias<'db>,
) -> bool {
    runtime_subscript(db, env, alias.origin(db)) == RuntimeSubscript::Unsupported
        && holds_every_instance(db, env, alias)
}

/// whether every instance of `alias`'s class is an instance of `alias`. a class with an
/// invariant parameter has no specialization that holds the others
fn holds_every_instance<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    alias: GenericAlias<'db>,
) -> bool {
    let origin = alias.origin(db);
    let Some(context) = origin.generic_context(db) else {
        return false;
    };
    // the specialization every other one lies under: each covariant parameter at its bound,
    // and each contravariant or bivariant one at `Never`
    let mut widest = Vec::new();
    for typevar in context.variables(db) {
        widest.push(match typevar.variance(db) {
            TypeVarVariance::Covariant => typevar.typevar(db).declared_ceiling(db, env),
            TypeVarVariance::Contravariant | TypeVarVariance::Bivariant => Type::Never,
            TypeVarVariance::Invariant => return false,
        });
    }
    let widest = origin.apply_specialization(db, |context| context.specialize(db, widest));
    Type::instance(db, env, widest).is_subtype_of(
        db,
        env,
        Type::instance(db, env, ClassType::Generic(alias)),
    )
}

/// The runtime test for an instance target — the common case, and the one the
/// parametric engine already answered for a specialization.
fn class_target_plan<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value_ty: Type<'db>,
    target: Type<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
) -> ParametricIsPlan {
    let Some(class) = target_class(db, env, target) else {
        return ParametricIsPlan::ErasedTarget(ErasedTargetReason::Unspellable);
    };
    let literal = class.class_literal(db);
    // a `TypedDict`'s instances are plain dicts, so the only runtime question
    // is whether the value is a `dict` — every key and value type would be
    // assumed. a test that must earn its `True` cannot assume them
    if literal.is_typed_dict(db) {
        return ParametricIsPlan::ErasedTarget(ErasedTargetReason::TypedDict);
    }
    match class {
        // a bare generic class in a type expression means every specialization
        // of it, which is the class itself — and `isinstance` answers exactly
        // that. only *written* arguments give the parametric engine something
        // to check, except to a class the runtime cannot subscript, where a
        // specialization every instance holds (`range[int]`) is the class too
        //
        // python refuses an `isinstance` against a protocol that is not `@runtime_checkable`, so
        // that one is left to be tested by its members
        ClassType::Generic(alias)
            if asks_only_about_class(db, env, alias)
                && class
                    .into_protocol_class(db)
                    .is_none_or(|protocol| protocol.is_runtime_checkable(db)) =>
        {
            match written_or_spelled(db, env, written, false, || {
                spell_class_literal(db, env, file, alias.origin(db)).or_else(|| {
                    let (written_in, scope) = written?.scope(db, env, file)?;
                    let cells = TypeParamCells::WrittenIn {
                        file: written_in,
                        scope,
                        min_version: None,
                    };
                    let origin = alias.origin(db);
                    spell_class_name(db, env, file, origin, cells)
                })
            }) {
                Ok(spelling) => ParametricIsPlan::Isinstance(spelling),
                Err(reason) => ParametricIsPlan::ErasedTarget(reason),
            }
        }
        // a specialization keeps the engine it always had: reified cells,
        // an `__orig_class__` probe, or a structural protocol check
        ClassType::Generic(alias) => {
            classify_parametric_is(db, env, file, value_ty, alias, written)
        }
        ClassType::NonGeneric(_) => {
            // an interface something visibly conforms to is answered by the
            // registry rather than by the class hierarchy, so it is checkable
            // even though a conforming type is not a subclass
            if let Some((members, declared_in)) =
                conformance_members(db, ProgramFile::new(db, file, env.program(db)), class)
            {
                return match written_or_spelled(db, env, written, false, || {
                    spell_class(db, env, file, class)
                        .or_else(|| spell_target_at(db, env, file, class, written?))
                }) {
                    Ok(target) => ParametricIsPlan::Conformance {
                        target,
                        members,
                        declared_in,
                    },
                    Err(reason) => ParametricIsPlan::ErasedTarget(reason),
                };
            }
            if let Some(protocol) = class.into_protocol_class(db) {
                // `@runtime_checkable` is the author's own statement that
                // `isinstance` may take the class, and it is what python then
                // checks — that the members are present
                if !protocol.is_runtime_checkable(db) {
                    // basedpython reifies class annotations, so a protocol whose
                    // members all have a runtime spelling can be checked against
                    // them member by member — a stricter answer than presence,
                    // and the only one available without the decorator
                    return match protocol_structural_members(db, env, file, class) {
                        Some(checks) => {
                            ParametricIsPlan::ProtocolStructural(checks.into_boxed_slice())
                        }
                        None => ParametricIsPlan::ErasedTarget(
                            ErasedTargetReason::NonRuntimeCheckableProtocol,
                        ),
                    };
                }
            }
            match written_or_spelled(db, env, written, false, || {
                spell_class(db, env, file, class)
                    .or_else(|| spell_target_at(db, env, file, class, written?))
            }) {
                Ok(spelling) => ParametricIsPlan::Isinstance(spelling),
                Err(reason) => ParametricIsPlan::ErasedTarget(reason),
            }
        }
    }
}

/// The required member names of `class` when something in `file`'s scope
/// visibly conforms to it, with the modules declaring those conformances, or
/// `None` when it is not a conformance interface.
fn conformance_members<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    class: ClassType<'db>,
) -> Option<(Vec<String>, Vec<File>)> {
    let mut declared_in: Vec<File> = Vec::new();
    for (extension, declared) in crate::types::conformance::visible_conformances(db, file) {
        let module = extension.file(db);
        if declared.class_literal(db) == class.class_literal(db) && !declared_in.contains(&module) {
            declared_in.push(module);
        }
    }
    if declared_in.is_empty() {
        return None;
    }
    let members = crate::types::conformance::interface_requirements(db, class)
        .iter()
        .map(ToString::to_string)
        .collect();
    Some((members, declared_in))
}

/// whether a callable signature says nothing beyond "this is callable" — the
/// gradual form `Callable[..., Any]` the bare `Callable` denotes
fn is_unannotated_signature(signature: &crate::types::signatures::Signature<'_>) -> bool {
    let parameters = signature.parameters();
    (parameters.is_gradual() && signature.return_ty.is_dynamic())
        || (parameters.is_fully_top() && signature.return_ty.is_object())
}

/// The class an instance target names, for both the nominal and the protocol
/// spelling of one.
fn target_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    target: Type<'db>,
) -> Option<ClassType<'db>> {
    match target {
        Type::NominalInstance(instance) => Some(instance.class(db, env)),
        Type::ProtocolInstance(instance) => instance.runtime_test_class(db).map(|class| *class),
        _ => None,
    }
}

/// The regular expression that matches exactly the strings a template literal
/// type produces, for `re.fullmatch`, or `None` when one of its holes has no
/// regular-expression spelling.
///
/// The holes are read through the same [`HoleShape`](crate::types::template::HoleShape)
/// classification
/// `matches_str` uses, so the runtime test and the static one decide the same
/// language rather than two that happen to agree on the cases anyone tried.
fn template_pattern<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    template: crate::types::template::TemplateLiteralType<'db>,
) -> Option<String> {
    let mut pattern = String::new();
    for part in template.parts(db) {
        match part {
            crate::types::template::TemplatePart::Text(text) => {
                escape_regex(text.as_str(), &mut pattern);
            }
            crate::types::template::TemplatePart::Hole(hole) => {
                pattern.push_str(crate::types::template::HoleShape::of(db, env, *hole).regex()?);
            }
        }
    }
    Some(pattern)
}

/// a template literal type in `ty` whose pattern has no regular expression, a hole of a
/// `LiteralRange` or a `Character` in it, so a runtime check of `ty` can test that a value is a
/// `str` and nothing about which one
pub(crate) fn unpatterned_template<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<Type<'db>> {
    let found = std::cell::Cell::new(None);
    any_over_type(db, env, ty, false, |part| {
        let unpatterned = part
            .as_literal_value()
            .and_then(LiteralValueType::as_template)
            .is_some_and(|template| template_pattern(db, env, template).is_none());
        if unpatterned {
            found.set(Some(part));
        }
        unpatterned
    });
    found.get()
}

/// Append `text` to `pattern` with every character python's `re` gives a
/// meaning escaped, so the text matches itself.
///
/// A character the emitted source cannot carry — anything the `str` escaping
/// below would have to spell — is written as its own `\\xNN` / `\\uNNNN`
/// escape, which `re` reads as that character. Passing one through raw would
/// put a literal control byte in the python, and CPython refuses to compile a
/// source containing a NUL at all.
fn escape_regex(text: &str, pattern: &mut String) {
    for ch in text.chars() {
        if "\\.^$*+?()[]{}|-#&~".contains(ch) {
            pattern.push('\\');
            pattern.push(ch);
        } else if ch.is_control() || ch == '"' {
            push_escaped_char(ch, pattern);
        } else {
            pattern.push(ch);
        }
    }
}

/// Write `ch` as the escape a python string literal reads back as that
/// character. Used for anything the emitted source cannot carry raw.
fn push_escaped_char(ch: char, out: &mut String) {
    match ch {
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '"' => out.push_str("\\\""),
        ch if (ch as u32) < 0x100 => {
            let _ = write!(out, "\\x{:02x}", ch as u32);
        }
        ch if (ch as u32) < 0x1_0000 => {
            let _ = write!(out, "\\u{:04x}", ch as u32);
        }
        ch => {
            let _ = write!(out, "\\U{:08x}", ch as u32);
        }
    }
}

/// basedpython: the structural runtime check for a protocol target whose data
/// members can all be verified against a value's reified class annotations, or
/// `None` when the protocol has a member that can't be — a method (its shape
/// isn't recoverable from an annotation) or a data member whose specialized
/// type has no runtime spelling.
///
/// shared by the parametric `is`-test (`x is A[int]`) and the checked cast
/// (`x cast A[int]`): both validate the same structural claim against the same
/// reified annotations, so both consult one source of truth.
pub(crate) fn protocol_structural_members<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    class: ClassType<'db>,
) -> Option<Vec<ProtocolMemberCheck>> {
    let protocol_class = class.into_protocol_class(db)?;
    let mut checks = Vec::new();
    let checked = |ty, variance| Some((protocol_member_spelling(db, env, file, ty)?, variance));
    // what a member takes: everything takes a value of `Never`, as there is none
    let taken = |ty: Type<'db>| {
        if ty.is_never() {
            checked(Type::object(), ArgVariance::Bivariant)
        } else {
            checked(ty, ArgVariance::Contravariant)
        }
    };
    for member in protocol_class.runtime_test_interface(db).members(db) {
        let name = member.name().to_owned();
        let check = match member.reified_member_shape(db, env)? {
            ReifiedMember::Attribute { read, write } => {
                let mut push = |(expected, variance)| {
                    checks.push(ProtocolMemberCheck::Attribute {
                        name: name.clone(),
                        expected,
                        variance,
                    });
                };
                if let Some(read) = read
                    && Some(read) == write
                {
                    push(checked(read, ArgVariance::Invariant)?);
                    continue;
                }
                if let Some(read) = read {
                    push(checked(read, ArgVariance::Covariant)?);
                }
                // a write that takes nothing asks nothing more of a member that is read
                if let Some(write) = write
                    && !(read.is_some() && write.is_never())
                {
                    push(taken(write)?);
                }
                continue;
            }
            ReifiedMember::Method { params, ret } => {
                // each parameter is contravariant; an unspellable parameter type
                // means the method can't be checked, so the whole protocol falls
                // back to the erased-target error
                let mut param_checks = Vec::with_capacity(params.len());
                for param_ty in params {
                    param_checks.push(taken(param_ty)?);
                }
                let ret = match reified_return_check(db, env, file, ret) {
                    ReturnCheck::Skip => None,
                    ReturnCheck::Check(expected) => Some((expected, ArgVariance::Covariant)),
                    ReturnCheck::Unspellable => return None,
                };
                ProtocolMemberCheck::Method {
                    name,
                    params: param_checks,
                    ret,
                }
            }
        };
        checks.push(check);
    }
    Some(checks)
}

/// [`runtime_spelling`] for a protocol member's specialized type, which may be a
/// *literal* (`A[True]` specializes `T` to `Literal[True]`).
///
/// An invariant member typed `Literal[True]` must not match a `bool` annotation, so a literal
/// the runtime cannot record exactly has no spelling here, where a type argument would
/// stand for it with its class.
fn protocol_member_spelling<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<RuntimeSpelling> {
    if let Type::LiteralValue(literal) = ty
        && !matches!(
            literal_value_spelling(db, env, file, literal, TypeParamCells::Written),
            LiteralValueSpelling::Value(_) | LiteralValueSpelling::Type(_)
        )
    {
        return None;
    }
    runtime_spelling(db, env, file, ty)
}

/// the covariant/skip/unspellable classification of a protocol method's return
/// type for a structural runtime check
enum ReturnCheck {
    /// the return imposes no runtime-checkable constraint (`None`, dynamic, or
    /// `object`) — nothing to verify
    Skip,
    /// check the value method's return annotation against this spelling
    Check(RuntimeSpelling),
    /// a meaningful return with no runtime spelling — the method can't be checked
    Unspellable,
}

fn reified_return_check<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ret: Type<'db>,
) -> ReturnCheck {
    if ret.is_none(db) || ret.is_dynamic() || is_object_instance(db, env, ret) {
        return ReturnCheck::Skip;
    }
    match protocol_member_spelling(db, env, file, ret) {
        Some(expected) => ReturnCheck::Check(expected),
        None => ReturnCheck::Unspellable,
    }
}

fn is_object_instance<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    matches!(ty, Type::NominalInstance(instance)
        if instance.class(db, env).class_literal(db).is_known(db, KnownClass::Object))
}

fn classify_value<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value_ty: Type<'db>,
    rhs_alias: crate::types::class::GenericAlias<'db>,
    target_args_ast: &[&ast::Expr],
    written: Option<WrittenTarget<'_, 'db>>,
) -> ParametricIsPlan {
    // when the value's type is carried by a reified type parameter, the answer
    // lives in a runtime cell rather than the static type — extract the cell
    // comparisons before falling back to static subtyping
    if value_ty.has_typevar(db, env)
        && let Some(plan) =
            try_token_eq(db, env, file, value_ty, rhs_alias, target_args_ast, written)
    {
        return plan;
    }

    // otherwise the arguments are read off the value, which records the specialization it was
    // made as. the source's own spelling is preferred: a name it wrote is in scope, and the
    // runtime probe unwraps a `TypeAliasType` for itself
    let target = match written_or_spelled(db, env, written, true, || {
        let class = ClassType::Generic(rhs_alias);
        written
            .and_then(|written| spell_target_at(db, env, file, class, written))
            .or_else(|| spell_class(db, env, file, class))
    }) {
        Ok(target) => target,
        Err(reason) => return ParametricIsPlan::ErasedTarget(reason),
    };
    ParametricIsPlan::Probe {
        target,
        variances: target_variances(db, rhs_alias),
        holds_no_record: false,
    }
}

/// The reified-cell comparisons for a value whose static type is (or is built
/// from) a reified type parameter — `x: T` against `C[args]` is `T == C[args]`,
/// `x: list[T]` against `list[int]` is `isinstance(x, list) and T == int`. `None`
/// when the value is not so shaped (the caller then reads the value's record).
///
/// the arguments come from the cells, but the class comes from the value: that `x` is a
/// `list` is the checker's claim about it, which a test must not take on trust. a union
/// value is answered the same way when exactly one of its arms is of the target's class
/// and every other arm is disjoint from that class, so the class check alone tells the
/// arms apart: `x: list[T] | None` against `list[int]`
fn try_token_eq<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    value_ty: Type<'db>,
    rhs_alias: crate::types::class::GenericAlias<'db>,
    target_args_ast: &[&ast::Expr],
    written: Option<WrittenTarget<'_, 'db>>,
) -> Option<ParametricIsPlan> {
    let target_origin = rhs_alias.origin(db);
    let rhs_node = written.and_then(WrittenTarget::node);
    let of_target_class = |ty: Type<'db>| match ty {
        Type::NominalInstance(instance) => match instance.class(db, env) {
            ClassType::Generic(alias) if alias.origin(db) == target_origin => Some(alias),
            _ => None,
        },
        _ => None,
    };
    let arm = match value_ty {
        // `x: T is <target>` compares the reified `T` cell against the target
        // *as spelled*. that is only sound when the source evaluates to the
        // specialization itself — a direct subscript. an alias name would
        // compare against the alias object (or, for a PEP 695 alias, a
        // `TypeAliasType` wrapper), so it falls through to the value's record. so does a target
        // that leaves an argument open: `D[str, *]` holds a value of `T = D[str, int]`, and the
        // two are not equal
        Type::TypeVar(bound_typevar)
            if is_reified_function_typevar(db, bound_typevar)
                && !rhs_alias
                    .specialization(db)
                    .types(db)
                    .iter()
                    .any(|argument| is_open_argument(db, *argument))
                && let Some(subscript @ ast::Expr::Subscript(_)) = rhs_node =>
        {
            return Some(ParametricIsPlan::TokenEq {
                class: None,
                tokens: vec![(bound_typevar.name(db).clone(), subscript.range())],
            });
        }
        Type::Union(union) => {
            let any_of_target_class =
                Type::instance(db, env, target_origin.default_specialization(db));
            let mut matching = None;
            for element in union.elements(db).iter().copied() {
                if let Some(alias) = of_target_class(element) {
                    if matching.replace(alias).is_some() {
                        return None;
                    }
                } else if !element.is_disjoint_from(db, env, any_of_target_class) {
                    return None;
                }
            }
            matching?
        }
        _ => of_target_class(value_ty)?,
    };
    let mut tokens = Vec::new();
    unify_specializations(
        db,
        env,
        target_origin,
        arm.specialization(db),
        rhs_alias.specialization(db),
        Some(target_args_ast),
        &mut tokens,
    )
    .ok()?;
    // arguments no cell answers are read off the value's record, as any other value's are
    if tokens.is_empty() {
        return None;
    }
    Some(match class_guard(db, env, file, target_origin, written) {
        Ok(class) => ParametricIsPlan::TokenEq {
            class: Some(class),
            tokens,
        },
        Err(reason) => ParametricIsPlan::ErasedTarget(reason),
    })
}

/// how the `isinstance` check a [`ParametricIsPlan::TokenEq`] makes of its value spells the class
/// `origin`, or why nothing can where the test runs
///
/// the class as the source writes it, the value of the target's subscript, names it where the
/// test is written, so it is preferred: `x is boxmod.Box[int]` checks `isinstance(x, boxmod.Box)`
/// and `x is Outer.Box[int]` checks `isinstance(x, Outer.Box)`, neither of which a bare name
/// spells. without such a subscript, the class is spelled by a name of the module's or a builtin's,
/// which has to hold the class where the test runs
fn class_guard<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    origin: ClassLiteral<'db>,
    written: Option<WrittenTarget<'_, 'db>>,
) -> Result<RuntimeSpelling, ErasedTargetReason> {
    if let Some(written) = written
        && let Some(ast::Expr::Subscript(subscript)) = written.node()
    {
        let class_node = &*subscript.value;
        match (written.inferred, written.scope(db, env, file)) {
            (Some(inferred), Some((program_file, scope))) => {
                if let Some((class, name)) =
                    written_class_at(db, env, program_file, scope, class_node)
                    && class == origin
                    && written_unbound_read(db, env, class_node, inferred).is_none()
                {
                    return Ok(name);
                }
            }
            // what names the class where the test is written is asked once the file is
            // inferred, and the question reports if nothing does. until then, the source's
            // own spelling is taken to hold
            _ => {
                if let Some(dotted) = ast::name::UnqualifiedName::from_expr(class_node) {
                    return Ok(RuntimeSpelling::text(dotted.to_string()));
                }
            }
        }
    }
    let spelling =
        spell_class_literal(db, env, file, origin).ok_or(ErasedTargetReason::Unspellable)?;
    match written
        .and_then(|written| written.site(db))
        .and_then(|site| spelling.unbound_read(db, env, site))
    {
        None => Ok(spelling),
        Some((name, binding)) => Err(ErasedTargetReason::NotAtRuntime(name, binding)),
    }
}

/// The runtime alias spelling and per-parameter variances for a *deep*
/// soundness check of `ty`, or `None` when no runtime parameter check is
/// possible. `Some` only when `ty` is an instance of a user-defined generic
/// class whose instances carry `__orig_class__` (so the type arguments survive
/// to runtime) and whose specialization has a runtime spelling (`A[int]`);
/// builtin collections erase their arguments and return `None`, as does any
/// specialization with an unspellable argument.
///
/// Used by the transpiler's soundness pass: where a shallow `isinstance`
/// check would validate only the base class, this lets it also validate the
/// type arguments against the value's reified `__orig_class__`.
pub(crate) fn parametric_soundness_spelling<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: File,
    ty: Type<'db>,
) -> Option<(RuntimeSpelling, Box<[ArgVariance]>)> {
    let Type::NominalInstance(instance) = ty else {
        return None;
    };
    let ClassType::Generic(alias) = instance.class(db, env) else {
        return None;
    };
    let origin = alias.origin(db);
    // a target whose instances don't carry a usable `__orig_class__` — a
    // builtin collection (erased arguments) or a protocol — has nothing to
    // probe, so the base `isinstance` check is all that's sound
    // a bare class says nothing of its arguments
    if erased_target_reason(db, origin).is_some()
        || is_its_bare_class(db, env, alias)
        || is_its_unsubscriptable_class(db, env, alias)
    {
        return None;
    }
    let spelling = spell_class(db, env, file, ClassType::Generic(alias))?;
    let variances = target_variances(db, alias);
    if variances.is_empty() {
        return None;
    }
    Some((spelling, variances))
}

/// the effective variance of each of the target's type parameters — how the
/// runtime probe matches each argument. this is the declared variance combined
/// with any use-site projection the target spells (`A[out int]` matches
/// covariantly even when `A`'s `T` is declared invariant), using the same
/// combiner that decides subtyping, so the probe agrees with `is_subtype_of`
///
/// the probe reads the value's `__orig_class__`, which records a concrete
/// construction (`A[bool](…)`) and never a projected view, so the source side
/// of the combination carries no projection
fn target_variances<'db>(db: &'db dyn Db, alias: GenericAlias<'db>) -> Box<[ArgVariance]> {
    let origin = alias.origin(db);
    let Some(generic_context) = origin.generic_context(db) else {
        return Box::default();
    };
    let specialization = alias.specialization(db);
    generic_context
        .variables(db)
        .map(|bound_typevar| {
            let declared = bound_typevar.variance(db);
            let effective = combine_use_site_projections(
                declared,
                None,
                specialization.projection_for(db, bound_typevar),
                false,
            )
            .unwrap_or(declared);
            ArgVariance::of(effective)
        })
        .collect()
}

/// Match the value's specialization against the target's, position by
/// position, collecting a runtime token comparison for each reified type
/// variable found on the value side. `Err(())` means the two do not unify to
/// a set of token comparisons (the caller then reads the value's record).
fn unify_specializations<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    origin: ClassLiteral<'db>,
    value_spec: Specialization<'db>,
    target_spec: Specialization<'db>,
    target_args_ast: Option<&[&ast::Expr]>,
    tokens: &mut Vec<(Name, TextRange)>,
) -> Result<(), ()> {
    if origin.is_known(db, KnownClass::Tuple) {
        return match (value_spec.tuple(db), target_spec.tuple(db)) {
            (Some(Tuple::Fixed(value)), Some(Tuple::Fixed(target)))
                if value.elements_slice().len() == target.elements_slice().len() =>
            {
                for (index, (s, t)) in value
                    .elements_slice()
                    .iter()
                    .zip(target.elements_slice())
                    .enumerate()
                {
                    unify_argument(
                        db,
                        env,
                        *s,
                        *t,
                        target_args_ast.and_then(|args| args.get(index).copied()),
                        tokens,
                    )?;
                }
                Ok(())
            }
            _ => Err(()),
        };
    }
    let value_types = value_spec.types(db);
    let target_types = target_spec.types(db);
    if value_types.len() != target_types.len() {
        return Err(());
    }
    for (index, (s, t)) in value_types.iter().zip(target_types).enumerate() {
        unify_argument(
            db,
            env,
            *s,
            *t,
            target_args_ast.and_then(|args| args.get(index).copied()),
            tokens,
        )?;
    }
    Ok(())
}

fn unify_argument<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value: Type<'db>,
    target: Type<'db>,
    target_ast: Option<&ast::Expr>,
    tokens: &mut Vec<(Name, TextRange)>,
) -> Result<(), ()> {
    // an open argument holds whatever the cell has, and no cell equals it
    if is_open_argument(db, target) || value == target || value.is_equivalent_to(db, env, target) {
        return Ok(());
    }
    if let Type::TypeVar(bound_typevar) = value {
        if !is_reified_function_typevar(db, bound_typevar) {
            return Err(());
        }
        // a pep 696 default can leave a target position with no source
        // expression to compare against
        let target_ast = target_ast.ok_or(())?;
        tokens.push((bound_typevar.name(db).clone(), target_ast.range()));
        return Ok(());
    }
    // both sides specializations of the same class: recurse structurally
    // (`list[T]` vs the `list[int]` written in the rhs)
    if let (Type::NominalInstance(value_instance), Type::NominalInstance(target_instance)) =
        (value, target)
        && let (ClassType::Generic(value_alias), ClassType::Generic(target_alias)) = (
            value_instance.class(db, env),
            target_instance.class(db, env),
        )
        && value_alias.origin(db) == target_alias.origin(db)
    {
        let nested_ast: Option<Vec<&ast::Expr>> =
            if let Some(ast::Expr::Subscript(subscript)) = target_ast {
                Some(match subscript.slice.as_ref() {
                    ast::Expr::Tuple(tuple) => tuple.elts.iter().collect(),
                    single => vec![single],
                })
            } else {
                None
            };
        return unify_specializations(
            db,
            env,
            value_alias.origin(db),
            value_alias.specialization(db),
            target_alias.specialization(db),
            nested_ast.as_deref(),
            tokens,
        );
    }
    Err(())
}

/// whether this type variable has a runtime cell to compare against — a
/// plain type parameter of a function that reifies it
fn is_reified_function_typevar<'db>(
    db: &'db dyn Db,
    bound_typevar: crate::types::typevar::BoundTypeVarInstance<'db>,
) -> bool {
    let crate::types::typevar::BindingContext::Definition(definition) =
        bound_typevar.binding_context(db)
    else {
        return false;
    };
    let def_file = definition.file(db);
    let module =
        parsed_module(db, crate::types::context::chosen_python_file(db, def_file)).load(db);
    let ty_python_core::definition::DefinitionKind::Function(function) = definition.kind(db) else {
        return false;
    };
    let node = function.node(&module);
    crate::reified::reified_type_param_names(def_file.source_type(db), node)
        .iter()
        .any(|name| name == bound_typevar.name(db))
}

/// why an override's reified type-parameter list is incompatible with the
/// base method it overrides
pub(crate) enum ReifiedOverrideError<'db> {
    /// the base reifies its type parameters; the override erases them, so a
    /// specialization through the base would subscript a plain function
    ErasesReified,
    /// the override reifies parameters the base leaves erased, and they have
    /// no defaults a bare call through the base could fall back on
    ReifiesErased(Box<[Name]>),
    /// the override does not accept every type-argument count the base
    /// permits
    Arity {
        base_required: usize,
        base_total: usize,
        sub_required: usize,
        sub_total: usize,
    },
    /// a bound rejects specializations the base permits — bounds are
    /// contravariant
    Bound {
        base_name: Name,
        sub_name: Name,
        base_admissible: Type<'db>,
        sub_admissible: Type<'db>,
    },
    /// a specialization through the base gives a type argument by name, after a bare `*`, and
    /// the override has no type parameter of that name to take it
    Unnamed(Name),
    /// a specialization through the base fills the override's type parameters by position,
    /// and the override's are in another order than the base's
    Reordered,
    /// the override tests a value against type parameters the base doesn't, so a type argument
    /// the runtime has no test for is one a specialization through the base may give it
    TestsUntested(Box<[Name]>),
}

/// Compatibility of an override's reified type-parameter list with its base
/// method's. Once `[...]` is a runtime step, the type-parameter list is part
/// of the method's interface: callers specialize through the *base* type and
/// dispatch lands on the override, so the override must accept every
/// specialization the base permits. `None` means compatible (or out of this
/// check's scope — plain erased generics, overloads, `*Ts` / `**P` lists).
pub(crate) fn reified_override_error<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    base: FunctionType<'db>,
    sub: FunctionType<'db>,
) -> Option<ReifiedOverrideError<'db>> {
    // a reified classmethod is rejected at its own definition
    if base.is_classmethod(db) || sub.is_classmethod(db) {
        return None;
    }
    match (base.is_reified(db), sub.is_reified(db)) {
        (false, false) => None,
        (true, false) => Some(ReifiedOverrideError::ErasesReified),
        (false, true) => {
            let missing = sub.reified_type_params_requiring_argument(db);
            (!missing.is_empty())
                .then(|| ReifiedOverrideError::ReifiesErased(missing.iter().cloned().collect()))
        }
        (true, true) => {
            let base_interface = type_param_interface(db, env, base)?;
            let sub_interface = type_param_interface(db, env, sub)?;
            let reached = reached_parameters(&base_interface.params, &sub_interface.params);
            let arity = || ReifiedOverrideError::Arity {
                base_required: base_interface.required(),
                base_total: base_interface.params.len(),
                sub_required: sub_interface.required(),
                sub_total: sub_interface.params.len(),
            };
            for (base_param, reached) in base_interface.params.iter().zip(&reached) {
                if reached.is_none() {
                    return Some(if base_param.given == ast::TypeParamKind::KeywordOnly {
                        ReifiedOverrideError::Unnamed(base_param.name.clone())
                    } else {
                        arity()
                    });
                }
            }
            // a parameter of the override no specialization through the base reaches has to
            // be able to go without
            if sub_interface
                .params
                .iter()
                .enumerate()
                .any(|(index, param)| !param.has_default && !reached.contains(&Some(index)))
            {
                return Some(arity());
            }
            for (base_param, reached) in base_interface.params.iter().zip(&reached) {
                let Some(sub_param) = reached.and_then(|index| sub_interface.params.get(index))
                else {
                    continue;
                };
                if !base_param
                    .admissible
                    .is_assignable_to(db, env, sub_param.admissible)
                {
                    return Some(ReifiedOverrideError::Bound {
                        base_name: base_param.name.clone(),
                        sub_name: sub_param.name.clone(),
                        base_admissible: base_param.admissible,
                        sub_admissible: sub_param.admissible,
                    });
                }
            }
            None
        }
    }
}

/// [`reified_override_error`], for what a method's body forwards. this reads the inference of
/// both bodies, so it is asked once the file is inferred ([`crate::types::runtime_reads`])
pub(crate) fn forwarded_override_error<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    base: FunctionType<'db>,
    sub: FunctionType<'db>,
) -> Option<ReifiedOverrideError<'db>> {
    if base.is_classmethod(db) || sub.is_classmethod(db) {
        return None;
    }
    let forwarded = sub.forwarded_type_params(db);
    let base_requires = base.is_reified(db) || !base.forwarded_type_params(db).required.is_empty();
    let missing: Box<[Name]> = forwarded
        .required
        .iter()
        .filter(|name| !sub.type_param_has_default(db, env, name))
        .cloned()
        .collect();
    if !base_requires && !missing.is_empty() {
        return Some(ReifiedOverrideError::ReifiesErased(missing));
    }
    let takes_arguments = |function: FunctionType<'db>| {
        function.is_reified(db) || !function.forwarded_type_params(db).names.is_empty()
    };
    (takes_arguments(base) && takes_arguments(sub) && !type_params_line_up(db, env, base, sub))
        .then_some(ReifiedOverrideError::Reordered)
}

/// whether the signature of `sub` still overrides that of `base` when each of its type
/// parameters is read as the base's in the same position, which is how a specialization through
/// the base reaches it
fn type_params_line_up<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    base: FunctionType<'db>,
    sub: FunctionType<'db>,
) -> bool {
    let (base_signature, sub_signature) = (base.signature(db), sub.signature(db));
    let ([base_overload], [sub_overload]) = (
        base_signature.overloads.as_ref(),
        sub_signature.overloads.as_ref(),
    ) else {
        return true;
    };
    let (Some(base_context), Some(sub_context)) =
        (base_overload.generic_context, sub_overload.generic_context)
    else {
        return true;
    };
    if base_context.len(db) < 2 || base_context.len(db) != sub_context.len(db) {
        return true;
    }
    // the base's parameter each of the override's is reached from, by name: `Self` is `Self`
    let (Some(base_interface), Some(sub_interface)) = (
        type_param_interface(db, env, base),
        type_param_interface(db, env, sub),
    ) else {
        return true;
    };
    let reached = reached_parameters(&base_interface.params, &sub_interface.params);
    let reached_from = |sub_name: &Name| {
        let index = sub_interface
            .params
            .iter()
            .position(|param| param.name == *sub_name)?;
        let base_index = reached.iter().position(|reached| *reached == Some(index))?;
        Some(&base_interface.params.get(base_index)?.name)
    };
    let in_base_order: Option<Vec<Type<'db>>> = sub_context
        .variables(db)
        .map(|sub_variable| {
            let sub_typevar = sub_variable.typevar(db);
            base_context
                .variables(db)
                .find(|base_variable| {
                    let base_typevar = base_variable.typevar(db);
                    if sub_typevar.is_self(db) {
                        base_typevar.is_self(db)
                    } else {
                        reached_from(sub_typevar.name(db)) == Some(base_typevar.name(db))
                    }
                })
                .map(Type::TypeVar)
        })
        .collect();
    let Some(in_base_order) = in_base_order else {
        return true;
    };
    let in_base_order = sub_context.specialize(db, in_base_order);
    let as_callable = |signature: &Signature<'db>| {
        let mut bound = signature.bind_self(db, env, None);
        bound.generic_context = None;
        Type::Callable(CallableType::single(db, bound))
    };
    as_callable(&sub_overload.apply_specialization(db, in_base_order)).is_assignable_to(
        db,
        env,
        as_callable(base_overload),
    )
}

/// the type-parameter interface of a reified generic: one entry per parameter, in declaration
/// order. `None` when the shape is outside this check — overloaded functions, or `*Ts` / `**P` in
/// the list (never reified)
struct TypeParamInterface<'db> {
    params: Vec<InterfaceParam<'db>>,
}

impl TypeParamInterface<'_> {
    fn required(&self) -> usize {
        self.params
            .iter()
            .filter(|param| !param.has_default)
            .count()
    }
}

struct InterfaceParam<'db> {
    name: Name,
    /// the types a specialization may give it: the bound, the union of the constraints, or
    /// `object`
    admissible: Type<'db>,
    /// whether a `/` or bare `*` restricts it to position or to name
    given: ast::TypeParamKind,
    has_default: bool,
}

/// the index of the override's parameter a specialization through the base gives each of the
/// base's, the way a call's value arguments reach an override's parameters: by position among the
/// override's parameters that take one, or by name for one written after a bare `*`. `None` for
/// a base parameter the override has no place for
fn reached_parameters(
    base: &[InterfaceParam<'_>],
    sub: &[InterfaceParam<'_>],
) -> Vec<Option<usize>> {
    let mut by_position = sub
        .iter()
        .enumerate()
        .filter(|(_, param)| param.given != ast::TypeParamKind::KeywordOnly)
        .map(|(index, _)| index);
    let mut reached: Vec<Option<usize>> = Vec::with_capacity(base.len());
    for param in base {
        let index = if param.given == ast::TypeParamKind::KeywordOnly {
            sub.iter().enumerate().position(|(index, sub_param)| {
                sub_param.name == param.name
                    && sub_param.given != ast::TypeParamKind::PositionalOnly
                    && !reached.contains(&Some(index))
            })
        } else {
            by_position.next()
        };
        reached.push(index);
    }
    reached
}

fn type_param_interface<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    function: FunctionType<'db>,
) -> Option<TypeParamInterface<'db>> {
    let signature = function.signature(db);
    let [overload] = signature.overloads.as_ref() else {
        return None;
    };
    let overload_literal = function.literal(db).last_definition;

    // admissible specializations per parameter name: the bound, the union of
    // the constraints, or `object` when unconstrained
    let admissible_by_name: FxHashMap<&Name, Type<'db>> = overload
        .generic_context
        .map(|generic_context| {
            generic_context
                .variables(db)
                .map(|bound_typevar| {
                    let typevar = bound_typevar.typevar(db);
                    (typevar.name(db), typevar.declared_ceiling(db, env))
                })
                .collect()
        })
        .unwrap_or_default();

    let module = parsed_module(db, overload_literal.program_file(db).python_file(db)).load(db);
    let node = overload_literal
        .body_scope(db)
        .node(db)
        .expect_function()
        .node(&module);
    let type_params = node.type_params.as_deref()?;

    let mut params = Vec::with_capacity(type_params.type_params.len());
    for (index, type_param) in type_params.type_params.iter().enumerate() {
        let ast::TypeParam::TypeVar(typevar) = type_param else {
            return None;
        };
        params.push(InterfaceParam {
            name: typevar.name.id.clone(),
            admissible: admissible_by_name
                .get(&typevar.name.id)
                .copied()
                .unwrap_or_else(Type::object),
            given: type_params.separators.kind_at(index),
            has_default: typevar.default.is_some(),
        });
    }
    Some(TypeParamInterface { params })
}
