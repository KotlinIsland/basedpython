//! dedicated playwright support: the mistakes playwright's types let through
//!
//! playwright ships inline types, so most of its api checks like any other. what its types can't
//! say is reported here: an assertion that reads the page once where `expect` waits for it, an
//! `expect` assertion that is never called, a selector that can't be parsed, the sync api in a
//! coroutine, and two pytest plugins that can't be installed together. see
//! `docs/basedpython/frameworks/playwright.md`
//!
//! a class or function is playwright's by the module that defines it, never by what it is
//! imported as

mod selector;

use ruff_db::source::source_text;
use ruff_diagnostics::{Edit, Fix};
use ruff_python_ast as ast;
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{DistributionName, ModuleName, distribution_index, file_to_module};
use ty_python_core::ProgramFile;
use ty_python_core::scope::NodeWithScopeKind;

use crate::Db;
use crate::importer::ImportRequest;
use crate::types::context::InferContext;
use crate::types::diagnostic::{
    CONFLICTING_PLAYWRIGHT_PLUGINS, INVALID_PLAYWRIGHT_SELECTOR, NON_RETRYING_ASSERTION,
    PLAYWRIGHT_SYNC_API_IN_ASYNC, UNCALLED_ASSERTION,
};
use crate::types::literal::LiteralValueTypeKind;
use crate::types::{ClassBase, KnownClass, ProgramEnvironment, Type};

/// one of playwright's two apis, whose classes have the same names
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Api {
    Sync,
    Async,
}

impl Api {
    const fn module(self) -> &'static str {
        match self {
            Self::Sync => "playwright.sync_api",
            Self::Async => "playwright.async_api",
        }
    }

    /// the api `file` is part of
    fn of_file(db: &dyn Db, file: ProgramFile<'_>) -> Option<Self> {
        let module = file_to_module(db, file.resolver_file(db))?;
        let mut components = module.name(db).components();
        if components.next() != Some("playwright") {
            return None;
        }
        match components.next() {
            Some("sync_api") => Some(Self::Sync),
            Some("async_api") => Some(Self::Async),
            _ => None,
        }
    }
}

/// the api and the name of the playwright class `ty` is an instance of, or of a subclass of
fn playwright_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<(Api, &'db str)> {
    ty.nominal_class(db, env)?
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find_map(|class| {
            let class = class.class_literal(db);
            Some((
                Api::of_file(db, class.program_file(db))?,
                class.name(db).as_str(),
            ))
        })
}

/// whether the `member` that `ty`, an instance of a playwright class, has is playwright's own. a
/// subclass can override one, and what it does then is its own affair
pub(crate) fn is_playwrights_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    member: &str,
) -> bool {
    ty.nominal_class(db, env)
        .into_iter()
        .flat_map(|class| class.iter_mro(db))
        .filter_map(ClassBase::into_class)
        .find(|class| !class.own_class_member(db, env, None, member).is_undefined())
        .is_some_and(|class| Api::of_file(db, class.class_literal(db).program_file(db)).is_some())
}

/// what playwright's locators are found from and through
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaywrightObject {
    Page,
    Locator,
    FrameLocator,
}

/// which of the objects a locator is written with `ty` is
pub(crate) fn playwright_object<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<PlaywrightObject> {
    match playwright_class(db, env, ty)?.1 {
        "Page" => Some(PlaywrightObject::Page),
        "Locator" => Some(PlaywrightObject::Locator),
        "FrameLocator" => Some(PlaywrightObject::FrameLocator),
        _ => None,
    }
}

/// a read of what a page shows now, and the assertion that waits for it
struct Read<'ast> {
    api: Api,
    /// the locator or page that is read
    subject: &'ast ast::Expr,
    /// the method or property that reads it
    member: &'ast str,
    /// the call that reads it, `None` for a property
    call: Option<&'ast ast::ExprCall>,
}

impl<'ast> Read<'ast> {
    /// the read `expression` is, awaited or not
    fn of<'db>(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        expression: &'ast ast::Expr,
        expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    ) -> Option<Self> {
        let read = match expression {
            ast::Expr::Await(awaited) => &*awaited.value,
            _ => expression,
        };
        let (attribute, call) = match read {
            ast::Expr::Call(call) => (call.func.as_attribute_expr()?, Some(call)),
            ast::Expr::Attribute(attribute) => (attribute, None),
            _ => return None,
        };
        let member = attribute.attr.as_str();
        let subject = expression_type(&attribute.value)?;
        let (api, class) = playwright_class(db, env, subject)?;
        let is_read = match class {
            "Locator" => {
                call.is_some()
                    && (state_assertion(member).is_some() || value_assertion(member).is_some())
            }
            "Page" => match member {
                "title" => call.is_some(),
                "url" => call.is_none(),
                _ => false,
            },
            _ => false,
        };
        // a coroutine that isn't awaited is always true, which is another mistake
        let is_awaited = expression.is_await_expr();
        let is_read = is_read
            && (call.is_none() || is_awaited == (api == Api::Async))
            && is_playwrights_member(db, env, subject, member);
        is_read.then_some(Self {
            api,
            subject: &attribute.value,
            member,
            call,
        })
    }
}

/// what follows `to_` in the assertion that waits for what the `Locator` method `member`, which
/// returns a `bool`, reads
fn state_assertion(member: &str) -> Option<&'static str> {
    Some(match member {
        "is_visible" => "be_visible",
        "is_hidden" => "be_hidden",
        "is_enabled" => "be_enabled",
        "is_disabled" => "be_disabled",
        "is_checked" => "be_checked",
        "is_editable" => "be_editable",
        _ => return None,
    })
}

/// what follows `to_` in the assertion that waits for the value `member` of a `Locator` or a
/// `Page` reads
fn value_assertion(member: &str) -> Option<&'static str> {
    Some(match member {
        "count" => "have_count",
        "text_content" | "inner_text" | "all_text_contents" | "all_inner_texts" => "have_text",
        "input_value" => "have_value",
        "get_attribute" => "have_attribute",
        "title" => "have_title",
        "url" => "have_url",
        _ => return None,
    })
}

/// reports `assert locator.is_visible()` and its like, which reads the page once, where
/// `expect(locator).to_be_visible()` waits for it to be so
pub(in crate::types) fn check_assert<'db>(
    context: &InferContext<'db, '_>,
    assert: &ast::StmtAssert,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) {
    if !context.is_lint_enabled(&NON_RETRYING_ASSERTION) {
        return;
    }
    let db = context.db();
    let env = context.program_environment();
    let read = |expression| Read::of(db, env, expression, expression_type);

    let (condition, is_negated) = match &*assert.test {
        ast::Expr::UnaryOp(ast::ExprUnaryOp {
            op: ast::UnaryOp::Not,
            operand,
            ..
        }) => (&**operand, true),
        condition => (condition, false),
    };
    // the value the page is compared with, for the assertion that takes it as it is
    let (read, assertion, is_negated, expected) = match condition {
        ast::Expr::Compare(compare) => {
            let ([op], [left, right]) = (&*compare.ops, &*compare.operands) else {
                return;
            };
            match op {
                ast::CmpOp::Eq | ast::CmpOp::NotEq => {
                    let Some((read, expected)) = read(left)
                        .map(|read| (read, right))
                        .or_else(|| read(right).map(|read| (read, left)))
                    else {
                        return;
                    };
                    let Some(assertion) = value_assertion(read.member) else {
                        return;
                    };
                    // no assertion takes the `None` of an attribute that is missing
                    if expression_type(expected).is_some_and(|ty| ty.is_none(db)) {
                        return;
                    }
                    let is_negated = is_negated != (*op == ast::CmpOp::NotEq);
                    // the other assertions don't compare as `==` does: `to_have_text` takes runs
                    // of whitespace as one space, and `to_have_url` a pattern
                    let expected = (read.member == "count").then_some(expected);
                    (read, assertion, is_negated, expected)
                }
                ast::CmpOp::In | ast::CmpOp::NotIn => {
                    let Some(read) = read(right) else { return };
                    if !matches!(read.member, "text_content" | "inner_text") {
                        return;
                    }
                    let is_negated = is_negated != (*op == ast::CmpOp::NotIn);
                    (read, "contain_text", is_negated, None)
                }
                _ => return,
            }
        }
        _ => {
            let Some(read) = read(condition) else { return };
            let Some(assertion) = state_assertion(read.member) else {
                return;
            };
            (read, assertion, is_negated, None)
        }
    };

    let Some(builder) = context.report_lint(&NON_RETRYING_ASSERTION, &*assert.test) else {
        return;
    };
    let not = if is_negated { "not_" } else { "" };
    let assertion = format!("{not}to_{assertion}");
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`{}` reads the page once, and does not wait for it to change",
        read.member
    ));
    diagnostic.help(format_args!(
        "`expect(...).{assertion}(...)` waits until it holds"
    ));

    // what the read was given, the assertion's own message and a comment in it have no place that
    // is the same
    let is_state = state_assertion(read.member).is_some();
    if !(is_state || expected.is_some())
        || assert.msg.is_some()
        || read.call.is_none_or(|call| !call.arguments.is_empty())
        || context
            .module()
            .tokens(db)
            .in_range(assert.range())
            .iter()
            .any(|token| token.kind().is_comment())
    {
        return;
    }
    // `to_have_count` refuses all but a whole number, and a `yield` is no argument without the
    // parentheses around it
    let is_yield = |expression: &ast::Expr| {
        matches!(expression, ast::Expr::Yield(_) | ast::Expr::YieldFrom(_))
    };
    if is_yield(read.subject)
        || expected.is_some_and(|expected| {
            is_yield(expected)
                || !expression_type(expected)
                    .and_then(|ty| ty.nominal_class(db, env))
                    .is_some_and(|class| class.is_known(db, KnownClass::Int))
        })
    {
        return;
    }
    let Some(action) = context.importer().import_for_diagnostic(
        ImportRequest::import_from(read.api.module(), "expect"),
        context.scope().file_scope_id(db),
        assert.start(),
    ) else {
        return;
    };
    let source = source_text(db, context.file());
    let expected = expected.map_or("", |expected| &source[expected.range()]);
    let awaits = match read.api {
        Api::Sync => "",
        Api::Async => "await ",
    };
    diagnostic.set_fix_adding_imports(
        Fix::unsafe_edits(
            Edit::range_replacement(
                format!(
                    "{awaits}{}({}).{assertion}({expected})",
                    action.symbol_text(),
                    &source[read.subject.range()],
                ),
                assert.range(),
            ),
            action.import().cloned(),
        ),
        action.fix_import(),
    );
}

/// reports an assertion of `expect` that is named on a line of its own and never called, as
/// `expect(locator).to_be_visible`, which checks nothing
pub(in crate::types) fn check_uncalled_assertion<'db>(
    context: &InferContext<'db, '_>,
    statement: &ast::Expr,
    ty: Type<'db>,
) {
    let (ast::Expr::Attribute(attribute), Type::BoundMethod(method)) = (statement, ty) else {
        return;
    };
    let db = context.db();
    let env = context.program_environment();
    let Some((_, "LocatorAssertions" | "PageAssertions" | "APIResponseAssertions")) =
        playwright_class(db, env, method.self_instance(db))
    else {
        return;
    };
    let Some(builder) = context.report_lint(&UNCALLED_ASSERTION, statement) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`{}` is never called, so nothing is checked",
        attribute.attr
    ));
    diagnostic.help("Call it");
}

/// reports a selector a call passes to playwright that playwright can't parse
pub(in crate::types) fn check_call<'db>(
    context: &InferContext<'db, '_>,
    call: &ast::ExprCall,
    callee: Type<'db>,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) {
    let Type::BoundMethod(method) = callee else {
        return;
    };
    let db = context.db();
    let Some(function) = method.function(db) else {
        return;
    };
    if Api::of_file(db, function.program_file(db)).is_none() {
        return;
    }
    if function.name(db) == "start" {
        check_sync_start(context, method.self_instance(db), call.range());
    }
    let signature = function.signature(db);
    let Some((index, name)) = signature.overloads.iter().find_map(|overload| {
        ["selector", "selector_or_locator"]
            .into_iter()
            .find_map(|name| {
                let (index, _) = overload.parameters().keyword_by_name(name)?;
                Some((index, name))
            })
    }) else {
        return;
    };
    // the call passes everything but the object the method is bound to
    let Some(argument) = index
        .checked_sub(1)
        .and_then(|index| call.arguments.find_argument_value(name, index))
    else {
        return;
    };
    let Some(LiteralValueTypeKind::String(selector)) =
        expression_type(argument).and_then(Type::as_literal_value_kind)
    else {
        return;
    };
    // a locator puts what it is given after its own selector, where a page takes a whole one
    let is_whole = !matches!(
        playwright_class(db, context.program_environment(), method.self_instance(db)),
        Some((_, "Locator" | "FrameLocator"))
    );
    let Some(error) = selector::selector_error(selector.value(db), is_whole) else {
        return;
    };
    if let Some(builder) = context.report_lint(&INVALID_PLAYWRIGHT_SELECTOR, argument) {
        builder.into_diagnostic(format_args!("Invalid selector: {error}"));
    }
}

/// reports the sync api started in the body of a coroutine. it refuses to run in one that asyncio
/// runs
///
/// `manager` is what a `with` enters, or what `.start()` is called on
pub(in crate::types) fn check_sync_start<'db>(
    context: &InferContext<'db, '_>,
    manager: Type<'db>,
    range: TextRange,
) {
    let db = context.db();
    let scope = context.scope();
    let NodeWithScopeKind::Function(function) = scope.node(db) else {
        return;
    };
    let env = context.program_environment();
    let Some((Api::Sync, "PlaywrightContextManager")) = playwright_class(db, env, manager) else {
        return;
    };
    if !function.node(context.module()).is_async {
        return;
    }
    let Some(builder) = context.report_lint(&PLAYWRIGHT_SYNC_API_IN_ASYNC, range) else {
        return;
    };
    let mut diagnostic = builder
        .into_diagnostic("The sync API of Playwright refuses to run in an asyncio event loop");
    diagnostic.help("Use `async_playwright` from `playwright.async_api`");
}

/// reports an import of playwright where both of its pytest plugins are installed, with which
/// pytest does not start
pub(in crate::types) fn check_import(
    context: &InferContext<'_, '_>,
    range: TextRange,
    module: &ModuleName,
) {
    if module.components().next() != Some("playwright") {
        return;
    }
    let db = context.db();
    let index = distribution_index(db, context.program_file().resolver_environment(db));
    let is_installed = |distribution: &str| {
        !index
            .top_levels_installed_by(&[DistributionName::new(distribution)])
            .is_empty()
    };
    if !is_installed("pytest-playwright") || !is_installed("pytest-playwright-asyncio") {
        return;
    }
    let Some(builder) = context.report_lint(&CONFLICTING_PLAYWRIGHT_PLUGINS, range) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(
        "`pytest-playwright` and `pytest-playwright-asyncio` are both installed, and refuse to run \
         together",
    );
    diagnostic.info(
        "pytest does not start unless `-p no:playwright` or `-p no:playwright-asyncio` turns one off",
    );
    diagnostic.help("Keep the one for the API the tests use");
}
