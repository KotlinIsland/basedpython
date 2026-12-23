use crate::{Db, Program, ProgramEnvironment};
use compact_str::CompactString;
use ruff_python_ast::helpers::TypeModifier;
use ruff_python_ast::{self as ast, AnyNodeRef};

use super::TypeInferenceBuilder;
use super::type_def::members;
use crate::types::call::{CallArguments, specializations_of_one};
use crate::types::constraints::ConstraintSetBuilder;
use crate::types::cyclic::CycleDetector;
use crate::types::deferred::{is_integer_operand, is_symbolic_operand};
use crate::types::diagnostic::{
    DIVISION_BY_ZERO, report_unsupported_augmented_assignment, report_unsupported_binary_operation,
};
use crate::types::function::OverloadLiteral;
use crate::types::gradual::GradualReading;
use crate::types::inferred_signature::gradual_hole;
use crate::types::int_range::{IntInterval, IntervalArithmetic};
use crate::types::optional_chain::coalesced;
use crate::types::set_theoretic::{KnownUnion, RecursivelyDefined};
use crate::types::tuple::{Tuple, TupleSpecBuilder, TupleType, VariableSegment};
use crate::types::type_fn::{
    NamedType, TypeOperator, apply_type_operator, is_plain_value, named_type, type_of_type_info,
};
use crate::types::typevar::TypeVarConstraints;
use crate::types::{
    DeferredOperation, DeferredType, DynamicType, InternedConstraintSet, KnownClass,
    KnownInstanceType, LiteralValueTypeKind, MemberLookupPolicy, Type, TypeContext,
    TypeVarBoundOrConstraints, TypedDictType, UnionBuilder, UnionType, UnionTypeInstance,
    UnsafeUnionType,
};

use cpython_arithmetic::{
    ComplexOperand, ComplexOperator, Evaluated, complex_arithmetic, float_div_mod, float_pow,
    int_true_divide,
};

mod cpython_arithmetic;

enum BinaryExpressionOperandTypes<'db> {
    Inferred(Type<'db>, Type<'db>),
    TypedDictResult(Type<'db>),
}

type BinaryExpressionVisitor<'db> =
    CycleDetector<'db, ast::Operator, (Type<'db>, ast::Operator, Type<'db>), Option<Type<'db>>, 1>;

fn is_union_type_operand(ty: Type<'_>) -> bool {
    matches!(
        ty,
        Type::ClassLiteral(_)
            | Type::SubclassOf(_)
            | Type::GenericAlias(_)
            | Type::SpecialForm(_)
            | Type::KnownInstance(
                KnownInstanceType::UnionType(_)
                    | KnownInstanceType::Literal(_)
                    | KnownInstanceType::Annotated(_)
                    | KnownInstanceType::TypeGenericAlias(_)
                    | KnownInstanceType::Callable(_)
                    | KnownInstanceType::TypeVar(_)
                    | KnownInstanceType::TypeAliasType(_)
                    | KnownInstanceType::NewType(_)
                    | KnownInstanceType::Sentinel(_)
                    | KnownInstanceType::WrappedOptionalClass(_)
            )
    )
}

/// Whether `class` might define or inherit the in-place method for `op`.
///
/// Literals of the same class share this lookup. If the method exists, we still bind
/// it to each literal separately.
#[salsa::tracked(returns(copy), cycle_initial=|_, _, _, _, _, _| true, heap_size=ruff_memory_usage::heap_size)]
pub(super) fn has_in_place_operator<'db>(
    db: &'db dyn Db,
    program: Program<'db>,
    class: KnownClass,
    op: ast::Operator,
) -> bool {
    let env = &ProgramEnvironment::from_program(program);
    class
        .to_class_literal(db, env)
        .find_name_in_mro_with_policy(
            db,
            env,
            op.in_place_dunder(),
            MemberLookupPolicy::NO_INSTANCE_FALLBACK,
        )
        .is_none_or(|member| !member.is_undefined())
}

/// An upper bound on the result of each step when distributing an operator over a union.
/// Only use this for operations that handle every pair directly, without calling user-defined
/// methods or emitting diagnostics. In particular, integer division can report division by zero
/// and exponentiation can produce a float.
#[derive(Clone, Copy)]
pub(super) struct LiteralResultBound {
    pub(super) class: KnownClass,
    inner_len: usize,
}

impl LiteralResultBound {
    pub(super) fn new<'db>(
        db: &'db dyn Db,
        op: ast::Operator,
        outer: UnionType<'db>,
        other: Type<'db>,
    ) -> Option<Self> {
        if !matches!(other, Type::Union(_) | Type::TypeAlias(_)) {
            return None;
        }

        let literal_class = |ty: &Type<'db>| {
            let literal = ty.as_literal_value()?;
            let class = literal.kind().known_class()?;
            // Even if we already have a `LiteralString`, a later concatenation can
            // still add the recursion flag to it.
            if class == KnownClass::Str && literal.recursively_defined().is_yes() {
                return None;
            }
            Some(class)
        };
        let mut elements = outer.elements(db).iter();
        let class = literal_class(elements.next()?)?;
        if !matches!(
            (class, op),
            (KnownClass::Str | KnownClass::Bytes, ast::Operator::Add)
                | (
                    KnownClass::Int,
                    ast::Operator::Add
                        | ast::Operator::Sub
                        | ast::Operator::Mult
                        | ast::Operator::BitAnd
                        | ast::Operator::BitOr
                        | ast::Operator::BitXor
                        | ast::Operator::LShift
                        | ast::Operator::RShift
                )
        ) {
            return None;
        }

        let inner = other.resolve_type_alias(db).as_union()?.elements(db);
        // Check in evaluation order so an unsupported inner operand can fail immediately.
        inner
            .iter()
            .chain(elements)
            .all(|ty| literal_class(ty) == Some(class))
            .then_some(Self {
                class,
                inner_len: inner.len(),
            })
    }
}

/// Repeated conditional concatenation can double the number of tuple alternatives at each step.
const MAX_TUPLE_ADDITION_ALTERNATIVES: usize = 32;
/// Repeated doubling (`x = x + x`) can grow a single tuple without introducing any union.
const MAX_TUPLE_ADDITION_ELEMENTS: usize = 4096;

/// State shared across the alternatives of one binary or augmented operation.
#[derive(Default)]
pub(crate) struct BinaryInferenceState<'db> {
    emitted_division_by_zero_diagnostic: bool,
    pub(super) deprecated_functions: Vec<OverloadLiteral<'db>>,
    used_tuple_addition: bool,
    /// basedpython: the `final` operands the inference took the modifier off, left and right
    exact_operands: ExactOperands<'db>,
}

/// basedpython: a `final A` operand is inferred as an `A`, so that every special case of `A`
/// applies to it, but the dunder call still sees it as `final A`: its class being exactly `A`
/// decides which dunder python asks first, and which domains the operand can't be inside
#[derive(Default, Clone, Copy)]
struct ExactOperands<'db> {
    left: Option<Type<'db>>,
    right: Option<Type<'db>>,
}

impl<'db> ExactOperands<'db> {
    /// `operand`, or the `final` operand it was taken from
    fn restore(db: &'db dyn Db, exact: Option<Type<'db>>, operand: Type<'db>) -> Type<'db> {
        match exact {
            Some(Type::Restricted(restricted)) if restricted.value_type(db) == operand => {
                Type::Restricted(restricted)
            }
            _ => operand,
        }
    }
}

impl<'db> BinaryInferenceState<'db> {
    fn tuple_alternative_count(db: &'db dyn Db, ty: Type<'db>) -> usize {
        match ty {
            Type::Union(union) => union
                .elements(db)
                .iter()
                .map(|ty| Self::tuple_alternative_count(db, *ty))
                .sum(),
            // Adding an alias can expose more tuples, so check the expanded result.
            Type::TypeAlias(_) => MAX_TUPLE_ADDITION_ALTERNATIVES,
            _ => usize::from(ty.exact_tuple_instance_spec(db).is_some()),
        }
    }

    /// Limit intermediate unions as well as the final result: waiting until all operands
    /// have been expanded can first construct an exponentially large union of tuples.
    pub(super) fn try_map_union<E>(
        &mut self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        union: UnionType<'db>,
        bound: Option<LiteralResultBound>,
        mut transform: impl FnMut(Type<'db>, &mut Self) -> Result<Type<'db>, E>,
    ) -> Result<Type<'db>, E> {
        let mut result = UnionBuilder::new(db, env);
        let mut tuple_alternatives = 0;
        for element in union.elements(db) {
            let mapped = transform(*element, self)?;
            result.add_in_place(mapped);
            if let Some(bound) = bound {
                // Many pairs can produce the same literal. Only stop once the builder
                // covers every remaining result. None of these results can be tuples.
                if result.covers_literal_group(bound.class, bound.inner_len) {
                    break;
                }
                continue;
            }
            tuple_alternatives += Self::tuple_alternative_count(db, mapped);
            // This count can include redundant alternatives. Rebuild only when widening
            // might be needed, so unrelated custom-operator results accumulate normally.
            if self.used_tuple_addition && tuple_alternatives >= MAX_TUPLE_ADDITION_ALTERNATIVES {
                let limited = self.limit_tuple_addition_result(db, env, result.build());
                tuple_alternatives = Self::tuple_alternative_count(db, limited);
                result = UnionBuilder::new(db, env).add(limited);
            }
        }
        Ok(result
            .or_recursively_defined(union.recursively_defined(db))
            .build())
    }

    /// Bound tuple alternatives produced by addition while preserving other operator results.
    fn limit_tuple_addition_result(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        ty: Type<'db>,
    ) -> Type<'db> {
        if !self.used_tuple_addition {
            return ty;
        }
        let Some(union) = ty.as_union() else {
            return ty;
        };
        if union.elements(db).len() < MAX_TUPLE_ADDITION_ALTERNATIVES
            || union
                .elements(db)
                .iter()
                .filter(|ty| ty.exact_tuple_instance_spec(db).is_some())
                .count()
                < MAX_TUPLE_ADDITION_ALTERNATIVES
        {
            return ty;
        }

        let mut elements = UnionBuilder::new(db, env).unpack_aliases(false);
        let mut result = UnionBuilder::new(db, env)
            .unpack_aliases(false)
            .or_recursively_defined(union.recursively_defined(db));
        for alternative in union.elements(db) {
            if let Some(tuple) = alternative.exact_tuple_instance_spec(db) {
                for element in tuple.iter_element_types(db) {
                    elements.add_in_place(element);
                }
            } else {
                result.add_in_place(*alternative);
            }
        }
        result
            .add(Type::homogeneous_tuple(db, env, elements.build()))
            .build()
    }
}

/// Whether a binary expression passes its type context to this operand.
pub(super) fn operand_uses_context(expr: &ast::Expr) -> bool {
    matches!(
        expr,
        ast::Expr::List(_)
            | ast::Expr::Tuple(_)
            | ast::Expr::Set(_)
            | ast::Expr::Dict(_)
            | ast::Expr::ListComp(_)
            | ast::Expr::SetComp(_)
            | ast::Expr::DictComp(_)
            | ast::Expr::BinOp(_)
    )
}

impl<'db> TypeInferenceBuilder<'db, '_> {
    pub(super) fn infer_binary_expression(
        &mut self,
        binary: &ast::ExprBinOp,
        tcx: TypeContext<'db>,
    ) -> Type<'db> {
        let env = self.program_environment();
        if tcx.is_typealias() {
            return self.infer_pep_604_union_type_alias(binary, tcx);
        }

        let ast::ExprBinOp {
            left,
            op,
            right,
            range: _,
            node_index: _,
        } = binary;

        // basedpython `a ?? b` lowers to `a if a is not None else b`, reading the present `a`
        // the way an optional chain does — a wrapped optional's through its `.value`. infer
        // accordingly: result is `(present left) | right`
        if *op == ast::Operator::Coalesce {
            let left_ty = self.infer_expression(left, tcx);
            let right_ty = self.infer_expression(right, tcx);
            return coalesced(self.db(), env, left_ty, right_ty);
        }

        let (left_ty, right_ty) =
            match self.infer_binary_expression_operand_types(left, *op, right, tcx) {
                BinaryExpressionOperandTypes::TypedDictResult(ty) => return ty,
                BinaryExpressionOperandTypes::Inferred(left_ty, right_ty) => (left_ty, right_ty),
            };

        self.infer_binary_expression_from_types(binary, left_ty, right_ty, tcx)
    }

    /// basedpython: the callee `A[int] & A[str]`, which calls `A` at whichever of the
    /// specializations its arguments fit. python has no value for one that is not called, so an
    /// `&` anywhere else is the ordinary operator
    pub(super) fn infer_specialization_intersection(
        &mut self,
        callee: &ast::Expr,
    ) -> Option<Type<'db>> {
        let ast::Expr::BinOp(binary) = callee else {
            return None;
        };
        if binary.op != ast::Operator::BitAnd || !self.is_basedpython_file() {
            return None;
        }
        let db = self.db();
        let tcx = TypeContext::default();
        let left = self
            .infer_specialization_intersection(&binary.left)
            .unwrap_or_else(|| self.infer_expression(&binary.left, tcx));
        let right = self.infer_expression(&binary.right, tcx);
        let ty = specializations_of_one(db, left, right)
            .unwrap_or_else(|| self.infer_binary_expression_from_types(binary, left, right, tcx));
        self.store_expression_type(callee, ty);
        Some(ty)
    }

    /// Evaluate a binary operator whose operands have already been inferred in their type contexts.
    pub(super) fn infer_binary_expression_from_types(
        &mut self,
        binary: &ast::ExprBinOp,
        left_ty: Type<'db>,
        right_ty: Type<'db>,
        tcx: TypeContext<'db>,
    ) -> Type<'db> {
        let op = binary.op;
        let mut state = BinaryInferenceState::default();
        let return_type = self
            .infer_binary_expression_type(binary.into(), left_ty, right_ty, op, tcx, &mut state)
            // basedpython: an applicable extension may supply the left
            // operand's dunder, or the right operand's reflected one
            .or_else(|| self.try_binary_extension_operator(left_ty, op, right_ty));
        self.report_deprecated_functions(binary, state.deprecated_functions);
        return_type.unwrap_or_else(|| {
            report_unsupported_binary_operation(&self.context, binary, left_ty, right_ty, op);
            Type::unknown()
        })
    }

    fn infer_pep_604_union_type_alias(
        &mut self,
        node: &ast::ExprBinOp,
        tcx: TypeContext<'db>,
    ) -> Type<'db> {
        let db = self.db();
        let ast::ExprBinOp {
            left,
            op,
            right,
            range: _,
            node_index: _,
        } = node;

        if *op != ast::Operator::BitOr {
            // TODO diagnostic?
            return Type::unknown();
        }

        let left_ty = self.infer_expression(left, tcx);
        let right_ty = self.infer_expression(right, tcx);

        // TODO this is overly aggressive; if the operands' `__or__` does not actually return a
        // `UnionType` at runtime, we should ideally not infer one here. But this is unlikely to be
        // a problem in practice: it would require someone having an explicitly annotated
        // `TypeAlias`, which uses `X | Y` syntax, where the returned type is not actually a union.
        // And attempting to enforce this more tightly showed a lot of potential false positives in
        // the ecosystem.
        UnionTypeInstance::from_value_expression_types(
            db,
            [left_ty, right_ty],
            self.scope(),
            self.typevar_binding_context,
            self.inference_flags(),
        )
    }

    /// Returns a `TypedDict` result when a PEP 584 special case succeeds, otherwise the inferred
    /// operand types for ordinary binary inference.
    fn infer_binary_expression_operand_types(
        &mut self,
        left: &ast::Expr,
        op: ast::Operator,
        right: &ast::Expr,
        tcx: TypeContext<'db>,
    ) -> BinaryExpressionOperandTypes<'db> {
        let db = self.db();
        // As a special case, pass `tcx` to binary operands that are collection literals/displays.
        // Note that it's not correct to pass it to all binary operands, for example:
        // ```
        // x: list[str] = ["x"] * 3
        // ```
        // It doesn't make sense to pass the list type context to the `3` expression. It wouldn't
        // have any effect in this case, but it could in more complicated cases.
        // TODO: When we support passing `tcx` through generic method calls, we can remove this
        // special case and handle the relevant dunder method instead.
        let operand_tcx = |expr: &ast::Expr| {
            if operand_uses_context(expr) {
                tcx
            } else {
                TypeContext::default()
            }
        };

        // When a dict literal is `|`'d with a TypedDict, infer the non-literal side first
        // so we can use bidirectional inference on the literal before calling the synthesized
        // `__or__`/`__ror__` method on the TypedDict side.
        if op == ast::Operator::BitOr && matches!(left, ast::Expr::Dict(_)) {
            let right_ty = self.infer_expression(right, operand_tcx(right));
            if let Type::TypedDict(typed_dict) = right_ty
                && let Some(ty) = self.try_typed_dict_pep_584_dunder(
                    left,
                    typed_dict.to_partial(db),
                    typed_dict,
                    "__ror__",
                )
            {
                return BinaryExpressionOperandTypes::TypedDictResult(ty);
            }

            // If the TypedDict update path rejects the literal, fall back to ordinary inference
            // even though that means re-inferring the literal without TypedDict context.
            return BinaryExpressionOperandTypes::Inferred(
                self.infer_expression(left, operand_tcx(left)),
                right_ty,
            );
        }

        let left_ty = self.infer_expression(left, operand_tcx(left));
        if op == ast::Operator::BitOr
            && let Type::TypedDict(typed_dict) = left_ty
            && matches!(right, ast::Expr::Dict(_))
            && let Some(ty) = self.try_typed_dict_pep_584_dunder(
                right,
                typed_dict.to_partial(db),
                typed_dict,
                "__or__",
            )
        {
            return BinaryExpressionOperandTypes::TypedDictResult(ty);
        }

        BinaryExpressionOperandTypes::Inferred(
            left_ty,
            self.infer_expression(right, operand_tcx(right)),
        )
    }

    fn try_typed_dict_pep_584_dunder(
        &mut self,
        update: &ast::Expr,
        update_context_typed_dict: TypedDictType<'db>,
        result_typed_dict: TypedDictType<'db>,
        dunder_name: &str,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let update_ty = self.speculate_without_diagnostics().infer_expression(
            update,
            TypeContext::preference(Some(Type::TypedDict(update_context_typed_dict))),
        );
        let env = self.program_environment();

        Type::TypedDict(result_typed_dict)
            .try_call_dunder(
                db,
                env,
                dunder_name,
                CallArguments::positional([update_ty]),
                TypeContext::default(),
            )
            .ok()
            .map(|bindings| bindings.return_type(db, env))
    }

    /// Handle `TypedDict |= value` before the normal `__ior__` path runs.
    ///
    /// The normal path's bidirectional inference would report missing or unknown constructor keys
    /// when the RHS doesn't exactly match the `TypedDict` schema. We probe here to decide the
    /// outcome without those side effects.
    ///
    /// Returns `Some` after handling either a compatible or incompatible operand.
    pub(super) fn try_infer_typed_dict_pep_584_augmented_assignment(
        &mut self,
        assignment: &ast::StmtAugAssign,
        target_type: Type<'db>,
        value_expr: &ast::Expr,
        infer_value_ty: &mut dyn FnMut(&mut Self, TypeContext<'db>) -> Type<'db>,
    ) -> Option<Type<'db>> {
        let db = self.db();
        if assignment.op != ast::Operator::BitOr {
            return None;
        }

        let Type::TypedDict(typed_dict) = target_type else {
            return None;
        };

        let typed_dict_ty = Type::TypedDict(typed_dict);

        // Prefer the full TypedDict as context when possible so exact-shape literals preserve the
        // named type in bidirectional inference.
        if self
            .try_typed_dict_pep_584_dunder(value_expr, typed_dict, typed_dict, "__ior__")
            .is_some()
        {
            infer_value_ty(self, TypeContext::preference(Some(typed_dict_ty)));
            return Some(typed_dict_ty);
        }

        // Subset updates use the mutation-safe patch as context.
        let update_patch = typed_dict.to_update_patch(db);
        if self
            .try_typed_dict_pep_584_dunder(value_expr, update_patch, typed_dict, "__ior__")
            .is_some()
        {
            infer_value_ty(
                self,
                TypeContext::preference(Some(Type::TypedDict(update_patch))),
            );
            return Some(typed_dict_ty);
        }

        // The probe failed. Infer the RHS without TypedDict context so we report only the operator
        // failure, not spurious typed-dict diagnostics.
        let value_ty = infer_value_ty(self, TypeContext::default());
        report_unsupported_augmented_assignment(&self.context, assignment, target_type, value_ty);
        Some(target_type)
    }

    /// Maps an operation over each constraint of a constrained `TypeVar`.
    ///
    /// Returns the original `TypeVar` if each result is equivalent to its input constraint;
    /// otherwise returns the union of all results.
    pub(super) fn map_constrained_typevar_constraints(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        typevar: Type<'db>,
        constraints: TypeVarConstraints<'db>,
        mut op: impl FnMut(Type<'db>) -> Option<Type<'db>>,
    ) -> Option<Type<'db>> {
        let mut builder = UnionBuilder::new(db, env);
        let mut any_different = false;

        for constraint in constraints.elements(db) {
            let result = op(*constraint)?;
            if !result.is_equivalent_to(db, env, *constraint) {
                any_different = true;
            }
            builder = builder.add(result);
        }

        Some(if any_different {
            builder.build()
        } else {
            typevar
        })
    }

    /// Collect deprecations from the selected operator methods while reusing cached resolution.
    fn infer_binary_dunder(
        &self,
        state: &mut BinaryInferenceState<'db>,
        left_ty: Type<'db>,
        op: ast::Operator,
        right_ty: Type<'db>,
        tcx: TypeContext<'db>,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let exact = state.exact_operands;
        let result = Type::try_call_bin_op_result_with_tcx(
            db,
            self.program_environment(),
            ExactOperands::restore(db, exact.left, left_ty),
            op,
            ExactOperands::restore(db, exact.right, right_ty),
            tcx,
        )?;
        state
            .deprecated_functions
            .extend(&result.deprecated_functions);
        Some(result.return_type)
    }

    /// Infer the result type and collect deprecated methods for the enclosing operation.
    /// The caller reports them together after expanding union operands and in-place fallbacks.
    pub(super) fn infer_binary_expression_type(
        &mut self,
        node: AnyNodeRef<'_>,
        left_ty: Type<'db>,
        right_ty: Type<'db>,
        op: ast::Operator,
        tcx: TypeContext<'db>,
        state: &mut BinaryInferenceState<'db>,
    ) -> Option<Type<'db>> {
        let env = self.program_environment();
        let operator = match op {
            ast::Operator::BitOr => Some(TypeOperator::Union),
            ast::Operator::BitAnd => Some(TypeOperator::Intersection),
            _ => None,
        };
        let result = if let Some(operator) = operator
            && self.context.is_in_type_def()
        {
            self.infer_type_def_operator(node, left_ty, right_ty, op, operator, tcx, state)?
        } else {
            self.infer_binary_expression_type_impl(
                node,
                left_ty,
                right_ty,
                op,
                &BinaryExpressionVisitor::new(Some(Type::Never)),
                tcx,
                state,
            )?
        };
        // an operator is a dunder call, so its result forgets a generator's items as a call's
        // does. the folded tuple `*` needs it most: `((g,) * 2)` holds one generator twice
        Some(
            state
                .limit_tuple_addition_result(self.db(), env, result)
                .forget_generator_items(self.db(), env),
        )
    }

    /// basedpython: infers `op` in the body of a `type def`, where it is an operator on types if an
    /// operand is a `TypeInfo`, or if python has none for the operands, and they name types.
    #[expect(clippy::too_many_arguments)]
    fn infer_type_def_operator(
        &mut self,
        node: AnyNodeRef<'_>,
        left_ty: Type<'db>,
        right_ty: Type<'db>,
        op: ast::Operator,
        operator: TypeOperator,
        tcx: TypeContext<'db>,
        state: &mut BinaryInferenceState<'db>,
    ) -> Option<Type<'db>> {
        let env = self.program_environment();
        let db = self.db();
        let scope = self.type_def_scope();
        let is_type_info = |ty| type_of_type_info(db, env, ty).is_some();
        let mut pythons = |left_ty, right_ty| {
            self.infer_binary_expression_type_impl(
                node,
                left_ty,
                right_ty,
                op,
                &BinaryExpressionVisitor::new(Some(Type::Never)),
                tcx,
                state,
            )
        };

        let left_members = members(db, left_ty);
        let right_members = members(db, right_ty);
        if !left_members
            .iter()
            .chain(&right_members)
            .copied()
            .any(is_type_info)
            && let Some(result) = pythons(left_ty, right_ty)
        {
            return Some(result);
        }
        let names_nothing = |ty| {
            matches!(
                named_type(db, env, scope, ty),
                NamedType::Nothing | NamedType::Rejection
            )
        };
        let mut results = UnionBuilder::new(db, env);
        for left in left_members {
            for right in &right_members {
                let right = *right;
                let of_types = || {
                    let named = [left, right].map(|operand| named_type(db, env, scope, operand));
                    apply_type_operator(db, env, operator, &named)
                };
                // a `TypeInfo` turns away an operand that names no type, which leaves the operator
                // to that operand
                let others_dunder = if is_type_info(left) && names_nothing(right) {
                    Some((right, op.reflected_dunder(), left))
                } else if is_type_info(right) && names_nothing(left) {
                    Some((left, op.dunder(), right))
                } else {
                    None
                };
                let result = if let Some((receiver, dunder, argument)) = others_dunder {
                    receiver
                        .try_call_dunder(
                            db,
                            env,
                            dunder,
                            CallArguments::positional([argument]),
                            TypeContext::default(),
                        )
                        .ok()?
                        .return_type(db, env)
                } else if (is_type_info(left) || is_type_info(right))
                    && let Some(result) = of_types()
                {
                    result
                } else if let Some(result) = pythons(left, right) {
                    result
                } else if is_plain_value(db, left) && is_plain_value(db, right) {
                    return None;
                } else {
                    of_types()?
                };
                results = results.add(result);
            }
        }
        Some(results.build())
    }

    #[expect(clippy::too_many_arguments)]
    fn infer_binary_expression_type_impl(
        &mut self,
        node: AnyNodeRef<'_>,
        left_ty: Type<'db>,
        right_ty: Type<'db>,
        op: ast::Operator,
        visitor: &BinaryExpressionVisitor<'db>,
        tcx: TypeContext<'db>,
        state: &mut BinaryInferenceState<'db>,
    ) -> Option<Type<'db>> {
        let env = self.program_environment();
        let db = self.db();

        // Check for division by zero; this doesn't change the inferred type for the expression, but
        // may emit a diagnostic
        if !state.emitted_division_by_zero_diagnostic
            && matches!(
                op,
                ast::Operator::Div | ast::Operator::FloorDiv | ast::Operator::Mod
            )
            && right_ty.as_literal_value().is_some_and(|literal| {
                literal.as_bool() == Some(false) || literal.as_int() == Some(0)
            })
        {
            state.emitted_division_by_zero_diagnostic =
                self.check_division_by_zero(node, op, left_ty);
        }

        match (left_ty, right_ty, op) {
            (Type::RecursiveVar(_), _, _) | (_, Type::RecursiveVar(_), _) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
            // parameter-only marker; behaves as the type a body sees (bound of `Key`)
            (Type::Overlapping(overlapping), _, _) => {
                visitor.visit(db, (left_ty, op, right_ty), || {
                    self.infer_binary_expression_type_impl(
                        node,
                        overlapping.value_type(db, env),
                        right_ty,
                        op,
                        visitor,
                        tcx,
                        state,
                    )
                })
            }
            // a use-site modifier says nothing about what the value can do, except that a
            // `final` operand's class is exact, which only the dunder call asks about
            (Type::Restricted(restricted), _, _) => {
                let outer = state.exact_operands;
                if restricted.modifier(db) == TypeModifier::Final {
                    state.exact_operands.left = Some(left_ty);
                }
                let result = visitor.visit(db, (left_ty, op, right_ty), || {
                    self.infer_binary_expression_type_impl(
                        node,
                        restricted.value_type(db),
                        right_ty,
                        op,
                        visitor,
                        tcx,
                        state,
                    )
                });
                state.exact_operands = outer;
                result
            }
            (_, Type::Restricted(restricted), _) => {
                let outer = state.exact_operands;
                if restricted.modifier(db) == TypeModifier::Final {
                    state.exact_operands.right = Some(right_ty);
                }
                let result = visitor.visit(db, (left_ty, op, right_ty), || {
                    self.infer_binary_expression_type_impl(
                        node,
                        left_ty,
                        restricted.value_type(db),
                        op,
                        visitor,
                        tcx,
                        state,
                    )
                });
                state.exact_operands = outer;
                result
            }
            (_, Type::Overlapping(overlapping), _) => {
                visitor.visit(db, (left_ty, op, right_ty), || {
                    self.infer_binary_expression_type_impl(
                        node,
                        left_ty,
                        overlapping.value_type(db, env),
                        op,
                        visitor,
                        tcx,
                        state,
                    )
                })
            }
            // basedpython: a hole nothing in the body bounded is the gradual type it replaced,
            // so an operation on it answers what that gradual type answered. resolving the
            // dunder against the hole instead lets the *other* operand decide the result —
            // `int * <hole>` reads as `int`, which `scale(3, 1.5)` disproves at runtime
            (left, right, _)
                if gradual_hole(db, env, left).is_some()
                    || gradual_hole(db, env, right).is_some() =>
            {
                visitor.visit(db, (left_ty, op, right_ty), || {
                    self.infer_binary_expression_type_impl(
                        node,
                        gradual_hole(db, env, left).unwrap_or(left),
                        gradual_hole(db, env, right).unwrap_or(right),
                        op,
                        visitor,
                        tcx,
                        state,
                    )
                })
            }

            // basedpython: arithmetic on a type parameter names a value that depends on the
            // specialization, so evaluating it through the bound's `__add__` would answer
            // `int` and throw that away. build the same symbolic operation the annotation
            // `-> I + 1` builds, so a body can be checked against its declared return type
            (left, right, op)
                if self.is_basedpython_file()
                    && DeferredOperation::Binary(op).is_checked_arithmetic()
                    && (is_symbolic_operand(left) || is_symbolic_operand(right))
                    && is_integer_operand(db, env, left)
                    && is_integer_operand(db, env, right) =>
            {
                Some(
                    DeferredType::build(
                        db,
                        env,
                        &DeferredOperation::Binary(op),
                        Box::new([left, right]),
                    )
                    .into_promotable_deferred(db),
                )
            }
            (Type::Deferred(deferred), _, _) => visitor.visit(db, (left_ty, op, right_ty), || {
                self.infer_binary_expression_type_impl(
                    node,
                    deferred.reduced(db, env),
                    right_ty,
                    op,
                    visitor,
                    tcx,
                    state,
                )
            }),
            (_, Type::Deferred(deferred), _) => visitor.visit(db, (left_ty, op, right_ty), || {
                self.infer_binary_expression_type_impl(
                    node,
                    left_ty,
                    deferred.reduced(db, env),
                    op,
                    visitor,
                    tcx,
                    state,
                )
            }),
            (Type::Union(lhs_union), rhs, _) => state
                .try_map_union(
                    db,
                    env,
                    lhs_union,
                    LiteralResultBound::new(db, op, lhs_union, rhs),
                    |lhs_element, state| {
                        self.infer_binary_expression_type_impl(
                            node,
                            lhs_element,
                            rhs,
                            op,
                            visitor,
                            tcx,
                            state,
                        )
                        .ok_or(())
                    },
                )
                .ok(),
            (lhs, Type::Union(rhs_union), _) => state
                .try_map_union(
                    db,
                    env,
                    rhs_union,
                    LiteralResultBound::new(db, op, rhs_union, lhs),
                    |rhs_element, state| {
                        self.infer_binary_expression_type_impl(
                            node,
                            lhs,
                            rhs_element,
                            op,
                            visitor,
                            tcx,
                            state,
                        )
                        .ok_or(())
                    },
                )
                .ok(),

            (Type::Recursive(recursive), rhs, _) => {
                visitor.visit(db, (left_ty, op, right_ty), || {
                    let unfolded = recursive.unfold(db, env).into_unfolded()?;
                    self.infer_binary_expression_type_impl(
                        node, unfolded, rhs, op, visitor, tcx, state,
                    )
                })
            }

            (lhs, Type::Recursive(recursive), _) => {
                visitor.visit(db, (left_ty, op, right_ty), || {
                    let unfolded = recursive.unfold(db, env).into_unfolded()?;
                    self.infer_binary_expression_type_impl(
                        node, lhs, unfolded, op, visitor, tcx, state,
                    )
                })
            }

            // Only the materializations that support the operator can be the one at hand, so
            // the results of those combine back into an unsafe union; the operator is
            // unsupported only if no materialization supports it.
            (Type::UnsafeUnion(lhs_unsafe_union), rhs, _) => {
                let results: Vec<_> = lhs_unsafe_union
                    .elements(db)
                    .iter()
                    .filter_map(|lhs_element| {
                        self.infer_binary_expression_type_impl(
                            node,
                            *lhs_element,
                            rhs,
                            op,
                            visitor,
                            tcx,
                            state,
                        )
                    })
                    .collect();
                (!results.is_empty())
                    .then(|| UnsafeUnionType::from_inferred_elements(db, env, results))
            }
            (lhs, Type::UnsafeUnion(rhs_unsafe_union), _) => {
                let results: Vec<_> = rhs_unsafe_union
                    .elements(db)
                    .iter()
                    .filter_map(|rhs_element| {
                        self.infer_binary_expression_type_impl(
                            node,
                            lhs,
                            *rhs_element,
                            op,
                            visitor,
                            tcx,
                            state,
                        )
                    })
                    .collect();
                (!results.is_empty())
                    .then(|| UnsafeUnionType::from_inferred_elements(db, env, results))
            }

            (Type::TypeAlias(alias), rhs, _) => visitor.visit(db, (left_ty, op, right_ty), || {
                self.infer_binary_expression_type_impl(
                    node,
                    alias.value_type(db),
                    rhs,
                    op,
                    visitor,
                    tcx,
                    state,
                )
            }),

            (lhs, Type::TypeAlias(alias), _) => visitor.visit(db, (left_ty, op, right_ty), || {
                self.infer_binary_expression_type_impl(
                    node,
                    lhs,
                    alias.value_type(db),
                    op,
                    visitor,
                    tcx,
                    state,
                )
            }),

            (Type::TypedDict(left_typed_dict), rhs, ast::Operator::BitOr)
                if rhs.is_assignable_to(db, env, Type::TypedDict(left_typed_dict)) =>
            {
                Some(Type::TypedDict(left_typed_dict))
            }

            (lhs, Type::TypedDict(right_typed_dict), ast::Operator::BitOr)
                if lhs.is_assignable_to(db, env, Type::TypedDict(right_typed_dict)) =>
            {
                Some(Type::TypedDict(right_typed_dict))
            }

            // Non-todo Anys take precedence over Todos (as if we fix this `Todo` in the future,
            // the result would then become Any or Unknown, respectively).
            (div @ Type::Divergent(_), _, _) | (_, div @ Type::Divergent(_), _) => Some(div),

            (unknown @ Type::Dynamic(DynamicType::AmbiguousOverload), _, _)
            | (_, unknown @ Type::Dynamic(DynamicType::AmbiguousOverload), _) => Some(unknown),

            (any @ Type::Dynamic(DynamicType::Any), _, _)
            | (_, any @ Type::Dynamic(DynamicType::Any), _) => Some(any),

            (Type::Dynamic(left), Type::Dynamic(right), _)
                if let Some(widened) = left.merge_widened(right) =>
            {
                Some(Type::Dynamic(widened))
            }
            (unknown @ Type::Dynamic(DynamicType::Widened(_)), _, _)
            | (_, unknown @ Type::Dynamic(DynamicType::Widened(_)), _) => Some(unknown),

            (unknown @ Type::Dynamic(DynamicType::Unknown), _, _)
            | (_, unknown @ Type::Dynamic(DynamicType::Unknown), _) => Some(unknown),

            (unknown @ Type::Dynamic(DynamicType::InvalidConcatenateUnknown), _, _)
            | (_, unknown @ Type::Dynamic(DynamicType::InvalidConcatenateUnknown), _) => {
                Some(unknown)
            }

            (unknown @ Type::Dynamic(DynamicType::UnknownGeneric(_)), _, _)
            | (_, unknown @ Type::Dynamic(DynamicType::UnknownGeneric(_)), _) => Some(unknown),

            (
                placeholder @ Type::Dynamic(
                    DynamicType::UnspecializedTypeVar
                    | DynamicType::PendingTypeVar
                    | DynamicType::UnknownLambdaParameter
                    | DynamicType::OpenElement,
                ),
                _,
                _,
            )
            | (
                _,
                placeholder @ Type::Dynamic(
                    DynamicType::UnspecializedTypeVar
                    | DynamicType::PendingTypeVar
                    | DynamicType::UnknownLambdaParameter
                    | DynamicType::OpenElement,
                ),
                _,
            ) => Some(placeholder),

            // When both operands are the same constrained TypeVar (e.g., `T: (int, str)`),
            // we check if the operation is valid for each constraint paired with itself.
            // This is different from treating it as a union, where we'd check all combinations.
            // For example, `T + T` where `T: (int, str)` should check `int + int` and `str + str`,
            // not `int + str` which would fail.
            //
            // If each constraint's operation returns the same type as the constraint (e.g.,
            // `int + int -> int`), we return the TypeVar to preserve the generic relationship.
            // Otherwise, we return the union of the return types.
            //
            // TODO: We expect to replace this with more general support for handling constrained TypeVars
            // in arbitrary method/function calls.
            (Type::TypeVar(left_tvar), Type::TypeVar(right_tvar), _)
                if left_tvar.identity(db) == right_tvar.identity(db) =>
            {
                match left_tvar.typevar(db).bound_or_constraints(db, env) {
                    Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                        Self::map_constrained_typevar_constraints(
                            db,
                            env,
                            left_ty,
                            constraints,
                            |constraint| {
                                self.infer_binary_expression_type(
                                    node, constraint, constraint, op, tcx, state,
                                )
                            },
                        )
                    }
                    // For bounded TypeVars or unconstrained TypeVars, fall through to the default handling.
                    _ => self.infer_binary_dunder(state, left_ty, op, right_ty, tcx),
                }
            }

            // When the left operand is a constrained TypeVar (e.g., `T: (int, float)`) and the
            // right operand is not a TypeVar, we check if each constraint supports the operation
            // with the right operand. For example, `T * 2` where `T: (int, float)` should check
            // `int * 2` and `float * 2`, both of which work.
            //
            // TODO: We expect to replace this with more general support once we migrate to the new
            // solver.
            (Type::TypeVar(left_tvar), rhs, _) if !rhs.is_type_var() => {
                match left_tvar.typevar(db).bound_or_constraints(db, env) {
                    Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                        Self::map_constrained_typevar_constraints(
                            db,
                            env,
                            left_ty,
                            constraints,
                            |constraint| {
                                self.infer_binary_expression_type_impl(
                                    node, constraint, rhs, op, visitor, tcx, state,
                                )
                            },
                        )
                    }
                    // For bounded TypeVars or unconstrained TypeVars, fall through to the default handling.
                    _ => self.infer_binary_dunder(state, left_ty, op, right_ty, tcx),
                }
            }

            // When the right operand is a constrained TypeVar and the left operand is not a TypeVar,
            // we check if each constraint supports the operation with the left operand.
            (lhs, Type::TypeVar(right_tvar), _) if !lhs.is_type_var() => {
                match right_tvar.typevar(db).bound_or_constraints(db, env) {
                    Some(TypeVarBoundOrConstraints::Constraints(constraints)) => {
                        Self::map_constrained_typevar_constraints(
                            db,
                            env,
                            right_ty,
                            constraints,
                            |constraint| {
                                self.infer_binary_expression_type_impl(
                                    node, lhs, constraint, op, visitor, tcx, state,
                                )
                            },
                        )
                    }
                    // For bounded TypeVars or unconstrained TypeVars, fall through to the default handling.
                    _ => self.infer_binary_dunder(state, left_ty, op, right_ty, tcx),
                }
            }

            // `try_call_bin_op` works for almost all `NewType`s, but not for `NewType`s of `float`
            // and `complex`, where the concrete base type is a union. In that case it turns out
            // the `self` types of the dunder methods in typeshed don't match, because they don't
            // get the same `int | float` and `int | float | complex` special treatment that the
            // positional arguments get. In those cases we need to explicitly delegate to the base
            // type, so that it hits the `Type::Union` branches above.
            (Type::NewTypeInstance(newtype), rhs, _) => self
                .infer_binary_dunder(state, left_ty, op, right_ty, tcx)
                .or_else(|| {
                    self.infer_binary_expression_type_impl(
                        node,
                        newtype.concrete_base_type(db),
                        rhs,
                        op,
                        visitor,
                        tcx,
                        state,
                    )
                }),
            (lhs, Type::NewTypeInstance(newtype), _) => self
                .infer_binary_dunder(state, left_ty, op, right_ty, tcx)
                .or_else(|| {
                    self.infer_binary_expression_type_impl(
                        node,
                        lhs,
                        newtype.concrete_base_type(db),
                        op,
                        visitor,
                        tcx,
                        state,
                    )
                }),

            (todo @ Type::Dynamic(DynamicType::Todo(_)), _, _)
            | (_, todo @ Type::Dynamic(DynamicType::Todo(_)), _) => Some(todo),

            (left, right, ast::Operator::Add)
                if let Some(left_tuple) = left.exact_tuple_instance_spec(db)
                    && let Some(right_tuple) = right.exact_tuple_instance_spec(db) =>
            {
                state.used_tuple_addition = true;
                // As with tuple slicing and iteration, assume that values typed as `tuple`
                // have the usual behavior even though they could be subclass instances.
                // Explicitly known subclasses still use their operator methods below.
                if left_tuple
                    .len()
                    .minimum()
                    .saturating_add(right_tuple.len().minimum())
                    > MAX_TUPLE_ADDITION_ELEMENTS
                {
                    let elements = UnionType::from_elements_leave_aliases(
                        db,
                        env,
                        left_tuple
                            .iter_element_types(db)
                            .chain(right_tuple.iter_element_types(db)),
                    );
                    return Some(Type::homogeneous_tuple(db, env, elements));
                }
                let tuple = TupleSpecBuilder::from(left_tuple.as_ref())
                    .concat(db, env, self.gradual_reading(), right_tuple.as_ref())
                    .build();
                Some(Type::tuple(TupleType::new(db, env.program(db), tuple)))
            }

            (Type::Never, _, _) | (_, Type::Never, _) => Some(Type::Never),

            (Type::LiteralValue(left), Type::LiteralValue(right), _) => {
                let recursively_defined = if left.recursively_defined().is_yes()
                    || right.recursively_defined().is_yes()
                {
                    RecursivelyDefined::Yes
                } else {
                    RecursivelyDefined::No
                };
                let result = literal_binary_op(
                    db,
                    env,
                    left_ty,
                    right_ty,
                    op,
                    self.literal_folding(),
                    state,
                );

                result.map(|result| match result {
                    Type::LiteralValue(literal) => {
                        Type::LiteralValue(literal.with_recursively_defined(recursively_defined))
                    }
                    _ => result,
                })
            }

            (
                Type::KnownInstance(KnownInstanceType::ConstraintSet(left)),
                Type::KnownInstance(KnownInstanceType::ConstraintSet(right)),
                ast::Operator::BitAnd,
            ) => {
                let constraints = ConstraintSetBuilder::new();
                let result = constraints.into_owned(|constraints| {
                    let left = constraints.load(db, env, left.constraints(db));
                    let right = constraints.load(db, env, right.constraints(db));
                    left.and(db, constraints, || right)
                });
                Some(Type::KnownInstance(KnownInstanceType::ConstraintSet(
                    InternedConstraintSet::new(db, result),
                )))
            }

            (
                Type::KnownInstance(KnownInstanceType::ConstraintSet(left)),
                Type::KnownInstance(KnownInstanceType::ConstraintSet(right)),
                ast::Operator::BitOr,
            ) => {
                let constraints = ConstraintSetBuilder::new();
                let result = constraints.into_owned(|constraints| {
                    let left = constraints.load(db, env, left.constraints(db));
                    let right = constraints.load(db, env, right.constraints(db));
                    left.or(db, constraints, || right)
                });
                Some(Type::KnownInstance(KnownInstanceType::ConstraintSet(
                    InternedConstraintSet::new(db, result),
                )))
            }

            // PEP 604-style union types using the `|` operator.
            (left, right, ast::Operator::BitOr)
                if (is_union_type_operand(left)
                    && (is_union_type_operand(right) || right.is_none(db)))
                    || (left.is_none(db) && is_union_type_operand(right)) =>
            {
                Some(UnionTypeInstance::from_value_expression_types(
                    db,
                    [left_ty, right_ty],
                    self.scope(),
                    self.typevar_binding_context,
                    self.inference_flags(),
                ))
            }

            // We avoid calling `type.__(r)or__`, as typeshed annotates these methods as
            // accepting `Any` (since typeforms are inexpressable in the type system currently).
            // This means that many common errors would not be caught if we fell back to typeshed's stubs here.
            //
            // Note that if a class had a custom metaclass that overrode `__(r)or__`, we would also ignore
            // that custom method as we'd take one of the earlier branches.
            // This seems like it's probably rare enough that it's acceptable, however.
            (
                Type::ClassLiteral(..) | Type::GenericAlias(..) | Type::SubclassOf(..),
                _,
                ast::Operator::BitOr,
            )
            | (
                _,
                Type::ClassLiteral(..) | Type::GenericAlias(..) | Type::SubclassOf(..),
                ast::Operator::BitOr,
            ) => Type::try_call_bin_op_with_policy(
                db,
                env,
                left_ty,
                ast::Operator::BitOr,
                right_ty,
                TypeContext::default(),
                MemberLookupPolicy::META_CLASS_NO_TYPE_FALLBACK,
            )
            .ok()
            .map(|binding| {
                state.deprecated_functions.extend(
                    binding
                        .deprecated_functions(db)
                        .map(|(_, function)| function),
                );
                binding.return_type(db, env).without_not_implemented(db)
            }),

            // fold `(a, b) * n` (and `n * (a, b)`) into the tuple with its elements repeated
            // `n` times, matching the runtime behaviour of `tuple.__mul__`. without this,
            // typeshed's stub widens the result to `tuple[T, ...]`, discarding the element order
            (Type::NominalInstance(_), _, ast::Operator::Mult)
            | (_, Type::NominalInstance(_), ast::Operator::Mult)
                if left_ty.exact_tuple_instance_spec(db).is_some()
                    || right_ty.exact_tuple_instance_spec(db).is_some() =>
            {
                fold_tuple_multiplication(db, env, left_ty, right_ty)
                    .or_else(|| self.infer_binary_dunder(state, left_ty, op, right_ty, tcx))
            }

            // fold `(a, b) + (c,)` into `(a, b, c)`. as with `*`, typeshed's `tuple.__add__`
            // otherwise widens the concatenation to `tuple[T, ...]`
            (Type::NominalInstance(_), Type::NominalInstance(_), ast::Operator::Add) => {
                fold_tuple_concat(db, env, self.gradual_reading(), left_ty, right_ty)
                    .or_else(|| self.infer_binary_dunder(state, left_ty, op, right_ty, tcx))
            }

            // We've handled all of the special cases that we support for literals, so we need to
            // fall back on looking for dunder methods on one of the operand types.
            (
                Type::FunctionLiteral(_)
                | Type::Callable(..)
                | Type::BoundMethod(_)
                | Type::WrapperDescriptor(_)
                | Type::KnownBoundMethod(_)
                | Type::DataclassDecorator(_)
                | Type::DataclassTransformer(_)
                | Type::ModuleLiteral(_)
                | Type::ClassLiteral(_)
                | Type::GenericAlias(_)
                | Type::SubclassOf(_)
                | Type::NominalInstance(_)
                | Type::ProtocolInstance(_)
                | Type::SpecialForm(_)
                | Type::KnownInstance(_)
                | Type::PropertyInstance(_)
                | Type::SlotDescriptor(_)
                | Type::Intersection(_)
                | Type::EnumComplement(_)
                | Type::AlwaysTruthy
                | Type::AlwaysFalsy
                | Type::LiteralValue(_)
                | Type::BoundSuper(_)
                | Type::TypeVar(_)
                | Type::TypeIs(_)
                | Type::TypeGuard(_)
                | Type::TypeForm(_)
                | Type::TypedDict(_),
                Type::FunctionLiteral(_)
                | Type::Callable(..)
                | Type::BoundMethod(_)
                | Type::WrapperDescriptor(_)
                | Type::KnownBoundMethod(_)
                | Type::DataclassDecorator(_)
                | Type::DataclassTransformer(_)
                | Type::ModuleLiteral(_)
                | Type::ClassLiteral(_)
                | Type::GenericAlias(_)
                | Type::SubclassOf(_)
                | Type::NominalInstance(_)
                | Type::ProtocolInstance(_)
                | Type::SpecialForm(_)
                | Type::KnownInstance(_)
                | Type::PropertyInstance(_)
                | Type::SlotDescriptor(_)
                | Type::Intersection(_)
                | Type::EnumComplement(_)
                | Type::AlwaysTruthy
                | Type::AlwaysFalsy
                | Type::LiteralValue(_)
                | Type::BoundSuper(_)
                | Type::TypeVar(_)
                | Type::TypeIs(_)
                | Type::TypeGuard(_)
                | Type::TypeForm(_)
                | Type::TypedDict(_),
                op,
            ) => self.infer_binary_dunder(state, left_ty, op, right_ty, tcx),
        }
    }

    /// Raise a diagnostic if the given type cannot be divided by zero.
    ///
    /// Expects the resolved type of the left side of the binary expression.
    fn check_division_by_zero(
        &mut self,
        node: AnyNodeRef<'_>,
        op: ast::Operator,
        left: Type<'db>,
    ) -> bool {
        let db = self.db();
        match left {
            Type::LiteralValue(literal)
                if matches!(
                    literal.kind(),
                    LiteralValueTypeKind::Bool(_)
                        | LiteralValueTypeKind::Int(_)
                        | LiteralValueTypeKind::IntRange(_)
                        | LiteralValueTypeKind::Float(_)
                ) => {}
            Type::NominalInstance(instance)
                if matches!(
                    instance.known_class(db),
                    Some(KnownClass::Float | KnownClass::Int | KnownClass::Bool)
                ) => {}
            _ => return false,
        }

        let (op, by_zero) = match op {
            ast::Operator::Div => ("divide", "by zero"),
            ast::Operator::FloorDiv => ("floor divide", "by zero"),
            ast::Operator::Mod => ("reduce", "modulo zero"),
            _ => return false,
        };

        if let Some(builder) = self.context.report_lint(&DIVISION_BY_ZERO, node) {
            builder.into_diagnostic(format_args!(
                "Cannot {op} object of type `{}` {by_zero}",
                left.display(db, self.program_environment())
            ));
        }

        true
    }
}

/// basedpython: extract an f64 value from a numeric-ish literal kind (bool/int/float)
pub(super) fn as_f64_value(kind: LiteralValueTypeKind<'_>) -> Option<f64> {
    match kind {
        LiteralValueTypeKind::Bool(b) => Some(if b { 1.0 } else { 0.0 }),
        #[expect(clippy::cast_precision_loss)]
        LiteralValueTypeKind::Int(n) => Some(n.as_i64() as f64),
        LiteralValueTypeKind::Float(f) => Some(f.as_f64()),
        _ => None,
    }
}

/// basedpython: a numeric-ish literal kind (bool/int/float/complex) as an operand of complex
/// arithmetic
fn as_complex_operand<'db>(
    db: &'db dyn Db,
    kind: LiteralValueTypeKind<'db>,
) -> Option<ComplexOperand> {
    match kind {
        LiteralValueTypeKind::Complex(c) => Some(ComplexOperand::Complex(c.re(db), c.im(db))),
        _ => as_f64_value(kind).map(ComplexOperand::Real),
    }
}

/// basedpython literal-arithmetic outcome
enum LiteralArithOutcome<'db> {
    /// A literal value was computed
    Literal(Type<'db>),
    /// the operation is defined between the operands but has no literal result: it produces a
    /// nan, or a value that depends on how cpython was compiled. widen to the union of the
    /// numeric types it can produce rather than fall through to dunder dispatch, since the
    /// typeshed dunder may return `Any` (e.g. `float.__pow__(float) -> Any`)
    Widen(KnownUnion),
    /// the operation raises (division by zero, an overflowing power). the union is what it
    /// would produce were it to return
    Raises(KnownUnion),
    /// Op not supported on this type; fall through to dunder dispatch
    Unsupported,
}

/// basedpython: compute the result of a binary operation on two f64 values
fn float_binary_op_result<'db>(a: f64, b: f64, op: ast::Operator) -> LiteralArithOutcome<'db> {
    let evaluated = match op {
        ast::Operator::Add => Evaluated::Value(a + b),
        ast::Operator::Sub => Evaluated::Value(a - b),
        ast::Operator::Mult => Evaluated::Value(a * b),
        ast::Operator::Div if b == 0.0 => Evaluated::Raises,
        ast::Operator::Div => Evaluated::Value(a / b),
        ast::Operator::FloorDiv => float_div_mod(a, b).map(|(quotient, _)| quotient),
        ast::Operator::Mod => float_div_mod(a, b).map(|(_, remainder)| remainder),
        ast::Operator::Pow => float_pow(a, b),
        _ => return LiteralArithOutcome::Unsupported,
    };
    match evaluated {
        Evaluated::Value(result) if !result.is_nan() => {
            LiteralArithOutcome::Literal(Type::float_literal(result))
        }
        Evaluated::Complex => LiteralArithOutcome::Widen(KnownUnion::Complex),
        Evaluated::Raises => LiteralArithOutcome::Raises(KnownUnion::Float),
        Evaluated::Value(_) | Evaluated::Unknown => LiteralArithOutcome::Widen(KnownUnion::Float),
    }
}

/// basedpython: compute the result of a binary operation where an operand is a complex.
/// Only Add/Sub/Mult/Div are supported; other operators fall through to the dunder
/// path so that `complex // complex` etc. surface as ordinary unsupported-op errors
fn complex_binary_op_result<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    left: ComplexOperand,
    right: ComplexOperand,
    op: ast::Operator,
) -> LiteralArithOutcome<'db> {
    let op = match op {
        ast::Operator::Add => ComplexOperator::Add,
        ast::Operator::Sub => ComplexOperator::Sub,
        ast::Operator::Mult => ComplexOperator::Mult,
        ast::Operator::Div => ComplexOperator::Div,
        _ => return LiteralArithOutcome::Unsupported,
    };
    match complex_arithmetic(left, right, op, env.python_version(db)) {
        Evaluated::Value((re, im)) if !re.is_nan() && !im.is_nan() => {
            LiteralArithOutcome::Literal(Type::complex_literal(db, re, im))
        }
        Evaluated::Raises => LiteralArithOutcome::Raises(KnownUnion::Complex),
        _ => LiteralArithOutcome::Widen(KnownUnion::Complex),
    }
}

/// Fold `left * right`, where one operand is an exact tuple, into that tuple with its elements
/// repeated.
///
/// A literal integer (or `bool`) repeats a fixed-length tuple into another fixed-length
/// tuple. Any other multiplier that `tuple.__mul__` accepts repeats it an unknown number of
/// times, `(a, b) * n` being `(a, b) * int`, whose elements still alternate. A tuple that
/// already repeats a run of elements with nothing before or after it is its own repetition.
///
/// Returns `None`, leaving the caller to fall back on typeshed's `tuple.__mul__`, which widens
/// to `tuple[T, ...]`, when neither operand is an exact tuple, when the operation does not
/// reach the tuple's own `__mul__` or `__rmul__`, or when the tuple has elements before or
/// after its variable-length part, which would interleave with the repetitions.
pub(crate) fn fold_tuple_multiplication<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    left_ty: Type<'db>,
    right_ty: Type<'db>,
) -> Option<Type<'db>> {
    fold_tuple_repeat(db, env, left_ty, right_ty, TupleOperand::Left)
        .or_else(|| fold_tuple_repeat(db, env, left_ty, right_ty, TupleOperand::Right))
}

/// which operand of a multiplication is the tuple being repeated
#[derive(Clone, Copy)]
enum TupleOperand {
    Left,
    Right,
}

fn fold_tuple_repeat<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    left_ty: Type<'db>,
    right_ty: Type<'db>,
    tuple_operand: TupleOperand,
) -> Option<Type<'db>> {
    /// Repeating into a longer tuple spells out every element, so past this length the
    /// result keeps only the repeated order.
    const MAX_LENGTH: usize = 512;

    let (tuple_ty, multiplier, method) = match tuple_operand {
        TupleOperand::Left => (left_ty, right_ty, "__mul__"),
        TupleOperand::Right => (right_ty, left_ty, "__rmul__"),
    };

    let spec = tuple_ty.exact_tuple_instance_spec(db)?;

    let factor = match multiplier.as_int_like_literal() {
        Some(factor) => Some(usize::try_from(factor).unwrap_or(0)),
        None if Type::bin_op_calls_method_of(
            db,
            env,
            left_ty,
            ast::Operator::Mult,
            right_ty,
            tuple_ty,
            method,
        ) =>
        {
            None
        }
        None => return None,
    };

    match spec.as_ref() {
        Tuple::Fixed(fixed) => {
            let elements = fixed.all_elements();
            if let Some(factor) = factor
                && let Some(new_length) = elements.len().checked_mul(factor)
                && new_length <= MAX_LENGTH
            {
                let mut repeated = Vec::with_capacity(new_length);
                for _ in 0..factor {
                    repeated.extend_from_slice(elements);
                }
                return Some(Type::heterogeneous_tuple(db, env, repeated));
            }
            // repeating `()` only ever produces `()`
            let Some(segment) = VariableSegment::repeating(db, env, elements) else {
                return Some(Type::empty_tuple(db, env));
            };
            Some(Type::tuple(TupleType::mixed_with_segment(
                db,
                env,
                [],
                segment,
                [],
            )))
        }
        Tuple::Variable(_) if factor == Some(0) => Some(Type::empty_tuple(db, env)),
        Tuple::Variable(variable)
            if variable.prefix_elements().is_empty()
                && variable.suffix_elements().is_empty()
                && variable.variable().typevartuple().is_none()
                // `(*: int, *: str)` twice is not one run of each again
                && !spec.holds_several_runs() =>
        {
            Some(tuple_ty)
        }
        Tuple::Variable(_) => None,
    }
}

/// Fold `left + right` into a single tuple concatenating their elements.
///
/// Returns `None` — leaving the caller to fall back on typeshed's `tuple.__add__` — unless
/// both operands are exact tuples.
pub(crate) fn fold_tuple_concat<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    reading: GradualReading,
    left_ty: Type<'db>,
    right_ty: Type<'db>,
) -> Option<Type<'db>> {
    let left = left_ty.exact_tuple_instance_spec(db)?;
    let right = right_ty.exact_tuple_instance_spec(db)?;
    Some(Type::tuple(TupleType::new(
        db,
        env.program(db),
        TupleSpecBuilder::from(left.as_ref())
            .concat(db, env, reading, &right)
            .build(),
    )))
}

/// basedpython: fold a unary operation on a literal operand (`-3` → `Literal[-3]`,
/// `~0` → `Literal[-1]`). Returns `None` when the operand isn't a numeric literal or
/// the operator isn't `+`/`-`/`~`, so callers fall back to dunder dispatch. Shared
/// between value inference and the deferred type-operation path.
pub(crate) fn literal_unary_op<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    op: ast::UnaryOp,
    literal: crate::types::LiteralValueType<'db>,
) -> Option<Type<'db>> {
    match (op, literal.kind()) {
        (ast::UnaryOp::UAdd, LiteralValueTypeKind::Int(value)) => {
            Some(Type::int_literal(value.as_i64()))
        }
        (ast::UnaryOp::UAdd, LiteralValueTypeKind::Bool(value)) => {
            Some(Type::int_literal(i64::from(value)))
        }
        (ast::UnaryOp::USub, LiteralValueTypeKind::Int(value)) => Some(
            value
                .as_i64()
                .checked_neg()
                .map(Type::int_literal)
                .unwrap_or_else(|| KnownClass::Int.to_instance(db, env)),
        ),
        (ast::UnaryOp::USub, LiteralValueTypeKind::Bool(value)) => {
            Some(Type::int_literal(-i64::from(value)))
        }
        (ast::UnaryOp::USub, LiteralValueTypeKind::Float(value)) => {
            Some(Type::float_literal(-value.as_f64()))
        }
        (ast::UnaryOp::USub, LiteralValueTypeKind::Complex(c)) => {
            Some(Type::complex_literal(db, -c.re(db), -c.im(db)))
        }
        (ast::UnaryOp::Invert, LiteralValueTypeKind::Int(value)) => {
            Some(Type::int_literal(!value.as_i64()))
        }
        (ast::UnaryOp::Invert, LiteralValueTypeKind::Bool(value)) => {
            Some(Type::int_literal(!i64::from(value)))
        }
        (op, LiteralValueTypeKind::IntRange(range)) => range
            .interval(db)
            .unary_op(op)
            .map(|interval| interval.to_type(db, true)),
        _ => None,
    }
}

/// basedpython: how a file folds an operation on literal operands
#[derive(Debug, Clone, Copy)]
pub(crate) struct LiteralFolding {
    /// whether a float result folds to its float literal
    pub(crate) float_literals: bool,
    /// whether an operation that raises at runtime is `Never`, rather than the type it would
    /// produce were it to return
    pub(crate) raising_is_never: bool,
}

impl LiteralFolding {
    /// how a `.by` file folds, and so how symbolic type arithmetic re-folds
    pub(crate) const BASEDPYTHON: Self = Self {
        float_literals: true,
        raising_is_never: true,
    };

    /// the type of an operation that raises, given the type it would produce were it to return
    fn raises<'db>(self, returns: impl FnOnce() -> Type<'db>) -> Type<'db> {
        if self.raising_is_never {
            Type::Never
        } else {
            returns()
        }
    }
}

/// basedpython: evaluate a binary operation on two literal operands, reusing the
/// exact literal/type logic the value-expression inferrer uses (so `1 + 1` folds to
/// `Literal[2]`, `0.1 + 0.2` keeps IEEE-754 semantics, and so on). returns `None`
/// when neither operand is a literal or the operator isn't supported between them.
/// shared with the symbolic type-arithmetic path, where a specialized `Dim + 1`
/// re-evaluates to `Literal[6]`
pub(crate) fn literal_binary_op<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    left_ty: Type<'db>,
    right_ty: Type<'db>,
    op: ast::Operator,
    folding: LiteralFolding,
    state: &mut BinaryInferenceState<'db>,
) -> Option<Type<'db>> {
    let (Type::LiteralValue(left), Type::LiteralValue(right)) = (left_ty, right_ty) else {
        return None;
    };
    let mut dunder_fallback = || {
        let result = Type::try_call_bin_op_result(db, env, left_ty, op, right_ty)?;
        state
            .deprecated_functions
            .extend(&result.deprecated_functions);
        Some(result.return_type)
    };
    match (left.kind(), right.kind(), op) {
        // basedpython: an operation on a range folds on the interval's ends, with an int or bool
        // literal standing for its one value
        (
            LiteralValueTypeKind::IntRange(_),
            LiteralValueTypeKind::IntRange(_)
            | LiteralValueTypeKind::Int(_)
            | LiteralValueTypeKind::Bool(_),
            _,
        )
        | (
            LiteralValueTypeKind::Int(_) | LiteralValueTypeKind::Bool(_),
            LiteralValueTypeKind::IntRange(_),
            _,
        ) => {
            let (Some(left), Some(right)) = (
                IntInterval::of_operand(db, left),
                IntInterval::of_operand(db, right),
            ) else {
                return dunder_fallback();
            };
            match left.binary_op(op, right) {
                IntervalArithmetic::Interval(interval) => Some(interval.to_type(db, true)),
                IntervalArithmetic::AnyInt => Some(KnownClass::Int.to_instance(db, env)),
                IntervalArithmetic::NotFolded => dunder_fallback(),
            }
        }

        // a range with any other literal goes through the `int` fallback
        (LiteralValueTypeKind::IntRange(_), _, _) | (_, LiteralValueTypeKind::IntRange(_), _) => {
            dunder_fallback()
        }

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::Add) => Some(
            n.as_i64()
                .checked_add(m.as_i64())
                .map(Type::int_literal)
                .unwrap_or_else(|| KnownClass::Int.to_instance(db, env)),
        ),

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::Sub) => Some(
            n.as_i64()
                .checked_sub(m.as_i64())
                .map(Type::int_literal)
                .unwrap_or_else(|| KnownClass::Int.to_instance(db, env)),
        ),

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::Mult) => Some(
            n.as_i64()
                .checked_mul(m.as_i64())
                .map(Type::int_literal)
                .unwrap_or_else(|| KnownClass::Int.to_instance(db, env)),
        ),

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::Div) => Some(
            // basedpython: int/int true division produces a float literal when the
            // divisor is non-zero and the file infers float literals
            match int_true_divide(n.as_i64(), m.as_i64()) {
                Evaluated::Value(quotient) if folding.float_literals => {
                    Type::float_literal(quotient)
                }
                Evaluated::Raises => folding.raises(|| KnownClass::Float.to_instance(db, env)),
                _ => KnownClass::Float.to_instance(db, env),
            },
        ),

        (
            LiteralValueTypeKind::Int(_),
            LiteralValueTypeKind::Int(m),
            ast::Operator::FloorDiv | ast::Operator::Mod,
        ) if m.as_i64() == 0 => Some(folding.raises(|| KnownClass::Int.to_instance(db, env))),

        // `i64::MIN // -1` overflows an i64 where it does not overflow python's int, so the two
        // arms below give `int` when the result has no i64 to fold to
        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::FloorDiv) => {
            Some({
                let mut q = n.as_i64().checked_div(m.as_i64());
                let r = n.as_i64().checked_rem(m.as_i64());
                // Division works differently in Python than in Rust. If the result is negative and
                // there is a remainder, the division rounds down (instead of towards zero):
                if n.as_i64().is_negative() != m.as_i64().is_negative() && r.unwrap_or(0) != 0 {
                    q = q.map(|q| q - 1);
                }
                q.map(Type::int_literal)
                    .unwrap_or_else(|| KnownClass::Int.to_instance(db, env))
            })
        }

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::Mod) => Some({
            let mut r = n.as_i64().checked_rem(m.as_i64());
            // Division works differently in Python than in Rust. If the result is negative and
            // there is a remainder, the division rounds down (instead of towards zero). Adjust
            // the remainder to compensate so that q * m + r == n:
            if n.as_i64().is_negative() != m.as_i64().is_negative() && r.unwrap_or(0) != 0 {
                r = r.map(|x| x + m.as_i64());
            }
            r.map(Type::int_literal)
                .unwrap_or_else(|| KnownClass::Int.to_instance(db, env))
        }),

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::Pow) => Some({
            if m.as_i64() < 0 {
                // a negative exponent makes it a float power: `int.__pow__` hands both operands
                // to `float.__pow__`, each converted to the nearest float
                #[expect(clippy::cast_precision_loss)]
                match float_pow(n.as_i64() as f64, m.as_i64() as f64) {
                    Evaluated::Value(power) if folding.float_literals => Type::float_literal(power),
                    Evaluated::Raises => folding.raises(|| KnownClass::Float.to_instance(db, env)),
                    _ => KnownClass::Float.to_instance(db, env),
                }
            } else {
                u32::try_from(m.as_i64())
                    .ok()
                    .and_then(|m| n.as_i64().checked_pow(m))
                    .map(Type::int_literal)
                    .unwrap_or_else(|| KnownClass::Int.to_instance(db, env))
            }
        }),

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::BitOr) => {
            Some(Type::int_literal(n.as_i64() | m.as_i64()))
        }

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::BitAnd) => {
            Some(Type::int_literal(n.as_i64() & m.as_i64()))
        }

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::BitXor) => {
            Some(Type::int_literal(n.as_i64() ^ m.as_i64()))
        }

        (
            LiteralValueTypeKind::Bytes(lhs),
            LiteralValueTypeKind::Bytes(rhs),
            ast::Operator::Add,
        ) => {
            let lhs = lhs.value(db);
            let rhs = rhs.value(db);
            let new_length = lhs.len().saturating_add(rhs.len());
            let ty = if new_length <= TypeInferenceBuilder::MAX_STRING_LITERAL_SIZE {
                Type::bytes_literal(db, &[lhs, rhs].concat())
            } else {
                KnownClass::Bytes.to_instance(db, env)
            };
            Some(ty)
        }

        (
            LiteralValueTypeKind::String(lhs),
            LiteralValueTypeKind::String(rhs),
            ast::Operator::Add,
        ) => {
            let lhs_value = lhs.value(db);
            let rhs_value = rhs.value(db);
            let new_length = lhs_value.len() + rhs_value.len();
            let ty = if new_length <= TypeInferenceBuilder::MAX_STRING_LITERAL_SIZE {
                let mut value = CompactString::with_capacity(new_length);
                value.push_str(lhs_value);
                value.push_str(rhs_value);
                Type::string_literal(db, value)
            } else {
                Type::literal_string()
            };
            Some(ty)
        }

        (
            LiteralValueTypeKind::String(_) | LiteralValueTypeKind::LiteralString,
            LiteralValueTypeKind::String(_) | LiteralValueTypeKind::LiteralString,
            ast::Operator::Add,
        ) => Some(Type::literal_string()),

        (LiteralValueTypeKind::String(s), LiteralValueTypeKind::Int(n), ast::Operator::Mult)
        | (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::String(s), ast::Operator::Mult) => {
            let ty = if n.as_i64() < 1 {
                Type::string_literal(db, "")
            } else if let Ok(n) = usize::try_from(n.as_i64())
                && let value = s.value(db)
                && n.checked_mul(value.len()).is_some_and(|new_length| {
                    new_length <= TypeInferenceBuilder::MAX_STRING_LITERAL_SIZE
                })
            {
                let new_literal = value.repeat(n);
                Type::string_literal(db, &*new_literal)
            } else {
                Type::literal_string()
            };
            Some(ty)
        }

        (
            LiteralValueTypeKind::LiteralString,
            LiteralValueTypeKind::Int(n),
            ast::Operator::Mult,
        )
        | (
            LiteralValueTypeKind::Int(n),
            LiteralValueTypeKind::LiteralString,
            ast::Operator::Mult,
        ) => {
            let ty = if n.as_i64() < 1 {
                Type::string_literal(db, "")
            } else {
                Type::literal_string()
            };
            Some(ty)
        }

        (LiteralValueTypeKind::Bool(b1), LiteralValueTypeKind::Bool(b2), ast::Operator::BitOr) => {
            Some(Type::bool_literal(b1 | b2))
        }

        (LiteralValueTypeKind::Bool(b1), LiteralValueTypeKind::Bool(b2), ast::Operator::BitAnd) => {
            Some(Type::bool_literal(b1 & b2))
        }

        (LiteralValueTypeKind::Bool(b1), LiteralValueTypeKind::Bool(b2), ast::Operator::BitXor) => {
            Some(Type::bool_literal(b1 ^ b2))
        }

        (
            LiteralValueTypeKind::Bool(b1),
            LiteralValueTypeKind::Bool(_) | LiteralValueTypeKind::Int(_),
            op,
        ) => literal_binary_op(
            db,
            env,
            Type::int_literal(i64::from(b1)),
            right_ty,
            op,
            folding,
            state,
        ),

        (LiteralValueTypeKind::Int(_), LiteralValueTypeKind::Bool(b2), op) => literal_binary_op(
            db,
            env,
            left_ty,
            Type::int_literal(i64::from(b2)),
            op,
            folding,
            state,
        ),

        (
            LiteralValueTypeKind::Int(_),
            LiteralValueTypeKind::Int(m),
            ast::Operator::LShift | ast::Operator::RShift,
        ) if m.as_i64() < 0 => Some(folding.raises(|| KnownClass::Int.to_instance(db, env))),

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(_), ast::Operator::LShift)
            if n.as_i64() == 0 =>
        {
            Some(Type::int_literal(0))
        }

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::LShift) => {
            let n = n.as_i64();

            // An additional overflow check beyond `checked_shl` is necessary
            // here, because `checked_shl` only rejects shift amounts >= 64;
            // it does not detect when significant bits are shifted into (or
            // past) the sign bit. For example, `1i64.checked_shl(63)` returns
            // `Some(i64::MIN)`, but Python's `1 << 63` is a large positive int.
            //
            // We compute the "headroom": the number of redundant sign-extension
            // bits minus one (for the sign bit itself). A shift is safe iff
            // `m <= headroom`.
            let headroom = if n >= 0 {
                n.leading_zeros().saturating_sub(1)
            } else {
                n.leading_ones().saturating_sub(1)
            };
            Some(
                u32::try_from(m.as_i64())
                    .ok()
                    .filter(|&m| m <= headroom)
                    .and_then(|m| n.checked_shl(m))
                    .map(Type::int_literal)
                    .unwrap_or_else(|| KnownClass::Int.to_instance(db, env)),
            )
        }

        (LiteralValueTypeKind::Int(n), LiteralValueTypeKind::Int(m), ast::Operator::RShift) => {
            let n = n.as_i64();
            let result = match u32::try_from(m.as_i64()) {
                Ok(m) => Type::int_literal(n >> m.clamp(0, 63)),
                Err(_) => Type::int_literal(if n >= 0 { 0 } else { -1 }),
            };
            Some(result)
        }

        (l, r, op) => {
            // basedpython: literal arithmetic on float/complex (and mixed numeric).
            // f64 arithmetic preserves IEEE 754 semantics — `0.1 + 0.2` becomes
            // `Literal[0.30000000000000004]`, not `Literal[0.3]`. an operation that
            // produces a nan widens rather than folding
            let complex_involved = matches!(l, LiteralValueTypeKind::Complex(_))
                || matches!(r, LiteralValueTypeKind::Complex(_));
            let float_involved = matches!(l, LiteralValueTypeKind::Float(_))
                || matches!(r, LiteralValueTypeKind::Float(_));

            let outcome = if complex_involved {
                as_complex_operand(db, l)
                    .zip(as_complex_operand(db, r))
                    .map(|(a, b)| complex_binary_op_result(db, env, a, b, op))
            } else if float_involved {
                as_f64_value(l)
                    .zip(as_f64_value(r))
                    .map(|(a, b)| float_binary_op_result(a, b, op))
            } else {
                None
            };

            match outcome {
                Some(LiteralArithOutcome::Literal(ty)) => Some(ty),
                Some(LiteralArithOutcome::Widen(union)) => {
                    // basedpython: widen to the typing-spec union form so the
                    // result mirrors how `float` / `complex` annotations are
                    // interpreted in `.py` files (`int | float`,
                    // `int | float | complex`). this gives callers something
                    // they can use without losing all type info.
                    //
                    // this does *not* consult `strict-float`: the union is sound for
                    // every producer, the operations whose float or complex result has
                    // no literal
                    Some(union.to_type(db, env))
                }
                Some(LiteralArithOutcome::Raises(union)) => {
                    Some(folding.raises(|| union.to_type(db, env)))
                }
                Some(LiteralArithOutcome::Unsupported) | None => dunder_fallback(),
            }
        }
    }
}
