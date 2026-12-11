use ruff_python_ast as ast;

use crate::types::call::Argument;
use crate::types::class::{ClassLiteral, DynamicClassAnchor, DynamicClassLiteral};
use crate::types::dedicated::django::{self, AddedNamesArgument, QuerysetManagerReturns};
use crate::types::infer::builder::TypeInferenceBuilder;
use crate::types::{ClassType, GenericAlias, Type};

impl<'db> TypeInferenceBuilder<'db, '_> {
    /// basedpython: django's `BaseManager.from_queryset` makes a class with `type(…)`, and
    /// `QuerySet.as_manager` returns an instance of one. such a call is read as that dynamic class,
    /// with the namespace django gives it (see [`django::queryset_manager`])
    pub(super) fn django_queryset_manager(
        &self,
        call_expression: &ast::ExprCall,
        callable_type: Type<'db>,
        return_type: Type<'db>,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let env = self.program_environment();
        let manager = django::queryset_manager(
            db,
            env,
            callable_type,
            &call_expression.arguments,
            |expression| self.try_expression_type(expression),
            return_type,
        )?;
        let anchor = DynamicClassAnchor::ScopeOffset {
            scope: self.scope(),
            offset: self.dynamic_class_scope_offset(call_expression),
            explicit_bases: Box::from([Type::from(manager.base)]),
        };
        let class = ClassLiteral::Dynamic(DynamicClassLiteral::new(
            db,
            manager.name,
            anchor,
            manager.namespace,
            false,
            None,
            manager.generic_context,
        ));
        Some(match manager.returns {
            QuerysetManagerReturns::Instance(Some(specialization)) => Type::instance(
                db,
                env,
                ClassType::Generic(GenericAlias::new(db, class, specialization)),
            ),
            QuerysetManagerReturns::Instance(None) => {
                Type::instance(db, env, ClassType::NonGeneric(class))
            }
            QuerysetManagerReturns::Class => Type::ClassLiteral(class),
        })
    }

    /// basedpython: a call of django's `annotate()` or `alias()` given a positional expression
    /// adds the name django gives it, which its argument says (see
    /// [`django::positional_annotation_name`]). binding reads the arguments' types alone, so
    /// the return type it gives has that name unknown: here it is read off the call's own
    /// expressions
    pub(super) fn django_added_names(
        &self,
        call_expression: &ast::ExprCall,
        callable_type: Type<'db>,
        return_type: Type<'db>,
    ) -> Option<Type<'db>> {
        let db = self.db();
        let env = self.program_environment();
        let Type::BoundMethod(bound_method) = callable_type else {
            return None;
        };
        let function = bound_method.function(db)?;
        let method = function.name(db).as_str();
        if !matches!(method, "annotate" | "alias")
            || !call_expression
                .arguments
                .args
                .iter()
                .any(|argument| !argument.is_starred_expr())
            || !django::runs_django_queryset_method(db, env, bound_method)
        {
            return None;
        }
        let expression_type = |expression: &ast::Expr| self.try_expression_type(expression);
        let arguments =
            call_expression
                .arguments
                .iter_source_order()
                .map(|argument| match argument {
                    ast::ArgOrKeyword::Arg(ast::Expr::Starred(starred)) => AddedNamesArgument {
                        kind: Argument::Variadic,
                        ty: expression_type(&starred.value),
                        name: None,
                    },
                    ast::ArgOrKeyword::Arg(argument) => AddedNamesArgument {
                        kind: Argument::Positional,
                        ty: expression_type(argument),
                        name: django::positional_annotation_name(
                            db,
                            env,
                            argument,
                            &expression_type,
                        ),
                    },
                    ast::ArgOrKeyword::Keyword(keyword) => AddedNamesArgument {
                        kind: keyword
                            .arg
                            .as_ref()
                            .map_or(Argument::Keywords, |name| Argument::Keyword(name.as_str())),
                        ty: expression_type(&keyword.value),
                        name: None,
                    },
                });
        django::with_added_names(
            db,
            env,
            method,
            bound_method.self_instance(db),
            arguments,
            return_type,
        )
    }
}
