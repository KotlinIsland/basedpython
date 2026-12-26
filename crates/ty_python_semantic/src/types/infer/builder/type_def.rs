//! basedpython: how the body of a `type def` is read. see [`type_fn`](crate::types::type_fn) for
//! what one is.

use std::borrow::Cow;

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::TextRange;
use ty_python_core::definition::Definition;
use ty_python_core::scope::{NodeWithScopeKind, ScopeId};
use ty_python_core::{ProgramFile, global_scope};

use super::{TypeInferenceBuilder, comparisons};
use crate::reachability::is_end_of_scope_reachable;
use crate::types::class::{NamedTupleField, NamedTupleSpec};
use crate::types::diagnostic::{
    report_implicit_return_type, report_invalid_explicit_return, report_type_def_returns_no_type,
};
use crate::types::infer::{InferenceFlags, nearest_enclosing_function};
use crate::types::tuple::Tuple;
use crate::types::type_fn::{
    NamedType, TypeOperator, applies_elsewhere, apply_type_operator, declared_return_type,
    is_plain_value, member_applies, named_type, relation_applies, subscripted_type,
    type_function_in_body, type_of_type_info, value_applies, with_open_elements,
    with_unknown_arguments,
};
use crate::types::{
    BoundTypeVarInstance, KnownClass, KnownInstanceType, Type, TypeContext, UnionBuilder,
    UnionType, binding_type,
};

/// The members of `ty`, or `ty` itself where it is not a union.
pub(super) fn members<'db>(db: &'db dyn crate::Db, ty: Type<'db>) -> Vec<Type<'db>> {
    match ty.resolve_type_alias(db) {
        Type::Union(union) => union.elements(db).to_vec(),
        ty => vec![ty],
    }
}

/// The elements a list or a tuple is written with.
fn elements(expression: &ast::Expr) -> Option<&[ast::Expr]> {
    match expression {
        ast::Expr::List(list) => Some(&list.elts),
        ast::Expr::Tuple(tuple) => Some(&tuple.elts),
        _ => None,
    }
}

impl<'db> TypeInferenceBuilder<'db, '_> {
    /// basedpython: whether this is the scope of the body of a `type def`, and not of a function
    /// written in one
    pub(super) fn is_type_def_scope(&self) -> bool {
        self.scope()
            .node(self.db())
            .as_function()
            .is_some_and(|function| ast::helpers::is_type_def(function.node(self.module())))
    }

    /// basedpython: whether `parameter` is a type parameter of the `type def` whose body this is in
    pub(super) fn is_type_def_parameter(&self, parameter: BoundTypeVarInstance<'db>) -> bool {
        let db = self.db();
        self.context.is_in_type_def()
            && parameter
                .typevar(db)
                .definition(db)
                .is_some_and(|definition| {
                    definition.program_file(db) == self.program_file()
                        && matches!(
                            definition.scope(db).node(db),
                            NodeWithScopeKind::FunctionTypeParameters(function)
                                if ast::helpers::is_type_def(function.node(self.module()))
                        )
                })
    }

    /// basedpython: checks that what the body of `function` returns names a type, and one that its
    /// `->` allows. no argument is known in the body, so a type parameter may be any type
    pub(super) fn check_type_def_returns(&self, function: &ast::StmtFunctionDef) {
        let db = self.db();
        let env = self.program_environment();
        // a body that is missing is reported as that, and one of a stub declares nothing
        if function.body.is_empty() || self.in_stub() {
            return;
        }
        // calling the body only makes a generator, whatever its `return` statements say
        if self
            .scope()
            .file_scope_id(db)
            .is_generator_function(self.index)
        {
            report_type_def_returns_no_type(
                &self.context,
                &function.name,
                KnownClass::GeneratorType.to_instance_unknown(db, env),
            );
            return;
        }

        let declared = nearest_enclosing_function(db, self.index, self.scope())
            .and_then(|type_def| Some((type_def, declared_return_type(db, env, type_def)?)))
            .zip(function.returns.as_deref());
        let allows = |named: NamedType<'db>| {
            let Some(((type_def, declared), _)) = declared else {
                return true;
            };
            if let NamedType::Exactly(ty) | NamedType::Within(ty) = named
                && [ty, declared]
                    .into_iter()
                    .any(|ty| relation_applies(db, env, ty))
            {
                return true;
            }
            let declared = with_unknown_arguments(db, type_def, declared);
            match named {
                NamedType::Exactly(ty) => {
                    with_unknown_arguments(db, type_def, ty).is_assignable_to(db, env, declared)
                }
                NamedType::Within(ty) => {
                    !with_unknown_arguments(db, type_def, ty).is_disjoint_from(db, env, declared)
                }
                NamedType::Rejection | NamedType::Nothing | NamedType::Unknown => true,
            }
        };

        for returned in &self.return_types_and_ranges {
            let mut no_types = UnionBuilder::new(db, env);
            let mut not_allowed = UnionBuilder::new(db, env);
            for value in members(db, returned.ty) {
                match named_type(db, env, self.type_def_scope(), value) {
                    NamedType::Nothing => no_types = no_types.add(value),
                    named @ (NamedType::Exactly(ty) | NamedType::Within(ty)) if !allows(named) => {
                        not_allowed = not_allowed.add(ty);
                    }
                    _ => {}
                }
            }
            if let Some(value) = no_types.try_build() {
                report_type_def_returns_no_type(&self.context, returned.range, value);
            }
            if let Some(ty) = not_allowed.try_build()
                && let Some(((_, declared), returns)) = declared
            {
                report_invalid_explicit_return(
                    &self.context,
                    returned.range,
                    returns,
                    declared,
                    ty,
                );
            }
        }

        if let Some(((_, declared), returns)) = declared
            && is_end_of_scope_reachable(db, self.scope())
            && !allows(NamedType::Exactly(Type::none(db, env)))
        {
            report_implicit_return_type(
                &self.context,
                returns,
                declared,
                false,
                None,
                self.return_types_and_ranges.is_empty(),
            );
        }
    }

    /// basedpython: what the type parameter called `name` is where the body it belongs to assigns
    /// to it and has not done so yet, as in `X = X | None`. the assignment makes `X` a variable of
    /// the body, as it does a parameter of a function
    pub(super) fn reassigned_type_parameter(&self, name: &Name) -> Option<Type<'db>> {
        let db = self.db();
        if !self.is_type_def_scope() {
            return None;
        }
        let function = self.scope().node(db).as_function()?.node(self.module());
        let parameter = function
            .type_params
            .as_deref()?
            .iter()
            .find(|parameter| parameter.name().id == *name)?;
        let definition = match parameter {
            ast::TypeParam::TypeVar(parameter) => {
                self.index.expect_single_definition(db, parameter)
            }
            ast::TypeParam::ParamSpec(parameter) => {
                self.index.expect_single_definition(db, parameter)
            }
            ast::TypeParam::TypeVarTuple(parameter) => {
                self.index.expect_single_definition(db, parameter)
            }
        };
        self.reified_type_parameter_read(binding_type(db, definition))
    }

    /// basedpython: `ty`, the type of `name`, whose `definition` this is where there is one, as the
    /// body of a `type def` reads it.
    ///
    /// what a collection a body makes holds is inferred from the types that are put in first, and
    /// the ones that are put in later need not be of their classes: `found = [int]` takes a
    /// `TypeInfo` as well. an alias that stands for an application of a `type def` is not known,
    /// since asking what it stands for would run that one, and neither is anything that another
    /// file writes with one
    pub(super) fn name_in_type_def(
        &self,
        name: Option<&Name>,
        ty: Type<'db>,
        definition: Option<Definition<'db>>,
    ) -> Type<'db> {
        let db = self.db();
        if !self.context.is_in_type_def() {
            return ty;
        }
        if let Some(name) = name
            && applies_elsewhere(db, self.program_file(), name)
        {
            return Type::unknown();
        }
        if let Type::KnownInstance(KnownInstanceType::TypeAliasType(alias)) = ty {
            return if value_applies(db, alias) {
                Type::unknown()
            } else {
                ty
            };
        }
        let is_declared = definition.is_some_and(|definition| {
            definition.program_file(db) != self.program_file()
                || definition
                    .kind(db)
                    .category(self.in_stub(), self.module())
                    .is_declaration()
        });
        if is_declared {
            return ty;
        }
        with_open_elements(db, self.program_environment(), ty)
    }

    /// basedpython: whether `attribute` is a member that takes an application of a `type def` to
    /// know, of a module that the body of another one reads it from
    pub(super) fn is_module_member_applying(
        &self,
        receiver: Type<'db>,
        attribute: &ast::ExprAttribute,
    ) -> bool {
        let db = self.db();
        let Type::ModuleLiteral(module) = receiver else {
            return false;
        };
        self.context.is_in_type_def()
            && module.module(db).file(db).is_some_and(|file| {
                let file = ProgramFile::new(db, file, self.program_file().program(db));
                file != self.program_file() && member_applies(db, file, &attribute.attr.id)
            })
    }

    /// basedpython: `ty`, the type of the `receiver` that an attribute is read from, as
    /// [`Self::name_in_type_def`] reads a name: `[X].index(int)` looks for a class among
    /// `TypeInfo`s. a name has been read already, and it may be declared
    pub(super) fn receiver_in_type_def(&self, receiver: &ast::Expr, ty: Type<'db>) -> Type<'db> {
        if receiver.is_name_expr() || !self.context.is_in_type_def() {
            return ty;
        }
        with_open_elements(self.db(), self.program_environment(), ty)
    }

    /// basedpython: what `ty`, a `type def`, is in the body of one, where it can be applied as
    /// `[]` applies it in a type expression
    pub(super) fn type_function_in_body(&self, ty: Type<'db>) -> Option<Type<'db>> {
        let db = self.db();
        let Type::FunctionLiteral(function) = ty else {
            return None;
        };
        (ty.is_type_fn(db)
            && !self
                .inference_flags()
                .contains(InferenceFlags::IN_TYPE_EXPRESSION)
            && self.context.is_in_type_def())
        .then(|| type_function_in_body(db, self.program_environment(), function))
    }

    /// The module scope that the names of a body are looked up in.
    pub(super) fn type_def_scope(&self) -> ScopeId<'db> {
        global_scope(self.db(), self.program_file())
    }

    /// The type that `value`, a value of the body of a `type def`, names.
    fn type_named_in_body(&self, value: Type<'db>) -> Type<'db> {
        named_type(
            self.db(),
            self.program_environment(),
            self.type_def_scope(),
            value,
        )
        .exactly()
        .unwrap_or_else(Type::unknown)
    }

    /// What `~` gives for `operand` in the body of a `type def`, where it gives a type or python
    /// has no `~` for the operand.
    pub(super) fn type_def_complement(&self, operand: Type<'db>) -> Option<Type<'db>> {
        let db = self.db();
        let env = self.program_environment();
        if !self.context.is_in_type_def() {
            return None;
        }
        let mut gives_type = false;
        let results = members(db, operand)
            .into_iter()
            .map(|operand| {
                if type_of_type_info(db, env, operand).is_none()
                    && let Ok(outcome) = operand.try_call_unary_dunder(db, env, "__invert__", None)
                {
                    return Some(outcome.return_type);
                }
                gives_type = true;
                let named = named_type(db, env, self.type_def_scope(), operand);
                apply_type_operator(db, env, TypeOperator::Complement, &[named])
            })
            .collect::<Option<Vec<_>>>()?;
        gives_type.then(|| UnionType::from_elements(db, env, results))
    }

    /// What an ordering gives in the body of a `type def`, where python has none for the operands
    /// and they name types.
    pub(super) fn type_def_ordering(
        &self,
        left: Type<'db>,
        op: ast::CmpOp,
        right: Type<'db>,
        range: TextRange,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let env = self.program_environment();
        if !matches!(
            op,
            ast::CmpOp::Lt | ast::CmpOp::LtE | ast::CmpOp::Gt | ast::CmpOp::GtE
        ) || !self.context.is_in_type_def()
        {
            return None;
        }
        let scope = self.type_def_scope();
        let are_types = |left, right| {
            [left, right]
                .into_iter()
                .all(|operand| named_type(db, env, scope, operand).is_type())
                && !(is_plain_value(db, left) && is_plain_value(db, right))
        };
        let mut results = Vec::new();
        for left in members(db, left) {
            for right in members(db, right) {
                let result = comparisons::infer_binary_type_comparison(
                    &self.context,
                    left,
                    op,
                    right,
                    range,
                );
                results.push(match result {
                    Ok(result) => result,
                    Err(_) if are_types(left, right) => KnownClass::Bool.to_instance(db, env),
                    Err(_) => return None,
                });
            }
        }
        Some(UnionType::from_elements(db, env, results))
    }

    /// Whether `result` is what `|=` or `&=` gives a target of the body of a `type def` that holds
    /// a type. The target takes any type then, whichever one it was made with.
    pub(super) fn is_type_def_operator_result(&self, result: Type<'db>) -> bool {
        let db = self.db();
        let env = self.program_environment();
        self.context.is_in_type_def()
            && members(db, result).into_iter().all(|result| {
                matches!(result, Type::KnownInstance(KnownInstanceType::UnionType(_)))
                    || type_of_type_info(db, env, result).is_some()
            })
    }

    /// Infers a form of a body that is written as a type expression is, whose parts are values.
    pub(super) fn reading_values_as_types<R>(&mut self, infer: impl FnOnce(&mut Self) -> R) -> R {
        let reads_values = self.context.is_in_type_def()
            && !self
                .inference_flags()
                .contains(InferenceFlags::IN_TYPE_EXPRESSION);
        let previously = self
            .context
            .inference_flags
            .replace(InferenceFlags::READING_VALUES_AS_TYPES, reads_values);
        let result = infer(self);
        self.context
            .inference_flags
            .set(InferenceFlags::READING_VALUES_AS_TYPES, previously);
        result
    }

    /// The type that `expression` names, where it is a part of a form that
    /// [`Self::reading_values_as_types`] infers.
    pub(super) fn infer_value_read_as_type(&mut self, expression: &ast::Expr) -> Option<Type<'db>> {
        if !self
            .inference_flags()
            .contains(InferenceFlags::READING_VALUES_AS_TYPES)
        {
            return None;
        }
        let flags = self.context.inference_flags;
        self.context.inference_flags.remove(
            InferenceFlags::READING_VALUES_AS_TYPES
                | InferenceFlags::IN_TYPE_EXPRESSION
                | InferenceFlags::IN_NESTED_TYPE_EXPRESSION,
        );
        let value = self.infer_expression(expression, TypeContext::default());
        self.context.inference_flags = flags;
        Some(self.type_named_in_body(value))
    }

    /// Infers `(X) -> str` in the body of a `type def`, whose parameters and return type are
    /// values.
    pub(super) fn infer_callable_in_type_def(
        &mut self,
        callable: &ast::ExprCallableType,
    ) -> Type<'db> {
        match self.reading_values_as_types(|builder| builder.infer_callable_arrow(callable, None)) {
            Type::Callable(callable) => Type::KnownInstance(KnownInstanceType::Callable(callable)),
            other => other,
        }
    }

    /// Infers the `fields` of a `NamedTuple(...)` in the body of a `type def`, which may work them
    /// out, and which hold values.
    pub(super) fn infer_type_def_named_tuple_fields(
        &mut self,
        fields: &ast::Expr,
    ) -> NamedTupleSpec<'db> {
        let db = self.db();
        self.infer_expression(fields, TypeContext::default());
        let field = |field: &ast::Expr| {
            let [name, ty] = elements(field)? else {
                return None;
            };
            Some(NamedTupleField {
                name: Name::new(self.expression_type(name).as_string_literal()?.value(db)),
                ty: self.type_named_in_body(self.expression_type(ty)),
                default: None,
                definition: None,
            })
        };
        elements(fields)
            .and_then(|fields| fields.iter().map(field).collect::<Option<Box<[_]>>>())
            .map_or_else(
                || NamedTupleSpec::unknown(db),
                |fields| NamedTupleSpec::known(db, fields),
            )
    }

    /// Infers a subscript in the body of a `type def` that gives type arguments to `generic`.
    ///
    /// What is in the brackets is a value, as it is in the python the body runs as:
    /// `list[kinds[k]]` is a list of the type that is in `kinds`. How many arguments fit is only
    /// known of a type that the body returns, so nothing is reported here.
    ///
    /// `None` for a subscript that does something else.
    pub(super) fn infer_type_def_subscript(
        &mut self,
        generic: Type<'db>,
        slice: &ast::Expr,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let env = self.program_environment();
        if self
            .inference_flags()
            .contains(InferenceFlags::IN_TYPE_EXPRESSION)
            || !self.context.is_in_type_def()
        {
            return None;
        }
        let scope = self.type_def_scope();
        if let Type::Union(union) = generic {
            return self.infer_type_def_subscript_of_union(union, slice);
        }
        // asked before the arguments are inferred, which they are once
        subscripted_type(db, env, scope, generic, &Tuple::heterogeneous([]), None)?;
        let arguments = self.infer_expression(slice, TypeContext::default());
        let arguments = arguments
            .exact_tuple_instance_spec(db)
            .map_or_else(|| Tuple::heterogeneous([arguments]), Cow::into_owned);
        // the type of a list does not say what is in it
        let parameters = slice
            .as_tuple_expr()
            .and_then(|slice| slice.elts.first())
            .and_then(ast::Expr::as_list_expr)
            .filter(|parameters| !parameters.iter().any(ast::Expr::is_starred_expr))
            .map(|parameters| {
                parameters
                    .iter()
                    .map(|parameter| self.expression_type(parameter))
                    .collect()
            });
        subscripted_type(db, env, scope, generic, &arguments, parameters)
    }

    /// [`Self::infer_type_def_subscript`] of one of several values, as `kinds[k][int]` is of
    /// `kinds = {"int": int, "list": list}`. Which of them it is, and so whether it has a subscript,
    /// is known where the type function is applied.
    ///
    /// `None` where none of them has.
    fn infer_type_def_subscript_of_union(
        &mut self,
        union: UnionType<'db>,
        slice: &ast::Expr,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let env = self.program_environment();
        let scope = self.type_def_scope();
        let argument = self
            .speculate_without_diagnostics()
            .infer_expression(slice, TypeContext::default());
        let arguments = argument
            .exact_tuple_instance_spec(db)
            .map_or_else(|| Tuple::heterogeneous([argument]), Cow::into_owned);
        let subscripted: Vec<_> = union
            .elements(db)
            .iter()
            .filter_map(|element| {
                let subscripted = subscripted_type(db, env, scope, *element, &arguments, None)
                    .or_else(|| {
                        element
                            .subscript(
                                db,
                                env,
                                argument,
                                ast::ExprContext::Load,
                                TypeContext::default(),
                            )
                            .ok()
                    })?;
                Some((*element, subscripted))
            })
            .collect();
        if subscripted.iter().all(|(element, _)| element.is_dynamic()) {
            return None;
        }
        self.infer_expression(slice, TypeContext::default());
        Some(UnionType::from_elements(
            db,
            env,
            subscripted.into_iter().map(|(_, subscripted)| subscripted),
        ))
    }
}
