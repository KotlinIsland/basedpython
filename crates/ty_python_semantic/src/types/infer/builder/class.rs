use crate::Db;
use crate::ProgramEnvironment;
use crate::place::TypeOrigin;
use crate::reified::{UnansweredReason, reified_class_reads};
use crate::types::dedicated::django;
use crate::types::diagnostic::{
    INVALID_MODEL_DEFINITION, INVALID_VARIANCE_DECLARATION, REIFIED_WITHOUT_RECEIVER,
};
use crate::types::infer::TypeExpressionFlags;
use crate::types::{
    CallArguments, ClassLiteral, ClassLiteralFlags, DataclassFlags, DataclassParams, DeclaredType,
    KnownClass, KnownInstanceType, SpecialFormType, StaticClassLiteral, SubclassOfType, Type,
    TypeContext, TypeQualifiers, TypingModule, UnionType,
    class::StaticClassHeader,
    function::{KnownFunction, OverloadLiteral},
    infer::{
        InferenceFlags, TypeInferenceBuilder,
        builder::{DeclaredAndInferredType, DeferredExpressionState, TypeParamReification},
        original_class_type,
    },
    special_form::TypeQualifier,
    typed_dict::typed_dict_params_from_class_def,
};
use ruff_python_ast as ast;
use ruff_python_ast::helpers::{
    VARIANT_TUPLE_MARKER, any_over_expr, synthetic_class_marker_keyword,
};
use ruff_text_size::Ranged;
use ty_module_resolver::{KnownModule, file_to_module};
use ty_python_core::{definition::Definition, scope::NodeWithScopeRef};

enum ClassDecoratorApplication<'db> {
    Ordinary(Option<(Type<'db>, ClassDecoratorResult<'db>)>),
    DataclassTransform,
    RuntimeCheckable,
}

enum ClassDecoratorResult<'db> {
    Success {
        return_type: Type<'db>,
        deprecated_functions: Box<[OverloadLiteral<'db>]>,
    },
    Failure {
        return_type: Type<'db>,
    },
}

impl<'db> ClassDecoratorResult<'db> {
    fn return_type(&self) -> Type<'db> {
        match self {
            Self::Success { return_type, .. } | Self::Failure { return_type } => *return_type,
        }
    }
}

impl<'db> TypeInferenceBuilder<'db, '_> {
    /// basedpython: report what `class`'s reified type parameters cannot do.
    ///
    /// A read no receiver can answer: a class's type argument belongs to the
    /// instance that carries it, so the class body — and a static method, which
    /// is handed no receiver — has nothing to read one from. The transpiler
    /// refuses the same reads from the same syntactic answer, so a program that
    /// checks clean is one it can lower.
    ///
    /// And a declared variance, which reification has already decided.
    fn report_reified_class_errors(&mut self, class: &ast::StmtClassDef) {
        let source_type = self.file().source_type(self.db());
        if !source_type.is_basedpython() {
            return;
        }
        let reads = reified_class_reads(source_type, class);

        // reification fixes the variance, so a declaration saying anything else
        // is a contradiction rather than a refinement — and the variance it
        // would override is what makes a bare construction solvable
        for type_param in class.type_params.iter().flat_map(|params| params.iter()) {
            if let ast::TypeParam::TypeVar(type_var) = type_param
                && type_var.variance.is_some()
                && reads.names.contains(&type_var.name.id)
                && let Some(builder) = self
                    .context
                    .report_lint(&INVALID_VARIANCE_DECLARATION, type_param)
            {
                let name = type_param.name();
                let mut diagnostic = builder.into_diagnostic(format_args!(
                    "Type parameter `{name}` cannot declare a variance"
                ));
                diagnostic.info(
                    "a reified type parameter is invariant: the program can read its type \
                     argument back, so two specializations match only when they were given \
                     the same one",
                );
            }
        }

        // `A[int]` is what records a class's type arguments, so a class that
        // answers that subscript itself leaves them nowhere to go
        if let Some(range) = reads.own_class_getitem
            && !reads.names.is_empty()
            && let Some(builder) = self.context.report_lint(&REIFIED_WITHOUT_RECEIVER, range)
        {
            let mut diagnostic = builder
                .into_diagnostic("A reified class cannot define `__class_getitem__`".to_string());
            diagnostic.info(
                "`A[int]` is what records the type arguments an instance carries, so the \
                 class cannot answer that subscript itself",
            );
        }

        for read in reads.unanswerable {
            let Some(builder) = self
                .context
                .report_lint(&REIFIED_WITHOUT_RECEIVER, read.range)
            else {
                continue;
            };
            let name = &read.name;
            let mut diagnostic = builder.into_diagnostic(format_args!(
                "Type parameter `{name}` has no receiver to be read from"
            ));
            diagnostic.info(match read.reason {
                UnansweredReason::OutsideMethod => {
                    "a class's type argument belongs to the instance that carries it, and this \
                     runs while the class is still being built"
                }
                UnansweredReason::WithoutReceiver => {
                    "a class's type argument belongs to the instance that carries it, and a \
                     static method is handed none"
                }
            });
        }
    }

    pub(super) fn infer_class_body(&mut self, class: &ast::StmtClassDef) {
        self.infer_scope_body(&class.body);
    }

    pub(super) fn infer_class_type_params(&mut self, class: &ast::StmtClassDef) {
        let type_params = class
            .type_params
            .as_deref()
            .expect("class type params scope without type params");

        let binding_context = self.index.expect_single_definition(self.db(), class);
        let previous_typevar_binding_context =
            self.typevar_binding_context.replace(binding_context);

        self.infer_type_parameters(type_params, TypeParamReification::Class);
        self.report_reified_class_errors(class);

        if class.arguments.is_some() {
            let defer_bases = self.reads_bases_deferred(class);
            let previous_deferred_state = self.replace_deferred_state(defer_bases.into());

            // PEP 695 class headers are inferred in the type-parameter scope, before the completed
            // class type is available. Infer the bases first because `extra_items=T` is an
            // annotation in `class C[T](TypedDict, extra_items=T)`, but an ordinary value argument
            // in `class C[T](Base, extra_items=T)`.
            let mut is_typed_dict = false;

            for base in class.bases() {
                let ty = if let Some(ty) = self.infer_parameter_shape_class_base(base, defer_bases)
                {
                    ty
                } else if let ast::Expr::Starred(starred) = base {
                    let ty = self.infer_expression(&starred.value, TypeContext::default());
                    self.store_expression_type(base, ty);
                    ty
                } else {
                    self.infer_expression(base, TypeContext::default())
                };
                is_typed_dict |= match ty {
                    ty if TypingModule::from_typed_dict_type(self.db(), ty).is_some() => true,
                    Type::ClassLiteral(class) => class.is_typed_dict(self.db()),
                    Type::GenericAlias(alias) => alias.is_typed_dict(self.db()),
                    _ => false,
                };
            }

            self.replace_deferred_state(self.in_stub().into());
            for keyword in class.keywords() {
                if is_typed_dict && keyword.arg.as_deref() == Some("extra_items") {
                    self.infer_typed_dict_extra_items(&keyword.value);
                } else {
                    self.infer_expression(&keyword.value, TypeContext::default());
                }
            }

            self.deferred_state = previous_deferred_state;
        }

        self.typevar_binding_context = previous_typevar_binding_context;
    }

    pub(super) fn infer_class_definition_statement(&mut self, class: &ast::StmtClassDef) {
        self.infer_definition(class);
        self.check_django_meta_options(class);
    }

    /// Report each name a model's `Meta` binds that django refuses as an option (see
    /// [`django::refused_meta_options`]).
    fn check_django_meta_options(&self, class: &ast::StmtClassDef) {
        if class.name.id != "Meta" {
            return;
        }
        let db = self.db();
        let Some(model) = self.class_of_body_scope(self.scope().file_scope_id(db)) else {
            return;
        };
        let definition = self.index.expect_single_definition(db, class);
        let Some(meta) = original_class_type(db, definition).and_then(ClassLiteral::as_static)
        else {
            return;
        };
        for (name, binding) in
            django::refused_meta_options(db, self.program_environment(), model, meta)
        {
            let range = binding.focus_range(db, self.module()).range();
            let Some(builder) = self.context.report_lint(&INVALID_MODEL_DEFINITION, range) else {
                continue;
            };
            let mut diagnostic = builder
                .into_diagnostic(format_args!("`class Meta` got invalid attribute `{name}`"));
            diagnostic.info(format_args!(
                "django raises `TypeError` for it as it creates the model `{}`",
                model.name(db)
            ));
        }
    }

    pub(super) fn infer_class_definition(
        &mut self,
        class_node: &ast::StmtClassDef,
        definition: Definition<'db>,
    ) {
        let env = self.program_environment();
        let ast::StmtClassDef {
            range: _,
            node_index: _,
            name,
            type_params,
            decorator_list,
            arguments: _,
            body: _,
        } = class_node;
        let db = self.db();

        let mut decorator_types_and_nodes: Vec<(Type<'db>, &ast::Decorator)> =
            Vec::with_capacity(decorator_list.len());
        let mut is_sealed = false;
        let mut is_abstract = false;
        let source = ruff_db::source::source_text(db, self.file());
        for decorator in decorator_list {
            let decorator_ty = self.infer_decorator(decorator);
            // basedpython constructs written as a keyword (`enum class Foo`,
            // `protocol Foo`, `sealed class Foo`, ...) parse to synthetic marker
            // decorators (no `@` in the source). their effect is applied here (the
            // `sealed` flag) or in `explicit_bases` (the injected `Enum` /
            // `Protocol` base); the marker itself is not a runtime decorator, so
            // applying it would resolve to `Unknown` and poison the whole class type.
            // the visibility markers (`private`/`public`/`open`) are transpile-time
            // only — a rename, or nothing at all, with no type-level effect — so they
            // are skipped here for the same reason. (`final`/`abstract`/`data` carry
            // real type semantics and are recognized further down instead.)
            if let ast::Expr::Name(name) = &decorator.expression
                && (synthetic_class_marker_keyword(name.id.as_str()).is_some()
                    || matches!(name.id.as_str(), "sealed" | "private" | "public" | "open"))
                && source
                    .as_bytes()
                    .get(usize::from(decorator.range.start()))
                    .copied()
                    != Some(b'@')
            {
                if name.id.as_str() == "sealed" {
                    is_sealed = true;
                }
                continue;
            }
            is_abstract |= matches!(
                &decorator.expression,
                ast::Expr::Name(name) if name.is_invalid() && name.id == "abstract"
            );
            decorator_types_and_nodes.push((decorator_ty, decorator));
        }

        let body_scope = self
            .index
            .node_scope(NodeWithScopeRef::Class(class_node))
            .to_scope_id(db, self.program_file());

        let importing_file = self.context.importing_file();
        let maybe_known_class = KnownClass::try_from_file_and_name(db, importing_file, name);

        let known_module = || {
            file_to_module(db, importing_file.resolver_file(db)).and_then(|module| module.known(db))
        };
        let in_typing_module = || {
            matches!(
                known_module(),
                Some(KnownModule::Typing | KnownModule::TypingExtensions)
            )
        };

        let mut decorators_to_apply = Vec::with_capacity(decorator_types_and_nodes.len());
        let mut metadata_applies_to_original_class = true;
        let mut deprecated = None;
        let mut type_check_only = false;
        let mut dataclass_params = None;
        // based-enum payload variants construct like frozen dataclasses: ty
        // synthesizes a positional `__init__` from their annotated fields. unit
        // variants are payload-less *values* and are modelled as enum-literal
        // members (see `enum_metadata`), so they need no dataclass synthesis
        if class_node.has_synthetic_marker(VARIANT_TUPLE_MARKER) {
            dataclass_params = Some(DataclassParams::from_flags(
                db,
                env,
                DataclassFlags::default() | DataclassFlags::FROZEN,
            ));
        }
        let mut dataclass_transformer_params = None;
        let mut total_ordering = false;
        // a basedpython header with no argument list can still have bases — an
        // implementation's interface, a based enum's `Enum` — so the flag has to
        // account for them, or the metaclass fast path below reads the class as
        // base-less and answers `type`
        let has_explicit_bases = class_node.has_injected_base()
            || class_node
                .arguments
                .as_deref()
                .is_some_and(|arguments| !arguments.args.is_empty());
        let has_explicit_metaclass = class_node
            .arguments
            .as_deref()
            .is_some_and(|arguments| arguments.find_keyword("metaclass").is_some());
        let mut class_flags = ClassLiteralFlags::empty();
        class_flags.set(ClassLiteralFlags::SEALED, is_sealed);
        class_flags.set(ClassLiteralFlags::ABSTRACT_KEYWORD, is_abstract);
        class_flags.set(
            ClassLiteralFlags::HAS_DECORATORS,
            !class_node.decorator_list.is_empty(),
        );
        class_flags.set(
            ClassLiteralFlags::HAS_TYPE_PARAMS,
            class_node.type_params.is_some(),
        );
        class_flags.set(
            ClassLiteralFlags::IS_ENUM_VARIANT,
            class_node.is_enum_variant(),
        );
        class_flags.set(ClassLiteralFlags::IS_EXTENSION, class_node.is_extension());
        class_flags.set(
            ClassLiteralFlags::RUNTIME_PROTOCOL_BASE,
            class_node.is_protocol_def()
                && ClassLiteral::protocols_lower_onto_the_runtime_base(db, self.program_file()),
        );
        let class_name = name.id.clone();
        let typed_dict_params = typed_dict_params_from_class_def(class_node);
        let infer_original_class_ty = |deprecated,
                                       type_check_only,
                                       dataclass_params,
                                       dataclass_transformer_params,
                                       total_ordering| {
            match (maybe_known_class, &*name.id) {
                (None, "NamedTuple") if in_typing_module() => {
                    Type::SpecialForm(SpecialFormType::NamedTuple)
                }
                (None, "Any") if in_typing_module() => Type::SpecialForm(SpecialFormType::Any),
                // `_collections_abc` gives `Callable` a real class definition, the way
                // the runtime does; `typing` and `collections.abc` both re-export it.
                // ty models a subscripted `Callable` as its own callable type rather
                // than an instance of that class, so the name denotes the special form
                (None, "Callable")
                    if known_module() == Some(KnownModule::CollectionsAbcInternal) =>
                {
                    Type::SpecialForm(SpecialFormType::CollectionsAbcCallable)
                }
                (None, "InitVar") if known_module() == Some(KnownModule::Dataclasses) => {
                    Type::SpecialForm(SpecialFormType::TypeQualifier(TypeQualifier::InitVar))
                }
                _ => Type::from(StaticClassLiteral::new(
                    db,
                    &class_name,
                    body_scope,
                    StaticClassHeader {
                        known: maybe_known_class,
                        dataclass_params,
                        typed_dict_params,
                        has_explicit_bases,
                        has_explicit_metaclass,
                    },
                    deprecated,
                    type_check_only,
                    dataclass_transformer_params,
                    total_ordering,
                    class_flags,
                )),
            }
        };
        // In the first pass, collect metadata decorators that shape the original class object.
        // Once an inner decorator replaces the public binding, outer decorators are ordinary
        // runtime applications only: they cannot retroactively add metadata to the original class.
        // For ordinary decorators that still apply to the original class, precompute the call so
        // the second pass can reuse it if no inner decorator has changed the binding.
        for &(decorator_ty, decorator) in decorator_types_and_nodes.iter().rev() {
            if decorator_ty
                .as_function_literal()
                .is_some_and(|function| function.is_known(db, KnownFunction::RuntimeCheckable))
            {
                decorators_to_apply.push((
                    decorator_ty,
                    decorator,
                    ClassDecoratorApplication::RuntimeCheckable,
                ));
                continue;
            }

            if !metadata_applies_to_original_class {
                decorators_to_apply.push((
                    decorator_ty,
                    decorator,
                    ClassDecoratorApplication::Ordinary(None),
                ));
                continue;
            }

            if decorator_ty
                .as_function_literal()
                .is_some_and(|function| function.is_known(db, KnownFunction::Dataclass))
            {
                dataclass_params = Some(DataclassParams::default_params(db, env));
                continue;
            }

            if decorator_ty
                .as_function_literal()
                .is_some_and(|function| function.is_known(db, KnownFunction::TotalOrdering))
            {
                total_ordering = true;
                continue;
            }

            if let Type::DataclassDecorator(params) = decorator_ty {
                dataclass_params = Some(params);
                continue;
            }

            if decorator_ty.is_unknown()
                && let ast::Expr::Call(call) = &decorator.expression
                && self
                    .expression_type(&call.func)
                    .as_function_literal()
                    .is_some_and(|function| function.is_known(db, KnownFunction::Dataclass))
            {
                continue;
            }

            if let Type::KnownInstance(KnownInstanceType::Deprecated(deprecated_inst)) =
                decorator_ty
            {
                deprecated = Some(deprecated_inst);
                continue;
            }

            if decorator_ty
                .as_function_literal()
                .is_some_and(|function| function.is_known(db, KnownFunction::TypeCheckOnly))
            {
                type_check_only = true;
                continue;
            }

            // Skip identity decorators to avoid salsa cycles on typeshed.
            if decorator_ty.as_function_literal().is_some_and(|function| {
                matches!(
                    function.known(db),
                    Some(KnownFunction::Final | KnownFunction::DisjointBase)
                )
            }) {
                continue;
            }

            if let Type::FunctionLiteral(f) = decorator_ty {
                // In class-decorator position, dataclass-transform metadata shapes the
                // original class object. We keep it metadata-only here because the call path
                // uses synthetic dataclass-transform return types to model decorator factories;
                // treating this as an ordinary replacement-returning class decorator would
                // conflate those two cases.
                if let Some(params) = f.dataclass_params(db) {
                    dataclass_params = Some(params);
                    // We only model the metadata of this application, but its selected overload
                    // can still be deprecated. Avoid resolving the call when no overload is
                    // deprecated: the decorator's annotations may depend on this class.
                    if f.iter_overloads_and_implementation(db).any(|overload| {
                        overload.is_overload(db) && overload.deprecated(db).is_some()
                    }) {
                        decorators_to_apply.push((
                            decorator_ty,
                            decorator,
                            ClassDecoratorApplication::DataclassTransform,
                        ));
                    }
                    continue;
                }
            }

            if let Type::DataclassTransformer(params) = decorator_ty {
                dataclass_transformer_params = Some(params);
                continue;
            }

            let original_class_ty = infer_original_class_ty(
                deprecated,
                type_check_only,
                dataclass_params,
                dataclass_transformer_params,
                total_ordering,
            );
            let decorator_result = apply_class_decorator(db, env, decorator_ty, original_class_ty);
            let decorated_ty = decorator_result.return_type();
            if !is_unknown_decorator_result(db, decorated_ty)
                && !type_retains_original_class(db, env, original_class_ty, decorated_ty)
            {
                metadata_applies_to_original_class = false;
            }

            decorators_to_apply.push((
                decorator_ty,
                decorator,
                ClassDecoratorApplication::Ordinary(Some((original_class_ty, decorator_result))),
            ));
        }

        let original_class_ty = infer_original_class_ty(
            deprecated,
            type_check_only,
            dataclass_params,
            dataclass_transformer_params,
            total_ordering,
        );

        // Class-body lookups need the original class even if the decorators currently
        // preserve it. Cycle recovery can widen the public binding to a union.
        if !decorator_list.is_empty() {
            self.undecorated_type = Some(original_class_ty);
        }

        // In the second pass, apply class decorators from inner to outer and use their return types
        // to update the public binding. `original_class_ty` remains the class object whose body and
        // metadata were inferred above.
        let mut inferred_ty = original_class_ty;
        for (decorator_ty, decorator_node, application) in decorators_to_apply {
            let precomputed_result = match application {
                ClassDecoratorApplication::Ordinary(precomputed_result) => precomputed_result,
                ClassDecoratorApplication::RuntimeCheckable => {
                    // Protocol bases can be deferred, so validate this identity decorator after
                    // inference. Retain its input in case an inner decorator replaced the class.
                    self.defer_decorator_call(decorator_node, inferred_ty);
                    continue;
                }
                ClassDecoratorApplication::DataclassTransform => {
                    if let ClassDecoratorResult::Success {
                        deprecated_functions,
                        ..
                    } = apply_class_decorator(db, env, decorator_ty, inferred_ty)
                    {
                        self.report_deprecated_functions(
                            &decorator_node.expression,
                            deprecated_functions,
                        );
                    }
                    continue;
                }
            };
            let decorator_result = match precomputed_result {
                // The metadata pass already called this decorator with the same input. If an inner
                // decorator changed the binding, apply this decorator to the new public binding.
                Some((precomputed_input_ty, decorator_result))
                    if precomputed_input_ty == inferred_ty =>
                {
                    decorator_result
                }
                _ => apply_class_decorator(db, env, decorator_ty, inferred_ty),
            };
            let decorated_ty = match decorator_result {
                ClassDecoratorResult::Success {
                    return_type,
                    deprecated_functions,
                } => {
                    self.report_deprecated_functions(
                        &decorator_node.expression,
                        deprecated_functions,
                    );
                    return_type
                }
                ClassDecoratorResult::Failure { return_type } => {
                    self.defer_decorator_call(decorator_node, inferred_ty);
                    return_type
                }
            };
            let decorated_ty = match decorated_ty {
                Type::DataclassDecorator(_) | Type::DataclassTransformer(_) => Type::unknown(),
                decorated_ty => decorated_ty,
            };
            inferred_ty = if is_unknown_decorator_result(db, decorated_ty) {
                inferred_ty
            } else if let divergent_ty @ Type::Divergent(_) = decorated_ty.resolve_type_alias(db) {
                // Keep the current binding to bootstrap decorators whose return annotations
                // depend on the decorated class. Retain the cycle marker too: replacing it with
                // only the class lets inferred lambda return types grow on every iteration.
                UnionType::from_elements_cycle_recovery(db, env, [inferred_ty, divergent_ty])
            } else if class_decorator_preserves_class_binding(
                db,
                env,
                original_class_ty,
                decorated_ty,
            ) {
                merge_class_preserving_decorator_result(
                    db,
                    env,
                    original_class_ty,
                    inferred_ty,
                    decorated_ty,
                )
            } else {
                decorated_ty
            };
        }

        // basedpython: the `basedpython-extensions` distribution defines `Character`, `CallSite`,
        // `TypeInfo` and `Yield`, and the checker uses each class on its own too, where nothing is
        // installed: a `Character` is the element of a `str`. the name the distribution binds is
        // the class the bundled core declares, so the two are one type and `s.first` is a
        // `basedpython_extensions.Character`. the class the statement defines stays the class its
        // body is checked as
        let core_class = match name.id.as_str() {
            "Character" => Some(KnownClass::Character),
            "CallSite" => Some(KnownClass::CallSite),
            "TypeInfo" => Some(KnownClass::TypeInfo),
            "Yield" => Some(KnownClass::Yield),
            _ => None,
        };
        if let Some(core_class) = core_class
            && known_module() == Some(KnownModule::BasedpythonExtensions)
            && self.scope().scope(db).kind().is_module()
        {
            self.undecorated_type = Some(original_class_ty);
            inferred_ty = core_class.to_class_literal(db, env);
        }

        // A decorator can replace a nested class with a writable value, including another class.
        let qualifiers = if self.scope().scope(db).kind().is_class()
            && type_retains_original_class(db, env, original_class_ty, inferred_ty)
        {
            TypeQualifiers::NESTED_CLASS
        } else {
            TypeQualifiers::empty()
        };
        self.add_declaration_with_binding(
            class_node.into(),
            definition,
            &DeclaredAndInferredType::FromDeclaration(DeclaredType::new(
                Some(inferred_ty),
                TypeOrigin::Inferred,
                qualifiers,
            )),
        );

        // if there are type parameters, then the keywords and bases are within that scope
        // and we don't need to run inference here
        if type_params.is_none() {
            // a keyword is an object the class is built with, read where it is written as a
            // base is, except in a stub, which is never run
            let previous_deferred_state = self.replace_deferred_state(self.in_stub().into());
            for keyword in class_node.keywords() {
                if keyword.arg.as_deref() != Some("extra_items") {
                    self.infer_expression(&keyword.value, TypeContext::default());
                }
            }
            self.deferred_state = previous_deferred_state;

            // Inference of bases deferred in stubs/basedpython, or if any are string literals.
            if self.in_stub()
                || self.is_basedpython_file()
                || class_node
                    .bases()
                    .iter()
                    .any(|expr| any_over_expr(expr, &ast::Expr::is_string_literal_expr))
                || class_node
                    .arguments
                    .as_deref()
                    .and_then(|args| args.find_keyword("extra_items"))
                    .is_some()
            {
                self.deferred.insert(definition);
            } else {
                let previous_typevar_binding_context =
                    self.typevar_binding_context.replace(definition);
                for base in class_node.bases() {
                    if self
                        .infer_parameter_shape_class_base(base, /* deferred = */ false)
                        .is_none()
                    {
                        self.infer_expression(base, TypeContext::default());
                    }
                }
                self.typevar_binding_context = previous_typevar_binding_context;
            }
        }
    }

    /// basedpython: resolve a class base written in the callable-parameter tuple form
    ///
    /// `(*: int)` is how basedpython spells `tuple[int, ...]`, and it is what the reverse
    /// transpiler writes into the `.byi` typeshed — `class _flags(_UninstantiableStructseq,
    /// (*: int))` is `sys.flags`. the form is type-only: no runtime value is ever spelled
    /// that way. inferring it as a value therefore reads its `*: int` element as an unpack
    /// in value position and yields `Unknown`, which as a base makes the class assignable
    /// to every type. so resolve the base as a type expression, exactly as the transpiler
    /// lowers it, and hand back the class the resulting instance is an instance of, which
    /// is the shape a base list needs. the same goes for a tuple that unpacks a type, `(int,
    /// *dynamic)`, whose element is no value to iterate.
    ///
    /// returns `None` for every base this does not apply to, leaving the caller's ordinary
    /// value inference to run
    fn infer_parameter_shape_class_base(
        &mut self,
        base: &ast::Expr,
        deferred: bool,
    ) -> Option<Type<'db>> {
        if !self.is_basedpython_file() {
            return None;
        }
        let ast::Expr::Tuple(tuple) = base else {
            return None;
        };
        if !tuple.has_parameter_shape() && !tuple.iter().any(ast::Expr::is_starred_expr) {
            return None;
        }
        let previous_deferred_state = if deferred {
            Some(std::mem::replace(
                &mut self.deferred_state,
                DeferredExpressionState::Deferred,
            ))
        } else {
            None
        };
        let ty = self.infer_type_expression_unstored(base);
        if let Some(previous) = previous_deferred_state {
            self.deferred_state = previous;
        }
        // a base that does not denote a class is recorded as it is, so the ordinary
        // `invalid-base` report fires instead of the type silently going missing
        let base_ty = ty
            .nominal_class(self.db(), self.program_environment())
            .map_or(ty, Type::from);
        self.store_expression_type(base, base_ty);
        self.store_type_expression_flags(base, TypeExpressionFlags::READ_AS_TYPE_FORM);
        Some(base_ty)
    }

    /// a `TypedDict`'s `extra_items=`, which is a type expression. in a basedpython file it is
    /// read as deferred, as an annotation is, though python evaluates it as the class is built,
    /// so the transpiler writes a forward reference in it as one python reads lazily
    fn infer_typed_dict_extra_items(&mut self, value: &ast::Expr) {
        let previous_deferred_state =
            self.replace_deferred_state((self.in_stub() || self.is_basedpython_file()).into());
        self.infer_extra_items_kwarg(value);
        self.deferred_state = previous_deferred_state;
        if self.is_basedpython_file() {
            self.store_type_expression_flags(value, TypeExpressionFlags::READ_DEFERRED);
        }
    }

    /// whether a class's bases are read as deferred rather than where they are written
    ///
    /// a base is the object the class is built on, so outside a stub it is read where it is
    /// written, and a name not yet bound there is unresolved, as python's `NameError` for it is
    ///
    /// a basedpython base's type arguments are deferred all the same, as every specialization
    /// written as a value is — see `infer_subscript_load`. the protocols a basedpython extension
    /// lists (`extension str(Show)`) are not bases: the conformance check reads them, and reports
    /// one declared below the extension itself, as `invalid-conformance`
    fn reads_bases_deferred(&self, class: &ast::StmtClassDef) -> bool {
        self.in_stub() || class.is_extension()
    }

    pub(super) fn infer_class_deferred(
        &mut self,
        definition: Definition<'db>,
        class: &ast::StmtClassDef,
    ) {
        let previous_typevar_binding_context = self.typevar_binding_context.replace(definition);
        let defer_bases = self.reads_bases_deferred(class);
        // resolve bases with `IN_TYPE_EXPRESSION` set so the basedpython
        // `dynamic` keyword resolves to `Any` in a base list (`class C(dynamic)`),
        // matching the transpiler's `dynamic → Any` rewrite. only `dynamic` name
        // resolution consults this flag, so other bases are unaffected
        let previously_in_type_expression = self
            .context
            .inference_flags
            .replace(InferenceFlags::IN_TYPE_EXPRESSION, true);
        for base in class.bases() {
            if self
                .infer_parameter_shape_class_base(base, defer_bases)
                .is_some()
            {
                continue;
            }
            let previously_reading_base_name = self
                .context
                .inference_flags
                .replace(InferenceFlags::READING_CLASS_BASE_NAME, base.is_name_expr());
            if defer_bases {
                self.infer_expression_with_state(
                    base,
                    TypeContext::default(),
                    DeferredExpressionState::Deferred,
                );
            } else {
                self.infer_expression(base, TypeContext::default());
            }
            self.context.inference_flags.set(
                InferenceFlags::READING_CLASS_BASE_NAME,
                previously_reading_base_name,
            );
        }
        self.context.inference_flags.set(
            InferenceFlags::IN_TYPE_EXPRESSION,
            previously_in_type_expression,
        );

        if let Some(arguments) = class.arguments.as_deref()
            && let Some(extra_items_keyword) = arguments.find_keyword("extra_items")
        {
            if original_class_type(self.db(), definition)
                .is_some_and(|class_literal| class_literal.is_typed_dict(self.db()))
            {
                self.infer_typed_dict_extra_items(&extra_items_keyword.value);
            } else if self.in_stub() {
                self.infer_expression_with_state(
                    &extra_items_keyword.value,
                    TypeContext::default(),
                    DeferredExpressionState::Deferred,
                );
            } else {
                self.infer_expression(&extra_items_keyword.value, TypeContext::default());
            }
        }

        self.typevar_binding_context = previous_typevar_binding_context;
    }
}

fn apply_class_decorator<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    decorator_ty: Type<'db>,
    decorated_ty: Type<'db>,
) -> ClassDecoratorResult<'db> {
    let call_arguments = CallArguments::positional([decorated_ty]);
    match decorator_ty.try_call(db, env, &call_arguments) {
        Ok(bindings) => ClassDecoratorResult::Success {
            return_type: bindings.return_type(db, env),
            deprecated_functions: bindings.deprecated_decorator_functions(db).collect(),
        },
        Err(error) => ClassDecoratorResult::Failure {
            return_type: error.return_type(db, env),
        },
    }
}

/// Return true if a decorator result still binds the name to the original class.
///
/// For example, an identity decorator keeps the public name bound to the same class:
/// ```python
/// def identity[T](cls: type[T]) -> type[T]:
///     return cls
///
/// @identity
/// class C: ...
/// ```
///
/// This also accepts metaclass-shaped results such as `type[C]`, because those still describe the
/// original class object even if the decorator call produced a `SubclassOf` type internally.
fn class_decorator_preserves_class_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    original_class: Type<'db>,
    decorated_class: Type<'db>,
) -> bool {
    let Type::ClassLiteral(original_literal) = original_class else {
        return false;
    };

    match decorated_class {
        Type::ClassLiteral(decorated_literal) => {
            decorated_literal == original_literal
                || decorated_literal
                    .definition(db)
                    .is_some_and(|definition| Some(definition) == original_literal.definition(db))
        }
        Type::SubclassOf(subclass_of) => subclass_of
            .subclass_of()
            .into_class(db, env)
            .is_some_and(|class| class == original_literal.default_specialization(db)),
        // A provisional decorator result does not establish that the class is preserved.
        // Keep its cycle marker so recursive return types can be normalized.
        Type::Divergent(_) => false,
        Type::Union(union) => union.elements(db).iter().all(|element| {
            class_decorator_preserves_class_binding(db, env, original_class, *element)
        }),
        Type::TypeAlias(alias) => {
            class_decorator_preserves_class_binding(db, env, original_class, alias.value_type(db))
        }
        _ => SubclassOfType::try_from_type(db, env, original_class).is_some_and(
            |original_meta_type| decorated_class.is_equivalent_to(db, env, original_meta_type),
        ),
    }
}

/// Return true if a type still contains the original class object, even if it also carries extra
/// intersection members.
fn type_retains_original_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    original_class: Type<'db>,
    decorated_class: Type<'db>,
) -> bool {
    match decorated_class {
        Type::Intersection(intersection) => intersection
            .positive(db)
            .iter()
            .any(|element| type_retains_original_class(db, env, original_class, *element)),
        Type::Union(union) => union
            .elements(db)
            .iter()
            .all(|element| type_retains_original_class(db, env, original_class, *element)),
        Type::TypeAlias(alias) => {
            type_retains_original_class(db, env, original_class, alias.value_type(db))
        }
        _ => class_decorator_preserves_class_binding(db, env, original_class, decorated_class),
    }
}

/// Return true if a class-decorator result should leave the current binding unchanged.
///
/// This also handles `type[Unknown]` results from generic decorator factories whose type
/// variables are specialized before the returned decorator receives the class. Explicit `Any`
/// results do not trigger this fallback.
fn is_unknown_decorator_result<'db>(db: &'db dyn Db, result_ty: Type<'db>) -> bool {
    match result_ty.resolve_type_alias(db) {
        Type::SubclassOf(subclass_of) => subclass_of
            .subclass_of()
            .into_dynamic()
            .is_some_and(|dynamic| Type::Dynamic(dynamic).is_unknown()),
        result_ty => result_ty.is_unknown(),
    }
}

/// Merge a class-preserving decorator result into the public binding.
///
/// If earlier decorators already exposed extra members through an intersection, keep those
/// members instead of collapsing back to the undecorated class when a later decorator simply
/// returns the original class object again.
fn merge_class_preserving_decorator_result<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    original_class: Type<'db>,
    current_binding: Type<'db>,
    decorated_binding: Type<'db>,
) -> Type<'db> {
    if current_binding == original_class
        || type_retains_original_class(db, env, original_class, current_binding)
    {
        current_binding
    } else {
        decorated_binding
            .as_class_literal()
            .map(Type::ClassLiteral)
            .unwrap_or(original_class)
    }
}
