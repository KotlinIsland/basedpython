//! what the running program is known to agree with the checker about
//!
//! the checker's answer to a condition is an answer about every run the source allows, worked out
//! from what it may take for granted: that a name narrowed to `None` is `None` until something it
//! can see changes it, that `TYPE_CHECKING` is true, that the python running is the one the
//! project is configured for. those are the right things to assume of a program nobody is
//! running, and each is wrong about some program that is being stopped:
//!
//! ```py
//! if self.connection is None:
//!     self.connect()                       # ← stopped here
//!     assert self.connection is not None   # false to the checker, and true in a moment
//! ```
//!
//! so which way a condition goes is taken from the checker only where everything the condition is
//! made of is settled: written in it, observed in the stopped program, or assigned since from
//! what is settled itself. this names what is known rather than what is not, so an expression
//! nobody thought of decides nothing

use ruff_db::parsed::parsed_module;
use ruff_python_ast::{self as ast, Expr, Pattern};
use ruff_text_size::{Ranged, TextSize};
use ty_python_core::ast_ids::HasScopedUseId;
use ty_python_core::definition::{Definition, DefinitionKind, NestedBindingExecution};
use ty_python_core::scope::FileScopeId;
use ty_python_core::{
    DefinitionState, PlaceExpr, PlaceExprRef, ProgramFile, Truthiness, semantic_index,
};

use super::lasting::{is_unconditional, is_undone};
use super::{Walker, call_end_of_body, called_function, declares_its_return, visible_body};
use crate::Db;
use crate::assumed::{is_at_or_below_stop_line, seeded_place};
use crate::place::{builtins_module_scope, made_only_for_the_checker};
use crate::reachability::{ReachabilityConstraintsExtension, is_non_terminal_call};
use crate::semantic_model::{HasType, SemanticModel};
use crate::types::context::ProgramEnvironment;
use crate::types::definition_resolution::{
    ImportAliasResolution, ResolvedDefinition, resolve_definition,
};
use crate::types::enums::{EnumMetadata, enum_metadata};
use crate::types::function::{FunctionType, KnownFunction};
use crate::types::{KnownClass, Type};

impl<'db> Walker<'_, 'db> {
    /// whether `expr` has the value the checker says it has in the stopped program too
    pub(super) fn is_settled(&self, expr: &Expr) -> bool {
        match expr {
            Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NoneLiteral(_)
            | Expr::EllipsisLiteral(_) => true,
            Expr::Name(name) => {
                self.is_observed(expr)
                    || self.is_assigned_what_is_settled(name)
                    || self.is_sole_definition(expr)
            }
            Expr::Attribute(_) => self.is_settled_attribute(expr) || self.is_sole_definition(expr),
            // what python does not get to has no say
            Expr::BoolOp(node) => {
                let short_circuit = Truthiness::from(node.op.is_or());
                for value in &node.values {
                    if !self.is_settled(value) {
                        return false;
                    }
                    // not `truth`, which asks whether `value` is settled once more, and so for
                    // each operand inside it twice as often as for the one around it
                    if self.settled_truth(value) == short_circuit {
                        break;
                    }
                }
                true
            }
            Expr::If(node) => match self.truth(&node.test) {
                Truthiness::AlwaysTrue => self.is_settled(&node.body),
                Truthiness::AlwaysFalse => self.is_settled(&node.orelse),
                Truthiness::Ambiguous | Truthiness::Uninhabited => false,
            },
            Expr::Named(node) => self.is_settled(&node.value),
            Expr::Tuple(node) => {
                !node.is_parameter_shape
                    && node.callable_shape.is_none()
                    && node.elts.iter().all(|element| self.is_settled(element))
            }
            Expr::UnaryOp(node) => match node.op {
                ast::UnaryOp::Not => self.is_settled(&node.operand),
                ast::UnaryOp::Invert | ast::UnaryOp::UAdd | ast::UnaryOp::USub => {
                    self.is_plain_number_or_text(&node.operand) && self.is_settled(&node.operand)
                }
                _ => false,
            },
            Expr::BinOp(node) => {
                (node.op == ast::Operator::Coalesce
                    || (self.is_plain_number_or_text(&node.left)
                        && self.is_plain_number_or_text(&node.right)))
                    && self.is_settled(&node.left)
                    && self.is_settled(&node.right)
            }
            Expr::Compare(node) => {
                let source_type = self.file.file(self.db).source_type(self.db);
                let is_identity = is_identity_test(node);
                node.operands.iter().enumerate().all(|(index, operand)| {
                    // basedpython spells `isinstance` as `is`
                    if index
                        .checked_sub(1)
                        .is_some_and(|operator| node.is_type_test(operator, source_type))
                    {
                        return operand.is_none_literal_expr()
                            || self.is_enum_member(operand)
                            || (operand.is_name_expr()
                                && self.is_name_defined_once(operand)
                                && self.decides_its_instances(operand));
                    }
                    // anything else may be compared by a method of its own
                    (is_identity || self.is_plain(operand)) && self.is_settled(operand)
                })
            }
            Expr::Call(node) => {
                node.cast_kind.is_none()
                    && matches!(
                        node.func.inferred_type(&self.model),
                        Some(Type::FunctionLiteral(function)) if matches!(
                            function.known(self.db),
                            Some(
                                KnownFunction::IsInstance
                                    | KnownFunction::IsSubclass
                                    | KnownFunction::Len
                            )
                        )
                    )
                    && self.is_sole_definition(&node.func)
                    && node.arguments.keywords.is_empty()
                    && node
                        .arguments
                        .args
                        .get(1)
                        .is_none_or(|class| self.decides_its_instances(class))
                    && node
                        .arguments
                        .args
                        .iter()
                        .all(|argument| self.is_settled(argument))
            }
            _ => false,
        }
    }

    /// whether looking the attribute `expr` up runs nothing and finds something: what was seen
    /// there, a member of an enum, or what a module of python itself has whichever python it is
    pub(super) fn is_settled_attribute(&self, expr: &Expr) -> bool {
        self.is_observed(expr)
            || self.is_enum_member(expr)
            || (self.is_sole_definition(expr)
                && expr
                    .as_attribute_expr()
                    .is_some_and(|attribute| self.is_always_in_python(attribute)))
    }

    fn is_always_in_python(&self, attribute: &ast::ExprAttribute) -> bool {
        let Some(Type::ModuleLiteral(module)) = attribute.value.inferred_type(&self.model) else {
            return false;
        };
        module.module(self.db).file(self.db).is_some_and(|file| {
            let program = self.file.program(self.db);
            file.path(self.db).is_vendored_path()
                && bindings_of(
                    self.db,
                    ProgramFile::new(self.db, file, program),
                    FileScopeId::global(),
                    &attribute.attr,
                )
                .into_iter()
                .any(|definition| is_unconditional(self.db, definition))
        })
    }

    /// whether `expr` names a member of an enum by its own name, and not something that holds one
    ///
    /// two names python makes one member of are told apart by the checker unless their values are
    /// written alike, so those of an enum it may be wrong about name nothing: `A = 1` and
    /// `B = True` are the same
    fn is_enum_member(&self, expr: &Expr) -> bool {
        let Expr::Attribute(attribute) = expr else {
            return false;
        };
        expr.inferred_type(&self.model)
            .and_then(Type::as_enum_literal)
            .is_some_and(|member| {
                *member.name(self.db) == attribute.attr.id
                    && enum_metadata(self.db, member.enum_class(self.db))
                        .is_some_and(EnumMetadata::members_are_distinct)
                    && attribute.value.inferred_type(&self.model)
                        == Some(Type::ClassLiteral(member.enum_class(self.db)))
            })
            && self.is_sole_definition(&attribute.value)
    }

    /// whether the instances of `class`, or of each class in a tuple of them, are those of it and
    /// its subclasses, rather than what its metaclass says they are
    pub(super) fn decides_its_instances(&self, class: &Expr) -> bool {
        if let Expr::Tuple(classes) = class {
            return classes
                .elts
                .iter()
                .all(|class| self.decides_its_instances(class));
        }
        class.inferred_type(&self.model).is_some_and(|ty| {
            // the class of a type test is read as the type it spells, which is its instance
            let class = ty.as_nominal_instance().map_or(ty, |instance| {
                Type::ClassLiteral(instance.class_literal(self.db, &self.env))
            });
            let metaclass = class.to_meta_type(self.db, &self.env);
            [KnownClass::Type, KnownClass::EnumType]
                .into_iter()
                .any(|known| metaclass == known.to_class_literal(self.db, &self.env))
        })
    }

    /// whether the value of `expr` is of a builtin type whose comparisons are python's own
    pub(super) fn is_plain(&self, expr: &Expr) -> bool {
        if let Expr::Tuple(tuple) = expr {
            return tuple.elts.iter().all(|element| self.is_plain(element));
        }
        self.is_one_value(expr)
            || expr
                .inferred_type(&self.model)
                .is_some_and(|ty| ty.is_none(self.db) || ty.as_enum_literal().is_some())
    }

    /// whether the value of `expr` is of a builtin type whose arithmetic is python's own
    ///
    /// a member of an enum is not: `Perm.READ & Perm.WRITE` is worked out by a method of `Perm`
    pub(super) fn is_plain_number_or_text(&self, expr: &Expr) -> bool {
        self.is_plain(expr)
            && match expr {
                Expr::Tuple(tuple) => tuple
                    .elts
                    .iter()
                    .all(|element| self.is_plain_number_or_text(element)),
                _ => expr
                    .inferred_type(&self.model)
                    .is_some_and(|ty| ty.as_enum_literal().is_none()),
            }
    }

    /// whether the debugger read the place `expr` names, and nothing has run since that the
    /// place could have been changed by
    ///
    /// the value of a property is that of the read the debugger did, and the next read runs the
    /// property again
    fn is_observed(&self, expr: &Expr) -> bool {
        let index = semantic_index(self.db, self.file);
        let (Some(place), Some(file_scope)) = (
            PlaceExpr::try_from_expr(expr),
            index.try_expression_scope_id(&ast::ExprRef::from(expr)),
        ) else {
            return false;
        };
        let scope = file_scope.to_scope_id(self.db, self.file);
        let is_seeded = seeded_place(self.db, scope, PlaceExprRef::from(&place)).is_some()
            && is_at_or_below_stop_line(self.db, scope, expr.range());
        if !is_seeded {
            return false;
        }
        match expr {
            Expr::Name(name) => {
                !self.disturbed
                    || (!self.is_shared(file_scope, &name.id) && self.is_unchangeable(expr))
            }
            // what was read off one object says nothing of another put in its place
            _ => {
                let mut root = expr;
                while let Expr::Attribute(attribute) = root {
                    if !attribute
                        .value
                        .inferred_type(&self.model)
                        .is_some_and(|object| self.is_read_off(object, &attribute.attr))
                    {
                        return false;
                    }
                    root = &attribute.value;
                }
                !self.disturbed
                    && root.as_name_expr().is_some_and(|name| {
                        bindings_of(self.db, self.file, file_scope, &name.id)
                            .iter()
                            .all(|definition| {
                                self.stop.is_some_and(|stop| {
                                    definition.full_range(self.db, self.parsed).range().start()
                                        < stop
                                })
                            })
                    })
            }
        }
    }

    /// whether nothing that has the value of `expr` can make it a value of another type
    ///
    /// an object of a class written in python may be given another `__class__`
    fn is_unchangeable(&self, expr: &Expr) -> bool {
        self.is_plain(expr)
            || expr
                .inferred_type(&self.model)
                .and_then(|ty| ty.nominal_class(self.db, &self.env))
                .is_some_and(|class| {
                    builtins_module_scope(self.db, &self.env).is_some_and(|builtins| {
                        class.class_literal(self.db).file(self.db) == builtins.file(self.db)
                    })
                })
    }

    /// whether each assignment `name` can have its value from is one the walk went through, and
    /// gave it a value that was settled when it did
    fn is_assigned_what_is_settled(&self, name: &ast::ExprName) -> bool {
        let expr = ast::ExprRef::from(name);
        let index = semantic_index(self.db, self.file);
        let Some(file_scope) = index.try_expression_scope_id(&expr) else {
            return false;
        };
        if self.is_assigned_elsewhere(file_scope, &name.id)
            || (self.disturbed && self.is_shared(file_scope, &name.id))
        {
            return false;
        }

        let use_def = index.use_def_map(self.db, file_scope);
        let bindings = use_def.bindings_at_use(name.scoped_use_id(self.db, self.file));
        let predicates = bindings.predicates();
        let constraints = bindings.reachability_constraints();
        let mut is_assigned = false;
        for binding in bindings {
            let is_dead = constraints
                .evaluate(self.db, predicates, binding.reachability_constraint)
                .is_always_false();
            let assigned = match binding.binding {
                DefinitionState::Defined(definition) => self
                    .assigned_at(definition)
                    .and_then(|start| self.assigned.get(&start))
                    .map(|assigned| assigned.is_settled),
                DefinitionState::Undefined | DefinitionState::Deleted => None,
            };
            match (assigned, is_dead) {
                (Some(true), false) => is_assigned = true,
                (None, true) => {}
                // an assignment the checker rules out though the walk had to leave it open, or one
                // the walk knows nothing of
                (Some(_), _) | (None, false) => return false,
            }
        }
        is_assigned
    }

    /// where the target of the assignment that makes `definition` starts
    pub(super) fn assigned_at(&self, definition: Definition<'db>) -> Option<TextSize> {
        match definition.kind(self.db) {
            DefinitionKind::Assignment(assignment) => Some(assignment.target(self.parsed).start()),
            DefinitionKind::AnnotatedAssignment(assignment) => {
                Some(assignment.target(self.parsed).start())
            }
            DefinitionKind::NamedExpression(named) => Some(named.node(self.parsed).target.start()),
            DefinitionKind::AugmentedAssignment(assignment) => {
                Some(assignment.node(self.parsed).target.start())
            }
            _ => None,
        }
    }

    /// whether code other than that of `scope` can assign the `name` it reads
    ///
    /// what is in a module is there for every other to assign
    pub(super) fn is_shared(&self, scope: FileScopeId, name: &str) -> bool {
        !semantic_index(self.db, self.file)
            .scope(scope)
            .kind()
            .is_function_like()
            || self.is_assigned_elsewhere(scope, name)
    }

    /// whether code of another scope in this file assigns the `name` that `scope` reads
    fn is_assigned_elsewhere(&self, scope: FileScopeId, name: &str) -> bool {
        let table = semantic_index(self.db, self.file).place_table(scope);
        table
            .symbol_id(name)
            .is_none_or(|symbol| !table.symbol(symbol).is_local())
            || bindings_of(self.db, self.file, scope, name)
                .iter()
                .any(|definition| is_lazy_rebinding(self.db, *definition))
    }

    /// whether `expr` names a function, a class or a module, and the one definition of it is what
    /// the name still means when the program gets here
    pub(super) fn is_sole_definition(&self, expr: &Expr) -> bool {
        let is_definition = matches!(
            expr.inferred_type(&self.model),
            Some(Type::FunctionLiteral(_) | Type::ClassLiteral(_) | Type::ModuleLiteral(_))
        );
        if !is_definition {
            return false;
        }
        match expr {
            Expr::Name(_) => self.is_name_defined_once(expr),
            Expr::Attribute(attribute) => {
                let Some(Type::ModuleLiteral(module)) = attribute.value.inferred_type(&self.model)
                else {
                    return false;
                };
                let Some(file) = module.module(self.db).file(self.db) else {
                    return false;
                };
                let file = ProgramFile::new(self.db, file, self.file.program(self.db));
                self.is_sole_definition(&attribute.value)
                    && (file.file(self.db).is_stub(self.db)
                        || is_defined_once(
                            self.db,
                            file,
                            FileScopeId::global(),
                            attribute.attr.as_str(),
                        ))
            }
            _ => false,
        }
    }

    /// whether the name `expr` has one definition, of a function, a class or a module
    fn is_name_defined_once(&self, expr: &Expr) -> bool {
        let Expr::Name(name) = expr else {
            return false;
        };
        let index = semantic_index(self.db, self.file);
        let Some(scope) = index.try_expression_scope_id(&ast::ExprRef::from(expr)) else {
            return false;
        };
        // a name nothing here binds is a builtin
        self.binding_scope(scope, &name.id)
            .is_none_or(|scope| is_defined_once(self.db, self.file, scope, &name.id))
    }

    /// the scope whose `name` a read of it in `scope` finds, if this file binds it
    pub(super) fn binding_scope(&self, scope: FileScopeId, name: &str) -> Option<FileScopeId> {
        let index = semantic_index(self.db, self.file);
        index.visible_ancestor_scopes(scope).find_map(|(id, _)| {
            let table = index.place_table(id);
            let symbol = table.symbol(table.symbol_id(name)?);
            if symbol.is_nonlocal() {
                None
            } else if symbol.is_global() {
                Some(FileScopeId::global())
            } else {
                (symbol.is_bound() || symbol.is_declared()).then_some(id)
            }
        })
    }

    /// whether calling `callee`, of type `ty`, runs what that type says it does
    ///
    /// a function that only its body says never returns is one whose name nothing else can have
    /// got hold of: an override, a decorator, a second assignment or a caller's argument may all
    /// put a function there that does return. one declared not to return has promised it for
    /// whatever takes its place
    pub(super) fn is_certain_callee(&self, callee: &Expr, ty: Type<'db>) -> bool {
        if ty.is_callable_type() {
            return callee.is_name_expr() && self.holds(callee);
        }
        let Some(function) = called_function(self.db, ty) else {
            return false;
        };
        let is_declared = declares_its_return(self.db, function);
        if self.is_decorated(function) {
            return false;
        }
        if self.is_sole_definition(callee) {
            return true;
        }
        let Expr::Attribute(attribute) = callee else {
            return false;
        };
        // a method by its own name, and not a function some instance was given
        let definition = function
            .literal(self.db)
            .last_definition
            .definition(self.db);
        is_declared
            && self.holds(callee)
            && *function.name(self.db) == attribute.attr.id
            && semantic_index(self.db, definition.program_file(self.db))
                .scope(definition.file_scope(self.db))
                .kind()
                .is_class()
    }

    /// whether `function` has a decorator that may put something else in its place
    pub(super) fn is_decorated(&self, function: FunctionType<'db>) -> bool {
        let overload = function.literal(self.db).last_definition;
        // a stub says what is there once its decorators have run
        if overload.file(self.db).is_stub(self.db) {
            return false;
        }
        let parsed = parsed_module(self.db, overload.python_file(self.db)).load(self.db);
        let model = SemanticModel::new(self.db, overload.program_file(self.db));
        overload
            .node(self.db, overload.file(self.db), &parsed)
            .decorator_list
            .iter()
            .any(
                |decorator| match decorator.expression.inferred_type(&model) {
                    Some(Type::FunctionLiteral(decorator)) => !matches!(
                        decorator.known(self.db),
                        Some(
                            KnownFunction::Overload
                                | KnownFunction::Final
                                | KnownFunction::Override
                                | KnownFunction::AbstractMethod
                        )
                    ),
                    Some(decorator) => ![KnownClass::Staticmethod, KnownClass::Classmethod]
                        .into_iter()
                        .any(|class| decorator == class.to_class_literal(self.db, &self.env)),
                    None => true,
                },
            )
    }

    /// whether matching `pattern` comes out the way the checker says once its subject is settled
    pub(super) fn is_settled_pattern(&self, pattern: &Pattern) -> bool {
        match pattern {
            Pattern::MatchValue(node) => self.is_plain(&node.value) && self.is_settled(&node.value),
            Pattern::MatchSingleton(_) => true,
            Pattern::MatchAs(node) => node
                .pattern
                .as_deref()
                .is_none_or(|pattern| self.is_settled_pattern(pattern)),
            Pattern::MatchOr(node) => node
                .patterns
                .iter()
                .all(|pattern| self.is_settled_pattern(pattern)),
            Pattern::MatchClass(node) => {
                // the one argument these take is the value itself, and any other class looks its
                // arguments up on it
                let takes_itself = [
                    KnownClass::Bool,
                    KnownClass::Bytes,
                    KnownClass::Float,
                    KnownClass::Int,
                    KnownClass::Str,
                ]
                .into_iter()
                .any(|class| {
                    node.cls.inferred_type(&self.model)
                        == Some(class.to_class_literal(self.db, &self.env))
                });
                let arguments_match = match &*node.arguments.items {
                    [] => true,
                    [ast::PatternOrKeyword::Pattern(pattern)] => {
                        takes_itself && pattern.is_irrefutable()
                    }
                    _ => false,
                };
                arguments_match
                    && self.is_settled(&node.cls)
                    && self.decides_its_instances(&node.cls)
            }
            _ => false,
        }
    }

    /// whether making a value of type `ty`, entering it or leaving it, whichever `method` is part of, runs
    /// into a method that never returns
    pub(super) fn never_gets_past(&self, ty: Type<'db>, method: &'static str) -> bool {
        ty.member_lookup_with_policy(
            self.db,
            &self.env,
            method,
            crate::types::MemberLookupPolicy::default(),
        )
        .place
        .ignore_possibly_undefined()
        .is_some_and(|method| {
            // a constructor's return type is not what says whether it returns, so its body is read
            // for that as well
            visible_body(self.db, method).is_some_and(|(overload, is_declared)| {
                !call_end_of_body(self.db, overload, is_declared, self.stopped).may_return
            }) || (matches!(method, Type::FunctionLiteral(_) | Type::BoundMethod(_))
                && is_non_terminal_call(self.db, &self.env, method, false, Type::unknown)
                    .is_always_false())
        })
    }

    pub(super) fn is_exception(&self, ty: Type<'db>) -> bool {
        !ty.is_dynamic()
            && ty.is_subtype_of(
                self.db,
                &self.env,
                KnownClass::BaseException.to_instance(self.db, &self.env),
            )
    }
}

/// whether every operator of `node` compares by what its operands are and not by a method of theirs
pub(super) fn is_identity_test(node: &ast::ExprCompare) -> bool {
    node.ops
        .iter()
        .all(|op| matches!(op, ast::CmpOp::Is | ast::CmpOp::IsNot))
}

/// all that `name` is bound to in `scope` of `file`, by code outside it too
pub(super) fn bindings_of<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    scope: FileScopeId,
    name: &str,
) -> Vec<Definition<'db>> {
    let index = semantic_index(db, file);
    index
        .place_table(scope)
        .symbol_id(name)
        .into_iter()
        .flat_map(|symbol| {
            index
                .use_def_map(db, scope)
                .reachable_symbol_bindings(symbol)
        })
        .filter_map(|binding| binding.binding.definition())
        .collect()
}

fn is_lazy_rebinding<'db>(db: &'db dyn Db, definition: Definition<'db>) -> bool {
    matches!(
        definition.kind(db),
        DefinitionKind::NestedBindings(nested)
            if nested.execution != NestedBindingExecution::Eager
    )
}

/// whether `name` is bound once in `scope` of `file`, by a definition or by an import of what is
/// defined once itself
fn is_defined_once<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    scope: FileScopeId,
    name: &str,
) -> bool {
    let bindings = bindings_of(db, file, scope, name);
    let [definition] = *bindings else {
        return false;
    };
    // where a condition decides whether it is made, the name may be one of an outer scope, or a
    // builtin
    if made_only_for_the_checker(db, definition)
        || !is_unconditional(db, definition)
        || is_undone(db, file, name)
    {
        return false;
    }
    match definition.kind(db) {
        DefinitionKind::Function(_) | DefinitionKind::Class(_) => true,
        DefinitionKind::Import(_)
        | DefinitionKind::ImportFrom(_)
        | DefinitionKind::StarImport(_) => {
            let env = ProgramEnvironment::from_file(definition.program_file(db));
            let resolved = resolve_definition(
                db,
                &env,
                definition,
                None,
                ImportAliasResolution::ResolveAliases,
            );
            !resolved.is_empty()
                && resolved.iter().all(|resolved| match resolved {
                    ResolvedDefinition::Module(_) => true,
                    ResolvedDefinition::Definition(target) => {
                        target.file(db).is_stub(db)
                            || (matches!(
                                target.kind(db),
                                DefinitionKind::Function(_) | DefinitionKind::Class(_)
                            ) && target.file_scope(db).is_global()
                                && target.name(db).is_some_and(|name| {
                                    is_defined_once(
                                        db,
                                        target.program_file(db),
                                        FileScopeId::global(),
                                        &name,
                                    )
                                }))
                    }
                    ResolvedDefinition::FileWithRange(_) => false,
                })
        }
        _ => false,
    }
}
