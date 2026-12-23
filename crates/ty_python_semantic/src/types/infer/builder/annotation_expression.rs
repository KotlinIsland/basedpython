use ruff_python_ast as ast;
use ruff_python_ast::helpers::{
    DeclarationMarker, DeclarationMarkerKind, MemberVisibility, is_dotted_name,
    type_modifier_marker,
};
use ty_python_core::definition::Definition;
use ty_python_core::scope::ScopeKind;

use super::{DeferredExpressionState, TypeHoles, TypeInferenceBuilder};
use crate::place::TypeOrigin;
use crate::types::diagnostic::{INVALID_TYPE_FORM, REDUNDANT_FINAL_CLASSVAR};
use crate::types::infer::builder::InferenceFlags;
use crate::types::infer::nearest_enclosing_class;
use crate::types::string_annotation::parse_string_annotation;
use crate::types::{
    DeclaredType, SpecialFormType, Type, TypeContext, TypeQualifier, TypeQualifiers, todo_type,
};

/// basedpython: the qualifier a declaration marker's visibility contributes,
/// empty for a marker that records none
fn visibility_qualifiers(visibility: MemberVisibility) -> TypeQualifiers {
    match visibility {
        MemberVisibility::Public => TypeQualifiers::empty(),
        MemberVisibility::Protected => TypeQualifiers::PROTECTED,
        MemberVisibility::Private => TypeQualifiers::PRIVATE,
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum PEP613Policy {
    Allowed,
    Disallowed,
}

/// The semantic result of inferring an annotation and the type stored for its expression node.
struct AnnotationExpressionInference<'db> {
    /// The type and qualifiers that the annotation contributes to the declaration.
    annotation_ty: DeclaredType<'db>,
    /// The type exposed for the annotation expression itself, including to IDE features.
    expression_ty: Type<'db>,
}

impl<'db> AnnotationExpressionInference<'db> {
    fn new(annotation_ty: DeclaredType<'db>) -> Self {
        Self {
            expression_ty: annotation_ty.inner_type_or_unknown(),
            annotation_ty,
        }
    }

    fn with_expression_type(annotation_ty: DeclaredType<'db>, expression_ty: Type<'db>) -> Self {
        Self {
            annotation_ty,
            expression_ty,
        }
    }
}

/// Annotation expressions.
impl<'db> TypeInferenceBuilder<'db, '_> {
    /// Infer the type of an annotation expression with the given [`DeferredExpressionState`].
    pub(super) fn infer_annotation_expression(
        &mut self,
        annotation: &ast::Expr,
        deferred_state: DeferredExpressionState,
    ) -> DeclaredType<'db> {
        self.infer_annotation_expression_inner(annotation, deferred_state, PEP613Policy::Disallowed)
    }

    /// Infer the type of an annotation expression with the given [`DeferredExpressionState`],
    /// allowing a PEP 613 `typing.TypeAlias` annotation.
    pub(super) fn infer_annotation_expression_allow_pep_613(
        &mut self,
        annotation: &ast::Expr,
        deferred_state: DeferredExpressionState,
    ) -> DeclaredType<'db> {
        self.infer_annotation_expression_inner(annotation, deferred_state, PEP613Policy::Allowed)
    }

    fn infer_annotation_expression_inner(
        &mut self,
        annotation: &ast::Expr,
        deferred_state: DeferredExpressionState,
        pep_613_policy: PEP613Policy,
    ) -> DeclaredType<'db> {
        // `DeferredExpressionState::InStringAnnotation` takes precedence over other deferred states.
        // However, if it's not a stringified annotation, we must still ensure that annotation expressions
        // are always deferred in stub files.
        let state = if deferred_state.in_string_annotation() {
            deferred_state
        } else if self.in_stub() {
            DeferredExpressionState::Deferred
        } else {
            deferred_state
        };

        let previous_deferred_state = self.replace_deferred_state(state);
        let previous_check_unbound_typevars = self
            .context
            .inference_flags
            .replace(InferenceFlags::CHECK_UNBOUND_TYPEVARS, true);
        let annotation_ty = self.infer_annotation_expression_impl(annotation, pep_613_policy);
        self.context.inference_flags.set(
            InferenceFlags::CHECK_UNBOUND_TYPEVARS,
            previous_check_unbound_typevars,
        );
        self.deferred_state = previous_deferred_state;
        annotation_ty
    }

    /// Implementation of [`infer_annotation_expression`].
    ///
    /// [`infer_annotation_expression`]: TypeInferenceBuilder::infer_annotation_expression
    fn infer_annotation_expression_impl(
        &mut self,
        annotation: &ast::Expr,
        pep_613_policy: PEP613Policy,
    ) -> DeclaredType<'db> {
        fn infer_name_or_attribute<'db>(
            reference: (Type<'db>, Option<Definition<'db>>),
            annotation: &ast::Expr,
            builder: &mut TypeInferenceBuilder<'db, '_>,
            pep_613_policy: PEP613Policy,
        ) -> AnnotationExpressionInference<'db> {
            let (ty, definition) = reference;
            let special_case = match ty {
                Type::SpecialForm(special_form) => match special_form {
                    SpecialFormType::TypeQualifier(qualifier) => {
                        let inner = match qualifier {
                            TypeQualifier::InitVar
                            | TypeQualifier::ReadOnly
                            | TypeQualifier::NotRequired
                            | TypeQualifier::Required => {
                                if let Some(builder) =
                                    builder.context.report_lint(&INVALID_TYPE_FORM, annotation)
                                {
                                    builder.into_diagnostic(format_args!(
                                        "`{}` may not be used without a type argument",
                                        qualifier.name(),
                                    ));
                                }
                                Some(Type::unknown())
                            }
                            TypeQualifier::ClassVar | TypeQualifier::Final => None,
                        };

                        Some(DeclaredType::new(
                            inner,
                            TypeOrigin::Declared,
                            TypeQualifiers::from(qualifier),
                        ))
                    }
                    SpecialFormType::TypeAlias if pep_613_policy == PEP613Policy::Allowed => {
                        Some(DeclaredType::from_type(ty))
                    }
                    _ => None,
                },
                // Conditional import of `typing.TypeAlias` or `typing_extensions.TypeAlias` on a
                // Python version where the former doesn't exist.
                Type::Union(union)
                    if pep_613_policy == PEP613Policy::Allowed
                        && union.elements(builder.db()).iter().all(|ty| {
                            matches!(
                                ty,
                                Type::SpecialForm(SpecialFormType::TypeAlias) | Type::Dynamic(_)
                            )
                        }) =>
                {
                    Some(DeclaredType::from_type(Type::SpecialForm(
                        SpecialFormType::TypeAlias,
                    )))
                }
                _ => None,
            };

            let annotation_ty = special_case.unwrap_or_else(|| {
                DeclaredType::from_type(
                    builder.infer_name_or_attribute_type_expression(ty, definition, annotation),
                )
            });

            if matches!(
                ty,
                Type::SpecialForm(SpecialFormType::TypeQualifier(TypeQualifier::Final))
            ) {
                AnnotationExpressionInference::with_expression_type(annotation_ty, ty)
            } else {
                AnnotationExpressionInference::new(annotation_ty)
            }
        }
        let db = self.db();

        // basedpython annotation markers — `let x = v`, `final x: T`, `class a = v`,
        // `[modifiers] a = v`, `newtype X = T`, `abstract a: T`, `private a: T`,
        // `sentinel A` parse to AnnAssign with a synthetic Name/Subscript annotation
        // whose id is one of `__let__`, `__final__`, `__classvar__`,
        // `__modifier_assign__`, `__modifier_annot__`, `__classvar_annot__`, `__newtype__`,
        // `__abstract_annot__`, `__private_annot__`, `__sentinel__`.
        // resolve them so ty applies the right qualifier without a transpile step
        // basedpython use-site type modifiers (`literal T`, `final T`) are type
        // expressions, not qualifiers: they restrict the declared type rather
        // than annotating it, so they resolve on the type-expression path
        if type_modifier_marker(annotation).is_some() {
            return DeclaredType::from_type(self.infer_type_expression(annotation));
        }

        // basedpython: a decorated type `@meta T` is what `Annotated[T, meta]`
        // spells, so it reads the same way — the annotation is the type it
        // decorates, qualifiers and all, and the decorator is metadata inferred as
        // the ordinary value expression it is. The type-expression path handles a
        // decoration written in a nested position; this is the annotation itself,
        // which never reaches that path when the decorator is a plain name
        if let ast::Expr::Subscript(subscript) = annotation
            && subscript.is_type_decoration
        {
            self.infer_type_decoration_metadata(&subscript.value);
            let inner = self.infer_annotation_expression_impl(&subscript.slice, pep_613_policy);
            self.store_expression_type(annotation, inner.inner_type_or_unknown());
            self.store_qualifiers(annotation, inner.qualifiers());
            return inner;
        }

        if let Some(result) = self.synthetic_annotation_marker(annotation) {
            self.store_expression_type(annotation, result.inner_type_or_unknown());
            self.store_qualifiers(annotation, result.qualifiers());
            return result;
        }

        let env = self.program_environment();
        // https://typing.python.org/en/latest/spec/annotations.html#grammar-token-expression-grammar-annotation_expression
        let inferred = match annotation {
            // String annotations: https://typing.python.org/en/latest/spec/annotations.html#string-annotations
            ast::Expr::StringLiteral(string) => {
                AnnotationExpressionInference::new(self.infer_string_annotation_expression(string))
            }

            ast::Expr::Attribute(attribute) => {
                if !is_dotted_name(annotation) {
                    return DeclaredType::from_type(self.infer_type_expression(annotation));
                }
                // basedpython: `float.inf` / `float.nan` are float-literal
                // types — defer to the type-expression path, which resolves
                // them (and the shadowed-`float` fallback) correctly
                if self.is_basedpython_file() && matches!(attribute.attr.as_str(), "inf" | "nan") {
                    return DeclaredType::from_type(self.infer_type_expression(annotation));
                }
                match attribute.ctx {
                    ast::ExprContext::Load => {
                        // resolve the dotted name as the type expression it is, as the
                        // bare-name arm below does, so the basedpython forms that only
                        // exist in a type position — `T.a` attribute types — read the
                        // same here as they do in a nested type expression
                        let reference = self.infer_dotted_type_expression_reference(annotation);
                        infer_name_or_attribute(reference, annotation, self, pep_613_policy)
                    }
                    ast::ExprContext::Invalid => {
                        AnnotationExpressionInference::new(DeclaredType::from_type(Type::unknown()))
                    }
                    ast::ExprContext::Store | ast::ExprContext::Del => {
                        AnnotationExpressionInference::new(DeclaredType::from_type(todo_type!(
                            "Attribute expression annotation in Store/Del context"
                        )))
                    }
                }
            }

            ast::Expr::Name(name) => match name.ctx {
                // a `_` that is the whole annotation leaves out no type argument
                ast::ExprContext::Load if self.is_type_hole(name) => {
                    return DeclaredType::from_type(self.infer_type_expression(annotation));
                }
                ast::ExprContext::Load => {
                    // resolve the bare name with `IN_TYPE_EXPRESSION` set so the
                    // basedpython `dynamic` keyword resolves to `Any` here, just
                    // as it does in a nested type expression. only the name
                    // lookup is wrapped — no recursion happens, so the
                    // nested-type-expression tracking is unaffected
                    let previously_in_type_expression = self
                        .context
                        .inference_flags
                        .replace(InferenceFlags::IN_TYPE_EXPRESSION, true);
                    let reference = self.infer_type_expression_reference(annotation);
                    self.context.inference_flags.set(
                        InferenceFlags::IN_TYPE_EXPRESSION,
                        previously_in_type_expression,
                    );
                    infer_name_or_attribute(reference, annotation, self, pep_613_policy)
                }
                ast::ExprContext::Invalid => {
                    AnnotationExpressionInference::new(DeclaredType::from_type(Type::unknown()))
                }
                ast::ExprContext::Store | ast::ExprContext::Del => {
                    AnnotationExpressionInference::new(DeclaredType::from_type(todo_type!(
                        "Name expression annotation in Store/Del context"
                    )))
                }
            },

            ast::Expr::Subscript(subscript @ ast::ExprSubscript { value, slice, .. }) => {
                if !is_dotted_name(value) {
                    return DeclaredType::from_type(self.infer_type_expression(annotation));
                }

                let slice = &**slice;
                // resolve the subscripted name with `IN_TYPE_EXPRESSION` set,
                // exactly as the bare-name arm above does: this *is* a type
                // position, and the basedpython names that only exist in one —
                // `dynamic`, a `type def` — must not be reported here as though
                // they had been used as a value. only the lookup is wrapped, so
                // the nested-type-expression tracking is unaffected
                let previously_in_type_expression = self
                    .context
                    .inference_flags
                    .replace(InferenceFlags::IN_TYPE_EXPRESSION, true);
                let (value_ty, definition) = self.infer_type_expression_reference(value);
                self.context.inference_flags.set(
                    InferenceFlags::IN_TYPE_EXPRESSION,
                    previously_in_type_expression,
                );
                let value_ty = self.finish_expression_type(value, value_ty, TypeContext::default());

                let annotation_ty = match value_ty {
                    Type::SpecialForm(special_form) => match special_form {
                        SpecialFormType::Annotated => self
                            .parse_subscription_of_annotated_special_form(
                                subscript,
                                |builder, argument| {
                                    builder.infer_annotation_expression_impl(
                                        argument,
                                        PEP613Policy::Disallowed,
                                    )
                                },
                            )
                            .unwrap_or_else(|| DeclaredType::from_type(Type::unknown())),
                        SpecialFormType::TypeQualifier(qualifier) => {
                            // basedpython: a parenthesized tuple in the slice
                            // is the `tuple[...]` type-expression form
                            // (`ClassVar[(int, str)]` ≡ `ClassVar[tuple[int, str]]`,
                            // `ClassVar[(*: T)]` ≡ `ClassVar[tuple[T, ...]]`),
                            // so treat it as a single argument rather than
                            // unwrapping its elements
                            let basedpython_tuple_type = matches!(slice, ast::Expr::Tuple(t)
                                if self.is_basedpython_file() && t.parenthesized);
                            let arguments = if let ast::Expr::Tuple(tuple) = slice
                                && !basedpython_tuple_type
                            {
                                &*tuple.elts
                            } else {
                                std::slice::from_ref(slice)
                            };
                            let type_and_qualifiers = if let [argument] = arguments {
                                let type_and_qualifiers = self.infer_annotation_expression_impl(
                                    argument,
                                    PEP613Policy::Disallowed,
                                );

                                // Emit a diagnostic if ClassVar and Final are combined in a class where
                                // Final already implies the semantics of ClassVar. Dataclasses and
                                // protocols treat an unqualified Final declaration as an instance
                                // attribute, so the combination is meaningful in those classes.
                                let classvar_and_final = match qualifier {
                                    TypeQualifier::Final => type_and_qualifiers
                                        .qualifiers
                                        .contains(TypeQualifiers::CLASS_VAR),
                                    TypeQualifier::ClassVar => type_and_qualifiers
                                        .qualifiers
                                        .contains(TypeQualifiers::FINAL),
                                    _ => false,
                                };
                                if classvar_and_final
                                    && nearest_enclosing_class(self.db(), self.index, self.scope())
                                        .is_none_or(|class| {
                                            !class.is_dataclass_like(self.db())
                                                && !class.is_protocol(self.db())
                                        })
                                    && let Some(builder) = self
                                        .context
                                        .report_lint(&REDUNDANT_FINAL_CLASSVAR, subscript)
                                {
                                    builder.into_diagnostic(format_args!(
                                        "`Combining `ClassVar` and `Final` is redundant"
                                    ));
                                }

                                if qualifier == TypeQualifier::ClassVar
                                    && type_and_qualifiers.inner_type().is_some_and(|ty| {
                                        // basedpython: the value gives a `_`, which leaves no
                                        // type variable in the type
                                        let ty = self
                                            .expected_type_of_declaration(Some(ty))
                                            .unwrap_or(ty);
                                        ty.has_non_self_typevar(db, env)
                                    })
                                    && let Some(builder) =
                                        self.context.report_lint(&INVALID_TYPE_FORM, subscript)
                                {
                                    builder.into_diagnostic(
                                        "`ClassVar` cannot contain type variables",
                                    );
                                }

                                // Reject nested `Required`/`NotRequired`, e.g.
                                // `Required[Required[int]]` or `Required[NotRequired[int]]`.
                                if matches!(
                                    qualifier,
                                    TypeQualifier::Required | TypeQualifier::NotRequired
                                ) && type_and_qualifiers.qualifiers.intersects(
                                    TypeQualifiers::REQUIRED | TypeQualifiers::NOT_REQUIRED,
                                ) && let Some(builder) =
                                    self.context.report_lint(&INVALID_TYPE_FORM, subscript)
                                {
                                    builder.into_diagnostic(format_args!(
                                        "`{qualifier}` cannot be nested inside \
                                        `Required` or `NotRequired`",
                                    ));
                                }

                                type_and_qualifiers.with_qualifier(TypeQualifiers::from(qualifier))
                            } else {
                                for element in arguments {
                                    self.infer_annotation_expression_impl(
                                        element,
                                        PEP613Policy::Disallowed,
                                    );
                                }
                                if let Some(builder) =
                                    self.context.report_lint(&INVALID_TYPE_FORM, subscript)
                                {
                                    let num_arguments = arguments.len();
                                    builder.into_diagnostic(format_args!(
                                        "Type qualifier `{qualifier}` expected exactly 1 \
                                        argument, got {num_arguments}",
                                    ));
                                }
                                DeclaredType::from_type(Type::unknown())
                            };
                            // when the slice is a basedpython tuple-type
                            // expression, the recursive
                            // `infer_annotation_expression_impl` call already
                            // stored the type for the tuple slice — don't
                            // double-store
                            if slice.is_tuple_expr() && !basedpython_tuple_type {
                                self.store_expression_type(
                                    slice,
                                    type_and_qualifiers.inner_type_or_unknown(),
                                );
                            }
                            type_and_qualifiers
                        }
                        _ => {
                            DeclaredType::from_type(self.infer_subscript_type_expression_no_store(
                                subscript, slice, value_ty, definition,
                            ))
                        }
                    },
                    _ => DeclaredType::from_type(self.infer_subscript_type_expression_no_store(
                        subscript, slice, value_ty, definition,
                    )),
                };

                AnnotationExpressionInference::new(annotation_ty)
            }

            // Fallback to `infer_type_expression_no_store` for everything else
            type_expr => {
                // basedpython: a `_` anywhere in here is a part of the annotation, as in
                // `x: (_, str) = (1, "a")`, rather than all of it
                let outer_holes = self.type_holes;
                if outer_holes == TypeHoles::Binding {
                    self.type_holes = TypeHoles::Given;
                }
                let ty = self.infer_type_expression_no_store(type_expr);
                self.type_holes = outer_holes;
                AnnotationExpressionInference::new(DeclaredType::from_type(ty))
            }
        };

        let AnnotationExpressionInference {
            annotation_ty,
            expression_ty,
        } = inferred;
        self.store_expression_type(annotation, expression_ty);
        self.store_qualifiers(annotation, annotation_ty.qualifiers());

        annotation_ty
    }

    /// detect basedpython synthetic annotation markers and return the equivalent
    /// declared type. returns `None` for ordinary annotations
    ///
    /// a marker that writes no type declares none, as a bare `Final` or `ClassVar` does: the
    /// declaration carries only its qualifiers, and the assigned value supplies the type
    fn synthetic_annotation_marker(&mut self, annotation: &ast::Expr) -> Option<DeclaredType<'db>> {
        let in_class_scope = self
            .index
            .scope(self.scope().file_scope_id(self.db()))
            .kind()
            == ScopeKind::Class;

        match annotation {
            ast::Expr::Name(name) => {
                // `sentinel A` binds the sentinel it names, and declares no type
                if name.ctx == ast::ExprContext::Invalid && name.id.as_str() == "__sentinel__" {
                    return Some(DeclaredType::new(
                        None,
                        TypeOrigin::Declared,
                        TypeQualifiers::empty(),
                    ));
                }
                let marker = DeclarationMarker::from_id(name.id.as_str())?;
                let visibility = visibility_qualifiers(marker.visibility);
                let qualifiers = match marker.kind {
                    // `let x = v` — read-only, which python spells `Final` outside a
                    // class body
                    DeclarationMarkerKind::Let if in_class_scope => TypeQualifiers::empty(),
                    // `class let x = v` is read-only in one
                    DeclarationMarkerKind::Let | DeclarationMarkerKind::Final => {
                        TypeQualifiers::FINAL
                    }
                    // `class x = v`
                    DeclarationMarkerKind::ClassVar => TypeQualifiers::CLASS_VAR,
                    // `[modifiers] x = v`, and the `init(private var a)` parameter
                    // that declares nothing but the attribute's visibility: the type
                    // is left where a bare `let a` leaves it
                    DeclarationMarkerKind::Annot | DeclarationMarkerKind::Assign => {
                        TypeQualifiers::empty()
                    }
                    // this always wraps a declared type
                    DeclarationMarkerKind::ClassVarAnnot => return None,
                };
                Some(DeclaredType::new(
                    None,
                    TypeOrigin::Declared,
                    qualifiers | visibility,
                ))
            }
            ast::Expr::Subscript(ast::ExprSubscript { value, slice, .. }) => {
                let ast::Expr::Name(value_name) = value.as_ref() else {
                    return None;
                };
                // every modifier declaration keeps the declared type as the slice
                let marker = DeclarationMarker::from_id(value_name.id.as_str())?;
                let visibility = visibility_qualifiers(marker.visibility);
                let always_final = match marker.kind {
                    // typed `let x: T = v` / `final x: T = v`. `final` is `Final`
                    // everywhere; `let` only outside a class body
                    DeclarationMarkerKind::Let => false,
                    DeclarationMarkerKind::Final => true,
                    // `class var x: T` — a class variable whose type is declared
                    // rather than read off a value
                    DeclarationMarkerKind::ClassVarAnnot => {
                        return Some(DeclaredType::new(
                            Some(self.infer_type_expression(slice)),
                            TypeOrigin::Declared,
                            TypeQualifiers::CLASS_VAR | visibility,
                        ));
                    }
                    // modifiers ty places no meaning on (`override x: T`, `abstract
                    // x: T`): the declaration is just `x: T`. a visibility keyword
                    // rides along as a qualifier — it decides who may reach the
                    // member
                    DeclarationMarkerKind::Annot => {
                        return Some(DeclaredType::new(
                            Some(self.infer_type_expression(slice)),
                            TypeOrigin::Declared,
                            visibility,
                        ));
                    }
                    DeclarationMarkerKind::ClassVar | DeclarationMarkerKind::Assign => return None,
                };
                let inner = self.infer_type_expression(slice);
                let mut qualifiers = if always_final || !in_class_scope {
                    TypeQualifiers::FINAL
                } else {
                    TypeQualifiers::empty()
                };
                qualifiers |= visibility;
                Some(DeclaredType::new(
                    Some(inner),
                    TypeOrigin::Declared,
                    qualifiers,
                ))
            }
            _ => None,
        }
    }

    /// Infer the type of a string annotation expression.
    fn infer_string_annotation_expression(
        &mut self,
        string: &ast::ExprStringLiteral,
    ) -> DeclaredType<'db> {
        // basedpython: string in annotation is `Literal[<str>]`, not a forward ref
        if self.is_basedpython_file() {
            let value = string.value.to_str();
            return DeclaredType::from_type(Type::string_literal(self.db(), value));
        }
        match parse_string_annotation(&self.context, self.inference_flags(), string) {
            Some(parsed) => {
                self.string_annotations
                    .insert(ruff_python_ast::ExprRef::StringLiteral(string).into());
                // String annotations are always evaluated in the deferred context.
                self.infer_annotation_expression(
                    parsed.expr(),
                    DeferredExpressionState::InStringAnnotation(
                        self.enclosing_node_key(string.into()),
                    ),
                )
            }
            None => DeclaredType::from_type(Type::unknown()),
        }
    }
}
