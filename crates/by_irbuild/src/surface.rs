//! the basedpython surface forms this backend has no lowering for
//!
//! the compiler lowers the *basedpython* ast. nothing between the parse and here
//! rewrites it — the transpiler's passes produce the interpreted twin's python
//! and never touch the tree the lowering walks — so every marker the parser set
//! for a basedpython-only form is still on the node when a body is lowered. a
//! lowering that reads such a node by its plain-python meaning answers a
//! different program, and answers it silently:
//!
//! - `item?.value` is not `item.value`. the whole of the form is the `None`
//!   guard, and reading the attribute unconditionally raises `AttributeError`
//!   where the source asked for `None`
//! - `(name="ada", age=36)` is not the tuple `("ada", 36)`. its fields are read
//!   by name, and a plain tuple has none
//! - `def area(Rect(w, h): Rect)` binds `w` and `h` from the pattern. dropping
//!   the pattern leaves the body reading two names nothing bound
//!
//! so every marker the parser can set is decided here, in one place. a form the
//! lowering understands is named and allowed with the reason it is safe; every
//! other one declines, and the function runs from its interpreted definition —
//! which is the twin the transpiler *did* lower, and is therefore right.
//!
//! this is deliberately a decision table rather than a check spread through the
//! lowering: a marker added to the ast is meant to be answered here before it
//! can reach a body.
//!
//! **annotations are not scanned.** one is read through ty rather than lowered, so a
//! basedpython type form in one — `typeof x`, `(a: int, b: str)`, `int.() -> str`, `some T` —
//! has already been resolved to a type by the time the lowering asks, and there is nothing left
//! of the surface syntax to misread. a type expression the frame does evaluate is decided where
//! it is lowered, by [`crate::evaluated_types`]

use ruff_python_ast::visitor::{
    Visitor, walk_expr, walk_parameter, walk_pattern, walk_stmt, walk_with_item,
};
use ruff_python_ast::{
    self as ast, Expr, Parameter, Pattern, PySourceType, Stmt, TypeParam, WithItem,
};
use ruff_python_stdlib::builtins::is_python_builtin;
use ruff_python_stdlib::identifiers::is_identifier;
use ty_python_semantic::reified::{reified_class_reads, reified_type_param_names};
use ty_python_semantic::types::context_params::implicit_context_arguments;
use ty_python_semantic::types::ide_support::repeated_underscore_read_of;
use ty_python_semantic::types::repeated_underscore::RepeatedUnderscoreRead;
use ty_python_semantic::{HasType, SemanticModel};

use crate::mapper::{Decline, Lowered};
use crate::module_private::ModulePrivate;

/// whether this function's body may be lowered at all
pub(crate) fn gate_function(
    source_type: PySourceType,
    model: &SemanticModel<'_>,
    private: &ModulePrivate<'_>,
    function: &ast::StmtFunctionDef,
    decorated_at_init: bool,
) -> Lowered<()> {
    // a reified type parameter is a runtime value the *specialization step* supplies,
    // and the step is the `[int]` subscript on the function object. an emitted
    // function is not subscriptable and carries no closure to rebuild, so the
    // parameter is not merely missing — the body reads its name as a module global.
    // reification is inferred from the body as well as declared, and from what the body
    // forwards as well as what it reads, so the marker on the type parameter is not enough to
    // find it
    if let Some(first) = reified_type_param_names(source_type, function)
        .first()
        .or(model.forwarded_type_params(function).names.first())
    {
        return Err(Decline::new(format!(
            "`{first}` is a reified type parameter, and a specialization has no emitted function to rebuild"
        )));
    }
    if let Some(read) = repeated_underscore_read(model, function) {
        return Err(Decline::new(format!(
            "{}, which has no one parameter to lower it to",
            read.message()
        )));
    }
    if let Some(refused) = module_private_reference(model, private, function, decorated_at_init) {
        return Err(Decline::new(refused));
    }
    if source_type.is_basedpython()
        && let Some(refused) = read_by_type(model, function)
    {
        return Err(Decline::new(refused));
    }
    let mut scanner = Scanner { found: None };
    scanner.walk_function(function);
    scanner.into_result()
}

/// why `function` is not what its syntax alone says, where what the checker resolved something in
/// it to is what the interpreted build writes there: a name read as the enum member an expected
/// type gives it, a value converted to the type it is accepted as, an argument filled from the
/// `context` around the call, an attribute answered by the conformance of the value it is read
/// off, an operator an `extension` supplies
///
/// each is the question the transpiler asks before it writes one, so a frame that is asked all of
/// them and has none reads its names, calls and attributes as python does
fn read_by_type(model: &SemanticModel<'_>, function: &ast::StmtFunctionDef) -> Option<String> {
    struct Reads<'m, 'db> {
        model: &'m SemanticModel<'db>,
        found: Option<String>,
    }
    impl Reads<'_, '_> {
        fn refuse(&mut self, reason: impl Into<String>) {
            if self.found.is_none() {
                self.found = Some(reason.into());
            }
        }

        fn call(&mut self, call: &ast::ExprCall) {
            if !self.model.call_conversions(call).is_empty() {
                self.refuse("an argument is converted to the type it is accepted as");
            }
            if let Some(callee) = call.func.inferred_type(self.model)
                && !implicit_context_arguments(
                    self.model.db(),
                    &self.model.program_environment(),
                    self.model.file(),
                    callee,
                    call,
                )
                .is_empty()
            {
                self.refuse("an argument is filled from the `context` around the call");
            }
        }
    }
    impl<'a> Visitor<'a> for Reads<'_, '_> {
        fn visit_annotation(&mut self, _expr: &'a Expr) {}

        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            if self.found.is_some() {
                return;
            }
            if !self.model.statement_conversions(stmt).is_empty() {
                self.refuse("a value is converted to the type it is accepted as");
            }
            walk_stmt(self, stmt);
        }

        fn visit_expr(&mut self, expr: &'a Expr) {
            if self.found.is_some() {
                return;
            }
            match expr {
                Expr::Name(name) if name.ctx.is_load() => {
                    if let Some(qualifier) = self.model.context_sensitive_qualifier(name) {
                        self.refuse(format!(
                            "`{0}` is read as `{qualifier}.{0}` by the type expected of it",
                            name.id
                        ));
                    }
                }
                Expr::Attribute(attribute) => {
                    if self.model.witness_dispatch(attribute).is_some() {
                        self.refuse(format!(
                            "`{}` is answered by the conformance of what it is read off",
                            attribute.attr
                        ));
                    }
                }
                Expr::Call(call) => self.call(call),
                _ => {}
            }
            if self.model.extension_operator_info(expr).is_some() {
                self.refuse("an operator is supplied by an `extension`");
            }
            walk_expr(self, expr);
        }

        fn visit_pattern(&mut self, pattern: &'a Pattern) {
            if let Pattern::MatchAs(ast::PatternMatchAs {
                pattern: None,
                name: Some(name),
                ..
            }) = pattern
                && let Some(qualifier) = self.model.case_name_qualifier(name)
            {
                self.refuse(format!(
                    "`case {name}` matches `{qualifier}.{name}` by the type of the subject"
                ));
            }
            walk_pattern(self, pattern);
        }
    }
    let mut reads = Reads { model, found: None };
    reads.visit_parameters(&function.parameters);
    reads.visit_body(&function.body);
    reads.found
}

/// why `function` cannot reach one of the module's `private` symbols by the name the module
/// binds it under ([`ModulePrivate::bound_as`]), where some name in it reads, writes or deletes
/// one
///
/// the transpiler renames a reference ty resolves to the module scope and leaves every other
/// one as written, and a frame reads a name it does not bind from the module namespace, which
/// is the same answer wherever ty indexed the name. so a reference ty did not index is
/// refused, and so is one the lowering would look up by the name the source wrote: a symbol
/// shadowing a builtin, whose own lowering asks whether the module binds the builtin's name.
/// the decorators module init applies are asked the same, since init reads them from the
/// module namespace too. an annotation is left out, since one is read through ty rather than
/// looked up, and a soundness check spelling one asks for the name itself
fn module_private_reference(
    model: &SemanticModel<'_>,
    private: &ModulePrivate<'_>,
    function: &ast::StmtFunctionDef,
    decorated_at_init: bool,
) -> Option<String> {
    struct References<'m, 'db> {
        model: &'m SemanticModel<'db>,
        private: &'m ModulePrivate<'m>,
        minor: u8,
        refused: Option<String>,
    }
    impl References<'_, '_> {
        fn refusal(&self, name: &ast::ExprName) -> Option<String> {
            let symbol = name.id.as_str();
            if name.ctx.is_invalid() || name.range.is_empty() {
                return Some(format!(
                    "`{symbol}` names a module-level `private` symbol where the source does not \
                     spell it, which the transpiler leaves as written"
                ));
            }
            match self.model.resolves_to_module_scope(name) {
                Some(false) => None,
                None => Some(format!(
                    "`{symbol}` names a module-level `private` symbol where ty does not say which \
                     binding it reads"
                )),
                Some(true) if !self.private.decided(symbol) => Some(format!(
                    "`{symbol}` is a module-level `private` symbol, and the python the module \
                     runs does not say what name it binds it under"
                )),
                Some(true) if is_python_builtin(symbol, self.minor, false) => Some(format!(
                    "`{symbol}` is a module-level `private` symbol shadowing the builtin, which \
                     the lowering recognises by the name the source declares"
                )),
                Some(true) => None,
            }
        }
    }
    impl<'a> Visitor<'a> for References<'_, '_> {
        fn visit_annotation(&mut self, _expr: &'a Expr) {}

        fn visit_expr(&mut self, expr: &'a Expr) {
            if self.refused.is_none()
                && let Expr::Name(name) = expr
                && self.private.declares(&name.id)
            {
                self.refused = self.refusal(name);
            }
            walk_expr(self, expr);
        }
    }
    if private.is_empty() {
        return None;
    }
    let mut references = References {
        model,
        private,
        minor: model.program_file().python_version(model.db()).minor,
        refused: None,
    };
    // a nested function's decorators are read by the frame its `def` stands in, which is
    // asked about them itself
    if decorated_at_init {
        for decorator in &function.decorator_list {
            references.visit_decorator(decorator);
        }
    }
    references.visit_parameters(&function.parameters);
    references.visit_body(&function.body);
    references.refused
}

/// the first read of `_` in `function` that may read one of a parameter list's repeated
/// `_`s — ty's answer, the one it reports and the transpiler refuses, so a module that
/// reaches the lowering through a transpiled build never holds one
///
/// python binds `_` to the first of the parameters and ty to the last, so such a read has
/// no one meaning. a read that only a rebinding of `_` reaches reads that rebinding, and
/// `del _` takes no value, so neither is one
fn repeated_underscore_read(
    model: &SemanticModel<'_>,
    function: &ast::StmtFunctionDef,
) -> Option<RepeatedUnderscoreRead> {
    struct Reads<'m, 'db> {
        model: &'m SemanticModel<'db>,
        found: Option<RepeatedUnderscoreRead>,
    }
    impl Reads<'_, '_> {
        fn ask(&mut self, name: &ast::ExprName) {
            if self.found.is_none() && name.id == "_" {
                self.found = repeated_underscore_read_of(self.model, name);
            }
        }
    }
    impl<'a> Visitor<'a> for Reads<'_, '_> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            // `_ += 1` reads `_` before it binds it
            if let Stmt::AugAssign(node) = stmt
                && let Expr::Name(name) = node.target.as_ref()
            {
                self.ask(name);
            }
            walk_stmt(self, stmt);
        }

        fn visit_expr(&mut self, expr: &'a Expr) {
            if let Expr::Name(name) = expr
                && name.ctx.is_load()
            {
                self.ask(name);
            }
            walk_expr(self, expr);
        }
    }
    let mut reads = Reads { model, found: None };
    reads.visit_body(&function.body);
    reads.found
}

/// whether this class may be lowered at all
pub(crate) fn gate_class(source_type: PySourceType, class: &ast::StmtClassDef) -> Lowered<()> {
    // a reified *class* parameter is read off the instance, which means the
    // specialization `Box[int]` has to build a memoized subclass carrying the type
    // argument. an emitted class refuses to be a base, so there is nowhere to put one
    if let Some(first) = reified_class_reads(source_type, class).names.first() {
        return Err(Decline::new(format!(
            "`{first}` is a reified type parameter, and an emitted class cannot carry the type argument a specialization builds"
        )));
    }
    let mut scanner = Scanner { found: None };
    scanner.walk_class(class);
    scanner.into_result()
}

struct Scanner {
    /// the first form with no lowering, and why it has none
    found: Option<String>,
}

impl Scanner {
    fn into_result(self) -> Lowered<()> {
        match self.found {
            Some(reason) => Err(Decline::new(reason)),
            None => Ok(()),
        }
    }

    fn refuse(&mut self, reason: impl Into<String>) {
        if self.found.is_none() {
            self.found = Some(reason.into());
        }
    }

    /// the parts of a `def` the walker reaches — `walk_stmt`'s `FunctionDef` arm,
    /// reached without a `Stmt` to hold the node. the return annotation is left out
    /// for the reason the module docs give
    fn walk_function(&mut self, function: &ast::StmtFunctionDef) {
        for decorator in &function.decorator_list {
            self.visit_decorator(decorator);
        }
        if let Some(type_params) = function.type_params.as_deref() {
            self.visit_type_params(type_params);
        }
        self.visit_parameters(&function.parameters);
        self.visit_body(&function.body);
    }

    /// the same for a `class`, whose body carries its methods
    fn walk_class(&mut self, class: &ast::StmtClassDef) {
        for decorator in &class.decorator_list {
            self.visit_decorator(decorator);
        }
        if let Some(type_params) = class.type_params.as_deref() {
            self.visit_type_params(type_params);
        }
        if let Some(arguments) = class.arguments.as_deref() {
            self.visit_arguments(arguments);
        }
        self.visit_body(&class.body);
    }
}

impl<'a> Visitor<'a> for Scanner {
    /// a type expression is resolved by ty, never lowered — see the module docs
    fn visit_annotation(&mut self, _expr: &'a Expr) {}

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if self.found.is_some() {
            return;
        }
        match stmt {
            // `if let P := subject:` matches a pattern and binds its captures. read as
            // an ordinary `if`, the subject becomes the condition and every capture the
            // body reads is an unbound name
            Stmt::If(node) if node.pattern.is_some() => {
                self.refuse("an `if let` pattern binds the names its body reads");
            }
            // `for P in xs:` and `let P := v` are lowered — both bind the pattern from
            // the value the way a single-case `match` does, which is the shape the
            // transpiler writes them as. an `if let` is not: it is a *condition* as
            // well as a binding, and the pattern's captures have to reach the clause
            // bodies rather than the statement after
            //
            // `break <value>` yields out of a loop being used as an expression, which
            // is the statement-expression form and is declined with it
            Stmt::Break(node) if node.value.is_some() => {
                self.refuse(
                    "a `break` that yields a value belongs to a loop used as an expression",
                );
            }
            // a decorator on a binding replaces what the name holds
            Stmt::Assign(node) if !node.decorator_list.is_empty() => {
                self.refuse("a decorator on a binding replaces the value the name holds");
            }
            Stmt::AnnAssign(node) if !node.decorator_list.is_empty() => {
                self.refuse("a decorator on a binding replaces the value the name holds");
            }
            // `context x: T = …` declares a value later calls are filled from
            Stmt::AnnAssign(node) if node.is_context => {
                self.refuse("a `context` declaration is read by the call sites it fills");
            }
            // `from x export y` re-exports as well as binds
            Stmt::ImportFrom(node) if node.is_export => {
                self.refuse(
                    "`from … export …` binds and re-exports, and only the module body does that",
                );
            }
            // a trailing-lambda block is an *argument* to the call above it, not a
            // definition standing in the body
            Stmt::FunctionDef(node) if node.is_trailing_lambda => {
                self.refuse("a trailing-lambda block is an argument to the call it follows");
            }
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.found.is_some() {
            return;
        }
        match expr {
            // `a?.b` answers `None` for a `None` receiver. reading the attribute
            // unconditionally raises where the source asked for `None`
            Expr::Attribute(node) if node.optional => {
                self.refuse(
                    "`?.` answers `None` for a `None` receiver, and nothing here guards it",
                );
            }
            // `p.1` indexes a tuple by position. the name is a number, so the dynamic
            // attribute read it lowers to can never find it
            Expr::Attribute(node) if !is_identifier(node.attr.as_str()) => {
                self.refuse("a positional tuple index is not an attribute name");
            }
            // `v cast! T` / `v cast? T` are checks, not calls
            Expr::Call(node) if node.cast_kind.is_some() => {
                self.refuse("a checked cast tests its value rather than calling it");
            }
            // `tag"…"` passes the literal to `tag` as a template
            Expr::Call(node) if node.is_string_tag => {
                self.refuse("a custom string tag is called with a template, not with the string");
            }
            // `(name="ada", age=36)` is read by field name
            Expr::Tuple(node) if node.is_anon_named_tuple_value => {
                self.refuse("an anonymous named tuple is read by field name, and a tuple has none");
            }
            // the remaining tuple markers are type forms, and a type expression is
            // never lowered — one reaching a value position is a form with no meaning
            // here at all
            Expr::Tuple(node)
                if node.is_anon_named_tuple
                    || node.is_parameter_shape
                    || node.callable_shape.is_some() =>
            {
                self.refuse("a callable-parameter or named-tuple type stands in a value position");
            }
            Expr::Subscript(node) if node.is_typeof || node.is_type_decoration => {
                self.refuse("a `typeof` or decorated type stands in a value position");
            }
            // the postfix `?` / `!` / `^` operators, the `??` / `?` infix ones and a type test
            // are declined by the lowerings of those themselves, which name what they refused
            _ => {}
        }
        walk_expr(self, expr);
    }

    fn visit_parameter(&mut self, parameter: &'a Parameter) {
        if self.found.is_some() {
            return;
        }
        // `def area(Rect(w, h): Rect)` binds `w` and `h` from the pattern. the
        // parameter itself is a synthetic name the body never reads
        if parameter.pattern.is_some() {
            self.refuse("a destructuring parameter binds the names the body reads");
        }
        // `context b: str` is filled from the call site, and a call with no argument
        // for it is declined there; `some T` is a type-only hole
        walk_parameter(self, parameter);
    }

    fn visit_with_item(&mut self, with_item: &'a WithItem) {
        if self.found.is_some() {
            return;
        }
        if with_item.pattern.is_some() {
            self.refuse("a destructuring `with` item binds the names the body reads");
        }
        walk_with_item(self, with_item);
    }

    fn visit_type_param(&mut self, type_param: &'a TypeParam) {
        if self.found.is_some() {
            return;
        }
        // a declared `reified` parameter is reified whether or not the body reads it.
        // an inferred one is found by the queries above, which see the whole body
        let declared = match type_param {
            TypeParam::TypeVar(node) => node.is_reified,
            TypeParam::TypeVarTuple(node) => node.is_reified,
            TypeParam::ParamSpec(node) => node.is_reified,
        };
        if declared {
            self.refuse("a `reified` type parameter is supplied by a specialization step");
        }
        // and no walk: every other part of a type parameter — a bound, a bound range, a
        // type mapping, a variance keyword, a `some` hole, a pep 696 default — is a type
        // expression ty reads and nothing the body runs, so it is left alone for the
        // reason the module docs give for an annotation
    }
}
