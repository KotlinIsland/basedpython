use ruff_python_ast as ast;

use crate::types::class::{ClassLiteral, DynamicClassAnchor, DynamicClassLiteral};
use crate::types::dedicated::django;
use crate::types::infer::builder::TypeInferenceBuilder;
use crate::types::{ClassType, Type};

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
        ));
        Some(if manager.returns_instance {
            Type::instance(db, env, ClassType::NonGeneric(class))
        } else {
            Type::ClassLiteral(class)
        })
    }
}
