//! what the walk takes from the checker about a value it does not know, and that a name can be read
//!
//! [`settled`](super::settled) asks what value an expression has. what a call runs, which overload
//! it is of and whether a manager swallows are asked of a type, and the type the checker gives a
//! place is what it was last seen to hold, by code that may have run since or by the one class of
//! many that the checker reads:
//!
//! ```py
//! if isinstance(self.handler, Quits):
//!     self.replace_handler()   # ← stopped here
//!     self.handler.stop()      # that of `Quits` to the checker, which never returns
//! ```
//!
//! so a type is believed for one of these reasons, and for no other:
//!
//! - the value is settled
//! - the place is declared to be of exactly that type
//! - it is a local nothing else can assign, and was given something of the type by code the walk
//!   went through, or by a call that says what it makes
//!
//! an attribute that is not declared is none of these: a subclass, or anything that has the object,
//! may have put something else there

use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::source_order::{self, SourceOrderVisitor};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_python_core::ast_ids::HasScopedUseId;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::{FileScopeId, NodeWithScopeKind, ScopeId};
use ty_python_core::symbol::Symbol;
use ty_python_core::{DefinitionState, ProgramFile, place_table, semantic_index};

use super::settled::bindings_of;
use super::{Walker, called_function, declares_its_return};
use crate::Db;
use crate::place::{builtins_module_scope, made_only_for_the_checker};
use crate::reachability::ReachabilityConstraintsExtension;
use crate::semantic_model::HasType;
use crate::types::class_base::ClassBase;
use crate::types::infer::{InferredDeclaration, infer_definition_types};
use crate::types::{ClassType, MemberLookupPolicy, Type, UnionType, binding_type};
use crate::{attribute_assignments, attribute_declarations};

impl<'db> Walker<'_, 'db> {
    /// whether `expr` is of the type the checker gives it in the stopped program too
    pub(super) fn holds(&self, expr: &Expr) -> bool {
        let lasting = self.lasting_type(expr);
        lasting.is_some() && lasting == expr.inferred_type(&self.model)
    }

    /// whether each argument of `call`, or of the call it awaits, is of the type the checker gives
    /// it
    pub(super) fn arguments_hold(&self, call: &Expr) -> bool {
        let call = match call {
            Expr::Await(node) => &node.value,
            call => call,
        };
        call.as_call_expr().is_some_and(|call| {
            call.arguments
                .args
                .iter()
                .chain(call.arguments.keywords.iter().map(|keyword| &keyword.value))
                .all(|argument| self.holds(argument))
        })
    }

    /// the type `expr` is known to be of whatever has run
    pub(super) fn lasting_type(&self, expr: &Expr) -> Option<Type<'db>> {
        let inferred = expr
            .inferred_type(&self.model)
            .filter(|ty| !ty.is_never() && !ty.is_dynamic())?;
        if self.is_settled(expr) {
            return Some(inferred);
        }
        match expr {
            Expr::Name(name) => self.is_name_lasting(name, inferred).then_some(inferred),
            Expr::Attribute(attribute) => self
                .lasting_type(&attribute.value)
                .is_some_and(|object| self.is_declared_on(object, &attribute.attr, inferred))
                .then_some(inferred),
            Expr::Call(call) => self.lasting_result(call, inferred),
            _ => None,
        }
    }

    /// what `call` hands back whatever its arguments are
    fn lasting_result(&self, call: &ast::ExprCall, inferred: Type<'db>) -> Option<Type<'db>> {
        if call.cast_kind.is_some() || !self.is_sole_definition(&call.func) {
            return None;
        }
        match call.func.inferred_type(&self.model)? {
            // the arguments decide what a generic class is of, and what an odd `__new__` returns
            Type::ClassLiteral(class) => (class.generic_context(self.db).is_none()
                && self.decides_its_instances(&call.func)
                && inferred
                    .erase_restriction(self.db)
                    .as_nominal_instance()
                    .is_some_and(|instance| instance.class_literal(self.db, &self.env) == class))
            .then_some(inferred),
            callee @ Type::FunctionLiteral(function)
                if declares_its_return(self.db, function) && !self.is_decorated(function) =>
            {
                let callables = callee.try_upcast_to_callable(self.db, &self.env)?;
                let returned: Vec<_> = callables
                    .signatures(self.db)
                    .map(|signature| signature.return_ty)
                    .collect();
                if returned.iter().any(|ty| ty.has_typevar(self.db, &self.env)) {
                    return None;
                }
                Some(match *returned {
                    [_] => inferred,
                    _ => UnionType::from_elements(self.db, &self.env, returned),
                })
            }
            _ => None,
        }
    }

    fn is_name_lasting(&self, name: &ast::ExprName, ty: Type<'db>) -> bool {
        let index = semantic_index(self.db, self.file);
        let Some(scope) = index.try_expression_scope_id(&ast::ExprRef::from(name)) else {
            return false;
        };
        if self.is_shared(scope, &name.id) {
            // it is not known when this was assigned
            return self
                .binding_scope(scope, &name.id)
                .map(|scope| bindings_of(self.db, self.file, scope, &name.id))
                .is_some_and(|bindings| {
                    !bindings.is_empty()
                        && bindings
                            .into_iter()
                            .all(|definition| self.declares(definition, ty))
                });
        }

        let use_def = index.use_def_map(self.db, scope);
        let bindings = use_def.bindings_at_use(name.scoped_use_id(self.db, self.file));
        let predicates = bindings.predicates();
        let constraints = bindings.reachability_constraints();
        let mut given = Vec::new();
        for binding in bindings {
            let DefinitionState::Defined(definition) = binding.binding else {
                continue;
            };
            let is_dead = constraints
                .evaluate(self.db, predicates, binding.reachability_constraint)
                .is_always_false();
            let assigned = self
                .assigned_at(definition)
                .and_then(|start| self.assigned.get(&start));
            let is_known = match assigned {
                // the walk leaves out what it did not go through, and what comes before the stop
                // is dead where the checker thinks so and nowhere else
                None if is_dead && self.is_ahead(definition) => continue,
                Some(assigned) => assigned.holds,
                None => self.is_made_by_a_call(definition),
            };
            if is_dead || !(is_known || self.declares(definition, ty)) {
                return false;
            }
            given.push(binding_type(self.db, definition));
        }
        // a test may have narrowed what it was given
        !given.is_empty() && UnionType::from_elements(self.db, &self.env, given) == ty
    }

    fn is_ahead(&self, definition: Definition<'db>) -> bool {
        self.stop
            .is_none_or(|stop| definition.full_range(self.db, self.parsed).range().start() >= stop)
    }

    /// whether `definition`, which the walk did not go through, is `name = call()` and the call
    /// says what it makes
    fn is_made_by_a_call(&self, definition: Definition<'db>) -> bool {
        let value = match definition.kind(self.db) {
            DefinitionKind::Assignment(assignment)
                if assignment.decorators(self.parsed).is_empty()
                    && assignment.target(self.parsed).is_name_expr() =>
            {
                assignment.value(self.parsed)
            }
            _ => return false,
        };
        !made_only_for_the_checker(self.db, definition)
            && value.is_call_expr()
            && self.lasting_type(value) == Some(binding_type(self.db, definition))
    }

    /// whether `definition` has an annotation next to it that says `ty`
    fn declares(&self, definition: Definition<'db>, ty: Type<'db>) -> bool {
        match definition.kind(self.db) {
            DefinitionKind::AnnotatedAssignment(_) => matches!(
                infer_definition_types(self.db, definition).inferred_declaration(definition),
                InferredDeclaration::Declared(declared) if declared.inner_type() == Some(ty)
            ),
            DefinitionKind::Parameter(parameter) => {
                let is_receiver = || {
                    let scope = definition.scope(self.db);
                    let index = semantic_index(self.db, self.file);
                    index
                        .parent_scope(scope.file_scope_id(self.db))
                        .is_some_and(|scope| scope.kind().is_class())
                        && scope.node(self.db).as_function().is_some_and(|function| {
                            function
                                .node(self.parsed)
                                .parameters
                                .iter()
                                .next()
                                .is_some_and(|first| {
                                    first.name().range()
                                        == definition.kind(self.db).target_range(self.parsed)
                                })
                        })
                };
                (parameter.annotation(self.parsed).is_some() || is_receiver())
                    && binding_type(self.db, definition) == ty
            }
            _ => false,
        }
    }

    /// whether the class of `object`, or `object` where it is a class, says that its `name` is
    /// `ty`: the attribute has an annotation, or is a method nothing stores over
    fn is_declared_on(&self, object: Type<'db>, name: &str, ty: Type<'db>) -> bool {
        let written = self.written_on_the_class(object, name);
        let is_method = matches!(written, Some(Type::FunctionLiteral(_)))
            && called_function(self.db, ty).is_some();
        if !is_method && written.is_some_and(|written| written != ty) {
            return false;
        }
        let Some(class) = object
            .erase_restriction(self.db)
            .nominal_class(self.db, &self.env)
            .or_else(|| object.to_class_type(self.db))
        else {
            return false;
        };
        // the first class to have it is the one it is read off
        class
            .iter_mro(self.db)
            .filter_map(ClassBase::into_class)
            .find_map(|class| self.declares_attribute(class, name, is_method))
            .unwrap_or(false)
    }

    /// whether `class` itself declares its `name`, if it has one
    fn declares_attribute(
        &self,
        class: ClassType<'db>,
        name: &str,
        is_method: bool,
    ) -> Option<bool> {
        let body = class
            .class_literal(self.db)
            .as_static()?
            .body_scope(self.db);
        let table = place_table(self.db, body);
        let symbol = table.symbol_id(name).map(|symbol| table.symbol(symbol));
        let is_written = symbol.is_some_and(|symbol| symbol.is_bound() || symbol.is_declared());
        let is_stored = attribute_assignments(self.db, body, name)
            .any(|(mut assignments, _)| assignments.any(|it| it.binding.definition().is_some()));
        let mut declared = attribute_declarations(self.db, body, name)
            .flat_map(|(declarations, _)| declarations)
            .filter_map(|declaration| declaration.declaration.definition())
            .peekable();
        let is_declared_in_a_method = declared.peek().is_some();
        if !is_written && !is_stored && !is_declared_in_a_method {
            return None;
        }
        let is_real = bindings_of(
            self.db,
            body.program_file(self.db),
            body.file_scope_id(self.db),
            name,
        )
        .into_iter()
        .all(|definition| !made_only_for_the_checker(self.db, definition));
        let is_declared = is_declared_in_a_method || symbol.is_some_and(Symbol::is_declared);
        Some(is_real && is_declared && !(is_method && is_stored))
    }

    /// whether looking `name` up on an `object` runs nothing written in the source, and so finds
    /// what was last stored there: it is no property, and no other descriptor
    pub(super) fn is_read_off(&self, object: Type<'db>, name: &str) -> bool {
        if object.is_dynamic() {
            return false;
        }
        let intercepts_every_lookup = !object
            .class_member_with_policy(
                self.db,
                &self.env,
                "__getattribute__",
                MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK
                    | MemberLookupPolicy::META_CLASS_NO_TYPE_FALLBACK
                    | MemberLookupPolicy::REQUIRE_CONCRETE,
            )
            .place
            .is_undefined();
        !intercepts_every_lookup
            && self
                .written_on_the_class(object, name)
                .is_none_or(|member| match member {
                    Type::FunctionLiteral(_)
                    | Type::BoundMethod(_)
                    | Type::Callable(_)
                    | Type::ClassLiteral(_)
                    | Type::SlotDescriptor(_) => true,
                    Type::Dynamic(_) | Type::PropertyInstance(_) => false,
                    member => member
                        .class_member_with_policy(
                            self.db,
                            &self.env,
                            "__get__",
                            MemberLookupPolicy::REQUIRE_CONCRETE,
                        )
                        .place
                        .is_undefined(),
                })
    }

    /// what the class of `object`, or `object` where it is a class, has for `name`, as
    /// `inspect.getattr_static` finds it
    pub(super) fn written_on_the_class(&self, object: Type<'db>, name: &str) -> Option<Type<'db>> {
        object
            .class_member(self.db, &self.env, name)
            .place
            .ignore_possibly_undefined()
            .or_else(|| {
                object
                    .find_name_in_mro(self.db, &self.env, name)?
                    .place
                    .ignore_possibly_undefined()
            })
    }

    /// whether reading `name` cannot fail for want of a value, and imports nothing
    ///
    /// a function is made by a statement of the scope around it, so what comes before that
    /// statement there, on every way to it, has run. what comes after it may not have, if the
    /// function is called first, nor may the statement itself: a decorator may call the function,
    /// and the body of a class what is in it
    pub(super) fn is_certainly_bound(&self, name: &ast::ExprName) -> bool {
        let index = semantic_index(self.db, self.file);
        let Some(scope) = index.try_expression_scope_id(&ast::ExprRef::from(name)) else {
            return false;
        };
        let Some(binding_scope) = self.binding_scope(scope, &name.id) else {
            return builtins_module_scope(self.db, &self.env).is_some_and(|builtins| {
                let file = builtins.program_file(self.db);
                bindings_of(self.db, file, FileScopeId::global(), &name.id)
                    .into_iter()
                    .any(|definition| is_unconditional(self.db, definition))
            });
        };
        if binding_scope == scope {
            // the checker keeps track of these
            return true;
        }
        // where the function, or whatever else is in between, is written
        let Some(made_at) = index
            .ancestor_scopes(scope)
            .take_while(|(id, _)| *id != binding_scope)
            .last()
            .and_then(|(id, _)| {
                scope_range(id.to_scope_id(self.db, self.file), self.db, self.parsed)
            })
        else {
            return false;
        };
        !is_undone(self.db, self.file, &name.id)
            && bindings_of(self.db, self.file, binding_scope, &name.id)
                .into_iter()
                .any(|definition| {
                    let range = definition.full_range(self.db, self.parsed).range();
                    range.end() <= made_at.start() && is_unconditional(self.db, definition)
                })
    }

    pub(super) fn is_bound_in_this_file(&self, name: &ast::ExprName) -> bool {
        semantic_index(self.db, self.file)
            .try_expression_scope_id(&ast::ExprRef::from(name))
            .and_then(|scope| self.binding_scope(scope, &name.id))
            .is_some()
    }

    /// whether reading `name` may be what runs the module it is imported from
    ///
    /// an import of basedpython waits for that, unless it says not to or the project does, which
    /// is not known here
    pub(super) fn may_import(&self, name: &ast::ExprName) -> bool {
        // these are there before any other
        let is_running = matches!(
            name.inferred_type(&self.model),
            Some(Type::ModuleLiteral(module))
                if matches!(module.module(self.db).name(self.db).as_str(), "sys" | "builtins")
        );
        if is_running {
            return false;
        }
        let index = semantic_index(self.db, self.file);
        let is_basedpython = self
            .file
            .file(self.db)
            .source_type(self.db)
            .is_basedpython();
        let waits = |is_lazy: bool, is_eager: bool| is_lazy || (is_basedpython && !is_eager);
        index
            .try_expression_scope_id(&ast::ExprRef::from(name))
            .and_then(|scope| self.binding_scope(scope, &name.id))
            .is_some_and(|scope| {
                bindings_of(self.db, self.file, scope, &name.id)
                    .into_iter()
                    .any(|definition| match definition.kind(self.db) {
                        DefinitionKind::Import(_) | DefinitionKind::ImportFrom(_) => {
                            let range = definition.full_range(self.db, self.parsed).range();
                            enclosing_import(self.parsed.suite(), range).is_none_or(|import| {
                                match import {
                                    Stmt::Import(node) => waits(node.is_lazy, node.is_eager),
                                    Stmt::ImportFrom(node) => waits(node.is_lazy, node.is_eager),
                                    _ => true,
                                }
                            })
                        }
                        _ => false,
                    })
            })
    }
}

/// the import statement in `suite` that `range` is part of
fn enclosing_import(suite: &[Stmt], range: TextRange) -> Option<&Stmt> {
    struct Finder<'a> {
        range: TextRange,
        found: Option<&'a Stmt>,
    }
    impl<'a> SourceOrderVisitor<'a> for Finder<'a> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            if self.found.is_some() || !stmt.range().contains_range(self.range) {
                return;
            }
            if matches!(stmt, Stmt::Import(_) | Stmt::ImportFrom(_)) {
                self.found = Some(stmt);
            } else {
                source_order::walk_stmt(self, stmt);
            }
        }
    }
    let mut finder = Finder { range, found: None };
    finder.visit_body(suite);
    finder.found
}

/// where the statement or expression that `scope` is the body of is written
fn scope_range(scope: ScopeId<'_>, db: &dyn Db, parsed: &ParsedModuleRef) -> Option<TextRange> {
    Some(match scope.node(db) {
        NodeWithScopeKind::Function(node) | NodeWithScopeKind::FunctionTypeParameters(node) => {
            node.node(parsed).range()
        }
        NodeWithScopeKind::Class(node) | NodeWithScopeKind::ClassTypeParameters(node) => {
            node.node(parsed).range()
        }
        NodeWithScopeKind::Lambda(node) => node.node(parsed).range(),
        NodeWithScopeKind::ListComprehension(node) => node.node(parsed).range(),
        NodeWithScopeKind::SetComprehension(node) => node.node(parsed).range(),
        NodeWithScopeKind::DictComprehension(node) => node.node(parsed).range(),
        NodeWithScopeKind::GeneratorExpression(node) => node.node(parsed).range(),
        _ => return None,
    })
}

/// whether something in `file` takes the value of `name` away again, or puts another body in the
/// function it names
pub(super) fn is_undone(db: &dyn Db, file: ProgramFile<'_>, name: &str) -> bool {
    undone_names(db, file).iter().any(|undone| undone == name)
}

/// each name a statement of `file` leaves without what its definition gave it, in whichever scope:
/// `del name`, which a function may do to one of the module, the end of an `except ... as name`
/// clause, and `name.__code__ = ...`
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn undone_names<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Box<[Name]> {
    struct Undone(Vec<Name>);
    impl<'a> SourceOrderVisitor<'a> for Undone {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            if let Stmt::Try(node) = stmt {
                self.0.extend(node.handlers.iter().filter_map(|handler| {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    Some(handler.name.as_ref()?.id.clone())
                }));
            }
            source_order::walk_stmt(self, stmt);
        }

        fn visit_expr(&mut self, expr: &'a Expr) {
            match expr {
                Expr::Name(name) if name.ctx.is_del() => self.0.push(name.id.clone()),
                Expr::Attribute(attribute)
                    if attribute.ctx.is_store() && attribute.attr.as_str() == "__code__" =>
                {
                    if let Expr::Name(function) = &*attribute.value {
                        self.0.push(function.id.clone());
                    }
                }
                _ => {}
            }
            source_order::walk_expr(self, expr);
        }
    }

    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let mut undone = Undone(Vec::new());
    undone.visit_body(parsed.suite());
    let mut names = undone.0;
    names.sort_unstable();
    names.dedup();
    names.into_boxed_slice()
}

/// whether `definition` is a statement of the body it is in itself, and not part of an `if`, a
/// `try` or another statement that may leave it out
///
/// a condition on the version of python is not asked which way it goes: the python running is not
/// the one the project is configured for
pub(super) fn is_unconditional<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let body: &[Stmt] = match definition.scope(db).node(db) {
        NodeWithScopeKind::Module => parsed.suite(),
        NodeWithScopeKind::Class(node) => &node.node(&parsed).body,
        NodeWithScopeKind::Function(node) => &node.node(&parsed).body,
        _ => return false,
    };
    let range = definition.kind(db).target_range(&parsed);
    if matches!(definition.kind(db), DefinitionKind::Parameter(_)) {
        return true;
    }
    body.iter()
        .find(|stmt| stmt.range().contains_range(range))
        .is_some_and(|stmt| {
            matches!(
                stmt,
                Stmt::FunctionDef(_)
                    | Stmt::ClassDef(_)
                    | Stmt::Assign(_)
                    | Stmt::AnnAssign(_)
                    | Stmt::Import(_)
                    | Stmt::ImportFrom(_)
                    | Stmt::TypeAlias(_)
            )
        })
}
