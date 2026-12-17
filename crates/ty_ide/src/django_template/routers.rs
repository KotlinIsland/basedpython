//! the routes a rest framework router serves, as its `urls` builds them
//!
//! ```py
//! router = DefaultRouter()
//! router.register("books", BookViewSet)
//!
//! urlpatterns = [path("api/", include(router.urls))]
//! ```
//!
//! `router.urls` is a list only running the router makes, so it is read the way
//! `SimpleRouter.get_urls()` makes it: for each registration, each route of the router class's
//! `routes`, with an `@action()` route for each action of the viewset in the place of the
//! dynamic route of its kind, at the pattern the route's `url` makes of the prefix, the lookup
//! the viewset names and the router's trailing slash. a route serves the methods its mapping
//! binds to a method the viewset has, by what the viewset's view answers, and a route none of
//! whose methods the viewset has is left out, as `get_method_map()` leaves it. a
//! `DefaultRouter` adds the index of what it registers and, for each route, one with a format
//! suffix
//!
//! a router is read only where how it builds its routes can be: a router class of the project's
//! or a library's that changes how the routes are built, rather than only the `routes` they are
//! built from, a router used otherwise than by `register()` before its `urls` is read, a prefix
//! that isn't known, and what makes `register()` or `urls` raise each leave the router's routes
//! out. a registration whose viewset's methods can't all be read, or that changes what rest
//! framework's `ViewSetMixin` binds, leaves out its own routes and, as django serves a request by
//! the first pattern that matches it, each later route whose requests one of its routes may
//! match: every later route of a router of regular expressions, where a part of a pattern that
//! can't be read may close the group it is in and match anything, and in a router of `path()`
//! patterns each whose text up to its first converter may start as one of its routes does.
//! only what the module that builds the router and the module that reads its `urls` do with it
//! is read

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::{File, FileRange};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::find_node::covering_node;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;
use ty_module_resolver::file_to_module;
use ty_project::Db;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::types::ide_support::{
    ClassLineage, TypeHierarchyClass, class_lineage, string_literal_value,
};
use ty_python_semantic::{HasDefinition, HasType, ResolvedDefinition, SemanticModel};

use super::names::stores_attribute;
use super::settings::{Settings, Value, settings_files};
use super::templates::class_statement;
use super::view_methods::{
    Given, Literal, VIEWSET_MIXIN, VIEWSET_SET_ATTRIBUTES, ViewClass, bound_names,
    is_stub_only_protocol, names, qualified_name,
};
use crate::endpoints::single_definition;

/// where rest framework defines its routers
const ROUTERS: &str = "rest_framework.routers";
const SIMPLE_ROUTER: (&str, &str) = (ROUTERS, "SimpleRouter");
const DEFAULT_ROUTER: (&str, &str) = (ROUTERS, "DefaultRouter");

/// the property of `BaseRouter` that lists a router's patterns
const URLS: (&str, &str) = ("rest_framework.routers.BaseRouter", "urls");

/// the method of `BaseRouter` that registers a viewset
const REGISTER: (&str, &str) = ("rest_framework.routers.BaseRouter", "register");

/// the two kinds of route a router's `routes` holds
const ROUTE: (&str, &str) = (ROUTERS, "Route");
const DYNAMIC_ROUTE: (&str, &str) = (ROUTERS, "DynamicRoute");

/// what a router class may bind of its own without changing how its routes are built: what they
/// are built from, and whether a `DefaultRouter` adds its index and format suffixes
const ROUTER_DATA: [&str; 4] = [
    "routes",
    "include_root_view",
    "include_format_suffixes",
    "root_view_name",
];

/// the names every class binds that change nothing of it
const CLASS_NAMES: [&str; 3] = ["__doc__", "__module__", "__qualname__"];

/// the class a `DefaultRouter` serves its index with, by the name of its attribute
const ROOT_VIEW_ATTRIBUTE: &str = "APIRootView";

/// the setting the name of a format suffix's capture is read from, and the name rest framework
/// gives it where the setting doesn't
const REST_FRAMEWORK_SETTING: &str = "REST_FRAMEWORK";
const FORMAT_SUFFIX_KWARG: &str = "FORMAT_SUFFIX_KWARG";
const DEFAULT_FORMAT_SUFFIX_KWARG: &str = "format";

/// a route a router serves
pub(crate) struct RouterRoute<'db> {
    /// its pattern, as the router writes it
    pub(crate) pattern: String,
    /// whether the pattern is a regular expression, as `re_path()` takes, or a route, as
    /// `path()` takes
    pub(crate) regex: bool,
    /// the methods it serves, as [`crate::Endpoint::methods`] lists them
    pub(crate) methods: Vec<String>,
    pub(crate) handler: ResolvedDefinition<'db>,
    /// the `register(...)` call that adds it, or for an index the call that builds the router
    pub(crate) declaration: FileRange,
}

/// a route of a router class's `routes`
struct RouteTemplate {
    url: String,
    /// for a `Route`, the methods it serves with the method of the viewset that handles each;
    /// `None` for a `DynamicRoute`, which each action of its kind fills
    mapping: Option<Vec<(String, String)>>,
    detail: bool,
    initkwargs: Vec<(String, Option<Vec<String>>)>,
}

/// the router class `lineage` is, read
struct RouterClass {
    routes: Vec<RouteTemplate>,
    /// whether it serves an index and format suffixes, as a `DefaultRouter` does
    root_view: bool,
    format_suffixes: bool,
    /// the `DefaultRouter` it inherits, which says what its index is served by
    default_router: Option<usize>,
}

/// every route the router whose `urls` the attribute at `attribute` in `file` reads serves, or
/// `None` where they can't all be read
pub(crate) fn router_routes(
    db: &dyn Db,
    file: File,
    attribute: TextRange,
) -> Option<Vec<RouterRoute<'_>>> {
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let found = covering_node(parsed.syntax().into(), attribute)
        .find_first(|node| node.is_expr_attribute() && node.range() == attribute)
        .ok()?;
    let ast::AnyNodeRef::ExprAttribute(urls) = found.node() else {
        return None;
    };
    if !qualified_name(db, file, urls).is_some_and(|defined| names(&defined, URLS)) {
        return None;
    }
    let model = SemanticModel::new(db, program_file);
    let Some(ResolvedDefinition::Definition(router)) = single_definition(&model, &urls.value)
    else {
        return None;
    };

    // the router is built by a statement at the top of its module, `router = DefaultRouter()`
    let defining = router.file(db);
    let defining_program = db.program_file(defining);
    let defining_parsed = parsed_module(db, defining_program.python_file(db)).load(db);
    let target = router.focus_range(db, &defining_parsed).range();
    let suite = defining_parsed.suite();
    let (built_at, built) = suite.iter().enumerate().find_map(|(index, statement)| {
        let Stmt::Assign(assign) = statement else {
            return None;
        };
        let [Expr::Name(name)] = assign.targets.as_slice() else {
            return None;
        };
        (name.range() == target).then_some((index, &*assign.value))
    })?;
    let Expr::Call(construction) = built else {
        return None;
    };
    let defining_model = SemanticModel::new(db, defining_program);
    let lineage = construction
        .func
        .inferred_type(&defining_model)
        .and_then(|class| class_lineage(db, class))?;
    let class = RouterClass::read(db, defining, &lineage)?;
    let (trailing_slash, regex) = construction_arguments(construction, &class)?;

    // what runs before `urls` is read: the rest of the module that builds the router, and the
    // module that reads it up to the statement that does
    let read_at = parsed
        .suite()
        .iter()
        .position(|statement| statement.range().contains_range(attribute))?;
    let mut statements: Vec<(File, &[Stmt])> = Vec::new();
    if defining == file {
        statements.push((defining, suite.get(built_at + 1..read_at)?));
    } else {
        statements.push((defining, &suite[built_at + 1..]));
        statements.push((file, &parsed.suite()[..read_at]));
    }
    let mut registrations = Vec::new();
    for (in_file, statements) in statements {
        let model = SemanticModel::new(db, db.program_file(in_file));
        for statement in statements {
            if let Stmt::Expr(expression) = statement
                && let Expr::Call(call) = &*expression.value
                && let Expr::Attribute(method) = &*call.func
                && is_router(&model, &method.value, router)
                && qualified_name(db, in_file, &*call.func)
                    .is_some_and(|defined| names(&defined, REGISTER))
            {
                if uses_router(&model, router, |finder| {
                    finder.visit_arguments(&call.arguments);
                }) {
                    return None;
                }
                registrations.push(registration(db, in_file, &model, call)?);
            } else if uses_router(&model, router, |finder| finder.visit_stmt(statement)) {
                return None;
            }
        }
    }

    // `register()` refuses a basename it was given before
    let mut basenames = FxHashSet::default();
    for registration in &registrations {
        if let Basename::Given(basename) = &registration.basename
            && !basenames.insert(basename)
        {
            return None;
        }
    }

    // each route, with how many of the registrations whose routes can't all be read come before
    // it
    let mut routes = Vec::new();
    let mut unread: Vec<&str> = Vec::new();
    for registration in &registrations {
        let found = match &registration.viewset {
            Ok(viewset) => {
                registration_routes(db, &class, registration, viewset, &trailing_slash, regex)
            }
            Err(unlisted) => Err(*unlisted),
        };
        match found {
            Ok(found) => routes.extend(found.into_iter().map(|route| (route, unread.len()))),
            Err(Unlisted::Registration) => unread.push(&registration.prefix),
            Err(Unlisted::Router) => return None,
        }
    }
    if class.root_view {
        let declaration = FileRange::new(defining, construction.range());
        let root = root_route(db, defining, &lineage, &class, declaration)?;
        routes.push((root, unread.len()));
    }
    if class.format_suffixes
        && let Some(kwarg) = format_suffix_kwarg(db)
    {
        routes = routes
            .into_iter()
            .flat_map(|(route, before)| {
                let suffixed = suffixed(&route, &kwarg);
                [(route, before), (suffixed, before)]
            })
            .collect();
    }

    // django serves a request by the first pattern that matches it
    Some(
        routes
            .into_iter()
            .filter(|(route, before)| {
                let reach = Reach::of(&route.pattern);
                unread[..*before]
                    .iter()
                    .all(|prefix| !class.may_take(prefix, &trailing_slash, regex, &reach))
            })
            .map(|(route, _)| route)
            .collect(),
    )
}

/// why the routes of a registration aren't listed
#[derive(Clone, Copy)]
enum Unlisted {
    /// what is read makes `register()` or the router's `urls` raise, which then serves nothing,
    /// or can't say where the router's routes are: none of the router's routes is listed
    Router,
    /// the registration's own routes can't all be read
    Registration,
}

/// the requests a pattern of `path()`'s syntax may match, by the text each starts with
struct Reach {
    /// the text before the pattern's first part that isn't matched as it is written
    literal: String,
    /// whether that text is the whole pattern, which matches only a request for it
    exact: bool,
}

impl Reach {
    /// what `pattern` may match: `path()` matches the text of a pattern before its first
    /// `<converter:name>` as it is written, from the start of the request
    fn of(pattern: &str) -> Self {
        match pattern.find('<') {
            Some(at) => Reach {
                literal: pattern[..at].to_string(),
                exact: false,
            },
            None => Reach {
                literal: pattern.to_string(),
                exact: true,
            },
        }
    }

    /// what the route `format_suffix_patterns()` adds after one that matches what `self` does
    /// may match: `rstrip('$').rstrip('/')` of the route, and a format suffix
    fn suffixed(&self) -> Reach {
        Reach {
            literal: self
                .literal
                .trim_end_matches('$')
                .trim_end_matches('/')
                .to_string(),
            exact: false,
        }
    }

    /// whether a request may match both `self` and `other`
    fn overlaps(&self, other: &Reach) -> bool {
        match (self.exact, other.exact) {
            (true, true) => self.literal == other.literal,
            (true, false) => self.literal.starts_with(&other.literal),
            (false, true) => other.literal.starts_with(&self.literal),
            (false, false) => {
                self.literal.starts_with(&other.literal) || other.literal.starts_with(&self.literal)
            }
        }
    }
}

/// whether `expr` names the router `router`
fn is_router(model: &SemanticModel<'_>, expr: &Expr, router: Definition<'_>) -> bool {
    matches!(
        single_definition(model, expr),
        Some(ResolvedDefinition::Definition(definition)) if definition == router
    )
}

/// whether anything `visit` visits names the router `router`, other than to read its `urls`
fn uses_router<'db>(
    model: &SemanticModel<'db>,
    router: Definition<'db>,
    visit: impl FnOnce(&mut UseFinder<'_, 'db>),
) -> bool {
    let mut finder = UseFinder {
        model,
        router,
        found: false,
    };
    visit(&mut finder);
    finder.found
}

/// finds a use of a router
struct UseFinder<'m, 'db> {
    model: &'m SemanticModel<'db>,
    router: Definition<'db>,
    found: bool,
}

impl<'ast> Visitor<'ast> for UseFinder<'_, '_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Attribute(attribute)
                if attribute.attr.as_str() == "urls"
                    && matches!(attribute.ctx, ExprContext::Load)
                    && attribute.value.is_name_expr() => {}
            Expr::Name(name) => {
                let named = single_definition(self.model, expr);
                self.found |= match named {
                    Some(ResolvedDefinition::Definition(definition)) => definition == self.router,
                    Some(_) => false,
                    // a name bound more than once may be bound to the router
                    None => {
                        !matches!(name.ctx, ExprContext::Store)
                            && name.id.as_str() == router_name(self.model, self.router)
                    }
                };
            }
            _ => walk_expr(self, expr),
        }
    }
}

/// the name the router is bound to
fn router_name(model: &SemanticModel<'_>, router: Definition<'_>) -> String {
    router.name(model.db()).unwrap_or_default()
}

/// the trailing slash and whether the patterns are regular expressions, by what the router is
/// built with: `SimpleRouter(trailing_slash=True, use_regex_path=True)`, and a `DefaultRouter`'s
/// `root_renderers`, which change nothing of its patterns
fn construction_arguments(call: &ast::ExprCall, class: &RouterClass) -> Option<(String, bool)> {
    let arguments = &call.arguments;
    if arguments.args.len() > 2 || arguments.args.iter().any(Expr::is_starred_expr) {
        return None;
    }
    for keyword in &arguments.keywords {
        let name = keyword.arg.as_ref()?.as_str();
        let known = ["trailing_slash", "use_regex_path"].contains(&name)
            || (name == "root_renderers" && class.default_router.is_some());
        if !known {
            return None;
        }
    }
    let flag = |name: &str, position: usize| match arguments
        .find_argument_value(name, position)
        .map(Literal::of)
    {
        None => Some(true),
        Some(Literal::Bool(value)) => Some(value),
        Some(_) => None,
    };
    let trailing_slash = if flag("trailing_slash", 0)? { "/" } else { "" };
    Some((trailing_slash.to_string(), flag("use_regex_path", 1)?))
}

impl RouterClass {
    /// read the router class `lineage`, `None` where it is no rest framework router, or one of
    /// its classes changes how its routes are built
    fn read(db: &dyn Db, importing: File, lineage: &ClassLineage<'_>) -> Option<Self> {
        let class = ViewClass::read_bindings(db, importing, lineage)?;
        if !class.inherits(SIMPLE_ROUTER) {
            return None;
        }
        let identities: Vec<(CompactString, CompactString)> = lineage
            .classes
            .iter()
            .map(|class| {
                let module = file_to_module(db, class.file)?;
                Some((
                    module.name(db).as_str().to_compact_string(),
                    class.name.as_str().to_compact_string(),
                ))
            })
            .collect::<Option<_>>()?;
        let is_rest_framework = |(module, _): &(CompactString, CompactString)| module == ROUTERS;

        // what rest framework's routers bind is what builds the routes
        let mut builders: FxHashSet<CompactString> = FxHashSet::default();
        for (class, identity) in lineage.classes.iter().zip(&identities) {
            if is_rest_framework(identity) {
                builders.extend(class_statement(db, importing, class, |_, statement| {
                    bound_names(&statement.body).into_keys().collect::<Vec<_>>()
                })?);
            }
        }
        for (class, identity) in lineage.classes.iter().zip(&identities) {
            if is_rest_framework(identity) || identity == &("builtins".into(), "object".into()) {
                continue;
            }
            let changes = class_statement(db, importing, class, |_, statement| {
                !statement.decorator_list.is_empty()
                    || bound_names(&statement.body).into_keys().any(|name| {
                        !ROUTER_DATA.contains(&name.as_str())
                            && !CLASS_NAMES.contains(&name.as_str())
                            && (builders.contains(&name)
                                || (name.starts_with("__") && name.ends_with("__")))
                    })
                    || builders
                        .iter()
                        .any(|name| stores_attribute(&statement.body, name))
            })?;
            if changes {
                return None;
            }
        }

        let default_router = identities
            .iter()
            .position(|identity| identity.0 == DEFAULT_ROUTER.0 && identity.1 == DEFAULT_ROUTER.1);
        let flag = |name: &str| match class.value(name)? {
            Literal::Bool(value) => Some(value),
            _ => None,
        };
        let (root_view, format_suffixes) = match default_router {
            Some(_) => (flag("include_root_view")?, flag("include_format_suffixes")?),
            None => (false, false),
        };

        // the routes, by the first class that binds them
        let binding = lineage.classes.iter().zip(&identities).find(|(class, _)| {
            class_statement(db, importing, class, |_, statement| {
                bound_names(&statement.body).contains_key("routes")
            })
            .unwrap_or(false)
        })?;
        let routes = class_statement(db, importing, binding.0, |file, statement| {
            route_templates(db, file, &statement.body, is_rest_framework(binding.1))
        })??;
        // `str.format()` fails on a field of a route's `url` the router doesn't give, which for
        // a `DynamicRoute` is what is left once `{url_path}` is replaced
        for route in &routes {
            let url = match route.mapping {
                Some(_) => route.url.clone(),
                None => route.url.replace("{url_path}", ""),
            };
            format(&url, "", "", "")?;
        }

        Some(Self {
            routes,
            root_view,
            format_suffixes,
            default_router,
        })
    }

    /// whether a route a registration at `prefix` whose routes can't all be read may make can
    /// match a request `reach` matches. in a router of regular expressions, a part of its pattern
    /// that can't be read, its viewset's `lookup_value_regex` or an action's `url_path`, may
    /// close the group it is written in and match anything
    fn may_take(&self, prefix: &str, trailing_slash: &str, regex: bool, reach: &Reach) -> bool {
        if regex {
            return true;
        }
        self.routes.iter().any(|route| {
            let taken = route.reach(prefix, trailing_slash);
            taken.overlaps(reach) || (self.format_suffixes && taken.suffixed().overlaps(reach))
        })
    }
}

impl RouteTemplate {
    /// what the route may match in a router of `path()` patterns, for a registration at `prefix`
    /// whose lookup and actions aren't known
    fn reach(&self, prefix: &str, trailing_slash: &str) -> Reach {
        let url = self.url.strip_prefix('^').unwrap_or(&self.url);
        let url = url.strip_suffix('$').unwrap_or(url);
        let mut known = String::new();
        let mut whole = true;
        let mut characters = url.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '{' | '}' if characters.peek() == Some(&character) => {
                    characters.next();
                    known.push(character);
                }
                '{' => {
                    let field: String = characters
                        .by_ref()
                        .take_while(|character| *character != '}')
                        .collect();
                    match field.as_str() {
                        "prefix" => known.push_str(prefix),
                        "trailing_slash" => known.push_str(trailing_slash),
                        _ => {
                            whole = false;
                            break;
                        }
                    }
                }
                character => known.push(character),
            }
        }
        if prefix.is_empty()
            && let Some(rest) = known.strip_prefix('/')
        {
            known = rest.to_string();
        }
        let mut reach = Reach::of(&known);
        reach.exact &= whole;
        reach
    }
}

/// the routes `routes = [...]` binds in a class body, written in `file`, each a `Route(...)` or
/// a `DynamicRoute(...)`. `own` is whether the body is rest framework's own module, where the
/// two are its own names
fn route_templates(
    db: &dyn Db,
    file: File,
    body: &[Stmt],
    own: bool,
) -> Option<Vec<RouteTemplate>> {
    // the last statement that binds `routes` is the one the class keeps
    let binding = body
        .iter()
        .rev()
        .find(|statement| bound_names(std::slice::from_ref(*statement)).contains_key("routes"))?;
    let Stmt::Assign(assign) = binding else {
        return None;
    };
    let ([Expr::Name(_)], Expr::List(list)) = (assign.targets.as_slice(), &*assign.value) else {
        return None;
    };
    let model = SemanticModel::new(db, db.program_file(file));
    list.elts
        .iter()
        .map(|element| {
            let Expr::Call(call) = element else {
                return None;
            };
            let kind = route_kind(db, file, &model, &call.func, own)?;
            let arguments = &call.arguments;
            let dynamic = kind == DYNAMIC_ROUTE;
            let fields: &[&str] = if dynamic {
                &["url", "name", "detail", "initkwargs"]
            } else {
                &["url", "mapping", "name", "detail", "initkwargs"]
            };
            if arguments.args.len() + arguments.keywords.len() != fields.len()
                || arguments.args.iter().any(Expr::is_starred_expr)
                || arguments.keywords.iter().any(|keyword| {
                    keyword
                        .arg
                        .as_ref()
                        .is_none_or(|arg| !fields.contains(&arg.as_str()))
                })
            {
                return None;
            }
            let field = |name: &str| {
                arguments.find_argument_value(name, fields.iter().position(|field| *field == name)?)
            };
            let Literal::Str(url) = Literal::of(field("url")?) else {
                return None;
            };
            let Literal::Bool(detail) = Literal::of(field("detail")?) else {
                return None;
            };
            let mapping = if dynamic {
                None
            } else {
                Some(string_dict(field("mapping")?)?)
            };
            let Expr::Dict(initkwargs) = field("initkwargs")? else {
                return None;
            };
            let initkwargs = initkwargs
                .items
                .iter()
                .map(|item| {
                    let Literal::Str(key) = Literal::of(item.key.as_ref()?) else {
                        return None;
                    };
                    // a route's own `http_method_names` is what its views answer for
                    if key == "http_method_names" {
                        return None;
                    }
                    Some((key, None))
                })
                .collect::<Option<_>>()?;
            Some(RouteTemplate {
                url,
                mapping,
                detail,
                initkwargs,
            })
        })
        .collect()
}

/// which of rest framework's two kinds of route `callee` makes
fn route_kind(
    db: &dyn Db,
    file: File,
    model: &SemanticModel<'_>,
    callee: &Expr,
    own: bool,
) -> Option<(&'static str, &'static str)> {
    if let Some(defined) = qualified_name(db, file, callee) {
        return [ROUTE, DYNAMIC_ROUTE]
            .into_iter()
            .find(|kind| names(&defined, *kind));
    }
    // rest framework's own module is one its stub stands in for, which gives what the module
    // defines no dotted name: there the two are the module's own `namedtuple()`s
    if !own {
        return None;
    }
    let Some(ResolvedDefinition::Definition(definition)) = single_definition(model, callee) else {
        return None;
    };
    if definition.file(db) != file || !matches!(definition.kind(db), DefinitionKind::Assignment(_))
    {
        return None;
    }
    let name = definition.name(db)?;
    [ROUTE, DYNAMIC_ROUTE]
        .into_iter()
        .find(|kind| kind.1 == name)
}

/// a dict display of strings to strings
fn string_dict(expr: &Expr) -> Option<Vec<(String, String)>> {
    let Expr::Dict(dict) = expr else {
        return None;
    };
    dict.items
        .iter()
        .map(|item| {
            let (Literal::Str(key), Literal::Str(value)) =
                (Literal::of(item.key.as_ref()?), Literal::of(&item.value))
            else {
                return None;
            };
            Some((key, value))
        })
        .collect()
}

/// a `register(prefix, viewset, basename=None)` call
struct Registration<'db> {
    prefix: String,
    basename: Basename,
    /// the viewset, or why its routes aren't listed where it can't be read in full
    viewset: Result<Viewset<'db>, Unlisted>,
    call: FileRange,
}

/// the basename a registration is given
enum Basename {
    Given(String),
    /// the one `register()` names after the viewset's queryset, given none
    OfQueryset,
    /// one that isn't a literal string
    Unknown,
}

/// a registration's viewset, read in full
struct Viewset<'db> {
    class: ViewClass,
    handler: ResolvedDefinition<'db>,
}

/// the registration `call` makes, `None` where `register()` refuses it or the prefix isn't known
fn registration<'db>(
    db: &'db dyn Db,
    file: File,
    model: &SemanticModel<'db>,
    call: &ast::ExprCall,
) -> Option<Registration<'db>> {
    let arguments = &call.arguments;
    if arguments.len() > 3
        || arguments.args.iter().any(Expr::is_starred_expr)
        || arguments.keywords.iter().any(|keyword| {
            keyword
                .arg
                .as_ref()
                .is_none_or(|arg| !["prefix", "viewset", "basename"].contains(&arg.as_str()))
        })
    {
        return None;
    }
    let prefix = string_literal_value(model, arguments.find_argument_value("prefix", 0)?)?;
    let viewset = arguments.find_argument_value("viewset", 1)?;
    let basename = match arguments.find_argument_value("basename", 2) {
        None => Basename::OfQueryset,
        Some(basename) if matches!(Literal::of(basename), Literal::None) => Basename::OfQueryset,
        Some(basename) => match string_literal_value(model, basename) {
            Some(basename) => Basename::Given(basename),
            None => Basename::Unknown,
        },
    };
    let viewset = match read_viewset(db, file, model, viewset) {
        Ok(viewset) => {
            // `register()` refuses a viewset without a queryset to name its routes after
            if matches!(basename, Basename::OfQueryset)
                && matches!(viewset.class.value("queryset"), None | Some(Literal::None))
            {
                return None;
            }
            Ok(viewset)
        }
        Err(Unlisted::Router) => return None,
        Err(Unlisted::Registration) => Err(Unlisted::Registration),
    };
    Some(Registration {
        prefix,
        basename,
        viewset,
        call: FileRange::new(file, call.range()),
    })
}

/// the viewset `expr` names
fn read_viewset<'db>(
    db: &'db dyn Db,
    file: File,
    model: &SemanticModel<'db>,
    expr: &Expr,
) -> Result<Viewset<'db>, Unlisted> {
    let unread = Unlisted::Registration;
    let handler = single_definition(model, expr).ok_or(unread)?;
    let lineage = expr
        .inferred_type(model)
        .and_then(|class| class_lineage(db, class))
        .ok_or(unread)?;
    let class = ViewClass::read(db, file, &lineage).ok_or(unread)?;
    // `get_urls()` calls the viewset's `get_extra_actions()`, which a class that isn't a
    // `ViewSetMixin` has only where it defines one
    if !class.inherits(VIEWSET_MIXIN) {
        return Err(match class.has("get_extra_actions") {
            Some(false) => Unlisted::Router,
            _ => unread,
        });
    }
    if class.decorates_otherwise() || changes_viewset_mixin(db, file, &lineage).ok_or(unread)? {
        return Err(unread);
    }
    Ok(Viewset { class, handler })
}

/// whether a class of the viewset `lineage` changes what `ViewSetMixin` binds, which the router
/// and the view `ViewSetMixin.as_view()` makes call on the viewset as they build and serve its
/// routes: `get_extra_actions()` for one, which says what its `@action()` routes are. a class
/// before `ViewSetMixin` in the method resolution order may bind such a member over it, and any
/// class may store one on the class or the instance
fn changes_viewset_mixin(db: &dyn Db, importing: File, lineage: &ClassLineage<'_>) -> Option<bool> {
    let is = |class: &TypeHierarchyClass<'_>, (module, name): (&str, &str)| {
        class.name.as_str() == name
            && file_to_module(db, class.file)
                .is_some_and(|defined| defined.name(db).as_str() == module)
    };
    let mixin_at = lineage
        .classes
        .iter()
        .position(|class| is(class, VIEWSET_MIXIN))?;
    let members: Vec<CompactString> =
        class_statement(db, importing, &lineage.classes[mixin_at], |_, statement| {
            bound_names(&statement.body).into_keys().collect()
        })?;
    for (at, class) in lineage.classes.iter().enumerate() {
        if at == mixin_at || is(class, ("builtins", "object")) {
            continue;
        }
        let changes = class_statement(db, importing, class, |_, statement| {
            (at < mixin_at
                && bound_names(&statement.body)
                    .keys()
                    .any(|name| members.contains(name)))
                || members
                    .iter()
                    .any(|name| stores_attribute(&statement.body, name))
        });
        match changes {
            Some(true) => return Some(true),
            Some(false) => {}
            None if is_stub_only_protocol(db, importing, class) => {}
            None => return None,
        }
    }
    Some(false)
}

/// the routes `SimpleRouter.get_urls()` makes for one registration
fn registration_routes<'db>(
    db: &'db dyn Db,
    class: &RouterClass,
    registration: &Registration<'db>,
    viewset: &Viewset<'db>,
    trailing_slash: &str,
    regex: bool,
) -> Result<Vec<RouterRoute<'db>>, Unlisted> {
    let unread = Unlisted::Registration;
    let handler = &viewset.handler;
    let viewset = &viewset.class;
    // a part that can't be read leaves the registration's routes out, once every route is read
    // for what makes `urls` raise
    let lookup = lookup(viewset, regex);
    let mut complete = lookup.is_some();

    // `get_routes()` refuses an action named like a method a route maps
    let actions = viewset.actions().ok_or(unread)?;
    let known: FxHashSet<&str> = class
        .routes
        .iter()
        .flat_map(|route| route.mapping.iter().flatten())
        .map(|(_, action)| action.as_str())
        .collect();
    if actions
        .iter()
        .any(|(action, ..)| known.contains(action.name.as_str()))
    {
        return Err(Unlisted::Router);
    }

    let mut routes = Vec::new();
    for template in &class.routes {
        let url = if regex {
            template.url.clone()
        } else {
            // a router of `path()` patterns strips each route of its anchors
            let url = template.url.strip_prefix('^').unwrap_or(&template.url);
            url.strip_suffix('$').unwrap_or(url).to_string()
        };
        match &template.mapping {
            Some(mapping) => routes.push((
                url,
                mapping.clone(),
                template.initkwargs.clone(),
                handler.clone(),
            )),
            None => {
                for (action, file, name) in &actions {
                    if action.detail != template.detail {
                        continue;
                    }
                    let path = action.url_path.replace('{', "{{").replace('}', "}}");
                    let mut initkwargs = template.initkwargs.clone();
                    initkwargs.extend(action.initkwargs.iter().cloned());
                    routes.push((
                        url.replace("{url_path}", &path),
                        action.mapping.clone(),
                        initkwargs,
                        method(db, *file, *name).unwrap_or_else(|| handler.clone()),
                    ));
                }
            }
        }
    }

    let mut found = Vec::new();
    for (url, mapping, mut initkwargs, handler) in routes {
        // only what the viewset has is bound
        let mut bound = Vec::new();
        let mut bound_known = true;
        for (method, action) in mapping {
            match viewset.has(&action) {
                Some(true) => bound.push(method),
                Some(false) => {}
                None => bound_known = false,
            }
        }
        initkwargs.push(("basename".to_string(), None));
        initkwargs.push(("detail".to_string(), None));
        // the view is made where the mapping binds anything
        let made = !bound.is_empty();
        if made || !bound_known {
            match as_view_refuses(viewset, &initkwargs) {
                Some(true) if made => return Err(Unlisted::Router),
                Some(false) => {}
                _ => complete = false,
            }
        }
        if !bound_known {
            complete = false;
            continue;
        }
        if !made {
            continue;
        }
        let Some(lookup) = &lookup else {
            continue;
        };
        let mut pattern =
            format(&url, &registration.prefix, lookup, trailing_slash).ok_or(Unlisted::Router)?;
        if registration.prefix.is_empty() {
            if regex {
                if let Some(rest) = pattern.strip_prefix("^/") {
                    pattern = format!("^{rest}");
                }
            } else if pattern.is_empty() {
                // `get_urls()` reads the first character of the pattern, which raises
                return Err(Unlisted::Router);
            } else if let Some(rest) = pattern.strip_prefix('/') {
                pattern = rest.to_string();
            }
        }
        found.push(RouterRoute {
            pattern,
            regex,
            methods: viewset_methods(viewset, &initkwargs, bound),
            handler,
            declaration: registration.call,
        });
    }
    if complete { Ok(found) } else { Err(unread) }
}

/// whether `viewset.as_view(mapping, **initkwargs)` refuses what it is given, `None` where that
/// can't be read
fn as_view_refuses(
    viewset: &ViewClass,
    initkwargs: &[(String, Option<Vec<String>>)],
) -> Option<bool> {
    let given = |name: &str| initkwargs.iter().any(|(given, _)| given == name);
    if given("name") && given("suffix") {
        return Some(true);
    }
    // a method's name, and a name the viewset has no attribute for
    let refused = viewset.http_method_names();
    let mut known = refused.is_some();
    for (name, _) in initkwargs {
        if refused
            .as_ref()
            .is_some_and(|refused| refused.contains(name))
        {
            return Some(true);
        }
        if VIEWSET_SET_ATTRIBUTES.contains(&name.as_str()) {
            continue;
        }
        match viewset.has(name) {
            Some(true) => {}
            Some(false) => return Some(true),
            None => known = false,
        }
    }
    known.then_some(false)
}

/// the methods the view `viewset.as_view(mapping, **initkwargs)` answers, which binds the
/// methods `bound`
fn viewset_methods(
    viewset: &ViewClass,
    initkwargs: &[(String, Option<Vec<String>>)],
    mut bound: Vec<String>,
) -> Vec<String> {
    let mut made = Given::default();
    for (name, value) in initkwargs {
        if let Some(value) = value {
            made.http_method_names = Some(value.clone());
        } else {
            made.attributes.push(name.clone());
        }
    }
    // the view binds GET's action to HEAD as well where the mapping binds no HEAD
    if bound.iter().any(|method| method == "get") && !bound.iter().any(|method| method == "head") {
        bound.push("head".to_string());
    }
    made.actions = bound;
    viewset.methods(&made, false).unwrap_or_default()
}

/// the pattern `SimpleRouter.get_lookup_regex()` matches one object of a viewset with
fn lookup(viewset: &ViewClass, regex: bool) -> Option<String> {
    let lookup_field = match viewset.value("lookup_field") {
        None => "pk".to_string(),
        Some(Literal::Str(field)) => field,
        Some(_) => return None,
    };
    let kwarg = match viewset.value("lookup_url_kwarg") {
        None | Some(Literal::None) => lookup_field,
        Some(Literal::Str(kwarg)) if kwarg.is_empty() => lookup_field,
        Some(Literal::Str(kwarg)) => kwarg,
        Some(_) => return None,
    };
    let converter = if regex {
        None
    } else {
        match viewset.value("lookup_value_converter") {
            None | Some(Literal::None) => None,
            Some(Literal::Str(converter)) => Some(converter),
            Some(_) => return None,
        }
    };
    let value = match converter {
        Some(converter) => converter,
        None => match viewset.value("lookup_value_regex") {
            None if regex => "[^/.]+".to_string(),
            None => "str".to_string(),
            Some(Literal::Str(value)) => value,
            Some(_) => return None,
        },
    };
    Some(if regex {
        format!("(?P<{kwarg}>{value})")
    } else {
        format!("<{value}:{kwarg}>")
    })
}

/// `url.format(prefix=..., lookup=..., trailing_slash=...)`, `None` where `str.format()` would
/// fail or take a field this doesn't read
fn format(url: &str, prefix: &str, lookup: &str, trailing_slash: &str) -> Option<String> {
    let mut formatted = String::new();
    let mut characters = url.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '{' if characters.peek() == Some(&'{') => {
                characters.next();
                formatted.push('{');
            }
            '}' if characters.peek() == Some(&'}') => {
                characters.next();
                formatted.push('}');
            }
            '{' => {
                let mut field = String::new();
                loop {
                    match characters.next()? {
                        '}' => break,
                        character => field.push(character),
                    }
                }
                formatted.push_str(match field.as_str() {
                    "prefix" => prefix,
                    "lookup" => lookup,
                    "trailing_slash" => trailing_slash,
                    _ => return None,
                });
            }
            '}' => return None,
            character => formatted.push(character),
        }
    }
    Some(formatted)
}

/// the method whose name is at `name` in `file`
fn method(db: &dyn Db, file: File, name: TextRange) -> Option<ResolvedDefinition<'_>> {
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let found = covering_node(parsed.syntax().into(), name)
        .find_first(|node| {
            node.as_stmt_function_def()
                .is_some_and(|function| function.name.range() == name)
        })
        .ok()?;
    let ast::AnyNodeRef::StmtFunctionDef(function) = found.node() else {
        return None;
    };
    let model = SemanticModel::new(db, program_file);
    Some(ResolvedDefinition::Definition(function.definition(&model)))
}

/// the index a `DefaultRouter` serves, `path("", APIRootView.as_view(...))`, by its class's
/// `APIRootView`
fn root_route<'db>(
    db: &'db dyn Db,
    importing: File,
    lineage: &ClassLineage<'db>,
    class: &RouterClass,
    declaration: FileRange,
) -> Option<RouterRoute<'db>> {
    let default_router = &lineage.classes[class.default_router?];
    let (handler, methods) = class_statement(db, importing, default_router, |file, statement| {
        let value = statement
            .body
            .iter()
            .rev()
            .find_map(|statement| match statement {
                Stmt::Assign(assign) => match assign.targets.as_slice() {
                    [Expr::Name(target)] if target.id.as_str() == ROOT_VIEW_ATTRIBUTE => {
                        Some(&*assign.value)
                    }
                    _ => None,
                },
                _ => None,
            })?;
        let model = SemanticModel::new(db, db.program_file(file));
        let handler = single_definition(&model, value)?;
        let methods = value
            .inferred_type(&model)
            .and_then(|class| class_lineage(db, class))
            .and_then(|lineage| ViewClass::read(db, file, &lineage))
            .and_then(|view| {
                let given = Given {
                    attributes: vec!["api_root_dict".to_string()],
                    ..Given::default()
                };
                view.methods(&given, true)
            })
            .unwrap_or_default();
        Some((handler, methods))
    })??;
    Some(RouterRoute {
        pattern: String::new(),
        regex: false,
        methods,
        handler,
        declaration,
    })
}

/// the route `format_suffix_patterns()` adds after `route`, which takes a format suffix
fn suffixed<'db>(route: &RouterRoute<'db>, kwarg: &str) -> RouterRoute<'db> {
    let stem = route.pattern.trim_end_matches('$').trim_end_matches('/');
    let pattern = if route.regex {
        format!(r"{stem}\.(?P<{kwarg}>[a-z0-9]+)/?$")
    } else {
        format!("{stem}<drf_format_suffix:{kwarg}>")
    };
    RouterRoute {
        pattern,
        regex: route.regex,
        methods: route.methods.clone(),
        handler: route.handler.clone(),
        declaration: route.declaration,
    }
}

/// the name rest framework gives a format suffix's capture, `REST_FRAMEWORK["FORMAT_SUFFIX_KWARG"]`,
/// where every settings module the project may run under agrees on one
fn format_suffix_kwarg(db: &dyn Db) -> Option<String> {
    let mut found: Option<String> = None;
    for settings in settings_files(db, db.project())? {
        let mut reader = Settings::new(db);
        let dicts = reader.dicts(
            settings,
            &Value::Name(REST_FRAMEWORK_SETTING.to_compact_string()),
        )?;
        let mut kwarg = DEFAULT_FORMAT_SUFFIX_KWARG.to_string();
        for (_, items) in dicts {
            for (key, value) in &items {
                if key.as_str() == FORMAT_SUFFIX_KWARG {
                    let Value::Str(value) = value else {
                        return None;
                    };
                    kwarg = value.to_string();
                }
            }
        }
        if found.as_ref().is_some_and(|found| *found != kwarg) {
            return None;
        }
        found = Some(kwarg);
    }
    found
}
