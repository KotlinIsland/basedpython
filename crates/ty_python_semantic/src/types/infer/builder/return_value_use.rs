//! basedpython: a call whose result is thrown away.
//!
//! A call on a line of its own keeps only what the call did on the way to its
//! answer, and discards the answer. For most functions that is a mistake —
//! `text.strip()` on its own line looks like it strips `text`, and strips
//! nothing — so basedpython reports it, in the same spirit as kotlin's
//! return-value checker.
//!
//! Some results genuinely are optional: `list.pop()` called to shorten a list,
//! a fluent method returning `self`, a cache primed for its side effect. Those
//! declarations say so with `@ignorable_return_value`, and a member of a class
//! that says so says otherwise with `@must_use_return_value`; the settings say
//! the same of declarations nobody can decorate, see
//! [`return_value_markers`](crate::types::return_value_markers). pytest documents
//! calling `request.getfixturevalue(...)` to set a fixture up, which its
//! declaration does not say, and django marks the methods that change the
//! database (`create()`, `update()`, `delete()`) with `alters_data`, which no
//! stub can say.
//!
//! A callee that hands back what it was given — `def fixed[T](arg: T) -> T` —
//! throws nothing away of its own when its result is: what is lost is whatever
//! the argument was, so the discard is judged by the argument instead.

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast as ast;
use ty_module_resolver::ModuleName;
use ty_python_core::ProgramFile;
use ty_python_core::definition::DefinitionKind;

use crate::Db;
use crate::semantic_model::{HasType, SemanticModel};
use crate::types::call::CallArguments;
use crate::types::call::bind::{ForwardedArgument, ForwardedSource};
use crate::types::class::ClassType;
use crate::types::constraints::ConstraintSetBuilder;
use crate::types::dedicated::{django, pytest};
use crate::types::definition_resolution::{ImportAliasResolution, ResolvedDefinition};
use crate::types::diagnostic::UNUSED_RETURN_VALUE;
use crate::types::ide_support::definitions_for_name;
use crate::types::infer::TypeInferenceBuilder;
use crate::types::return_value_markers::{
    CalleeDeclaration, ConfiguredMarkers, DiscardedResult, ReturnValueMarker, callee_marker,
    configured_markers, resolve_marked_declaration,
};
use crate::types::{CallError, ProgramEnvironment, Type, TypeContext};

/// The call an expression statement discards the result of, if it is one.
///
/// `await f()` is one call, not two: the coroutine `f()` builds is what the
/// `await` consumes, and the value that reaches the end of the statement — the
/// one being discarded — is what the awaited coroutine returned.
fn discarded_call(value: &ast::Expr) -> Option<&ast::ExprCall> {
    match value {
        ast::Expr::Call(call) => Some(call),
        ast::Expr::Await(await_expression) => await_expression.value.as_call_expr(),
        _ => None,
    }
}

/// A discarded result someone has to answer for: the callee whose declaration
/// would have to say it may be thrown away.
#[derive(Debug, Clone, Copy)]
struct LostResult<'db, 'ast> {
    /// the callee as written: a call's callee, or a callable handed to a callee
    /// that hands back what calling it returns
    callee_expression: &'ast ast::Expr,
    callee: Type<'db>,
    /// how the discarded call handed back what `callee` produced, when it was
    /// not a call to `callee` itself
    forwarded: Option<Forwarded>,
}

/// How a discarded call handed back a value something else produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Forwarded {
    /// one of its arguments
    Argument,
    /// what calling one of its arguments returned
    Called,
    /// its receiver
    Receiver,
}

/// What is lost by throwing away a value.
enum Discard<'db, 'ast> {
    /// nothing: the value is still held by something else, or was declared
    /// as fine to drop
    Kept,
    /// a value made for this one use, which no declaration answers for
    Fresh,
    Lost(LostResult<'db, 'ast>),
}

/// Judges the discards of one scope's expressions.
struct DiscardJudge<'db, 'a> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    file: File,
    configured: &'a ConfiguredMarkers<'db>,
    expression_type: &'a dyn Fn(&ast::Expr) -> Option<Type<'db>>,
}

impl<'db> DiscardJudge<'db, '_> {
    fn ty(&self, expression: &ast::Expr) -> Type<'db> {
        (self.expression_type)(expression).unwrap_or_else(Type::unknown)
    }

    /// Who answers for throwing away the result of `call`, if anyone does.
    fn lost_call_result<'ast>(&self, call: &'ast ast::ExprCall) -> Option<LostResult<'db, 'ast>> {
        match self.call(call) {
            Discard::Lost(lost) => Some(lost),
            Discard::Kept | Discard::Fresh => None,
        }
    }

    fn call<'ast>(&self, call: &'ast ast::ExprCall) -> Discard<'db, 'ast> {
        let db = self.db;
        let callee = self.ty(&call.func);
        let lost = Discard::Lost(LostResult {
            callee_expression: &call.func,
            callee,
            forwarded: None,
        });
        match callee_marker(db, callee, self.configured) {
            Some(ReturnValueMarker::MustUse) => return lost,
            Some(ReturnValueMarker::Ignorable) => return Discard::Kept,
            None => {}
        }
        if pytest::is_getfixturevalue(db, self.env, callee)
            || django::alters_data_call(db, self.env, callee)
        {
            return Discard::Kept;
        }
        // a callee with no declaration behind it, the callable a decorator returns among them,
        // has nowhere a `@must_use_return_value` could be read from, so what it is passed is
        // no evidence that it hands it back
        if CalleeDeclaration::of(db, callee).is_none() {
            return lost;
        }
        let Some(sources) = self.forwarded_sources(call, callee) else {
            return lost;
        };
        for source in sources {
            match self.source(call, source) {
                Discard::Kept => {}
                // a value nothing else holds is lost to whoever discarded the call
                // that handed it back
                Discard::Fresh => return lost,
                Discard::Lost(inner) => {
                    let forwarded = match source.argument {
                        ForwardedArgument::Receiver => Forwarded::Receiver,
                        ForwardedArgument::Argument(_) if source.called => Forwarded::Called,
                        ForwardedArgument::Argument(_) => Forwarded::Argument,
                    };
                    return Discard::Lost(LostResult {
                        forwarded: Some(forwarded),
                        ..inner
                    });
                }
            }
        }
        Discard::Kept
    }

    /// The arguments `call` hands its result back from, bound as the call binds them.
    fn forwarded_sources(
        &self,
        call: &ast::ExprCall,
        callee: Type<'db>,
    ) -> Option<Vec<ForwardedSource>> {
        let db = self.db;
        let env = self.env;
        let bindings = callee.bindings(db, env);
        if !bindings.may_forward_result() {
            return None;
        }
        let arguments =
            CallArguments::from_arguments_typed(self.file, &call.arguments, |expression| {
                (self.expression_type)(expression)
            });
        let bindings = bindings
            .match_parameters(db, env, &arguments)
            .check_types(
                db,
                env,
                &ConstraintSetBuilder::new(),
                &arguments,
                TypeContext::default(),
                &[],
            )
            .unwrap_or_else(CallError::into_bindings);
        bindings.forwarded_result_sources(db, env)
    }

    fn source<'ast>(
        &self,
        call: &'ast ast::ExprCall,
        source: ForwardedSource,
    ) -> Discard<'db, 'ast> {
        let argument = match source.argument {
            // the receiver is what the callee was reached through, and a bound
            // method that was not looked up here holds its receiver itself
            ForwardedArgument::Receiver => match call.func.as_ref() {
                ast::Expr::Attribute(attribute) => attribute.value.as_ref(),
                func => func,
            },
            ForwardedArgument::Argument(index) => {
                let Some(argument) = call.arguments.iter_source_order().nth(index) else {
                    return Discard::Fresh;
                };
                argument.value()
            }
        };
        if source.called {
            self.called_value(argument)
        } else {
            self.value(argument)
        }
    }

    /// What is lost by throwing away the value of `expression`.
    fn value<'ast>(&self, expression: &'ast ast::Expr) -> Discard<'db, 'ast> {
        match expression {
            // a value read from somewhere is still there, and one a walrus binds
            // is held by its target
            ast::Expr::Name(_) | ast::Expr::Attribute(_) | ast::Expr::Named(_) => Discard::Kept,
            // an unpacked argument stands for the values it unpacks
            ast::Expr::Starred(starred) => self.value(&starred.value),
            expression => match discarded_call(expression) {
                Some(_) if discards_nothing(self.db, self.env, self.ty(expression)) => {
                    Discard::Kept
                }
                Some(call) => self.call(call),
                None => Discard::Fresh,
            },
        }
    }

    /// What is lost by throwing away what calling the value of `expression` returns.
    fn called_value<'ast>(&self, expression: &'ast ast::Expr) -> Discard<'db, 'ast> {
        // a lambda returns what its body evaluates to
        if let ast::Expr::Lambda(lambda) = expression {
            return self.value(&lambda.body);
        }
        let callee = self.ty(expression);
        match callee_marker(self.db, callee, self.configured) {
            Some(ReturnValueMarker::Ignorable) => Discard::Kept,
            Some(ReturnValueMarker::MustUse) | None => Discard::Lost(LostResult {
                callee_expression: expression,
                callee,
                forwarded: None,
            }),
        }
    }
}

/// Whether throwing away a value of type `ty` throws nothing away.
///
/// `None` is the answer of a function that has no answer, so discarding it discards nothing, and
/// `Never` is the answer of a call that never comes back. A gradual result is not known to be
/// anything at all, so nothing is known to have been discarded — which holds just as much for a
/// gradual result with a `None` in it, the shape a call on an untyped receiver answers with
/// (`Path.mkdir` reached through an unannotated path is `Any | None`). The most specific fully
/// static form the result could take covers all of those at once: when even that carries no
/// value, there is nothing to report. A call on a type parameter (`T.method()`) reads as what the
/// bound's member returns, as it does everywhere but under specialization.
fn discards_nothing<'db>(db: &'db dyn Db, env: &ProgramEnvironment<'db>, ty: Type<'db>) -> bool {
    let discarded = ty.reduce_deferred(db, env).bottom_materialization(db, env);
    discarded.is_none(db) || discarded.is_never()
}

/// What the thing being called is called, where it has a name worth printing.
fn callee_name<'db>(db: &'db dyn Db, callee: Type<'db>) -> Option<&'db str> {
    match callee {
        Type::FunctionLiteral(function) => function.written_name(db).map(ast::name::Name::as_str),
        Type::BoundMethod(bound) => bound
            .function(db)?
            .written_name(db)
            .map(ast::name::Name::as_str),
        Type::ClassLiteral(class) => Some(class.name(db)),
        Type::GenericAlias(alias) => Some(ClassType::Generic(alias).class_literal(db).name(db)),
        _ => None,
    }
}

/// basedpython: the declaration that answers for the result `statement`, an expression statement
/// of `file`, throws away, when `unused-return-value` reports it: the declaration its diagnostic
/// asks to be marked `@ignorable_return_value`.
///
/// `None` for a statement that throws nothing away a declaration answers for, and for one whose
/// callee is not a function, a method or a class.
pub fn discarded_result<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    statement: &ast::StmtExpr,
) -> Option<DiscardedResult<'db>> {
    let model = SemanticModel::new(db, file);
    let env = ProgramEnvironment::from_file(file);
    let call = discarded_call(&statement.value)?;
    let expression_type = |expression: &ast::Expr| expression.inferred_type(&model);
    let judge = DiscardJudge {
        db,
        env: &env,
        file: file.file(db),
        configured: configured_markers(db, file),
        expression_type: &expression_type,
    };
    let lost = judge.lost_call_result(call)?;
    // marking a must-use declaration ignorable leaves it reported
    if callee_marker(db, lost.callee, judge.configured) == Some(ReturnValueMarker::MustUse) {
        return None;
    }
    let declaration = CalleeDeclaration::of(db, lost.callee)?;
    let listed_name = imported_name(&model, lost.callee_expression)
        .into_iter()
        .chain(std::iter::once(declaration.qualified_name(db)))
        .find(|name| {
            resolve_marked_declaration(db, &env, name)
                .is_some_and(|marked| declaration.is(db, marked))
        });
    Some(DiscardedResult {
        declaration,
        listed_name,
    })
}

/// The dotted name `callee` reaches what it names by, through the import that binds the name it
/// starts with: `requests.post` for `requests.post` under `import requests`, and for `post`
/// under `from requests import post as post`.
fn imported_name(model: &SemanticModel<'_>, callee: &ast::Expr) -> Option<String> {
    let db = model.db();
    let mut attributes = Vec::new();
    let mut root = callee;
    while let ast::Expr::Attribute(attribute) = root {
        attributes.push(attribute.attr.as_str());
        root = &attribute.value;
        // the setting names a declaration through the modules and classes declaring it, which
        // a name reached through an instance is not
        if !matches!(
            root.inferred_type(model),
            Some(Type::ModuleLiteral(_) | Type::ClassLiteral(_) | Type::GenericAlias(_))
        ) {
            return None;
        }
    }
    let ast::Expr::Name(name) = root else {
        return None;
    };
    let joined = |imported: &str| {
        std::iter::once(imported)
            .chain(attributes.iter().rev().copied())
            .collect::<Vec<_>>()
            .join(".")
    };
    // a module is named by its own name, however the import that binds it spelled it
    if let Some(Type::ModuleLiteral(module)) = root.inferred_type(model) {
        return Some(joined(module.module(db).name(db)));
    }
    let definitions = definitions_for_name(
        model,
        name.id.as_str(),
        root.into(),
        ImportAliasResolution::PreserveAliases,
    );
    let [ResolvedDefinition::Definition(definition)] = definitions.as_slice() else {
        return None;
    };
    let file = definition.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let DefinitionKind::ImportFrom(import) = definition.kind(db) else {
        return None;
    };
    let from =
        ModuleName::from_import_statement(db, file.as_importing_file(db), import.import(&module))
            .ok()?;
    Some(joined(&format!("{from}.{}", import.alias(&module).name)))
}

impl<'db> TypeInferenceBuilder<'db, '_> {
    /// Report an expression statement that drops the result of a call.
    ///
    /// `result` is the type of the whole statement expression, which for
    /// `await f()` is what the coroutine resolved to rather than the coroutine.
    /// An unawaited coroutine never reaches here: a missing `await` is
    /// `unused-coroutine`'s to report.
    pub(super) fn check_unused_return_value(&mut self, value: &ast::Expr, result: Type<'db>) {
        if !self.context.is_lint_enabled(&UNUSED_RETURN_VALUE) {
            return;
        }
        let db = self.db();
        let env = self.program_environment();
        if discards_nothing(db, env, result) {
            return;
        }
        let Some(call) = discarded_call(value) else {
            return;
        };

        let configured = configured_markers(db, self.program_file());
        let expression_type = |expression: &ast::Expr| self.try_expression_type(expression);
        let judge = DiscardJudge {
            db,
            env,
            file: self.file(),
            configured,
            expression_type: &expression_type,
        };
        let Some(lost) = judge.lost_call_result(call) else {
            return;
        };

        let Some(builder) = self.context.report_lint(&UNUSED_RETURN_VALUE, value) else {
            return;
        };
        let mut diagnostic = builder.into_diagnostic("The result of this call is unused");
        let outer = self.expression_type(&call.func);
        match callee_name(db, outer) {
            Some(name) => diagnostic.info(format_args!(
                "`{name}` returns `{}`",
                result.display(db, env)
            )),
            None => diagnostic.info(format_args!(
                "the call returns `{}`",
                result.display(db, env)
            )),
        }
        let decisive = callee_name(db, lost.callee);
        if let Some(forwarded) = lost.forwarded
            && let Some(outer) = callee_name(db, outer)
        {
            let given = match forwarded {
                Forwarded::Argument => "what it is passed",
                Forwarded::Called => "what calling what it is passed returns",
                Forwarded::Receiver => "its receiver",
            };
            match decisive {
                Some(inner) => diagnostic.info(format_args!(
                    "`{outer}` returns {given}, here the result of `{inner}`"
                )),
                None => diagnostic.info(format_args!("`{outer}` returns {given}")),
            }
        }
        // a declaration marked must-use is reported however it is also marked ignorable, so
        // there is nothing to suggest. one of the project's own can be decorated where it is
        // written, and one of a package or the standard library can only be named in the
        // settings
        let must_use =
            callee_marker(db, lost.callee, configured) == Some(ReturnValueMarker::MustUse);
        match CalleeDeclaration::of(db, lost.callee) {
            _ if must_use => {}
            Some(declaration) if !declaration.is_first_party(db) => {
                diagnostic.help(format_args!(
                    "List `{}` in the `ignorable-return-value` setting if discarding its result is expected",
                    declaration.qualified_name(db)
                ));
            }
            _ if let Some(name) = decisive => {
                diagnostic.help(format_args!(
                    "Decorate `{name}` with `@ignorable_return_value` if discarding its result is expected"
                ));
            }
            _ => {}
        }
    }
}
