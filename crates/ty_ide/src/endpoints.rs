//! the HTTP endpoints a project serves: what an editor's *endpoints* view lists
//!
//! ```py
//! # app/items.py
//! router = APIRouter(prefix="/items")
//!
//! @router.get("/{item_id}")
//! def read_item(item_id: int) -> Item: ...
//!
//! # app/main.py
//! app = FastAPI()
//! app.include_router(items.router, prefix="/v1")
//! ```
//!
//! `read_item` serves `GET /v1/items/{item_id}` for the application `app.main.app`. every part of
//! that is read through what the code means rather than how it is spelled: `router.get` is a route
//! because it resolves to FastAPI's `APIRouter.get`, whatever the router is called and however it
//! was imported, the router `include_router` is handed is the one the route was declared on because
//! both names resolve to the same assignment, and the prefixes are what ty infers them to be, so a
//! prefix held in a constant is read as well as one written out
//!
//! django's routes are read the same way from the urlconf module `ROOT_URLCONF` names, or, in a
//! project whose settings do not name one, from every module with `urlpatterns` that no other
//! includes. the list `urlpatterns` holds is read as the checks of a route name read it, through
//! every statement that binds it: a spread, `left + right`, `+=`, `.append()` and an import of the
//! list from another module. an entry is a route when it is a call of `django.urls.path` or
//! `re_path`, an `include()` is followed to the module, the list or the module object it names,
//! and a view built by `as_view()`, django's own or a view class's override of it, is handled by
//! its class
//!
//! a route whose path, or a prefix it is mounted under, is not a string ty knows exactly is left
//! out rather than listed at a path it may not have

use ruff_db::files::{File, FileRange};
use ruff_db::parsed::parsed_module;
use ruff_python_ast::find_node::covering_node;
use ruff_python_ast::visitor::source_order::{self, SourceOrderVisitor};
use ruff_python_ast::{self as ast};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::file_to_module;
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::types::ide_support::{class_lineage, string_literal_value};
use ty_python_semantic::{
    HasDefinition, HasType, ImportAliasResolution, ResolvedDefinition, SemanticModel,
    class_definition_mro,
};

use crate::declaration::declaration;
use crate::django_template::{
    IncludedPatterns, UrlPattern, binds_urlpatterns, class_view_methods, function_view_methods,
    router_routes, urlconf_patterns,
};
use crate::goto::{GotoTarget, navigation_target};
use crate::{Db, NavigationTarget};

/// the framework that serves an endpoint
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Framework {
    FastApi,
    Django,
}

impl Framework {
    /// the name a client sees
    pub const fn as_str(self) -> &'static str {
        match self {
            Framework::FastApi => "fastapi",
            Framework::Django => "django",
        }
    }
}

/// one route a project declares
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub framework: Framework,
    /// the HTTP methods the route serves, upper case: `["GET"]`. empty for a route that serves
    /// every method, as each of django's does
    pub methods: Vec<String>,
    /// the path it is served at, with every prefix it is mounted under, and its parameters as the
    /// route writes them: `/v1/items/{item_id}`
    pub path: String,
    /// what handles a request to it
    pub handler: EndpointTarget,
    /// where the route is declared: the decorator, or the call that adds it, `path(...)` among them
    pub declaration: FileRange,
    /// the application that serves it: a FastAPI application, or the urlconf module django starts
    /// at. `None` for a route on a router no application includes
    pub application: Option<EndpointTarget>,
}

/// a declaration an endpoint names: its qualified name, where it has one, and where it is
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointTarget {
    pub name: Option<String>,
    pub target: NavigationTarget,
}

/// every endpoint the project's files declare, ordered by path and then by method
pub fn endpoints(db: &dyn Db) -> Vec<Endpoint> {
    let mut scan = FastApiScan::default();
    for file in db.project().files(db).iter() {
        let file = db.program_file(file);
        scan.scan_file(db, file);
    }
    let mut found = scan.endpoints(db);
    found.extend(django_endpoints(db));
    found.sort_by(|a, b| {
        (
            &a.path,
            &a.methods,
            a.declaration.file(),
            a.declaration.range().start(),
        )
            .cmp(&(
                &b.path,
                &b.methods,
                b.declaration.file(),
                b.declaration.range().start(),
            ))
    });
    found
}

/// the FastAPI class that holds the methods declaring routes on an application
const FASTAPI_APPLICATION: &str = "fastapi.applications.FastAPI";

/// the FastAPI class that holds the methods declaring routes on a router
const FASTAPI_ROUTER: &str = "fastapi.routing.APIRouter";

/// the decorators that declare a route for one method, by the method they name
const METHOD_DECORATORS: [&str; 8] = [
    "get", "post", "put", "patch", "delete", "options", "head", "trace",
];

/// the decorator that declares a route for the methods it is given
const API_ROUTE_DECORATOR: &str = "api_route";

/// the call that adds a route for a function it is handed rather than decorates
const ADD_API_ROUTE: &str = "add_api_route";

/// the call that mounts a router's routes on an application or another router
const INCLUDE_ROUTER: &str = "include_router";

/// what FastAPI serves a route declared without `methods` for
const DEFAULT_METHOD: &str = "GET";

/// whether routes are declared on an application or on a router
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Application,
    Router,
}

/// a route as declared, on the application or router `owner`
struct Route<'db> {
    owner: Definition<'db>,
    owner_kind: Owner,
    methods: Vec<String>,
    path: String,
    handler: ResolvedDefinition<'db>,
    declaration: FileRange,
}

/// a router mounted on an application or another router
struct Include<'db> {
    parent: Definition<'db>,
    parent_kind: Owner,
    router: Definition<'db>,
    prefix: String,
}

#[derive(Default)]
struct FastApiScan<'db> {
    routes: Vec<Route<'db>>,
    includes: Vec<Include<'db>>,
}

impl<'db> FastApiScan<'db> {
    fn scan_file(&mut self, db: &'db dyn Db, file: ProgramFile<'db>) {
        let parsed = parsed_module(db, file.python_file(db)).load(db);
        let mut visitor = FastApiVisitor {
            db,
            model: SemanticModel::new(db, file),
            file,
            scan: self,
        };
        visitor.visit_body(parsed.suite());
    }

    /// each route at every path an application serves it at, and a route on a router no
    /// application includes at the path the router gives it
    fn endpoints(&self, db: &'db dyn Db) -> Vec<Endpoint> {
        let mut found = Vec::new();
        let mut prefixes = FxHashMap::default();
        for route in &self.routes {
            let handler = target(db, &route.handler);
            let mounted = match route.owner_kind {
                Owner::Application => vec![(Some(route.owner), route.path.clone())],
                Owner::Router => {
                    let Some(own) = router_prefix(db, &mut prefixes, route.owner) else {
                        continue;
                    };
                    self.mounted(
                        db,
                        &mut prefixes,
                        route.owner,
                        format!("{own}{}", route.path),
                        &mut FxHashSet::default(),
                    )
                }
            };
            for (application, path) in mounted {
                found.push(Endpoint {
                    framework: Framework::FastApi,
                    methods: route.methods.clone(),
                    path,
                    handler: handler.clone(),
                    declaration: route.declaration,
                    application: application.map(|application| {
                        target(db, &ResolvedDefinition::Definition(application))
                    }),
                });
            }
        }
        found
    }

    /// every application `router` is mounted on, directly or through other routers, with the
    /// path that serves `path` there: FastAPI copies a router's routes into what includes it,
    /// under the include's prefix and the including router's own. a router no application
    /// includes is served nowhere, and answers itself with no application
    fn mounted(
        &self,
        db: &'db dyn Db,
        prefixes: &mut FxHashMap<Definition<'db>, Option<String>>,
        router: Definition<'db>,
        path: String,
        visiting: &mut FxHashSet<Definition<'db>>,
    ) -> Vec<(Option<Definition<'db>>, String)> {
        // a router included, around a loop, in itself is mounted nowhere new
        if !visiting.insert(router) {
            return Vec::new();
        }
        let mut found = Vec::new();
        let mut included = false;
        for include in self
            .includes
            .iter()
            .filter(|include| include.router == router)
        {
            included = true;
            let path = format!("{}{path}", include.prefix);
            match include.parent_kind {
                Owner::Application => found.push((Some(include.parent), path)),
                Owner::Router => {
                    let Some(own) = router_prefix(db, prefixes, include.parent) else {
                        continue;
                    };
                    found.extend(self.mounted(
                        db,
                        prefixes,
                        include.parent,
                        format!("{own}{path}"),
                        visiting,
                    ));
                }
            }
        }
        visiting.remove(&router);
        if !included {
            found.push((None, path));
        }
        found
    }
}

struct FastApiVisitor<'a, 'db> {
    db: &'db dyn Db,
    model: SemanticModel<'db>,
    file: ProgramFile<'db>,
    scan: &'a mut FastApiScan<'db>,
}

impl<'db> FastApiVisitor<'_, 'db> {
    /// the FastAPI method `function` resolves to, with whether it is an application's or a
    /// router's: `router.get` is the router's `get` for an `APIRouter` however it is spelled
    fn fastapi_method(&self, function: &ast::ExprAttribute) -> Option<Owner> {
        let db = self.db;
        let definitions = GotoTarget::Expression(ast::ExprRef::Attribute(function))
            .expression_definitions(&self.model, ImportAliasResolution::ResolveAliases)?;
        let mut owners = definitions.iter().map(|resolved| {
            let qualified = declaration(db, resolved)?.qualified_name?;
            let (class, method) = qualified.rsplit_once('.')?;
            if method != function.attr.as_str() {
                return None;
            }
            match class {
                FASTAPI_APPLICATION => Some(Owner::Application),
                FASTAPI_ROUTER => Some(Owner::Router),
                _ => None,
            }
        });
        let owner = owners.next()??;
        owners.all(|other| other == Some(owner)).then_some(owner)
    }

    /// the one assignment `receiver` names, which is how two mentions of an application or a
    /// router are known to be the same one
    fn assignment(&self, receiver: &ast::Expr) -> Option<Definition<'db>> {
        let definitions = GotoTarget::Expression(receiver.into())
            .expression_definitions(&self.model, ImportAliasResolution::ResolveAliases)?;
        let mut assignments = definitions.iter().map(|resolved| match resolved {
            ResolvedDefinition::Definition(definition) => Some(*definition),
            _ => None,
        });
        let first = assignments.next()??;
        assignments
            .all(|other| other == Some(first))
            .then_some(first)
    }

    /// the methods a route declared with `methods=` serves, or GET without it. `None` where
    /// `methods` is something other than a display of strings ty knows
    fn methods(&self, arguments: &ast::Arguments) -> Option<Vec<String>> {
        let Some(methods) = arguments.find_keyword("methods") else {
            return Some(vec![DEFAULT_METHOD.to_string()]);
        };
        let elements = match &methods.value {
            ast::Expr::List(list) => &list.elts,
            ast::Expr::Tuple(tuple) => &tuple.elts,
            ast::Expr::Set(set) => &set.elts,
            _ => return None,
        };
        elements
            .iter()
            .map(|element| {
                string_literal_value(&self.model, element).map(|method| method.to_uppercase())
            })
            .collect()
    }

    /// the route a decorator declares on `function`
    fn decorator(&mut self, decorator: &ast::Decorator, function: &ast::StmtFunctionDef) {
        let ast::Expr::Call(call) = &decorator.expression else {
            return;
        };
        let ast::Expr::Attribute(callee) = call.func.as_ref() else {
            return;
        };
        let name = callee.attr.as_str();
        let methods = if METHOD_DECORATORS.contains(&name) {
            vec![name.to_uppercase()]
        } else if name == API_ROUTE_DECORATOR {
            let Some(methods) = self.methods(&call.arguments) else {
                return;
            };
            methods
        } else {
            return;
        };
        let handler = ResolvedDefinition::Definition(function.definition(&self.model));
        self.route(call, callee, methods, handler);
    }

    /// `add_api_route(path, endpoint, methods=...)`, which declares a route for a function
    /// without decorating it
    fn add_api_route(&mut self, call: &ast::ExprCall, callee: &ast::ExprAttribute) {
        let Some(endpoint) = call.arguments.find_argument_value("endpoint", 1) else {
            return;
        };
        let Some(handler) = self.assignment(endpoint) else {
            return;
        };
        let Some(methods) = self.methods(&call.arguments) else {
            return;
        };
        self.route(
            call,
            callee,
            methods,
            ResolvedDefinition::Definition(handler),
        );
    }

    fn route(
        &mut self,
        call: &ast::ExprCall,
        callee: &ast::ExprAttribute,
        methods: Vec<String>,
        handler: ResolvedDefinition<'db>,
    ) {
        let Some(owner_kind) = self.fastapi_method(callee) else {
            return;
        };
        let Some(owner) = self.assignment(&callee.value) else {
            return;
        };
        let Some(path) = call
            .arguments
            .find_argument_value("path", 0)
            .and_then(|path| string_literal_value(&self.model, path))
        else {
            return;
        };
        self.scan.routes.push(Route {
            owner,
            owner_kind,
            methods,
            path,
            handler,
            declaration: FileRange::new(self.file.file(self.db), call.range()),
        });
    }

    /// `include_router(router, prefix=...)`, which mounts a router on what it is called on
    fn include_router(&mut self, call: &ast::ExprCall, callee: &ast::ExprAttribute) {
        let Some(parent_kind) = self.fastapi_method(callee) else {
            return;
        };
        let (Some(parent), Some(router)) = (
            self.assignment(&callee.value),
            call.arguments
                .find_argument_value("router", 0)
                .and_then(|router| self.assignment(router)),
        ) else {
            return;
        };
        let prefix = match call.arguments.find_keyword("prefix") {
            None => String::new(),
            Some(prefix) => match string_literal_value(&self.model, &prefix.value) {
                Some(prefix) => prefix,
                None => return,
            },
        };
        self.scan.includes.push(Include {
            parent,
            parent_kind,
            router,
            prefix,
        });
    }
}

impl<'a> SourceOrderVisitor<'a> for FastApiVisitor<'_, '_> {
    fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
        if let ast::Stmt::FunctionDef(function) = statement {
            for decorator in &function.decorator_list {
                self.decorator(decorator, function);
            }
        }
        source_order::walk_stmt(self, statement);
    }

    fn visit_expr(&mut self, expression: &'a ast::Expr) {
        if let ast::Expr::Call(call) = expression
            && let ast::Expr::Attribute(callee) = call.func.as_ref()
        {
            match callee.attr.as_str() {
                ADD_API_ROUTE => self.add_api_route(call, callee),
                INCLUDE_ROUTER => self.include_router(call, callee),
                _ => {}
            }
        }
        source_order::walk_expr(self, expression);
    }
}

/// the prefix a router declares its routes under, `APIRouter(prefix="/items")`, read once per
/// router. empty for a router built without one, and `None` for one whose prefix ty does not know
/// exactly, or which is not built where it is assigned
fn router_prefix<'db>(
    db: &'db dyn Db,
    prefixes: &mut FxHashMap<Definition<'db>, Option<String>>,
    router: Definition<'db>,
) -> Option<String> {
    prefixes
        .entry(router)
        .or_insert_with(|| {
            let file = router.program_file(db);
            let parsed = parsed_module(db, file.python_file(db)).load(db);
            let value = match router.kind(db) {
                DefinitionKind::Assignment(assignment) => assignment.value(&parsed),
                DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&parsed)?,
                _ => return None,
            };
            let ast::Expr::Call(call) = value else {
                return None;
            };
            match call.arguments.find_keyword("prefix") {
                None => Some(String::new()),
                Some(prefix) => string_literal_value(&SemanticModel::new(db, file), &prefix.value),
            }
        })
        .clone()
}

/// the functions an entry of `urlpatterns` is built with, by what they resolve to
const DJANGO_PATH: &str = "django.urls.conf.path";
const DJANGO_RE_PATH: &str = "django.urls.conf.re_path";

/// the method a class-based view is turned into a view function with
const DJANGO_AS_VIEW: &str = "django.views.generic.base.View.as_view";

/// the class whose `as_view()` turns a class-based view into a view function
const DJANGO_VIEW_MODULE: &str = "django.views.generic.base";
const DJANGO_VIEW: &str = "View";
const AS_VIEW: &str = "as_view";

/// the routes django serves, from the urlconf module `ROOT_URLCONF` names or, without one, from
/// every module of the project with `urlpatterns` that no other includes
fn django_endpoints(db: &dyn Db) -> Vec<Endpoint> {
    let roots = match *crate::django_template::django_root_urlconf(db, db.project()) {
        Some(root) => vec![db.program_file(root)],
        None => db
            .project()
            .source_files(db)
            .iter()
            .map(|file| db.program_file(file))
            .filter(|file| binds_urlpatterns(db, file.file(db)))
            .collect(),
    };
    let mut walks: Vec<(ProgramFile<'_>, DjangoWalk<'_>)> = roots
        .into_iter()
        .map(|root| (root, DjangoWalk::from_root(db, root)))
        .collect();
    let included: FxHashSet<ProgramFile<'_>> = walks
        .iter()
        .flat_map(|(_, walk)| walk.included.iter().copied())
        .collect();
    if walks.len() > 1 {
        walks.retain(|(root, _)| !included.contains(root));
    }
    walks
        .into_iter()
        .flat_map(|(root, walk)| {
            let application = target(db, &ResolvedDefinition::Module(root));
            walk.found.into_iter().map(move |route| Endpoint {
                framework: Framework::Django,
                methods: route.methods,
                path: route.path,
                handler: target(db, &route.handler),
                declaration: route.declaration,
                application: Some(application.clone()),
            })
        })
        .collect()
}

/// a route of django's url tree, with what handles it
pub(crate) struct DjangoRoute<'db> {
    /// the whole path, as [`Endpoint::path`] writes it
    pub(crate) path: String,
    pub(crate) handler: ResolvedDefinition<'db>,
    /// the `path(...)` or `re_path(...)` call
    pub(crate) declaration: FileRange,
    /// the `View.as_view(...)` call that makes a class the view, with the attributes it sets on
    /// each instance
    pub(crate) as_view: Option<FileRange>,
    /// the methods the view answers, as [`Endpoint::methods`] lists them
    pub(crate) methods: Vec<String>,
}

/// every route of the url tree django walks from the urlconf module `root`
pub(crate) fn django_routes<'db>(db: &'db dyn Db, root: ProgramFile<'db>) -> Vec<DjangoRoute<'db>> {
    DjangoWalk::from_root(db, root).found
}

/// a part of a route's pattern, as `path()` or `re_path()` writes it
#[derive(Clone)]
struct RoutePart {
    text: String,
    regex: bool,
}

/// the url tree walked from one urlconf module
struct DjangoWalk<'db> {
    db: &'db dyn Db,
    found: Vec<DjangoRoute<'db>>,
    /// every module an `include()` reached
    included: FxHashSet<ProgramFile<'db>>,
    /// the modules whose patterns are being walked, outermost first: one that includes a module
    /// among them includes itself, whose routes would nest under themselves without end
    walking: Vec<ProgramFile<'db>>,
}

impl<'db> DjangoWalk<'db> {
    fn from_root(db: &'db dyn Db, root: ProgramFile<'db>) -> Self {
        let mut walk = DjangoWalk {
            db,
            found: Vec::new(),
            included: FxHashSet::default(),
            walking: Vec::new(),
        };
        walk.module(root, &[]);
        walk
    }

    /// the routes of the url configuration module `file`, read as the route checks read it
    /// ([`urlconf_patterns`])
    fn module(&mut self, file: ProgramFile<'db>, prefix: &[RoutePart]) {
        if self.walking.contains(&file) {
            return;
        }
        self.walking.push(file);
        for pattern in urlconf_patterns(self.db, file.file(self.db)) {
            self.pattern(&pattern, prefix);
        }
        self.walking.pop();
    }

    fn pattern(&mut self, pattern: &UrlPattern, prefix: &[RoutePart]) {
        let db = self.db;
        let (file, call) = match pattern {
            UrlPattern::Route { file, call } | UrlPattern::Include { file, call, .. } => {
                (file, call)
            }
            UrlPattern::Members { file, attribute } => {
                self.router(*file, *attribute, prefix);
                return;
            }
        };
        let file = db.program_file(*file);
        let parsed = parsed_module(db, file.python_file(db)).load(db);
        let Ok(found) = covering_node(parsed.syntax().into(), *call)
            .find_first(|node| node.is_expr_call() && node.range() == *call)
        else {
            return;
        };
        let ast::AnyNodeRef::ExprCall(call) = found.node() else {
            return;
        };
        let model = SemanticModel::new(db, file);
        let regex = match callee(db, &model, call).as_deref() {
            Some(DJANGO_PATH) => false,
            Some(DJANGO_RE_PATH) => true,
            _ => return,
        };
        let Some(route) = call
            .arguments
            .find_argument_value("route", 0)
            .and_then(|route| string_literal_value(&model, route))
        else {
            return;
        };
        let mut parts = prefix.to_vec();
        parts.push(RoutePart { text: route, regex });

        match pattern {
            UrlPattern::Members { .. } => {}
            UrlPattern::Route { .. } => {
                if let Some(view) = call.arguments.find_argument_value("view", 1) {
                    self.view(&model, file, call, view, &parts);
                }
            }
            UrlPattern::Include { included, .. } => match included {
                Some(IncludedPatterns::Module(module)) => {
                    let module = db.program_file(*module);
                    self.included.insert(module);
                    self.module(module, &parts);
                }
                Some(IncludedPatterns::Patterns(patterns)) => {
                    for pattern in patterns {
                        self.pattern(pattern, &parts);
                    }
                }
                Some(IncludedPatterns::Members(attribute)) => {
                    self.router(file.file(db), *attribute, &parts);
                }
                None => {}
            },
        }
    }

    /// the routes of the rest framework router whose `urls` the attribute at `attribute` in
    /// `file` reads, behind `prefix`. a router whose routes can't all be read is left out
    fn router(&mut self, file: File, attribute: TextRange, prefix: &[RoutePart]) {
        let Some(routes) = router_routes(self.db, file, attribute) else {
            return;
        };
        for route in routes {
            let mut parts = prefix.to_vec();
            parts.push(RoutePart {
                text: route.pattern,
                regex: route.regex,
            });
            self.found.push(DjangoRoute {
                path: format!("/{}", joined(&parts)),
                handler: route.handler,
                declaration: route.declaration,
                as_view: None,
                methods: route.methods,
            });
        }
    }

    /// the route `call` makes for `view`: a view function, or a class whose `as_view()` makes one
    fn view(
        &mut self,
        model: &SemanticModel<'db>,
        file: ProgramFile<'db>,
        call: &ast::ExprCall,
        view: &ast::Expr,
        parts: &[RoutePart],
    ) {
        let db = self.db;
        let ast::Expr::Call(view_call) = view else {
            if let Some(handler) = single_definition(model, view) {
                let methods = match &handler {
                    ResolvedDefinition::Definition(definition) => {
                        function_view_methods(db, *definition)
                    }
                    _ => None,
                };
                self.route(file, call, parts, &handler, None, methods);
            }
            return;
        };
        if let ast::Expr::Attribute(as_view) = view_call.func.as_ref()
            && let Some(class) = single_definition(model, &as_view.value)
            && (callee(db, model, view_call).as_deref() == Some(DJANGO_AS_VIEW)
                || (as_view.attr.as_str() == AS_VIEW && self.is_view_class(&class)))
        {
            let methods = as_view
                .value
                .inferred_type(model)
                .and_then(|class| class_lineage(db, class))
                .and_then(|lineage| class_view_methods(db, file.file(db), &lineage, view_call));
            let as_view = FileRange::new(file.file(db), view_call.range());
            self.route(file, call, parts, &class, Some(as_view), methods);
        }
    }

    /// whether `class` is a class that inherits django's `View`, whose own `as_view()` overrides
    /// django's
    fn is_view_class(&self, class: &ResolvedDefinition<'db>) -> bool {
        let db = self.db;
        let ResolvedDefinition::Definition(definition) = class else {
            return false;
        };
        matches!(definition.kind(db), DefinitionKind::Class(_))
            && class_definition_mro(db, *definition)
                .iter()
                .any(|ancestor| {
                    ancestor.name.as_str() == DJANGO_VIEW
                        && file_to_module(db, ancestor.file)
                            .is_some_and(|module| module.name(db) == DJANGO_VIEW_MODULE)
                })
    }

    fn route(
        &mut self,
        file: ProgramFile<'db>,
        call: &ast::ExprCall,
        parts: &[RoutePart],
        handler: &ResolvedDefinition<'db>,
        as_view: Option<FileRange>,
        methods: Option<Vec<String>>,
    ) {
        self.found.push(DjangoRoute {
            path: format!("/{}", joined(parts)),
            handler: handler.clone(),
            declaration: FileRange::new(file.file(self.db), call.range()),
            as_view,
            methods: methods.unwrap_or_default(),
        });
    }
}

/// the parts of a route joined into its path, without the leading slash
///
/// django matches a route against the path without its leading slash, and a regular
/// expression's anchors say where the part it matches starts and stops, which joined into one
/// path they no longer do
fn joined(parts: &[RoutePart]) -> String {
    parts
        .iter()
        .map(|part| {
            if part.regex {
                let text = part.text.strip_prefix('^').unwrap_or(&part.text);
                text.strip_suffix('$').unwrap_or(text)
            } else {
                &part.text
            }
        })
        .collect()
}

pub(crate) use ty_python_semantic::declaration::{callee, single_definition};

fn target(db: &dyn Db, definition: &ResolvedDefinition<'_>) -> EndpointTarget {
    EndpointTarget {
        name: declaration(db, definition).and_then(|declaration| declaration.qualified_name),
        target: navigation_target(db, definition),
    }
}

#[cfg(test)]
mod tests {
    use insta::assert_snapshot;
    use ruff_db::source::source_text;
    use ruff_source_file::LineIndex;
    use ruff_text_size::Ranged;

    use crate::tests::CursorTest;

    const FASTAPI_ROUTING: &str = "\
from typing import Any, Callable

Decorator = Callable[[Callable[..., Any]], Callable[..., Any]]

class APIRouter:
    def __init__(self, *, prefix: str = '') -> None: ...
    def get(self, path: str) -> Decorator: ...
    def post(self, path: str) -> Decorator: ...
    def delete(self, path: str) -> Decorator: ...
    def api_route(self, path: str, *, methods: list[str] | None = None) -> Decorator: ...
    def add_api_route(
        self, path: str, endpoint: Callable[..., Any], *, methods: list[str] | None = None
    ) -> None: ...
    def include_router(self, router: APIRouter, *, prefix: str = '') -> None: ...
";

    const FASTAPI_APPLICATIONS: &str = "\
from typing import Any, Callable

from fastapi.routing import APIRouter, Decorator

class FastAPI:
    def get(self, path: str) -> Decorator: ...
    def post(self, path: str) -> Decorator: ...
    def add_api_route(
        self, path: str, endpoint: Callable[..., Any], *, methods: list[str] | None = None
    ) -> None: ...
    def include_router(self, router: APIRouter, *, prefix: str = '') -> None: ...
";

    fn test(sources: &[(&str, &str)]) -> CursorTest {
        let mut builder = CursorTest::builder();
        builder
            .source(
                "fastapi/__init__.py",
                "from .applications import FastAPI as FastAPI\nfrom .routing import APIRouter as APIRouter\n",
            )
            .source("fastapi/routing.py", FASTAPI_ROUTING)
            .source("fastapi/applications.py", FASTAPI_APPLICATIONS);
        for (path, source) in sources {
            builder.source(*path, *source);
        }
        builder.build()
    }

    impl CursorTest {
        fn endpoints(&self) -> String {
            super::endpoints(&self.db)
                .iter()
                .map(|endpoint| {
                    let file = endpoint.declaration.file();
                    let source = source_text(&self.db, file);
                    let line = LineIndex::from_source_text(&source)
                        .line_index(endpoint.declaration.range().start());
                    format!(
                        "{} {} {} -> {} declared at {}:{line} for {}",
                        endpoint.framework.as_str(),
                        endpoint.methods.join("|"),
                        endpoint.path,
                        endpoint.handler.name.as_deref().unwrap_or("-"),
                        file.path(&self.db).as_str(),
                        endpoint
                            .application
                            .as_ref()
                            .map_or("nothing", |application| application
                                .name
                                .as_deref()
                                .unwrap_or("-")),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    #[test]
    fn a_route_is_served_at_every_prefix_it_is_mounted_under() {
        let test = test(&[
            (
                "app/items.py",
                "\
from fastapi import APIRouter

PREFIX = '/items'
router = APIRouter(prefix=PREFIX)

@router.get('/{item_id}')
def read_item(item_id: int) -> int:
    return item_id

@router.api_route('/', methods=['get', 'POST'])
def items() -> None: ...
",
            ),
            (
                "app/users.py",
                "\
from fastapi import APIRouter

users_router = APIRouter(prefix='/users')
admin = APIRouter()

@admin.delete('/{user_id}')
def remove(user_id: int) -> None: ...

users_router.include_router(admin, prefix='/admin')
",
            ),
            (
                "app/main.py",
                "\
from fastapi import FastAPI as Application
from app import items
from app.users import users_router

app = Application()
app.include_router(items.router, prefix='/v1')
app.include_router(users_router)

@app.get('/health')
def health() -> str: ...

def ping() -> str: ...

app.add_api_route('/ping', ping, methods=['HEAD'])
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        fastapi GET /health -> app.main.health declared at /app/main.py:9 for app.main.app
        fastapi HEAD /ping -> app.main.ping declared at /app/main.py:14 for app.main.app
        fastapi DELETE /users/admin/{user_id} -> app.users.remove declared at /app/users.py:6 for app.main.app
        fastapi GET|POST /v1/items/ -> app.items.items declared at /app/items.py:10 for app.main.app
        fastapi GET /v1/items/{item_id} -> app.items.read_item declared at /app/items.py:6 for app.main.app
        ");
    }

    #[test]
    fn a_route_on_a_router_nothing_includes_is_served_by_nothing() {
        let test = test(&[(
            "main.py",
            "\
from fastapi import APIRouter

orphan = APIRouter(prefix='/orphan')

@orphan.post('/x')
def x() -> None: ...
<CURSOR>",
        )]);
        assert_snapshot!(test.endpoints(), @"fastapi POST /orphan/x -> main.x declared at /main.py:5 for nothing");
    }

    #[test]
    fn a_method_named_like_a_route_is_not_one() {
        let test = test(&[(
            "main.py",
            "\
from typing import Any, Callable

class Registry:
    def get(self, path: str) -> Callable[[Callable[..., Any]], Callable[..., Any]]: ...

registry = Registry()

@registry.get('/nope')
def nope() -> None: ...
<CURSOR>",
        )]);
        assert_snapshot!(test.endpoints(), @"");
    }

    #[test]
    fn a_path_that_is_not_known_exactly_is_left_out() {
        let test = test(&[(
            "main.py",
            "\
from fastapi import FastAPI

app = FastAPI()

def route(path: str) -> None:
    @app.get(path)
    def handler() -> None: ...
<CURSOR>",
        )]);
        assert_snapshot!(test.endpoints(), @"");
    }

    fn django_test(sources: &[(&str, &str)]) -> CursorTest {
        let mut builder = CursorTest::builder();
        builder
            .source(
                "django/urls/__init__.py",
                "from .conf import include as include, path as path, re_path as re_path\n",
            )
            .source(
                "django/urls/conf.py",
                "\
from typing import Any

def include(arg: Any) -> Any: ...
def path(route: str, view: Any, name: str | None = None) -> Any: ...
def re_path(route: str, view: Any, name: str | None = None) -> Any: ...
",
            )
            .source(
                "django/views/generic/base.py",
                "\
from typing import Any, Callable

class View:
    @classmethod
    def as_view(cls) -> Callable[..., Any]: ...
",
            );
        for (path, source) in sources {
            builder.source(*path, *source);
        }
        builder.build()
    }

    #[test]
    fn a_django_route_is_served_behind_every_include_it_is_mounted_under() {
        let test = django_test(&[
            (
                "blog/views.py",
                "\
from django.views.generic.base import View

def index(request: object) -> None: ...
def archive(request: object, year: str) -> None: ...

class PostDetail(View): ...
",
            ),
            (
                "blog/urls.py",
                "\
from django.urls import path, re_path

from . import views

urlpatterns = [
    path('', views.index),
    path('<int:pk>/', views.PostDetail.as_view()),
]
urlpatterns += [re_path(r'^archive/(?P<year>[0-9]{4})/$', views.archive)]
",
            ),
            (
                "mysite/urls.py",
                "\
from django.urls import include, path

import blog.urls
from blog import views

urlpatterns = [
    path('blog/', include('blog.urls')),
    path('again/', include(blog.urls)),
    path('inline/', include([path('index/', views.index)])),
]
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        django  /again/ -> blog.views.index declared at /blog/urls.py:6 for mysite.urls
        django  /again/<int:pk>/ -> blog.views.PostDetail declared at /blog/urls.py:7 for mysite.urls
        django  /again/archive/(?P<year>[0-9]{4})/ -> blog.views.archive declared at /blog/urls.py:9 for mysite.urls
        django  /blog/ -> blog.views.index declared at /blog/urls.py:6 for mysite.urls
        django  /blog/<int:pk>/ -> blog.views.PostDetail declared at /blog/urls.py:7 for mysite.urls
        django  /blog/archive/(?P<year>[0-9]{4})/ -> blog.views.archive declared at /blog/urls.py:9 for mysite.urls
        django  /inline/index/ -> blog.views.index declared at /mysite/urls.py:9 for mysite.urls
        ");
    }

    /// a urlconf that includes itself mounts its own routes under itself without end, which no
    /// request can reach the bottom of, so the include that closes the cycle is left out
    #[test]
    fn a_urlconf_that_includes_itself_is_walked_once() {
        let test = django_test(&[(
            "mysite/urls.py",
            "\
from django.urls import include, path

def index(request: object) -> None: ...

urlpatterns = [
    path('again/', include('mysite.urls')),
    path('a/', include([path('b/', include([path('c/', index)]))])),
]
<CURSOR>",
        )]);
        assert_snapshot!(test.endpoints(), @"django  /a/b/c/ -> mysite.urls.index declared at /mysite/urls.py:7 for mysite.urls");
    }

    /// a list of patterns is read through every statement that binds it, as the checks of a
    /// route name read it: a spread, a concatenation, a list imported from another module, and
    /// patterns that serve files and name no route
    #[test]
    fn a_django_route_is_read_through_every_statement_that_binds_the_list() {
        let test = django_test(&[
            (
                "django/conf/urls/static.py",
                "from typing import Any\n\ndef static(prefix: str, **kwargs: Any) -> list[Any]: ...\n",
            ),
            (
                "blog/views.py",
                "\
from typing import Any, Callable

from django.views.generic.base import View

def index(request: object) -> None: ...
def star(request: object) -> None: ...
def left(request: object) -> None: ...
def right(request: object) -> None: ...
def imported(request: object) -> None: ...

class Detail(View):
    @classmethod
    def as_view(cls) -> Callable[..., Any]:
        return super().as_view()
",
            ),
            (
                "blog/routes.py",
                "\
from django.urls import path

from blog import views

patterns = [path('imported/', views.imported)]
",
            ),
            (
                "blog/imported.py",
                "from blog.routes import patterns as urlpatterns\n",
            ),
            (
                "blog/urls.py",
                "\
from django.conf.urls.static import static
from django.urls import include, path

from blog import views

extra = [path('star/', views.star)]
first = [path('left/', views.left)]
second = [path('right/', views.right)]

urlpatterns = [
    *extra,
    path('', views.index),
    path('detail/<int:pk>/', views.Detail.as_view()),
    path('imp/', include('blog.imported')),
] + first + second + static('/media/')
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        django  / -> blog.views.index declared at /blog/urls.py:12 for blog.urls
        django  /detail/<int:pk>/ -> blog.views.Detail declared at /blog/urls.py:13 for blog.urls
        django  /imp/imported/ -> blog.views.imported declared at /blog/routes.py:5 for blog.urls
        django  /left/ -> blog.views.left declared at /blog/urls.py:7 for blog.urls
        django  /right/ -> blog.views.right declared at /blog/urls.py:8 for blog.urls
        django  /star/ -> blog.views.star declared at /blog/urls.py:6 for blog.urls
        ");
    }

    const DJANGO_HTTP_DECORATORS: &str = "\
from collections.abc import Callable, Container
from typing import Any, TypeVar

_F = TypeVar('_F', bound=Callable[..., Any])

def require_http_methods(request_method_list: Container[str]) -> Callable[[_F], _F]: ...

require_GET: Callable[[_F], _F]
require_POST: Callable[[_F], _F]
require_safe: Callable[[_F], _F]
";

    #[test]
    fn a_function_view_answers_what_its_decorators_let_through() {
        let test = django_test(&[
            ("django/views/decorators/http.pyi", DJANGO_HTTP_DECORATORS),
            (
                "django/views/decorators/csrf.pyi",
                "from typing import TypeVar\n\n_F = TypeVar('_F')\n\ndef csrf_exempt(view_func: _F) -> _F: ...\n",
            ),
            (
                "views.py",
                "\
from django.views.decorators.csrf import csrf_exempt
from django.views.decorators.http import require_GET, require_http_methods, require_safe
from django.views.decorators.http import require_POST as post_only

def anything(request: object) -> None: ...

@post_only
def subscribe(request: object) -> None: ...

@require_safe
def safe(request: object) -> None: ...

@csrf_exempt
@require_http_methods(['GET', 'POST', 'PUT'])
@require_http_methods(['PUT', 'GET'])
def stacked(request: object) -> None: ...

def own(view: object) -> object: ...

@own
@require_GET
def unknown(request: object) -> None: ...
",
            ),
            (
                "urls.py",
                "\
from django.urls import path

import views

urlpatterns = [
    path('anything/', views.anything),
    path('subscribe/', views.subscribe),
    path('safe/', views.safe),
    path('stacked/', views.stacked),
    path('unknown/', views.unknown),
]
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        django  /anything/ -> views.anything declared at /urls.py:6 for urls
        django GET|HEAD /safe/ -> views.safe declared at /urls.py:8 for urls
        django GET|PUT /stacked/ -> views.stacked declared at /urls.py:9 for urls
        django POST /subscribe/ -> views.subscribe declared at /urls.py:7 for urls
        django  /unknown/ -> views.unknown declared at /urls.py:10 for urls
        ");
    }

    /// django's `View` and rest framework's views and routers, as far as the methods of a route
    /// are read off them
    const VIEW_SOURCES: [(&str, &str); 10] = [
        (
            "django/views/generic/base.py",
            "\
from typing import Any, Callable

class View:
    http_method_names = ['get', 'post', 'put', 'patch', 'delete', 'head', 'options', 'trace']

    def __init__(self, **kwargs: Any) -> None: ...
    @classmethod
    def as_view(cls, **initkwargs: Any) -> Callable[..., Any]: ...
    def setup(self, request: Any, *args: Any, **kwargs: Any) -> None:
        if hasattr(self, 'get') and not hasattr(self, 'head'):
            self.head = self.get
    def dispatch(self, request: Any, *args: Any, **kwargs: Any) -> Any: ...
    def http_method_not_allowed(self, request: Any, *args: Any, **kwargs: Any) -> Any: ...
    def options(self, request: Any, *args: Any, **kwargs: Any) -> Any: ...
",
        ),
        (
            "django/views/__init__.py",
            "from .generic.base import View as View\n",
        ),
        (
            "django/utils/decorators.py",
            "from typing import Any\n\ndef method_decorator(decorator: Any, name: str = '') -> Any: ...\n",
        ),
        (
            "rest_framework/views.py",
            "\
from typing import Any, Callable

from django.views.generic.base import View

class APIView(View):
    @classmethod
    def as_view(cls, **initkwargs: Any) -> Callable[..., Any]: ...
    def dispatch(self, request: Any, *args: Any, **kwargs: Any) -> Any: ...
    def options(self, request: Any, *args: Any, **kwargs: Any) -> Any: ...
",
        ),
        (
            "rest_framework/decorators.py",
            "\
from typing import Any, Callable

def api_view(http_method_names: list[str] | None = None) -> Callable[[Any], Any]: ...
def action(
    methods: list[str] | None = None,
    detail: bool | None = None,
    url_path: str | None = None,
    url_name: str | None = None,
    **kwargs: Any,
) -> Callable[[Any], Any]: ...
",
        ),
        (
            "rest_framework/generics.py",
            "\
from rest_framework.views import APIView

class GenericAPIView(APIView):
    queryset = None
    lookup_field = 'pk'
    lookup_url_kwarg = None
",
        ),
        (
            "rest_framework/mixins.py",
            "\
from typing import Any

class CreateModelMixin:
    def create(self, request: Any) -> Any: ...

class ListModelMixin:
    def list(self, request: Any) -> Any: ...

class RetrieveModelMixin:
    def retrieve(self, request: Any) -> Any: ...

class UpdateModelMixin:
    def update(self, request: Any) -> Any: ...
    def partial_update(self, request: Any) -> Any: ...

class DestroyModelMixin:
    def destroy(self, request: Any) -> Any: ...
",
        ),
        (
            "rest_framework/viewsets.py",
            "\
from typing import Any, Callable

from rest_framework import generics, mixins
from rest_framework.views import APIView

class ViewSetMixin:
    @classmethod
    def as_view(cls, actions: Any = None, **initkwargs: Any) -> Callable[..., Any]: ...
    @classmethod
    def get_extra_actions(cls) -> list[Any]: ...

class ViewSet(ViewSetMixin, APIView): ...
class GenericViewSet(ViewSetMixin, generics.GenericAPIView): ...
class ModelViewSet(
    mixins.CreateModelMixin,
    mixins.RetrieveModelMixin,
    mixins.UpdateModelMixin,
    mixins.DestroyModelMixin,
    mixins.ListModelMixin,
    GenericViewSet,
): ...
",
        ),
        (
            "rest_framework/routers.py",
            r"
from collections import namedtuple
from typing import Any

from rest_framework.views import APIView

Route = namedtuple('Route', ['url', 'mapping', 'name', 'detail', 'initkwargs'])
DynamicRoute = namedtuple('DynamicRoute', ['url', 'name', 'detail', 'initkwargs'])

class BaseRouter:
    def register(self, prefix: str, viewset: Any, basename: str | None = None) -> None: ...
    def get_urls(self) -> list[Any]: ...
    @property
    def urls(self) -> list[Any]: ...

class SimpleRouter(BaseRouter):
    routes = [
        Route(
            url=r'^{prefix}{trailing_slash}$',
            mapping={'get': 'list', 'post': 'create'},
            name='{basename}-list',
            detail=False,
            initkwargs={'suffix': 'List'},
        ),
        DynamicRoute(
            url=r'^{prefix}/{url_path}{trailing_slash}$',
            name='{basename}-{url_name}',
            detail=False,
            initkwargs={},
        ),
        Route(
            url=r'^{prefix}/{lookup}{trailing_slash}$',
            mapping={
                'get': 'retrieve',
                'put': 'update',
                'patch': 'partial_update',
                'delete': 'destroy',
            },
            name='{basename}-detail',
            detail=True,
            initkwargs={'suffix': 'Instance'},
        ),
        DynamicRoute(
            url=r'^{prefix}/{lookup}/{url_path}{trailing_slash}$',
            name='{basename}-{url_name}',
            detail=True,
            initkwargs={},
        ),
    ]

    def __init__(self, trailing_slash: bool = True, use_regex_path: bool = True) -> None: ...
    def get_routes(self, viewset: Any) -> list[Any]: ...
    def get_method_map(self, viewset: Any, method_map: Any) -> Any: ...
    def get_lookup_regex(self, viewset: Any, lookup_prefix: str = '') -> str: ...

class APIRootView(APIView):
    def get(self, request: Any) -> Any: ...

class DefaultRouter(SimpleRouter):
    include_root_view = True
    include_format_suffixes = True
    root_view_name = 'api-root'
    APIRootView = APIRootView

    def get_api_root_view(self, api_urls: Any = None) -> Any: ...
",
        ),
        ("rest_framework/__init__.py", ""),
    ];

    fn views_test(sources: &[(&str, &str)]) -> CursorTest {
        let mut builder = CursorTest::builder();
        builder
            .source(
                "django/urls/__init__.py",
                "from .conf import include as include, path as path, re_path as re_path\n",
            )
            .source(
                "django/urls/conf.py",
                "\
from typing import Any

def include(arg: Any) -> Any: ...
def path(route: str, view: Any, name: str | None = None) -> Any: ...
def re_path(route: str, view: Any, name: str | None = None) -> Any: ...
",
            )
            .source("django/views/decorators/http.pyi", DJANGO_HTTP_DECORATORS);
        for (path, source) in VIEW_SOURCES.iter().chain(sources) {
            builder.source(*path, *source);
        }
        builder.build()
    }

    /// django's `View.dispatch()` calls the handler each name of `http_method_names` names,
    /// HEAD `get` where the class has no `head`, and `View.options()` answers OPTIONS
    #[test]
    fn a_view_class_answers_what_it_has_a_handler_for() {
        let test = views_test(&[
            (
                "views.py",
                "\
from typing import Any

from django.utils.decorators import method_decorator
from django.views import View
from django.views.decorators.http import require_POST

class Read(View):
    def get(self, request: Any) -> Any: ...

class Write(View):
    def post(self, request: Any) -> Any: ...

class Narrowed(View):
    http_method_names = ['get', 'post']

    def get(self, request: Any) -> Any: ...
    def post(self, request: Any) -> Any: ...
    def put(self, request: Any) -> Any: ...

@method_decorator(require_POST, name='dispatch')
class Decorated(View):
    def get(self, request: Any) -> Any: ...
    def post(self, request: Any) -> Any: ...

class HandsOn(View):
    def dispatch(self, request: Any, *args: Any, **kwargs: Any) -> Any:
        return super().dispatch(request, *args, **kwargs)

    def get(self, request: Any) -> Any: ...

class OwnDispatch(View):
    def dispatch(self, request: Any, *args: Any, **kwargs: Any) -> Any: ...
    def get(self, request: Any) -> Any: ...

class SetsAHandler(View):
    def setup(self, request: Any, *args: Any, **kwargs: Any) -> None:
        self.put = self.get

    def get(self, request: Any) -> Any: ...
",
            ),
            (
                "urls.py",
                "\
from django.urls import path

import views

urlpatterns = [
    path('read/', views.Read.as_view()),
    path('write/', views.Write.as_view()),
    path('narrowed/', views.Narrowed.as_view()),
    path('given/', views.Narrowed.as_view(http_method_names=['post', 'put'])),
    path('decorated/', views.Decorated.as_view()),
    path('hands-on/', views.HandsOn.as_view()),
    path('own-dispatch/', views.OwnDispatch.as_view()),
    path('sets-a-handler/', views.SetsAHandler.as_view()),
]
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        django POST|PUT /given/ -> views.Narrowed declared at /urls.py:9 for urls
        django GET|HEAD|OPTIONS /hands-on/ -> views.HandsOn declared at /urls.py:11 for urls
        django GET|POST /narrowed/ -> views.Narrowed declared at /urls.py:8 for urls
        django  /own-dispatch/ -> views.OwnDispatch declared at /urls.py:12 for urls
        django GET|HEAD|OPTIONS /read/ -> views.Read declared at /urls.py:6 for urls
        django  /sets-a-handler/ -> views.SetsAHandler declared at /urls.py:13 for urls
        django POST|OPTIONS /write/ -> views.Write declared at /urls.py:7 for urls
        ");
    }

    /// `@api_view()` answers the methods it is given, GET where it is given none, and OPTIONS,
    /// and an `APIView` answers as django's `View` does
    #[test]
    fn a_rest_framework_view_answers_what_rest_framework_dispatches() {
        let test = views_test(&[
            (
                "views.py",
                "\
from typing import Any

from rest_framework.decorators import api_view
from rest_framework.views import APIView

@api_view(['POST'])
def create(request: Any) -> Any: ...

@api_view()
def read(request: Any) -> Any: ...

class Thing(APIView):
    def get(self, request: Any) -> Any: ...
    def put(self, request: Any) -> Any: ...
",
            ),
            (
                "urls.py",
                "\
from django.urls import path

import views

urlpatterns = [
    path('create/', views.create),
    path('read/', views.read),
    path('thing/', views.Thing.as_view()),
]
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        django POST|OPTIONS /create/ -> views.create declared at /urls.py:6 for urls
        django GET|OPTIONS /read/ -> views.read declared at /urls.py:7 for urls
        django GET|PUT|HEAD|OPTIONS /thing/ -> views.Thing declared at /urls.py:8 for urls
        ");
    }

    /// a router serves, for each viewset registered with it, each of its `routes` whose mapping
    /// binds a method the viewset has, and an `@action()` route for each action, at the pattern
    /// the route's `url` makes of the prefix, the viewset's lookup and the trailing slash. a
    /// `DefaultRouter` adds an index and, for each route, one with a format suffix
    #[test]
    fn a_router_serves_the_routes_it_builds_for_each_registration() {
        let test = views_test(&[
            (
                "manage.py",
                "\
import os

def main():
    os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')
",
            ),
            (
                "settings.py",
                "REST_FRAMEWORK = {'FORMAT_SUFFIX_KWARG': 'fmt'}\n",
            ),
            (
                "views.py",
                "\
from typing import Any

from rest_framework import viewsets
from rest_framework.decorators import action

class Item: ...

class Items(viewsets.ModelViewSet):
    queryset = Item

    @action(detail=True)
    def mark_read(self, request: Any, pk: Any = None) -> Any: ...

    @action(detail=False, methods=['post'], url_path='bulk-x')
    def bulk(self, request: Any) -> Any: ...

    @bulk.mapping.delete
    def clear(self, request: Any) -> Any: ...

class Slugs(viewsets.ViewSet):
    lookup_field = 'slug'

    def retrieve(self, request: Any, slug: Any = None) -> Any: ...

class NoActions(viewsets.ViewSet):
    @classmethod
    def get_extra_actions(cls) -> list[Any]:
        return []

    def list(self, request: Any) -> Any: ...

    @action(detail=False)
    def hidden(self, request: Any) -> Any: ...
",
            ),
            (
                "routers.py",
                "\
from typing import Any

from rest_framework.routers import SimpleRouter

class OwnRoutes(SimpleRouter):
    def get_routes(self, viewset: Any) -> list[Any]: ...
",
            ),
            (
                "urls.py",
                "\
from django.urls import include, path
from rest_framework.routers import DefaultRouter, SimpleRouter

import views
from routers import OwnRoutes

router = DefaultRouter(use_regex_path=False)
router.register('items', views.Items)

flat = SimpleRouter(trailing_slash=False)
flat.register('slugs', views.Slugs, basename='slug')

own = OwnRoutes()
own.register('own', views.Items, basename='own')

# the router asks a viewset's `get_extra_actions()` what its `@action()` routes are
hidden = SimpleRouter()
hidden.register('hidden', views.NoActions, basename='hidden')

urlpatterns = [
    path('api/', include(router.urls)),
    path('own/', include(own.urls)),
    path('hidden/', include(hidden.urls)),
]
urlpatterns += flat.urls
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        django GET|HEAD|OPTIONS /api/ -> rest_framework.routers.DefaultRouter.APIRootView declared at /urls.py:7 for urls
        django GET|HEAD|OPTIONS /api/<drf_format_suffix:fmt> -> rest_framework.routers.DefaultRouter.APIRootView declared at /urls.py:7 for urls
        django GET|POST|HEAD|OPTIONS /api/items/ -> views.Items declared at /urls.py:8 for urls
        django GET|PUT|PATCH|DELETE|HEAD|OPTIONS /api/items/<str:pk>/ -> views.Items declared at /urls.py:8 for urls
        django GET|HEAD|OPTIONS /api/items/<str:pk>/mark_read/ -> views.Items.mark_read declared at /urls.py:8 for urls
        django GET|HEAD|OPTIONS /api/items/<str:pk>/mark_read<drf_format_suffix:fmt> -> views.Items.mark_read declared at /urls.py:8 for urls
        django GET|PUT|PATCH|DELETE|HEAD|OPTIONS /api/items/<str:pk><drf_format_suffix:fmt> -> views.Items declared at /urls.py:8 for urls
        django POST|DELETE|OPTIONS /api/items/bulk-x/ -> views.Items.bulk declared at /urls.py:8 for urls
        django POST|DELETE|OPTIONS /api/items/bulk-x<drf_format_suffix:fmt> -> views.Items.bulk declared at /urls.py:8 for urls
        django GET|POST|HEAD|OPTIONS /api/items<drf_format_suffix:fmt> -> views.Items declared at /urls.py:8 for urls
        django GET|HEAD|OPTIONS /slugs/(?P<slug>[^/.]+) -> views.Slugs declared at /urls.py:11 for urls
        ");
    }

    /// a registration whose viewset can't be read in full leaves out its own routes, and each
    /// later one its routes may match a request for first. what makes `register()` or the
    /// router's `urls` raise leaves the router out
    #[test]
    fn a_router_leaves_out_what_a_registration_it_cannot_read_may_serve() {
        let test = views_test(&[
            (
                "views.py",
                "\
from typing import Any

from rest_framework import viewsets
from rest_framework.decorators import action

class Item: ...

class Items(viewsets.GenericViewSet):
    queryset = Item

    def list(self, request: Any) -> Any: ...
    def retrieve(self, request: Any, pk: Any = None) -> Any: ...

class Unread(viewsets.ModelViewSet):
    queryset = Item

    @classmethod
    def get_extra_actions(cls) -> list[Any]:
        return []

class Refused(viewsets.ModelViewSet):
    queryset = Item

    @action(detail=False)
    def list(self, request: Any) -> Any: ...
",
            ),
            (
                "urls.py",
                "\
from django.urls import include, path
from rest_framework.routers import SimpleRouter

import views

# a part of a regular expression the router can't read may match anything
regex = SimpleRouter()
regex.register('before', views.Items, basename='before')
regex.register('unread', views.Unread, basename='unread')
regex.register('after', views.Items, basename='after')

paths = SimpleRouter(use_regex_path=False)
paths.register('before', views.Items, basename='before')
paths.register('unread', views.Unread, basename='unread')
paths.register('after', views.Items, basename='after')
paths.register('unread/sub', views.Items, basename='sub')

# `urls` refuses an action named like a method a route maps
raises = SimpleRouter()
raises.register('items', views.Items, basename='items')
raises.register('unread', views.Unread, basename='unread')
raises.register('refused', views.Refused, basename='refused')

# `register()` refuses a basename it was given before
twice = SimpleRouter()
twice.register('items', views.Items, basename='items')
twice.register('unread', views.Unread, basename='items')

urlpatterns = [
    path('regex/', include(regex.urls)),
    path('paths/', include(paths.urls)),
    path('raises/', include(raises.urls)),
    path('twice/', include(twice.urls)),
]
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        django GET|HEAD|OPTIONS /paths/after/ -> views.Items declared at /urls.py:15 for urls
        django GET|HEAD|OPTIONS /paths/after/<str:pk>/ -> views.Items declared at /urls.py:15 for urls
        django GET|HEAD|OPTIONS /paths/before/ -> views.Items declared at /urls.py:13 for urls
        django GET|HEAD|OPTIONS /paths/before/<str:pk>/ -> views.Items declared at /urls.py:13 for urls
        django GET|HEAD|OPTIONS /regex/before/ -> views.Items declared at /urls.py:8 for urls
        django GET|HEAD|OPTIONS /regex/before/(?P<pk>[^/.]+)/ -> views.Items declared at /urls.py:8 for urls
        ");
    }

    /// `get_urls()` reads the first character of a `path()` pattern a registration without a
    /// prefix makes, which raises where the pattern is empty
    #[test]
    fn a_router_whose_urls_raise_serves_nothing() {
        let test = views_test(&[
            (
                "views.py",
                "\
from typing import Any

from rest_framework import viewsets

class Item: ...

class Items(viewsets.GenericViewSet):
    queryset = Item

    def list(self, request: Any) -> Any: ...
    def retrieve(self, request: Any, pk: Any = None) -> Any: ...
",
            ),
            (
                "urls.py",
                "\
from django.urls import include, path
from rest_framework.routers import SimpleRouter

import views

empty = SimpleRouter(trailing_slash=False, use_regex_path=False)
empty.register('', views.Items, basename='empty')

slashed = SimpleRouter(use_regex_path=False)
slashed.register('', views.Items, basename='slashed')

urlpatterns = [
    path('empty/', include(empty.urls)),
    path('slashed/', include(slashed.urls)),
]
<CURSOR>",
            ),
        ]);
        assert_snapshot!(test.endpoints(), @"
        django GET|HEAD|OPTIONS /slashed/ -> views.Items declared at /urls.py:10 for urls
        django GET|HEAD|OPTIONS /slashed/<str:pk>/ -> views.Items declared at /urls.py:10 for urls
        ");
    }

    #[test]
    fn a_call_named_like_path_is_not_a_route() {
        let test = django_test(&[(
            "urls.py",
            "\
def path(route: str, view: object) -> object: ...
def index() -> None: ...

urlpatterns = [path('nope/', index)]
<CURSOR>",
        )]);
        assert_snapshot!(test.endpoints(), @"");
    }
}
