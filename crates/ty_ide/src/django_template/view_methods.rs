//! the http methods a django view answers with anything but `405 Method Not Allowed`
//!
//! ```py
//! @require_POST
//! def subscribe(request): ...
//!
//! class Article(View):
//!     def get(self, request): ...
//! ```
//!
//! `subscribe` answers POST and nothing else. a view of `Article` answers GET, HEAD, which
//! `View.setup()` hands to `get` where the class has no `head` of its own, and OPTIONS, which
//! `View.options()` answers for every view: `View.dispatch()` calls the handler named by each
//! name in `http_method_names` the view has an attribute for, and refuses every other method
//!
//! a function view serves every method unless a decorator says otherwise: django's
//! `require_http_methods()` and the decorators made from it, which answer exactly the methods
//! they are given, and rest framework's `@api_view()`, which answers the methods it is given and
//! OPTIONS. decorators stack, so a view answers what every one of them lets through. django's
//! other view decorators let every method through, whatever else they refuse a request for
//!
//! a view whose methods can't be read in full serves every method as far as this says: one under
//! a decorator that isn't django's or rest framework's, or of a class with a `dispatch()` or a
//! `setup()` of its own, or one that sets a handler as it runs

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::file_to_module;
use ty_project::Db;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::declaration::{declaration, expression_definitions};
use ty_python_semantic::types::ide_support::{ClassLineage, TypeHierarchyClass};
use ty_python_semantic::{ImportAliasResolution, SemanticModel};

use super::names::stores_attribute;
use super::project::defined_as;
use super::templates::{class_statement, stub_only_class};

/// the methods django's `View` lists in `http_method_names`, in its order, which is the order
/// a view's methods are listed in
const HTTP_METHODS: [&str; 8] = [
    "get", "post", "put", "patch", "delete", "head", "options", "trace",
];

/// where django's view decorators are defined
const HTTP_DECORATORS: &str = "django.views.decorators.http";
const REQUIRE_HTTP_METHODS: &str = "require_http_methods";

/// the decorators made from `require_http_methods()`, with the methods each answers
const REQUIRE_METHODS: [(&str, &[&str]); 3] = [
    ("require_GET", &["GET"]),
    ("require_POST", &["POST"]),
    ("require_safe", &["GET", "HEAD"]),
];

/// django's view decorators that hand every method on to the view they decorate, used bare
const PASSING_DECORATORS: [(&str, &str); 13] = [
    ("django.views.decorators.csrf", "csrf_exempt"),
    ("django.views.decorators.csrf", "csrf_protect"),
    ("django.views.decorators.csrf", "ensure_csrf_cookie"),
    ("django.views.decorators.csrf", "requires_csrf_token"),
    ("django.contrib.auth.decorators", "login_required"),
    ("django.views.decorators.cache", "never_cache"),
    ("django.views.decorators.vary", "vary_on_cookie"),
    ("django.views.decorators.gzip", "gzip_page"),
    (
        "django.views.decorators.clickjacking",
        "xframe_options_deny",
    ),
    (
        "django.views.decorators.clickjacking",
        "xframe_options_sameorigin",
    ),
    (
        "django.views.decorators.clickjacking",
        "xframe_options_exempt",
    ),
    ("django.views.decorators.common", "no_append_slash"),
    (HTTP_DECORATORS, "conditional_page"),
];

/// django's view decorators that hand every method on to the view they decorate, called with
/// what they are configured with
const PASSING_DECORATOR_FACTORIES: [(&str, &str); 11] = [
    ("django.contrib.auth.decorators", "login_required"),
    ("django.contrib.auth.decorators", "permission_required"),
    ("django.contrib.auth.decorators", "user_passes_test"),
    ("django.views.decorators.cache", "cache_page"),
    ("django.views.decorators.cache", "cache_control"),
    ("django.views.decorators.vary", "vary_on_headers"),
    (HTTP_DECORATORS, "condition"),
    (HTTP_DECORATORS, "etag"),
    (HTTP_DECORATORS, "last_modified"),
    ("django.views.decorators.debug", "sensitive_post_parameters"),
    ("django.views.decorators.debug", "sensitive_variables"),
];

/// rest framework's decorator that makes a function a view of an `APIView`
const API_VIEW: (&str, &str) = ("rest_framework.decorators", "api_view");

/// rest framework's decorators that set what an `@api_view()` view is made with, which only
/// work beneath it
const API_POLICY_DECORATORS: [&str; 9] = [
    "renderer_classes",
    "parser_classes",
    "authentication_classes",
    "throttle_classes",
    "permission_classes",
    "content_negotiation_class",
    "metadata_class",
    "versioning_class",
    "schema",
];

/// what applies a function decorator to a method of a class
const METHOD_DECORATOR: (&str, &str) = ("django.utils.decorators", "method_decorator");

/// the classes whose dispatch is what this module models: their `dispatch()`, `setup()` and
/// `as_view()` are the ones read in the module doc
const DJANGO_VIEW: (&str, &str) = ("django.views.generic.base", "View");
const API_VIEW_CLASS: (&str, &str) = ("rest_framework.views", "APIView");
pub(super) const VIEWSET_MIXIN: (&str, &str) = ("rest_framework.viewsets", "ViewSetMixin");

/// django's access mixins, whose `dispatch()` refuses a request it doesn't let in for who sent
/// it, whatever its method, and hands every other on
const ACCESS_MIXINS: [(&str, &str); 3] = [
    ("django.contrib.auth.mixins", "LoginRequiredMixin"),
    ("django.contrib.auth.mixins", "PermissionRequiredMixin"),
    ("django.contrib.auth.mixins", "UserPassesTestMixin"),
];

/// the members through which a view class can answer a request otherwise than django does:
/// what makes the view, what dispatches a request to a handler, and what looks a handler up
const DISPATCH_MEMBERS: [&str; 9] = [
    "dispatch",
    "setup",
    "http_method_not_allowed",
    "as_view",
    "__init__",
    "__new__",
    "__getattr__",
    "__getattribute__",
    "__init_subclass__",
];

const DISPATCH: &str = "dispatch";
const HTTP_METHOD_NAMES: &str = "http_method_names";
const GET: &str = "get";
const HEAD: &str = "head";
const OPTIONS: &str = "options";

/// the methods a view answers, upper case, or `None` where it answers every method or which it
/// answers can't be read
pub(crate) type Methods = Option<Vec<String>>;

/// `methods` upper case, in the order django lists them, any it doesn't list last
fn ordered(methods: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut methods: Vec<String> = methods.into_iter().collect();
    methods.sort_by_key(|method| {
        let lower = method.to_lowercase();
        (
            HTTP_METHODS
                .iter()
                .position(|known| *known == lower)
                .unwrap_or(HTTP_METHODS.len()),
            method.clone(),
        )
    });
    methods.dedup();
    methods
}

/// the methods both of two sets let through, where `None` lets every method through
fn intersect(left: Option<Vec<String>>, right: Vec<String>) -> Vec<String> {
    match left {
        None => right,
        Some(left) => left
            .into_iter()
            .filter(|method| right.contains(method))
            .collect(),
    }
}

/// the strings a list or a tuple display holds, `None` where it holds anything else
fn strings(expr: &Expr) -> Option<Vec<String>> {
    let elements = match expr {
        Expr::List(list) => &list.elts,
        Expr::Tuple(tuple) => &tuple.elts,
        _ => return None,
    };
    elements
        .iter()
        .map(|element| {
            element
                .as_string_literal_expr()
                .map(|literal| literal.value.to_str().to_string())
        })
        .collect()
}

/// what a decorator does to the methods a view answers
enum Decorator {
    /// it answers only these, as `require_http_methods()` compares them: exactly
    Restricts(Vec<String>),
    /// it hands every method on
    Passes,
    /// `@api_view()`, which makes the function the view of an `APIView` answering these
    ApiView(Vec<String>),
    /// one of rest framework's decorators that set what `@api_view()` makes the view with
    ApiPolicy,
    /// it may do anything
    Unknown,
}

/// the dotted name of what `expr`, written in `file`, names, where every declaration of it
/// agrees on one
///
/// read off its declaration rather than its definition, since a stub declares several of
/// django's decorators as an annotated name, `require_POST: Callable[[_F], _F]`
pub(super) fn qualified_name<'a>(
    db: &dyn Db,
    file: File,
    expr: impl Into<ast::ExprRef<'a>>,
) -> Option<String> {
    let model = SemanticModel::new(db, db.program_file(file));
    let definitions =
        expression_definitions(&model, expr.into(), ImportAliasResolution::ResolveAliases)?;
    let mut names = definitions
        .iter()
        .map(|resolved| declaration(db, resolved).and_then(|declared| declared.qualified_name));
    let first = names.next()??;
    names
        .all(|other| other.as_ref() == Some(&first))
        .then_some(first)
}

/// whether `qualified` is the dotted name of `name` in `module`
pub(super) fn names(qualified: &str, (module, name): (&str, &str)) -> bool {
    qualified
        .strip_prefix(module)
        .and_then(|rest| rest.strip_prefix('.'))
        == Some(name)
}

/// what the decorator `expr`, written in `file`, is
fn decorator(db: &dyn Db, file: File, expr: &Expr) -> Decorator {
    match expr {
        Expr::Call(call) => {
            let Some(defined) = qualified_name(db, file, &call.func) else {
                return Decorator::Unknown;
            };
            if names(&defined, (HTTP_DECORATORS, REQUIRE_HTTP_METHODS)) {
                return match call.arguments.find_argument_value("request_method_list", 0) {
                    Some(methods) if call.arguments.len() == 1 => match strings(methods) {
                        // django upper-cases the method of a request, so one given in lower case
                        // is never it
                        Some(methods) => Decorator::Restricts(
                            methods
                                .into_iter()
                                .filter(|method| *method == method.to_uppercase())
                                .collect(),
                        ),
                        None => Decorator::Unknown,
                    },
                    _ => Decorator::Unknown,
                };
            }
            if names(&defined, API_VIEW) {
                // `api_view(http_method_names=None)` answers GET where it isn't given methods,
                // and lower-cases each it is given, adding OPTIONS
                let given = match call.arguments.find_argument_value("http_method_names", 0) {
                    None | Some(Expr::NoneLiteral(_)) if call.arguments.len() <= 1 => {
                        vec![GET.to_string()]
                    }
                    Some(methods) if call.arguments.len() == 1 => match strings(methods) {
                        Some(methods) => methods,
                        None => return Decorator::Unknown,
                    },
                    _ => return Decorator::Unknown,
                };
                return Decorator::ApiView(
                    given
                        .iter()
                        .map(|method| method.to_lowercase())
                        .chain([OPTIONS.to_string()])
                        .map(|method| method.to_uppercase())
                        .collect(),
                );
            }
            if API_POLICY_DECORATORS
                .iter()
                .any(|policy| names(&defined, (API_VIEW.0, policy)))
            {
                return Decorator::ApiPolicy;
            }
            if PASSING_DECORATOR_FACTORIES
                .iter()
                .any(|known| names(&defined, *known))
            {
                return Decorator::Passes;
            }
            Decorator::Unknown
        }
        Expr::Name(_) | Expr::Attribute(_) => {
            let Some(defined) = qualified_name(db, file, expr) else {
                return Decorator::Unknown;
            };
            if let Some((_, methods)) = REQUIRE_METHODS
                .iter()
                .find(|(name, _)| names(&defined, (HTTP_DECORATORS, name)))
            {
                return Decorator::Restricts(methods.iter().map(ToString::to_string).collect());
            }
            if PASSING_DECORATORS
                .iter()
                .any(|known| names(&defined, *known))
            {
                return Decorator::Passes;
            }
            Decorator::Unknown
        }
        _ => Decorator::Unknown,
    }
}

/// the methods a function view answers, by its decorators, outermost first
fn decorated(db: &dyn Db, file: File, decorators: &[ast::Decorator]) -> Option<Methods> {
    let mut methods: Methods = None;
    let mut under_api_view = false;
    for decorator_expr in decorators {
        match decorator(db, file, &decorator_expr.expression) {
            Decorator::Restricts(given) => methods = Some(intersect(methods, given)),
            Decorator::ApiView(given) => {
                under_api_view = true;
                methods = Some(intersect(methods, given));
            }
            Decorator::ApiPolicy if under_api_view => {}
            Decorator::Passes => {}
            Decorator::ApiPolicy | Decorator::Unknown => return None,
        }
    }
    Some(methods)
}

/// the methods the function `definition` answers as a view
pub(crate) fn function_view_methods(db: &dyn Db, definition: Definition<'_>) -> Methods {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return None;
    };
    let file = definition.file(db);
    let parsed = parsed_module(db, definition.program_file(db).python_file(db)).load(db);
    let function = function.node(&parsed);
    let methods = decorated(db, file, &function.decorator_list)??;
    // a view that answers no method at all is one there is no list to say so with
    (!methods.is_empty()).then(|| ordered(methods))
}

/// how a class body binds a name, at its top level
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Binds {
    Surely,
    /// in a branch or a loop, which may not run
    Maybe,
}

/// a class of a view's lineage, as its body is written in the module that runs
#[expect(dead_code, reason = "read by the router reader")]
struct Read {
    identity: (CompactString, CompactString),
    /// whether the class is one whose dispatch the module doc models
    modelled: bool,
    /// the module the body is written in
    file: File,
    /// every name the body binds
    binds: FxHashMap<CompactString, Binds>,
    /// what the body binds each name to, by the last statement at its top level that binds it
    values: FxHashMap<CompactString, Literal>,
    /// the functions the body defines, by the last statement at its top level that binds the
    /// name
    functions: FxHashMap<CompactString, Function>,
    /// whether a function the body defines in a branch or a loop is decorated
    decorates_in_a_branch: bool,
    /// `http_method_names = [...]`, where the body binds it to a display of strings
    http_method_names: Option<Vec<String>>,
    /// the methods the class's `dispatch()` lets through, by its decorators and the class's
    /// own `method_decorator(..., name="dispatch")`, `None` where it lets every one through
    restricts: Methods,
    /// whether the class's own code may answer a request otherwise than django does
    unreadable: bool,
}

/// a value a class body binds a name to
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Literal {
    Str(String),
    None,
    Bool(bool),
    /// anything else
    Other,
}

impl Literal {
    pub(super) fn of(expr: &Expr) -> Self {
        match expr {
            Expr::StringLiteral(literal) => Literal::Str(literal.value.to_str().to_string()),
            Expr::NoneLiteral(_) => Literal::None,
            Expr::BooleanLiteral(literal) => Literal::Bool(literal.value),
            _ => Literal::Other,
        }
    }
}

/// a function a class body defines
#[expect(dead_code, reason = "read by the router reader")]
pub(super) struct Function {
    /// the range of its name
    name: TextRange,
    decorated: Decorated,
}

/// what a method's decorators make of it
pub(super) enum Decorated {
    /// it has none
    Plain,
    /// rest framework's `@action()`, the method's only decorator
    Action(Action),
    /// `@other.mapping.post`, which binds another method of an action to the method
    Maps,
    /// django's `method_decorator()` of decorators that let every method through
    Passes,
    /// a `property`, `staticmethod`, `classmethod` or cached property, none of which is a
    /// handler
    Builtin,
    /// anything else, which may make anything of it
    Unknown,
}

/// a method `@action()` routes, with what the action is given
#[derive(Clone)]
#[expect(dead_code, reason = "read by the router reader")]
pub(super) struct Action {
    pub(super) name: String,
    /// the methods it answers, lower case, each with the method of the viewset that handles it
    pub(super) mapping: Vec<(String, String)>,
    pub(super) detail: bool,
    pub(super) url_path: String,
    /// the keyword arguments the router makes its view with, beyond its route's
    pub(super) initkwargs: Vec<(String, Option<Vec<String>>)>,
}

/// rest framework's decorator that routes a method of a viewset
const ACTION: (&str, &str) = ("rest_framework.decorators", "action");

/// the methods a `MethodMapper` maps another method of an action to
const MAPPED_METHODS: [&str; 8] = HTTP_METHODS;

/// the builtin decorators that make a method something other than a handler
const BUILTIN_DECORATORS: [(&str, &str); 5] = [
    ("builtins", "property"),
    ("builtins", "staticmethod"),
    ("builtins", "classmethod"),
    ("functools", "cached_property"),
    ("django.utils.functional", "cached_property"),
];

/// the action `call`, an `@action(...)` decorating `function`, makes, `None` where what it is
/// given can't be read or `action()` refuses it
fn action(function: &ast::StmtFunctionDef, call: &ast::ExprCall) -> Option<Action> {
    let arguments = &call.arguments;
    if arguments.args.len() > 4 || arguments.args.iter().any(Expr::is_starred_expr) {
        return None;
    }
    let methods = match arguments.find_argument_value("methods", 0) {
        None | Some(Expr::NoneLiteral(_)) => vec![GET.to_string()],
        Some(methods) => strings(methods)?
            .into_iter()
            .map(|method| method.to_lowercase())
            .collect(),
    };
    let Literal::Bool(detail) = Literal::of(arguments.find_argument_value("detail", 1)?) else {
        return None;
    };
    let url_path = match arguments
        .find_argument_value("url_path", 2)
        .map(Literal::of)
    {
        None | Some(Literal::None) => function.name.to_string(),
        Some(Literal::Str(path)) if !path.is_empty() => path,
        Some(Literal::Str(_)) => function.name.to_string(),
        Some(_) => return None,
    };
    let mut initkwargs = Vec::new();
    for keyword in &arguments.keywords {
        let name = keyword.arg.as_ref()?.as_str();
        if ["methods", "detail", "url_path", "url_name"].contains(&name) {
            continue;
        }
        let value = if name == HTTP_METHOD_NAMES {
            Some(strings(&keyword.value)?)
        } else {
            None
        };
        initkwargs.push((name.to_string(), value));
    }
    let given = |initkwargs: &[(String, Option<Vec<String>>)], name: &str| {
        initkwargs.iter().any(|(given, _)| given == name)
    };
    let (named, suffixed) = (given(&initkwargs, "name"), given(&initkwargs, "suffix"));
    if named && suffixed {
        return None;
    }
    // `action()` names the view after the method unless it is given a name or a suffix, and
    // describes it with the method's docstring
    if !named && !suffixed {
        initkwargs.push(("name".to_string(), None));
    }
    if !given(&initkwargs, "description") {
        initkwargs.push(("description".to_string(), None));
    }
    Some(Action {
        name: function.name.to_string(),
        mapping: methods
            .into_iter()
            .map(|method| (method, function.name.to_string()))
            .collect(),
        detail,
        url_path,
        initkwargs,
    })
}

/// the functions a class body defines, by what their decorators make of them, with the methods
/// `@other.mapping.post` binds to an action of the body added to it
fn functions(db: &dyn Db, file: File, body: &[Stmt]) -> FxHashMap<CompactString, Function> {
    let mut found: FxHashMap<CompactString, Function> = FxHashMap::default();
    for statement in body {
        let Stmt::FunctionDef(function) = statement else {
            for name in bound_names(std::slice::from_ref(statement)).into_keys() {
                found.remove(&name);
            }
            continue;
        };
        let decorated = match function.decorator_list.as_slice() {
            [] => Decorated::Plain,
            [only] => match &only.expression {
                Expr::Call(call)
                    if qualified_name(db, file, &call.func)
                        .is_some_and(|defined| names(&defined, ACTION)) =>
                {
                    action(function, call).map_or(Decorated::Unknown, Decorated::Action)
                }
                // `@other.mapping.post`, where `other` is an action the body defines before
                Expr::Attribute(method)
                    if let Expr::Attribute(mapping) = &*method.value
                        && mapping.attr.as_str() == "mapping"
                        && let Expr::Name(other) = &*mapping.value
                        && MAPPED_METHODS.contains(&method.attr.as_str()) =>
                {
                    match found.get_mut(other.id.as_str()) {
                        Some(Function {
                            decorated: Decorated::Action(action),
                            ..
                        }) if action.name != function.name.as_str()
                            && !action
                                .mapping
                                .iter()
                                .any(|(mapped, _)| mapped == method.attr.as_str()) =>
                        {
                            action
                                .mapping
                                .push((method.attr.to_string(), function.name.to_string()));
                            Decorated::Maps
                        }
                        _ => Decorated::Unknown,
                    }
                }
                expr => decorated_otherwise(db, file, expr),
            },
            several => {
                if several.iter().all(|decorator| {
                    matches!(
                        decorated_otherwise(db, file, &decorator.expression),
                        Decorated::Passes
                    )
                }) {
                    Decorated::Passes
                } else {
                    Decorated::Unknown
                }
            }
        };
        found.insert(
            function.name.as_str().to_compact_string(),
            Function {
                name: function.name.range(),
                decorated,
            },
        );
    }
    found
}

/// what a decorator other than `@action()` or `@other.mapping.post` makes of a method
fn decorated_otherwise(db: &dyn Db, file: File, expr: &Expr) -> Decorated {
    if let Some((applied, None)) = method_decorator(db, file, expr) {
        return match method_decorated(db, file, applied) {
            Some(None) => Decorated::Passes,
            _ => Decorated::Unknown,
        };
    }
    match qualified_name(db, file, expr) {
        Some(defined)
            if BUILTIN_DECORATORS
                .iter()
                .any(|known| names(&defined, *known)) =>
        {
            Decorated::Builtin
        }
        _ => Decorated::Unknown,
    }
}

/// whether a function a compound statement of a class body defines is decorated
fn decorates_in_a_branch(body: &[Stmt]) -> bool {
    struct Finder {
        found: bool,
    }

    impl<'ast> Visitor<'ast> for Finder {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            match stmt {
                Stmt::FunctionDef(function) => self.found |= !function.decorator_list.is_empty(),
                Stmt::ClassDef(_) => {}
                _ => walk_stmt(self, stmt),
            }
        }
    }

    let mut finder = Finder { found: false };
    for statement in body {
        if !matches!(statement, Stmt::FunctionDef(_) | Stmt::ClassDef(_)) {
            finder.visit_stmt(statement);
        }
    }
    finder.found
}

/// what a class body binds each name to, by the last statement at its top level that binds it
fn values(body: &[Stmt]) -> FxHashMap<CompactString, Literal> {
    let mut found = FxHashMap::default();
    for statement in body {
        let (target, value) = match statement {
            Stmt::Assign(assign) => match assign.targets.as_slice() {
                [Expr::Name(target)] => (target, Some(&*assign.value)),
                _ => {
                    for name in bound_names(std::slice::from_ref(statement)).into_keys() {
                        found.insert(name, Literal::Other);
                    }
                    continue;
                }
            },
            Stmt::AnnAssign(assign) => match (&*assign.target, &assign.value) {
                (Expr::Name(target), Some(value)) => (target, Some(&**value)),
                _ => continue,
            },
            statement => {
                for name in bound_names(std::slice::from_ref(statement)).into_keys() {
                    found.insert(name, Literal::Other);
                }
                continue;
            }
        };
        found.insert(
            target.id.as_str().to_compact_string(),
            value.map_or(Literal::Other, Literal::of),
        );
    }
    found
}

/// the names a class body binds, and how
pub(super) fn bound_names(body: &[Stmt]) -> FxHashMap<CompactString, Binds> {
    fn targets(expr: &Expr, how: Binds, found: &mut FxHashMap<CompactString, Binds>) {
        match expr {
            Expr::Name(name) => bind(name.id.as_str(), how, found),
            Expr::Tuple(tuple) => {
                for element in &tuple.elts {
                    targets(element, how, found);
                }
            }
            Expr::List(list) => {
                for element in &list.elts {
                    targets(element, how, found);
                }
            }
            Expr::Starred(starred) => targets(&starred.value, how, found),
            _ => {}
        }
    }

    fn bind(name: &str, how: Binds, found: &mut FxHashMap<CompactString, Binds>) {
        let entry = found.entry(name.to_compact_string()).or_insert(how);
        if how == Binds::Surely {
            *entry = Binds::Surely;
        }
    }

    fn statements(body: &[Stmt], how: Binds, found: &mut FxHashMap<CompactString, Binds>) {
        for statement in body {
            match statement {
                Stmt::Assign(assign) => {
                    for target in &assign.targets {
                        targets(target, how, found);
                    }
                }
                // an annotation without a value binds nothing as the class runs
                Stmt::AnnAssign(assign) if assign.value.is_some() => {
                    targets(&assign.target, how, found);
                }
                Stmt::AugAssign(assign) => targets(&assign.target, how, found),
                Stmt::FunctionDef(function) => bind(function.name.as_str(), how, found),
                Stmt::ClassDef(class) => bind(class.name.as_str(), how, found),
                Stmt::Import(import) => {
                    for alias in &import.names {
                        let name = alias.asname.as_ref().unwrap_or(&alias.name);
                        let name = name.as_str().split('.').next().unwrap_or_default();
                        bind(name, how, found);
                    }
                }
                Stmt::ImportFrom(import) => {
                    for alias in &import.names {
                        bind(
                            alias.asname.as_ref().unwrap_or(&alias.name).as_str(),
                            how,
                            found,
                        );
                    }
                }
                Stmt::If(conditional) => {
                    statements(&conditional.body, Binds::Maybe, found);
                    for clause in &conditional.elif_else_clauses {
                        statements(&clause.body, Binds::Maybe, found);
                    }
                }
                Stmt::Try(attempt) => {
                    statements(&attempt.body, Binds::Maybe, found);
                    for handler in &attempt.handlers {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        statements(&handler.body, Binds::Maybe, found);
                    }
                    statements(&attempt.orelse, Binds::Maybe, found);
                    statements(&attempt.finalbody, Binds::Maybe, found);
                }
                Stmt::For(each) => {
                    targets(&each.target, Binds::Maybe, found);
                    statements(&each.body, Binds::Maybe, found);
                    statements(&each.orelse, Binds::Maybe, found);
                }
                Stmt::While(each) => {
                    statements(&each.body, Binds::Maybe, found);
                    statements(&each.orelse, Binds::Maybe, found);
                }
                Stmt::With(with) => {
                    for item in &with.items {
                        if let Some(target) = &item.optional_vars {
                            targets(target, how, found);
                        }
                    }
                    statements(&with.body, how, found);
                }
                Stmt::Match(matching) => {
                    for case in &matching.cases {
                        statements(&case.body, Binds::Maybe, found);
                    }
                }
                _ => {}
            }
        }
    }

    let mut found = FxHashMap::default();
    statements(body, Binds::Surely, &mut found);
    found
}

/// whether `function` is a `dispatch()` that does nothing but hand the request on to the one
/// it overrides: `return super().dispatch(request, *args, **kwargs)`
fn hands_on(db: &dyn Db, file: File, function: &ast::StmtFunctionDef) -> bool {
    let body = match function.body.as_slice() {
        [Stmt::Expr(docstring), rest @ ..] if docstring.value.is_string_literal_expr() => rest,
        body => body,
    };
    let [
        Stmt::Return(ast::StmtReturn {
            value: Some(value), ..
        }),
    ] = body
    else {
        return false;
    };
    let Expr::Call(call) = &**value else {
        return false;
    };
    let Expr::Attribute(method) = &*call.func else {
        return false;
    };
    let Expr::Call(sup) = &*method.value else {
        return false;
    };
    if method.attr.as_str() != DISPATCH
        || !sup.arguments.is_empty()
        || defined_as(db, file, &sup.func)
            .is_none_or(|defined| (defined.0.as_str(), defined.1.as_str()) != ("builtins", "super"))
    {
        return false;
    }

    let parameters = &function.parameters;
    let positional: Vec<&str> = parameters
        .posonlyargs
        .iter()
        .chain(&parameters.args)
        .skip(1)
        .map(|parameter| parameter.name().as_str())
        .collect();
    let named = |expr: &Expr, name: &str| matches!(expr, Expr::Name(found) if found.id == name);
    let mut arguments = call.arguments.args.iter();
    for name in &positional {
        if !arguments
            .next()
            .is_some_and(|argument| named(argument, name))
        {
            return false;
        }
    }
    match (&parameters.vararg, arguments.next()) {
        (None, None) => {}
        (Some(vararg), Some(Expr::Starred(starred))) if named(&starred.value, vararg.name()) => {
            if arguments.next().is_some() {
                return false;
            }
        }
        _ => return false,
    }
    let mut keywords = call.arguments.keywords.iter();
    for parameter in &parameters.kwonlyargs {
        let name = parameter.name().as_str();
        if !keywords.next().is_some_and(|keyword| {
            keyword.arg.as_ref().is_some_and(|arg| arg.as_str() == name)
                && named(&keyword.value, name)
        }) {
            return false;
        }
    }
    match (&parameters.kwarg, keywords.next()) {
        (None, None) => true,
        (Some(kwarg), Some(keyword)) => {
            keyword.arg.is_none()
                && named(&keyword.value, kwarg.name())
                && keywords.next().is_none()
        }
        _ => false,
    }
}

/// the methods `method_decorator(decorator, name=...)` lets through, written in `file`: the
/// decorator it applies, or each of a list or a tuple of them, outermost first. `None` where one
/// of them may do anything
fn method_decorated(db: &dyn Db, file: File, decorators: &Expr) -> Option<Methods> {
    let decorators: Vec<&Expr> = match decorators {
        Expr::List(list) => list.elts.iter().collect(),
        Expr::Tuple(tuple) => tuple.elts.iter().collect(),
        decorator => vec![decorator],
    };
    let mut methods: Methods = None;
    for expr in decorators {
        match decorator(db, file, expr) {
            Decorator::Restricts(given) => methods = Some(intersect(methods, given)),
            Decorator::Passes => {}
            _ => return None,
        }
    }
    Some(methods)
}

/// the `method_decorator(...)` call `decorator` is, with the method it applies to
fn method_decorator<'a>(
    db: &dyn Db,
    file: File,
    decorator: &'a Expr,
) -> Option<(&'a Expr, Option<&'a Expr>)> {
    let Expr::Call(call) = decorator else {
        return None;
    };
    if !names(&qualified_name(db, file, &call.func)?, METHOD_DECORATOR) || call.arguments.len() > 2
    {
        return None;
    }
    Some((
        call.arguments.find_argument_value("decorator", 0)?,
        call.arguments.find_argument_value("name", 1),
    ))
}

/// read one class of a view's lineage
///
/// `checks` is whether to look for the code through which a view of the class may answer a
/// request otherwise than django does
fn read_class(
    db: &dyn Db,
    importing: File,
    class: &TypeHierarchyClass<'_>,
    checks: bool,
) -> Option<Read> {
    let module = file_to_module(db, class.file)?;
    let identity = (
        module.name(db).as_str().to_compact_string(),
        class.name.as_str().to_compact_string(),
    );
    let is = |(module, name): (&str, &str)| identity.0 == module && identity.1 == name;
    let modelled = is(DJANGO_VIEW) || is(API_VIEW_CLASS) || is(VIEWSET_MIXIN);
    let access_mixin = ACCESS_MIXINS.iter().any(|mixin| is(*mixin));

    class_statement(db, importing, class, |file, statement| {
        let body = &statement.body;
        let binds = bound_names(body);
        let http_method_names = match binds.get(HTTP_METHOD_NAMES) {
            Some(Binds::Surely) => body.iter().rev().find_map(|statement| match statement {
                Stmt::Assign(assign)
                    if matches!(assign.targets.as_slice(), [Expr::Name(target)] if target.id == HTTP_METHOD_NAMES) =>
                {
                    Some(strings(&assign.value))
                }
                Stmt::AnnAssign(assign)
                    if matches!(&*assign.target, Expr::Name(target) if target.id == HTTP_METHOD_NAMES) =>
                {
                    Some(assign.value.as_deref().and_then(strings))
                }
                _ => None,
            }),
            _ => None,
        };
        let mut read = Read {
            identity: identity.clone(),
            modelled,
            file,
            http_method_names: http_method_names.flatten(),
            restricts: None,
            unreadable: false,
            values: values(body),
            functions: functions(db, file, body),
            decorates_in_a_branch: decorates_in_a_branch(body),
            binds,
        };
        if modelled || !checks {
            return read;
        }

        // a handler under a decorator may refuse a method it is handed
        read.unreadable |= read.functions.iter().any(|(name, function)| {
            (HTTP_METHODS.contains(&name.as_str())
                || read
                    .http_method_names
                    .iter()
                    .flatten()
                    .any(|method| method == name.as_str()))
                && !matches!(function.decorated, Decorated::Plain | Decorated::Passes)
        });
        // a binding of `http_method_names` that isn't a display of strings, or one that may not run
        if read.binds.contains_key(HTTP_METHOD_NAMES) && read.http_method_names.is_none() {
            read.unreadable = true;
        }

        for decorator in &statement.decorator_list {
            match method_decorator(db, file, &decorator.expression) {
                Some((applied, Some(Expr::StringLiteral(name))))
                    if name.value.to_str() == DISPATCH =>
                {
                    match method_decorated(db, file, applied) {
                        Some(Some(given)) => {
                            read.restricts = Some(intersect(read.restricts, given));
                        }
                        Some(None) => {}
                        None => read.unreadable = true,
                    }
                }
                _ => read.unreadable = true,
            }
        }

        for member in DISPATCH_MEMBERS {
            if !read.binds.contains_key(member) || (member == DISPATCH && access_mixin) {
                continue;
            }
            let overrides = body.iter().rev().find_map(|statement| match statement {
                Stmt::FunctionDef(function) if function.name.as_str() == member => {
                    Some(Some(function))
                }
                statement if bound_names(std::slice::from_ref(statement)).contains_key(member) => {
                    Some(None)
                }
                _ => None,
            });
            match overrides {
                Some(Some(function))
                    if member == DISPATCH
                        && read.binds.get(member) == Some(&Binds::Surely)
                        && hands_on(db, file, function) =>
                {
                    for decorator in &function.decorator_list {
                        match method_decorator(db, file, &decorator.expression) {
                            Some((applied, None)) => match method_decorated(db, file, applied) {
                                Some(Some(given)) => {
                                    read.restricts = Some(intersect(read.restricts.take(), given));
                                }
                                Some(None) => {}
                                None => read.unreadable = true,
                            },
                            _ => read.unreadable = true,
                        }
                    }
                }
                _ => read.unreadable = true,
            }
        }

        // a handler, or the list of them, set on the view as it runs
        if stores_attribute(body, HTTP_METHOD_NAMES)
            || HTTP_METHODS
                .iter()
                .any(|method| stores_attribute(body, method))
        {
            read.unreadable = true;
        }

        read
    })
}

/// a view class's lineage, read
pub(super) struct ViewClass {
    classes: Vec<Read>,
}

#[expect(dead_code, reason = "read by the router reader")]
impl ViewClass {
    /// read every class of `lineage`, `None` where one of them can't be read or may answer a
    /// request otherwise than django does
    pub(super) fn read(db: &dyn Db, importing: File, lineage: &ClassLineage<'_>) -> Option<Self> {
        Self::read_checked(db, importing, lineage, true)
    }

    /// read every class of `lineage` for what it binds, `None` where one of them can't be read
    pub(super) fn read_bindings(
        db: &dyn Db,
        importing: File,
        lineage: &ClassLineage<'_>,
    ) -> Option<Self> {
        Self::read_checked(db, importing, lineage, false)
    }

    fn read_checked(
        db: &dyn Db,
        importing: File,
        lineage: &ClassLineage<'_>,
        checks: bool,
    ) -> Option<Self> {
        if !lineage.complete {
            return None;
        }
        let mut classes = Vec::new();
        for class in &lineage.classes {
            let module = file_to_module(db, class.file)?;
            if module.name(db).as_str() == "builtins" && class.name.as_str() == "object" {
                continue;
            }
            let Some(read) = read_class(db, importing, class, checks) else {
                // a protocol a stub declares a class to inherit, which nothing inherits as the
                // module runs, as rest framework's stub has `GenericAPIView` inherit
                // `UsesQuerySet`
                if stub_only_class(db, importing, class, |stub, statement| {
                    statement.bases().iter().any(|base| {
                        let base = match base {
                            Expr::Subscript(subscript) => &*subscript.value,
                            base => base,
                        };
                        qualified_name(db, stub, base).is_some_and(|defined| {
                            names(&defined, ("typing", "Protocol"))
                                || names(&defined, ("typing_extensions", "Protocol"))
                        })
                    })
                }) == Some(true)
                {
                    continue;
                }
                return None;
            };
            if read.unreadable {
                return None;
            }
            classes.push(read);
        }
        Some(Self { classes })
    }

    /// whether a method of a class of the lineage, other than the classes whose dispatch the
    /// module doc models, is under a decorator that may make anything of it
    pub(super) fn decorates_otherwise(&self) -> bool {
        self.classes.iter().any(|class| {
            !class.modelled
                && (class.decorates_in_a_branch
                    || class
                        .functions
                        .values()
                        .any(|function| matches!(function.decorated, Decorated::Unknown)))
        })
    }

    /// whether `identity` is a class of the lineage
    pub(super) fn inherits(&self, (module, name): (&str, &str)) -> bool {
        self.classes
            .iter()
            .any(|class| class.identity.0 == module && class.identity.1 == name)
    }

    /// whether the class has an attribute `name`, `None` where only a branch may give it one
    pub(super) fn has(&self, name: &str) -> Option<bool> {
        let mut maybe = false;
        for class in &self.classes {
            match class.binds.get(name) {
                Some(Binds::Surely) => return Some(true),
                Some(Binds::Maybe) => maybe = true,
                None => {}
            }
        }
        (!maybe).then_some(false)
    }

    /// what the class binds `name` to, by the first class that binds it, `None` where none does
    pub(super) fn value(&self, name: &str) -> Option<Literal> {
        let class = self
            .classes
            .iter()
            .find(|class| class.binds.contains_key(name))?;
        Some(match class.binds.get(name) {
            Some(Binds::Surely) => class.values.get(name).cloned().unwrap_or(Literal::Other),
            _ => Literal::Other,
        })
    }

    /// the actions of the class, sorted by name as `ViewSetMixin.get_extra_actions()` lists
    /// them, each with the module its method is defined in and the range of its name. `None`
    /// where a method may be an action this can't read
    pub(super) fn actions(&self) -> Option<Vec<(Action, File, TextRange)>> {
        let mut found = Vec::new();
        let mut seen = FxHashSet::default();
        for class in &self.classes {
            if class.decorates_in_a_branch {
                return None;
            }
            let mut binds: Vec<_> = class.binds.iter().collect();
            binds.sort_unstable_by_key(|(name, _)| *name);
            for (name, how) in binds {
                // the first class that binds a name is the one its attribute comes from
                if !seen.insert(name.clone()) {
                    continue;
                }
                let Some(function) = class.functions.get(name) else {
                    continue;
                };
                match (&function.decorated, how) {
                    (Decorated::Action(action), Binds::Surely) => {
                        found.push((action.clone(), class.file, function.name));
                    }
                    // the decorators of the classes the module doc models are read, and make
                    // no action
                    (Decorated::Unknown, _) if class.modelled => {}
                    (Decorated::Action(_) | Decorated::Unknown, _) => return None,
                    _ => {}
                }
            }
        }
        found.sort_by(|(left, ..), (right, ..)| left.name.cmp(&right.name));
        Some(found)
    }

    /// the class's own `http_method_names`, by the first class that binds it
    pub(super) fn http_method_names(&self) -> Option<Vec<String>> {
        self.classes
            .iter()
            .find(|class| class.binds.contains_key(HTTP_METHOD_NAMES))?
            .http_method_names
            .clone()
    }

    /// the methods a view of the class answers: each name of `http_method_names` the view has a
    /// handler for, by `View.dispatch()`, which lower-cases the method of the request to look it
    /// up, let through by every `dispatch()` of the lineage
    ///
    /// `given` is what the view is made with: `http_method_names` and any other attribute it is
    /// handed, and `actions` the handlers rest framework's `ViewSetMixin.as_view()` sets, by
    /// method. `setup` is whether the view is made by django's `View.as_view()`, whose
    /// `setup()` hands HEAD to `get` where there is no `head`
    pub(super) fn methods(&self, given: &Given, setup: bool) -> Methods {
        let http_method_names = match &given.http_method_names {
            Some(names) => names.clone(),
            None => self.http_method_names()?,
        };
        let mut handled = FxHashSet::default();
        for name in &http_method_names {
            // `dispatch()` looks up the lower-cased method, which a name in upper case never is
            if *name != name.to_lowercase() {
                continue;
            }
            let handles = given.attributes.contains(name)
                || given.actions.contains(name)
                || match name.as_str() {
                    HEAD if setup => {
                        self.has(HEAD)? || given.attributes.iter().any(|given| given == GET) || {
                            self.has(GET)?
                        }
                    }
                    _ => self.has(name)?,
                };
            if handles {
                handled.insert(name.to_uppercase());
            }
        }
        let mut methods: Methods = Some(handled.into_iter().collect());
        for class in &self.classes {
            if let Some(restricts) = &class.restricts {
                methods = Some(intersect(methods, restricts.clone()));
            }
        }
        let methods = methods?;
        (!methods.is_empty()).then(|| ordered(methods))
    }
}

/// what a view is made with, besides its class
#[derive(Default)]
pub(super) struct Given {
    /// `http_method_names=` given to `as_view()`
    pub(super) http_method_names: Option<Vec<String>>,
    /// every other attribute given to `as_view()`, which each view is made with
    pub(super) attributes: Vec<String>,
    /// the methods rest framework's `ViewSetMixin.as_view()` binds to an action
    pub(super) actions: Vec<String>,
}

impl Given {
    /// what the keyword arguments of an `as_view()` call give a view, `None` where they can't be
    /// read or `as_view()` refuses them
    ///
    /// `as_view()` refuses a positional argument beyond the `positional` it takes, the name of a
    /// method of the class's own `http_method_names`, and a name the class has no attribute for
    /// unless it is one of `set`, which it sets on the class itself first
    fn of_keywords(
        arguments: &ast::Arguments,
        class: &ViewClass,
        positional: &[&str],
        set: &[&str],
    ) -> Option<Self> {
        if arguments.args.len() > positional.len()
            || arguments.args.iter().any(Expr::is_starred_expr)
        {
            return None;
        }
        let refused = class.http_method_names()?;
        let mut given = Given::default();
        for keyword in &arguments.keywords {
            let name = keyword.arg.as_ref()?.as_str();
            if positional.contains(&name) {
                continue;
            }
            if refused.iter().any(|method| method == name)
                || !(set.contains(&name) || class.has(name)?)
            {
                return None;
            }
            if name == HTTP_METHOD_NAMES {
                given.http_method_names = Some(strings(&keyword.value)?);
            } else {
                given.attributes.push(name.to_string());
            }
        }
        Some(given)
    }
}

/// the `as_view()` methods whose view dispatches as the module doc says, by where they are
/// defined: django's own, and rest framework's for an `APIView`, which wraps django's
const AS_VIEWS: [(&str, &str); 2] = [
    ("django.views.generic.base", "as_view"),
    ("rest_framework.views", "as_view"),
];

/// rest framework's `as_view()` for a viewset, which binds the actions it is given to methods
const VIEWSET_AS_VIEW: (&str, &str) = ("rest_framework.viewsets", "as_view");
const ACTIONS: &str = "actions";

/// the attributes a viewset's `as_view()` sets on the class before it reads what it is given
pub(super) const VIEWSET_SET_ATTRIBUTES: [&str; 5] =
    ["name", "description", "suffix", "detail", "basename"];

/// the methods the view `call`, an `as_view()` call written in `file`, makes of a class of
/// `lineage` answers
pub(crate) fn class_view_methods(
    db: &dyn Db,
    file: File,
    lineage: &ClassLineage<'_>,
    call: &ast::ExprCall,
) -> Methods {
    let defined = defined_as(db, file, &call.func)?;
    let defined = (defined.0.as_str(), defined.1.as_str());
    let class = ViewClass::read(db, file, lineage)?;
    if AS_VIEWS.contains(&defined) {
        let given = Given::of_keywords(&call.arguments, &class, &[], &[])?;
        return class.methods(&given, true);
    }
    if defined == VIEWSET_AS_VIEW && class.inherits(VIEWSET_MIXIN) {
        // `as_view(actions, **initkwargs)`: each method of `actions` is bound to the action it
        // names, GET's to HEAD as well where `actions` binds no HEAD
        let Some(Expr::Dict(actions)) = call.arguments.find_argument_value(ACTIONS, 0) else {
            return None;
        };
        let mut methods = Vec::new();
        for item in &actions.items {
            let method = item.key.as_ref()?.as_string_literal_expr()?;
            item.value.as_string_literal_expr()?;
            methods.push(method.value.to_str().to_string());
        }
        let mut given =
            Given::of_keywords(&call.arguments, &class, &[ACTIONS], &VIEWSET_SET_ATTRIBUTES)?;
        if methods.iter().any(|method| method == GET)
            && !methods.iter().any(|method| method == HEAD)
        {
            methods.push(HEAD.to_string());
        }
        given.actions = methods;
        return class.methods(&given, false);
    }
    None
}

/// whether `definition` is a function each of whose decorators is one of django's or rest
/// framework's view decorators, each of which makes a view function of what it decorates
pub(super) fn is_decorated_view(db: &dyn Db, definition: Definition<'_>) -> bool {
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return false;
    };
    let file = definition.file(db);
    let parsed = parsed_module(db, definition.program_file(db).python_file(db)).load(db);
    let function = function.node(&parsed);
    !function.decorator_list.is_empty() && decorated(db, file, &function.decorator_list).is_some()
}

/// whether `call`, written in `file`, is rest framework's `as_view()`, which makes a view
/// function of an `APIView` or of a viewset
pub(super) fn is_rest_framework_as_view(db: &dyn Db, file: File, call: &ast::ExprCall) -> bool {
    defined_as(db, file, &call.func).is_some_and(|defined| {
        let defined = (defined.0.as_str(), defined.1.as_str());
        defined == AS_VIEWS[1] || defined == VIEWSET_AS_VIEW
    })
}
