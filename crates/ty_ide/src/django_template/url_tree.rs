//! every route django can reverse a name to
//!
//! `reverse("blog:detail")` is answered from the tree django builds out of the
//! root url configuration: the routes each module names, the modules it includes,
//! and the namespace each include puts what it brings under. saying a name
//! reverses to nothing takes that whole tree, so it is read here for everything
//! it may hold. a list of patterns is read through every statement that binds it
//! ([`super::bindings`]), and where part of the tree can't be read (a list a
//! function built, a router's urls, a view that may be an `include()`) the part
//! is kept as one that may hold anything: a scope that is open to any route
//! name, or to any namespace
//!
//! an include under a namespace is a scope of its own, so what can't be read
//! inside it leaves the names outside it known. django's admin is the include
//! nearly every project has, and its routes are built as django runs, so it is
//! kept as the namespace `admin` with everything inside it unknown

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{ImportingFile, ModuleName, file_to_module, resolve_real_module};
use ty_project::{Db, Project};
use ty_python_semantic::SemanticModel;
use ty_python_semantic::types::ide_support::{
    ModuleRead, is_never_tuple_or_list, module_read, module_value_file,
};

use super::bindings::{Binding, ModuleBindings, Read, Reads, bindings_of, module_bindings};
use super::middleware;
use super::names::AS_VIEW;
use super::project::{self, RouteView, ServedRoute, UrlName, defined, defined_as, definitions_of};
use super::settings::{
    INSTALLED_APPS_SETTING, Overrides, ROOT_URLCONF_SETTING, Settings, overrides, settings_files,
};
use super::templates::configurations;
use super::url_arguments::{Captures, Defaults, Takes};
use super::view_methods;

/// the names django reads off a url configuration module
const URLPATTERNS: &str = "urlpatterns";
const APP_NAME: &str = "app_name";

/// where django defines what a url configuration is written with
const URL_CONF: &str = "django.urls.conf";
const PATH: &str = "path";
const RE_PATH: &str = "re_path";
const INCLUDE: &str = "include";

/// the wrapper that puts patterns behind a language prefix, naming what they name
const I18N_PATTERNS: (&str, &str) = ("django.conf.urls.i18n", "i18n_patterns");
const I18N_PREFIX_KEYWORD: &str = "prefix_default_language";

/// the helpers whose patterns serve files and name no route
const NAMELESS: [(&str, &str); 2] = [
    ("django.conf.urls.static", "static"),
    ("django.contrib.staticfiles.urls", "staticfiles_urlpatterns"),
];

/// django's admin: where its sites are defined, the default site, the urls of a
/// site, and the namespace the default site's urls are mounted under
const ADMIN_SITES: &str = "django.contrib.admin.sites";
const ADMIN_SITE: &str = "site";
const ADMIN_URLS: &str = "urls";
const ADMIN_NAMESPACE: &str = "admin";

/// where django defines the configurations of its admin, each of which names the site it ships
const ADMIN_APPS: &str = "django.contrib.admin.apps";

/// how deep includes are followed
const MAX_INCLUDE_DEPTH: usize = 32;

/// an expression of a url configuration, as far as it can be read without running it
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum Url {
    Str(CompactString),
    /// a list or a tuple display, and the arguments of `i18n_patterns()`
    List(Box<[Url]>),
    /// `*value` in a display
    Spread(Box<Url>),
    /// `left + right`
    Concat(Box<Url>, Box<Url>),
    Name(CompactString),
    /// an attribute of a module-level name that is no module, `router.urls` for one, by the name
    /// and the range of the attribute
    Members(CompactString, TextRange),
    /// `path()` or `re_path()` given a view
    Route(Box<Route>),
    /// `path()` or `re_path()` given an `include()`
    Include(Box<Include>),
    /// `path("admin/", admin.site.urls)`, by the range of the `path()` call
    Admin(TextRange),
    /// patterns that name no route
    Nameless,
    Opaque,
}

/// a pattern that serves a view
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Route {
    /// the name, and the range of the literal that gives it
    name: Option<(CompactString, TextRange)>,
    takes: Takes,
    /// the `path()` or `re_path()` call
    call: TextRange,
    /// the pattern, where it is a literal
    pattern: Option<CompactString>,
    view: Option<RouteView>,
}

/// a pattern that is given `include(target, namespace=…)`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Include {
    /// the `path()` or `re_path()` call
    call: TextRange,
    target: Target,
    namespace: Namespace,
    /// what the pattern takes that the included ones are under
    takes: Takes,
    /// the pattern, where it is a literal
    pattern: Option<CompactString>,
}

/// what an `include()` is given
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
enum Target {
    /// a module by its dotted name
    Module(CompactString),
    /// a module itself
    File(File),
    /// a list of patterns
    Patterns(Url),
    /// `(target, app_name)`
    Applied(Box<Target>, CompactString),
    /// an attribute of a module-level name that is no module, `router.urls` for one, by the name
    /// and the range of the attribute
    Members(CompactString, TextRange),
    Opaque,
}

/// the `namespace=` of an `include()`
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
enum Namespace {
    Unset,
    Named(CompactString),
    Unknown,
}

impl Read for Url {
    fn module(db: &dyn Db, file: File) -> &ModuleBindings<Self> {
        url_module(db, file)
    }

    fn name(&self) -> Option<&str> {
        match self {
            Self::Name(name) => Some(name),
            _ => None,
        }
    }

    fn holds(&self, name: &str) -> bool {
        match self {
            Self::List(items) => items
                .iter()
                .any(|item| item.name() == Some(name) || item.holds(name)),
            _ => false,
        }
    }

    fn added_outside<'db>(
        db: &'db dyn Db,
        file: File,
        name: &str,
    ) -> Option<Vec<(File, &'db Binding<Self>)>> {
        if name != URLPATTERNS {
            return Some(Vec::new());
        }
        let named = named_outside(db, db.project());
        if named.anywhere || named.changed.binary_search(&file).is_ok() {
            return None;
        }

        Some(
            named
                .added
                .iter()
                .filter(|(module, ..)| *module == file)
                .flat_map(|(_, importer, name)| {
                    url_module(db, *importer)
                        .of(name)
                        .iter()
                        .filter(|binding| {
                            matches!(binding, Binding::Element(_) | Binding::Extended(_))
                        })
                        .map(|binding| (*importer, binding))
                })
                .collect(),
        )
    }
}

/// where the `urlpatterns` of url configurations are named outside the module
/// that binds them
///
/// the list django reads is the one object, so another module that gets hold
/// of it changes what the url configuration holds: `urls.urlpatterns.append(…)`
/// in an app's `ready()`, or `from project.urls import *` followed by
/// `urlpatterns += […]`, which adds to the list in place
#[derive(Debug, Clone, Default, PartialEq, Eq, get_size2::GetSize)]
struct NamedOutside {
    /// the modules whose list may be changed in a way no statement shows, sorted
    changed: Box<[File]>,
    /// a module, a module that imports its list, and the name it imports it
    /// under, where statements of the importing module add to the list
    added: Box<[(File, File, CompactString)]>,
    /// whether the list of a module that isn't known is named
    anywhere: bool,
}

#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn named_outside(db: &dyn Db, project: Project) -> NamedOutside {
    let mut changed = Vec::new();
    let mut added = Vec::new();
    let mut anywhere = false;

    for file in &project.source_files(db) {
        let found = named_outside_in(db, file);
        changed.extend(found.changed.iter().copied());
        added.extend(found.added.iter().cloned());
        anywhere |= found.anywhere;
    }
    changed.sort_unstable();
    changed.dedup();

    NamedOutside {
        changed: changed.into_boxed_slice(),
        added: added.into_boxed_slice(),
        anywhere,
    }
}

#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn named_outside_in(db: &dyn Db, file: File) -> NamedOutside {
    if !project::mentions(db, file, &[URLPATTERNS]) {
        return NamedOutside::default();
    }

    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let mut visitor = OutsideVisitor {
        db,
        model: SemanticModel::new(db, db.program_file(file)),
        file,
        nested: 0,
        changed: Vec::new(),
        added: Vec::new(),
        anywhere: false,
    };
    visitor.visit_body(parsed.suite());

    NamedOutside {
        changed: visitor.changed.into_boxed_slice(),
        added: visitor.added.into_boxed_slice(),
        anywhere: visitor.anywhere,
    }
}

struct OutsideVisitor<'db> {
    db: &'db dyn Db,
    model: SemanticModel<'db>,
    file: File,
    /// how many functions and classes the statement being read is in
    nested: usize,
    changed: Vec<File>,
    added: Vec<(File, File, CompactString)>,
    anywhere: bool,
}

impl OutsideVisitor<'_> {
    fn changed(&mut self, module: Option<File>) {
        match module {
            Some(module) => self.changed.push(module),
            None => self.anywhere = true,
        }
    }

    /// `from module import urlpatterns as name`, and `from module import *`,
    /// which binds `urlpatterns` to the list of `module`
    fn imported(&mut self, module: Option<File>, name: &str) {
        let Some(module) = module else {
            self.anywhere = true;
            return;
        };
        // a name of a function's own is read by nothing here
        if self.nested > 0 {
            self.changed.push(module);
            return;
        }

        let bindings = url_module(self.db, self.file);
        if bindings.changes_unseen(name, &[]) {
            self.changed.push(module);
        } else if bindings
            .of(name)
            .iter()
            .any(|binding| matches!(binding, Binding::Element(_) | Binding::Extended(_)))
        {
            self.added
                .push((module, self.file, name.to_compact_string()));
        }
    }
}

impl<'ast> Visitor<'ast> for OutsideVisitor<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            Stmt::ImportFrom(import) => {
                let module = self
                    .model
                    .resolve_module(import.module.as_deref(), import.level)
                    .and_then(|module| module.file(self.db));
                for alias in &import.names {
                    if &alias.name == "*" {
                        self.imported(module, URLPATTERNS);
                    } else if &alias.name == URLPATTERNS {
                        self.imported(module, alias.asname.as_ref().unwrap_or(&alias.name));
                    }
                }
            }
            Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {
                self.nested += 1;
                walk_stmt(self, stmt);
                self.nested -= 1;
                return;
            }
            _ => {}
        }

        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            // `urls.urlpatterns`
            Expr::Attribute(attribute) if attribute.attr.as_str() == URLPATTERNS => {
                match module_read(&self.model, &attribute.value) {
                    ModuleRead::Module(module) => self.changed(Some(module)),
                    ModuleRead::Unknown => self.changed(None),
                    ModuleRead::Never => {}
                }
            }
            // `getattr(urls, "urlpatterns")`
            Expr::Call(call) => {
                if call.arguments.args.iter().any(is_urlpatterns) {
                    self.changed(None);
                }
            }
            // `vars()["urlpatterns"]`
            Expr::Subscript(subscript) if is_urlpatterns(&subscript.slice) => self.changed(None),
            _ => {}
        }

        walk_expr(self, expr);
    }
}

/// whether `expr` is the string `"urlpatterns"`
fn is_urlpatterns(expr: &Expr) -> bool {
    matches!(expr, Expr::StringLiteral(name) if name.value.to_str() == URLPATTERNS)
}

/// what the top level of a url configuration module binds
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn url_module(db: &dyn Db, file: File) -> ModuleBindings<Url> {
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let reader = Reader {
        db,
        model: SemanticModel::new(db, db.program_file(file)),
        file,
    };
    let mut convert = |expr: &Expr, reads: &mut Reads| reader.url(expr, reads);

    module_bindings(db, file, parsed.suite(), &mut convert)
}

/// whether a call spreads arguments this can't count: `f(*args)`, `f(**kwargs)`
pub(super) fn spreads(arguments: &ast::Arguments) -> bool {
    arguments.args.iter().any(Expr::is_starred_expr)
        || arguments
            .keywords
            .iter()
            .any(|keyword| keyword.arg.is_none())
}

/// reads the expressions of one url configuration module
struct Reader<'db> {
    db: &'db dyn Db,
    model: SemanticModel<'db>,
    file: File,
}

impl Reader<'_> {
    fn url(&self, expr: &Expr, reads: &mut Reads) -> Url {
        match expr {
            Expr::StringLiteral(literal) => Url::Str(literal.value.to_str().to_compact_string()),
            Expr::List(ast::ExprList { elts, .. }) | Expr::Tuple(ast::ExprTuple { elts, .. }) => {
                Url::List(elts.iter().map(|item| self.url(item, reads)).collect())
            }
            Expr::Starred(starred) => Url::Spread(Box::new(self.url(&starred.value, reads))),
            Expr::BinOp(binary) if binary.op == ast::Operator::Add => Url::Concat(
                Box::new(self.url(&binary.left, reads)),
                Box::new(self.url(&binary.right, reads)),
            ),
            Expr::Name(name) if matches!(name.ctx, ExprContext::Load) => {
                reads.insert(name.range());
                Url::Name(name.id.to_compact_string())
            }
            Expr::Attribute(_) => project::local_binding(expr)
                .map_or(Url::Opaque, |name| Url::Members(name, expr.range())),
            Expr::Call(call) => self.call(call, reads),
            _ => Url::Opaque,
        }
    }

    /// whether `expr` is what django defines as `name` in `module`
    fn calls(&self, expr: &Expr, module: &str, name: &str) -> bool {
        defined_as(self.db, self.file, expr)
            .is_some_and(|defined| (defined.0.as_str(), defined.1.as_str()) == (module, name))
    }

    fn call(&self, call: &ast::ExprCall, reads: &mut Reads) -> Url {
        let arguments = &call.arguments;

        let is_regex = self.calls(&call.func, URL_CONF, RE_PATH);
        if is_regex || self.calls(&call.func, URL_CONF, PATH) {
            if spreads(arguments) {
                return Url::Opaque;
            }
            let Some(view) = arguments.find_argument_value("view", 1) else {
                return Url::Opaque;
            };
            let name = match arguments.find_argument_value("name", 3) {
                None | Some(Expr::NoneLiteral(_)) => None,
                Some(Expr::StringLiteral(name)) => {
                    Some((name.value.to_str().to_compact_string(), name.range()))
                }
                Some(_) => return Url::Opaque,
            };
            let pattern = match arguments.find_argument_value("route", 0) {
                Some(Expr::StringLiteral(route)) => Some(route.value.to_str().to_compact_string()),
                _ => None,
            };
            let takes = |includes: bool| Takes {
                captures: match arguments.find_argument_value("route", 0) {
                    Some(Expr::StringLiteral(route)) if is_regex => {
                        Captures::of_regex(route.value.to_str(), includes)
                    }
                    Some(Expr::StringLiteral(route)) => Captures::of_route(route.value.to_str()),
                    _ => Captures::Unknown,
                },
                defaults: match arguments.find_argument_value("kwargs", 2) {
                    None | Some(Expr::NoneLiteral(_)) => Defaults::Known(Vec::new()),
                    Some(Expr::Dict(dict)) => dict
                        .items
                        .iter()
                        .map(|item| match &item.key {
                            Some(Expr::StringLiteral(key)) => {
                                Some(key.value.to_str().to_compact_string())
                            }
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>()
                        .map_or(Defaults::Unknown, Defaults::Known),
                    Some(_) => Defaults::Unknown,
                },
            };

            return match view {
                Expr::Call(inner) if self.calls(&inner.func, URL_CONF, INCLUDE) => self
                    .include(call.range(), inner, takes(true), pattern, reads)
                    .map_or(Url::Opaque, |include| Url::Include(Box::new(include))),
                view if self.is_admin_urls(view) => Url::Admin(call.range()),
                // django takes a tuple or a list for what an `include()` returned,
                // and anything else for a view. its own `as_view()` returns a function,
                // which is read off where it is defined as it has no type without stubs
                view if matches!(view, Expr::Call(made) if self.calls(&made.func, AS_VIEW.0, AS_VIEW.1)
                    || view_methods::is_rest_framework_as_view(self.db, self.file, made))
                    || is_never_tuple_or_list(&self.model, view)
                    || self.is_decorated_view(view) =>
                {
                    Url::Route(Box::new(Route {
                        name,
                        takes: takes(false),
                        call: call.range(),
                        pattern,
                        view: project::route_view(self.db, self.file, view),
                    }))
                }
                _ => Url::Opaque,
            };
        }

        if self.calls(&call.func, I18N_PATTERNS.0, I18N_PATTERNS.1) {
            if arguments
                .keywords
                .iter()
                .any(|keyword| keyword.arg.as_deref() != Some(I18N_PREFIX_KEYWORD))
            {
                return Url::Opaque;
            }
            return Url::List(
                arguments
                    .args
                    .iter()
                    .map(|argument| self.url(argument, reads))
                    .collect(),
            );
        }

        if NAMELESS
            .iter()
            .any(|(module, name)| self.calls(&call.func, module, name))
        {
            return Url::Nameless;
        }

        Url::Opaque
    }

    /// `include(arg, namespace=None)`, given to the pattern `pattern`
    fn include(
        &self,
        given: TextRange,
        call: &ast::ExprCall,
        takes: Takes,
        pattern: Option<CompactString>,
        reads: &mut Reads,
    ) -> Option<Include> {
        if spreads(&call.arguments) {
            return None;
        }
        let target = self.target(call.arguments.find_argument_value("arg", 0)?, reads);
        let namespace = match call.arguments.find_argument_value("namespace", 1) {
            None | Some(Expr::NoneLiteral(_)) => Namespace::Unset,
            // an empty namespace is none to django, which is left for it to say
            Some(Expr::StringLiteral(name)) if !name.value.is_empty() => {
                Namespace::Named(name.value.to_str().to_compact_string())
            }
            Some(_) => Namespace::Unknown,
        };

        Some(Include {
            call: given,
            target,
            namespace,
            takes,
            pattern,
        })
    }

    fn target(&self, expr: &Expr, reads: &mut Reads) -> Target {
        match expr {
            Expr::StringLiteral(module) => {
                Target::Module(module.value.to_str().to_compact_string())
            }
            Expr::Tuple(tuple) => match tuple.elts.as_slice() {
                [inner, Expr::StringLiteral(app)] if !app.value.is_empty() => Target::Applied(
                    Box::new(self.target(inner, reads)),
                    app.value.to_str().to_compact_string(),
                ),
                _ => Target::Opaque,
            },
            Expr::Name(_) | Expr::Attribute(_)
                if let Some(module) = module_value_file(&self.model, expr) =>
            {
                Target::File(module)
            }
            // a router's `urls` and the like, which only running it lists
            Expr::Attribute(_) => project::local_binding(expr)
                .map_or(Target::Opaque, |name| Target::Members(name, expr.range())),
            _ => Target::Patterns(self.url(expr, reads)),
        }
    }

    /// whether `expr` names a function under django's or rest framework's view decorators, which
    /// each make a view function of what they decorate, whatever type its stub gives it
    fn is_decorated_view(&self, expr: &Expr) -> bool {
        let definitions = definitions_of(self.db, self.file, expr);
        !definitions.is_empty()
            && definitions.iter().all(|resolved| {
                resolved
                    .definition()
                    .is_some_and(|definition| view_methods::is_decorated_view(self.db, definition))
            })
    }

    /// whether `expr` is `admin.site.urls`, the urls of the admin site django makes itself
    ///
    /// the site is told by where it is defined. its `urls` is not, since the
    /// site is an object that hands every attribute on to the one it wraps
    fn is_admin_urls(&self, expr: &Expr) -> bool {
        let Expr::Attribute(urls) = expr else {
            return false;
        };
        let site = match &*urls.value {
            Expr::Attribute(site) => site.attr.as_str(),
            Expr::Name(site) => site.id.as_str(),
            _ => return false,
        };

        urls.attr.as_str() == ADMIN_URLS
            && site == ADMIN_SITE
            && defined(self.db, self.file, &urls.value).is_some_and(|definitions| {
                definitions.iter().all(|(module, _)| module == ADMIN_SITES)
            })
    }
}

/// the routes one resolver of django's holds: a root url configuration, or what
/// an include brought under a namespace
#[derive(Debug, Clone, Default, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Scope {
    /// the name of each route, and what it takes from here down
    routes: Vec<(CompactString, Takes)>,
    namespaces: Vec<Namespaced>,
    /// whether it may hold routes that were not read
    open: bool,
    /// whether it may hold namespaces that were not read
    namespaces_open: bool,
}

/// an include under a namespace
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct Namespaced {
    /// the namespace of this include, and the one every include of the app shares
    instance: CompactString,
    app: CompactString,
    /// what the patterns the include is under capture
    prefix: Captures,
    scope: Scope,
}

impl Scope {
    /// a scope that may hold anything
    fn unknown() -> Self {
        Self {
            open: true,
            namespaces_open: true,
            ..Self::default()
        }
    }

    /// whether no name can be told missing from it
    fn tells_nothing(&self) -> bool {
        self.open && self.namespaces_open
    }

    /// take in what an include without a namespace brings: its routes and its
    /// namespaces become this scope's own
    fn merge(&mut self, other: Self) {
        self.routes.extend(other.routes);
        self.namespaces.extend(other.namespaces);
        self.open |= other.open;
        self.namespaces_open |= other.namespaces_open;
    }

    /// the scope as it is under a pattern that takes `prefix`
    ///
    /// a route takes what the pattern takes too. a namespace is under what the
    /// pattern captures, and django reverses into one without the `kwargs` of
    /// the patterns it is under
    fn under(mut self, prefix: &Takes) -> Self {
        for (_, takes) in &mut self.routes {
            *takes = prefix.then(takes);
        }
        for namespaced in &mut self.namespaces {
            namespaced.prefix = prefix.captures.then(&namespaced.prefix);
        }
        self
    }

    /// add every route `name`, split at its colons, may reverse to, each with
    /// what it takes under `prefix`. `false` where it may be a route that was
    /// not read
    ///
    /// django takes a namespace for an app's or for an instance's, and for an
    /// app's picks one of the instances. which one is not followed: a name is
    /// missing only where no instance has it
    fn find(&self, name: &[&str], prefix: &Captures, found: &mut Vec<Takes>) -> bool {
        match name {
            [] => true,
            [route] => {
                found.extend(self.routes.iter().filter(|(known, _)| known == route).map(
                    |(_, takes)| Takes {
                        captures: prefix.then(&takes.captures),
                        defaults: takes.defaults.clone(),
                    },
                ));
                !self.open
            }
            [namespace, rest @ ..] => {
                !self.namespaces_open
                    && self
                        .namespaces
                        .iter()
                        .filter(|namespaced| {
                            namespaced.instance == *namespace || namespaced.app == *namespace
                        })
                        .all(|namespaced| {
                            namespaced
                                .scope
                                .find(rest, &prefix.then(&namespaced.prefix), found)
                        })
            }
        }
    }
}

/// every route `name` may reverse to under one of the root url configurations,
/// or `None` where it may be a route that was not read
pub(super) fn routes_named(roots: &[Scope], name: &str) -> Option<Vec<Takes>> {
    let name: Vec<&str> = name.split(project::NAMESPACE_SEPARATOR).collect();
    let mut found = Vec::new();

    roots
        .iter()
        .all(|root| root.find(&name, &Captures::none(), &mut found))
        .then_some(found)
}

/// the routes of every root url configuration django may run this project under,
/// or `None` where the roots can't all be named
///
/// a test that overrides `ROOT_URLCONF` reverses against the module it names, so
/// each such module is a root beside the ones the settings name, and a name is
/// missing only where it is missing under every one of them
#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn url_roots(db: &dyn Db, project: Project) -> Option<Box<[Scope]>> {
    let named = settings_files(db, project)?;
    let mut reader = Settings::new(db);
    let mut modules = Vec::new();
    for settings in &named {
        modules.extend(reader.named_strings(*settings, ROOT_URLCONF_SETTING)?);
    }
    modules.sort_unstable();
    modules.dedup();

    let importing = *named.first()?;
    let mut builder = Builder {
        db,
        project,
        named: &named,
        including: Vec::new(),
        admin_is_named: None,
    };
    let mut roots = builder.roots(importing, modules)?;

    // every file of the project is read for what it overrides, under this one query
    // that every check of a route name waits on. a root that tells nothing leaves
    // every name unknown whatever a test adds, so the files are not read for it
    if roots.iter().any(|(_, root)| root.tells_nothing()) {
        return None;
    }

    let overrides = overrides(db, project);
    if overrides.urlconf_unknown {
        return None;
    }
    // a middleware may give a request a url configuration as a test does
    let given = middleware::urlconfs(db, project, &named, overrides)?;
    let mut added: Vec<_> = overrides
        .urlconfs
        .iter()
        .chain(&given)
        .filter(|module| roots.iter().all(|(root, _)| root != *module))
        .cloned()
        .collect();
    added.sort_unstable();
    added.dedup();
    roots.extend(builder.roots(importing, added)?);
    roots.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));

    Some(roots.into_iter().map(|(_, root)| root).collect())
}

/// whether the admin site django makes is the one it ships, whose urls are
/// mounted under the namespace `admin`
///
/// an app configuration may name another site class for it, and a site class
/// may name itself anything. so every app each settings module installs is
/// read, and none of them may take a configuration that inherits django's
/// admin's: such a class is there to name another site
fn admin_is_named(db: &dyn Db, named: &[File], overrides: &Overrides) -> bool {
    if overrides.templates || overrides.admin_site_replaced {
        return false;
    }
    let mut reader = Settings::new(db);

    named
        .iter()
        .chain(
            overrides
                .settings_modules
                .iter()
                .filter(|settings| !named.contains(settings)),
        )
        .all(|settings| {
            let Some((_, apps)) = reader.named_list(*settings, INSTALLED_APPS_SETTING) else {
                return false;
            };

            apps.into_iter().all(|(file, app)| {
                reader.strings(file, &app).is_some_and(|entries| {
                    entries
                        .iter()
                        .all(|entry| installs_the_shipped_admin_or_none(db, *settings, entry))
                })
            })
        })
}

/// whether no configuration an `INSTALLED_APPS` entry may take is a class made
/// from django's admin's
fn installs_the_shipped_admin_or_none(db: &dyn Db, settings: File, entry: &str) -> bool {
    let Some((_, configurations)) = configurations(db, settings, entry) else {
        return false;
    };

    configurations.iter().all(|lineage| {
        let shipped = lineage.classes.iter().position(|class| {
            file_to_module(db, class.file)
                .is_some_and(|module| module.name(db).as_str() == ADMIN_APPS)
        });

        lineage.complete && shipped.is_none_or(|position| position == 0)
    })
}

/// the module that runs under the dotted name `module`, rather than a stub for it
pub(super) fn real_module(db: &dyn Db, importing: File, module: &str) -> Option<File> {
    resolve_real_module(
        db,
        ImportingFile::File(
            importing,
            db.program_file(importing).resolver_environment(db),
        ),
        &ModuleName::new(module)?,
    )?
    .file(db)
}

/// the namespace a module gives the includes of it
enum AppName {
    Unset,
    Named(Vec<CompactString>),
    Unknown,
}

struct Builder<'db> {
    db: &'db dyn Db,
    project: Project,
    /// the settings modules the project is run under
    named: &'db [File],
    /// the modules being included, innermost last
    including: Vec<File>,
    /// read when the first admin site is met, as it takes every file of the project
    admin_is_named: Option<bool>,
}

impl<'db> Builder<'db> {
    /// the scope of each of `modules`, or `None` where one of them can't be found
    fn roots(
        &mut self,
        importing: File,
        modules: Vec<CompactString>,
    ) -> Option<Vec<(CompactString, Scope)>> {
        modules
            .into_iter()
            .map(|module| {
                let file = real_module(self.db, importing, &module)?;
                Some((module, self.module(file)))
            })
            .collect()
    }

    fn admin_is_named(&mut self) -> bool {
        *self.admin_is_named.get_or_insert_with(|| {
            admin_is_named(self.db, self.named, overrides(self.db, self.project))
        })
    }

    /// what the `urlpatterns` of a module hold
    fn module(&mut self, file: File) -> Scope {
        // a module that includes itself, which django would never finish loading
        if self.including.contains(&file) || self.including.len() >= MAX_INCLUDE_DEPTH {
            return Scope::unknown();
        }
        self.including.push(file);
        let mut scope = Scope::default();
        for held in PatternReader::named(self.db, file, URLPATTERNS) {
            self.pattern(held, &mut scope);
        }
        self.including.pop();

        scope
    }

    /// add what one pattern holds to `scope`
    fn pattern(&mut self, held: Held<'db>, scope: &mut Scope) {
        match held {
            Held::Route(_, route) => scope.routes.extend(
                route
                    .name
                    .as_ref()
                    .map(|(name, _)| (name.clone(), route.takes.clone())),
            ),
            Held::Include(file, include) => self.include(file, include, scope),
            Held::Admin(..) if self.admin_is_named() => scope.namespaces.push(Namespaced {
                instance: ADMIN_NAMESPACE.to_compact_string(),
                app: ADMIN_NAMESPACE.to_compact_string(),
                prefix: Captures::Unknown,
                scope: Scope::unknown(),
            }),
            Held::Admin(..) | Held::Members(..) | Held::Unknown => scope.merge(Scope::unknown()),
        }
    }

    fn include(&mut self, file: File, include: &'db Include, scope: &mut Scope) {
        let Some((included, app)) = self.target(file, &include.target) else {
            scope.merge(Scope::unknown());
            return;
        };

        match (app, &include.namespace) {
            // without a namespace an include's routes are the including scope's own
            (AppName::Unset, Namespace::Unset) => scope.merge(included.under(&include.takes)),
            // django refuses a namespace without an app name as it loads the
            // configuration, and whether there is an app name may not be known
            (AppName::Unset | AppName::Unknown, _) => scope.merge(Scope::unknown()),
            (AppName::Named(apps), namespace) => {
                for app in apps {
                    let instance = match namespace {
                        Namespace::Unset => app.clone(),
                        Namespace::Named(namespace) => namespace.clone(),
                        Namespace::Unknown => {
                            scope.namespaces_open = true;
                            app.clone()
                        }
                    };
                    scope.namespaces.push(Namespaced {
                        instance,
                        app,
                        prefix: include.takes.captures.clone(),
                        scope: included.clone(),
                    });
                }
            }
        }
    }

    /// what an include's target holds, and the app name it carries
    fn target(&mut self, file: File, target: &'db Target) -> Option<(Scope, AppName)> {
        let (included, applied) = included_by(self.db, file, target)?;
        let (scope, own) = match included {
            Included::Module(module) => (self.module(module), app_name(self.db, module)),
            Included::Patterns(patterns) => {
                let mut scope = Scope::default();
                for held in PatternReader::value(self.db, file, patterns) {
                    self.pattern(held, &mut scope);
                }
                (scope, AppName::Unset)
            }
        };
        // a module's own `app_name` outranks the one it is included with
        let app = match (own, applied) {
            (AppName::Unset, Some(app)) => AppName::Named(vec![app.clone()]),
            (own, _) => own,
        };
        Some((scope, app))
    }
}

/// the `app_name` a url configuration module binds
fn app_name(db: &dyn Db, file: File) -> AppName {
    let Some(bindings) = bindings_of::<Url>(db, file, APP_NAME, false, &[]) else {
        return AppName::Unknown;
    };
    if bindings.is_empty() {
        return AppName::Unset;
    }

    bindings
        .into_iter()
        .map(|(_, binding)| match binding {
            Binding::Value(Url::Str(name)) if !name.is_empty() => Some(name.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .map_or(AppName::Unknown, AppName::Named)
}

/// what an `include()` is given, once found
enum Included<'db> {
    /// a url configuration module, which runs rather than a stub for it
    Module(File),
    /// a list of patterns, read in the module of the `include()`
    Patterns(&'db Url),
}

/// what `target` includes, and the app name a `(target, app_name)` pair gives it, the innermost
/// where pairs nest. `None` where it can't be found
fn included_by<'db>(
    db: &dyn Db,
    file: File,
    target: &'db Target,
) -> Option<(Included<'db>, Option<&'db CompactString>)> {
    match target {
        Target::Module(module) => Some((Included::Module(real_module(db, file, module)?), None)),
        Target::File(module) => {
            // the module an import resolves to may be a stub, which lists no patterns
            let name = project::module_name(db, *module)?;
            Some((Included::Module(real_module(db, file, &name)?), None))
        }
        Target::Patterns(patterns) => Some((Included::Patterns(patterns), None)),
        Target::Applied(inner, app) => {
            let (included, applied) = included_by(db, file, inner)?;
            Some((included, applied.or(Some(app))))
        }
        Target::Members(..) | Target::Opaque => None,
    }
}

/// a pattern a list of patterns holds, with the module it is written in
#[derive(Clone, Copy)]
enum Held<'db> {
    Route(File, &'db Route),
    Include(File, &'db Include),
    /// `admin.site.urls`, by the `path()` call it is given to
    Admin(File, TextRange),
    /// an attribute of a module-level name that is no module, `router.urls` for one, by the name
    /// and the range of the attribute
    Members(File, &'db CompactString, TextRange),
    /// patterns that couldn't be read, which may be any
    Unknown,
}

/// reads every pattern a list of patterns holds, through every statement that binds the list
/// ([`super::bindings`]): a display, `*spread` into one, `left + right`, a name, `+=`,
/// `.append()`, `.extend()` and an import of the list from another module
///
/// the route names django can reverse ([`url_roots`]), the endpoints a project serves
/// ([`urlconf_patterns`]) and the routes the editor and the route checks read ([`walk_routes`])
/// are all read through this
struct PatternReader<'db> {
    db: &'db dyn Db,
    /// the lists being read, so that `urlpatterns = urlpatterns + […]` reads `urlpatterns` once
    reading: Vec<(File, CompactString)>,
    held: Vec<Held<'db>>,
}

impl<'db> PatternReader<'db> {
    fn new(db: &'db dyn Db) -> Self {
        Self {
            db,
            reading: Vec::new(),
            held: Vec::new(),
        }
    }

    /// what the list `name` of `file` holds
    fn named(db: &'db dyn Db, file: File, name: &str) -> Vec<Held<'db>> {
        let mut reader = Self::new(db);
        reader.name(file, name);
        reader.held
    }

    /// what the list of patterns `value`, written in `file`, holds
    fn value(db: &'db dyn Db, file: File, value: &'db Url) -> Vec<Held<'db>> {
        let mut reader = Self::new(db);
        reader.patterns(file, value);
        reader.held
    }

    fn patterns(&mut self, file: File, value: &'db Url) {
        match value {
            Url::List(items) => {
                for item in items {
                    match item {
                        Url::Spread(spread) => self.patterns(file, spread),
                        item => self.pattern(file, item),
                    }
                }
            }
            Url::Concat(left, right) => {
                self.patterns(file, left);
                self.patterns(file, right);
            }
            Url::Name(name) => self.name(file, name),
            Url::Members(name, range) => self.held.push(Held::Members(file, name, *range)),
            Url::Nameless => {}
            _ => self.held.push(Held::Unknown),
        }
    }

    fn name(&mut self, file: File, name: &str) {
        let key = (file, name.to_compact_string());
        // a list read while it is being read adds nothing to itself
        if self.reading.contains(&key) {
            return;
        }
        let bindings = bindings_of::<Url>(self.db, file, name, true, &self.reading)
            .filter(|bindings| !bindings.is_empty());
        let Some(bindings) = bindings else {
            self.held.push(Held::Unknown);
            return;
        };

        self.reading.push(key);
        for (file, binding) in bindings {
            match binding {
                Binding::Value(value) | Binding::Extended(value) => self.patterns(file, value),
                Binding::Element(value) => self.pattern(file, value),
                Binding::Imported(..) | Binding::Opaque => self.held.push(Held::Unknown),
            }
        }
        self.reading.pop();
    }

    fn pattern(&mut self, file: File, value: &'db Url) {
        match value {
            Url::Route(route) => self.held.push(Held::Route(file, route)),
            Url::Include(include) => self.held.push(Held::Include(file, include)),
            Url::Admin(call) => self.held.push(Held::Admin(file, *call)),
            // `home = path(…)`, listed by its name
            Url::Name(name) => {
                let bindings = bindings_of::<Url>(self.db, file, name, false, &self.reading)
                    .filter(|bindings| !bindings.is_empty());
                let Some(bindings) = bindings else {
                    self.held.push(Held::Unknown);
                    return;
                };
                for (file, binding) in bindings {
                    match binding {
                        Binding::Value(
                            value @ (Url::Route(_) | Url::Include(_) | Url::Admin(_)),
                        ) => self.pattern(file, value),
                        _ => self.held.push(Held::Unknown),
                    }
                }
            }
            _ => self.held.push(Held::Unknown),
        }
    }
}

/// the routes of the url tree the root url configuration `root` starts
pub(super) struct RouteWalk {
    /// each named route under the namespace and behind the patterns it is reversed through
    pub(super) names: Vec<UrlName>,
    /// each route with a view, named or not, behind the patterns it is served through
    pub(super) served: Vec<ServedRoute>,
    /// whether every route was read
    pub(super) complete: bool,
}

/// walk the url tree the root url configuration `root` starts
///
/// what a rest framework router registers is read off the registrations
/// ([`project::router_routes`]), as only running the router lists its `urls`
pub(super) fn walk_routes(db: &dyn Db, root: File) -> RouteWalk {
    let mut walk = Walk {
        db,
        including: Vec::new(),
        found: RouteWalk {
            names: Vec::new(),
            served: Vec::new(),
            complete: true,
        },
    };
    walk.module(root, "", Some(""));

    walk.found
}

struct Walk<'db> {
    db: &'db dyn Db,
    /// the modules being included, innermost last
    including: Vec<File>,
    found: RouteWalk,
}

impl<'db> Walk<'db> {
    /// the `urlpatterns` of `file`, under `namespace` and behind the pattern `prefix`
    fn module(&mut self, file: File, namespace: &str, prefix: Option<&str>) {
        // a module that includes itself, which django would never finish loading
        if self.including.contains(&file) {
            return;
        }
        if self.including.len() >= MAX_INCLUDE_DEPTH {
            self.found.complete = false;
            return;
        }
        self.including.push(file);
        self.held(
            PatternReader::named(self.db, file, URLPATTERNS),
            namespace,
            prefix,
        );
        self.including.pop();
    }

    fn held(&mut self, held: Vec<Held<'db>>, namespace: &str, prefix: Option<&str>) {
        for held in held {
            match held {
                Held::Route(file, route) => {
                    let pattern: Option<Box<str>> =
                        project::join_routes(prefix, route.pattern.as_deref())
                            .map(|route| route.as_str().into());
                    let extra_arguments = !matches!(
                        &route.takes.defaults,
                        Defaults::Known(keys) if keys.is_empty()
                    );
                    if let Some(view) = &route.view {
                        self.found.served.push(ServedRoute {
                            file,
                            route: pattern.clone(),
                            view: view.clone(),
                            extra_arguments,
                        });
                    }
                    if let Some((name, range)) = &route.name {
                        self.found.names.push(UrlName {
                            name: project::extend(namespace, Some(name)),
                            file,
                            range: *range,
                            route: pattern,
                            exact: true,
                            view: route.view.clone(),
                            extra_arguments,
                        });
                    }
                }
                Held::Include(file, include) => self.include(file, include, namespace, prefix),
                Held::Members(file, name, _) => self.router(file, name, namespace, prefix),
                // the admin's routes are only named as it runs
                Held::Admin(..) => {}
                Held::Unknown => self.found.complete = false,
            }
        }
    }

    fn include(
        &mut self,
        file: File,
        include: &'db Include,
        namespace: &str,
        prefix: Option<&str>,
    ) {
        let prefix = project::join_routes(prefix, include.pattern.as_deref());
        let prefix = prefix.as_deref();

        let (target, applied) = applied(&include.target);
        let (included, app) = match target {
            Target::Members(name, _) => (Err(name), app_name_given(applied)),
            target => match included_by(self.db, file, target) {
                Some((Included::Module(module), _)) => {
                    // a module's own `app_name` outranks the one it is included with
                    let app = match app_name(self.db, module) {
                        AppName::Unset => app_name_given(applied),
                        own => own,
                    };
                    (Ok(Included::Module(module)), app)
                }
                Some((included, _)) => (Ok(included), app_name_given(applied)),
                None => {
                    self.found.complete = false;
                    return;
                }
            },
        };

        let namespaces = match (app, &include.namespace) {
            (AppName::Unset, Namespace::Unset) => vec![namespace.to_compact_string()],
            // django refuses a namespace without an app name as it loads the
            // configuration, and whether there is an app name may not be known
            (AppName::Unset | AppName::Unknown, _) => {
                self.found.complete = false;
                return;
            }
            (AppName::Named(apps), given) => apps
                .into_iter()
                .map(|app| {
                    let instance = match given {
                        Namespace::Named(given) => given.clone(),
                        Namespace::Unset => app,
                        Namespace::Unknown => {
                            self.found.complete = false;
                            app
                        }
                    };
                    project::extend(namespace, Some(&instance))
                })
                .collect(),
        };

        for namespace in &namespaces {
            match &included {
                Ok(Included::Module(module)) => self.module(*module, namespace, prefix),
                Ok(Included::Patterns(patterns)) => {
                    self.held(
                        PatternReader::value(self.db, file, patterns),
                        namespace,
                        prefix,
                    );
                }
                Err(name) => self.router(file, name, namespace, prefix),
            }
        }
    }

    /// what the router bound to `name` in `file` registers
    fn router(&mut self, file: File, name: &str, namespace: &str, prefix: Option<&str>) {
        let (routes, complete) = project::router_routes(self.db, file, name);
        self.found.complete &= complete;
        self.found.names.extend(
            routes
                .into_iter()
                .map(|route| project::mounted(route, namespace, prefix)),
        );
    }
}

/// the target a `(target, app_name)` pair is given, and the app name of the innermost pair
fn applied(target: &Target) -> (&Target, Option<&CompactString>) {
    match target {
        Target::Applied(inner, app) => {
            let (inner, applied) = applied(inner);
            (inner, applied.or(Some(app)))
        }
        target => (target, None),
    }
}

fn app_name_given(applied: Option<&CompactString>) -> AppName {
    applied.map_or(AppName::Unset, |app| AppName::Named(vec![app.clone()]))
}

/// a pattern of a url configuration, as the endpoints of a project are listed from it
pub(crate) enum UrlPattern {
    /// a `path()` or `re_path()` call given a view, `admin.site.urls` among them
    Route { file: File, call: TextRange },
    /// the patterns an attribute of a name that is no module holds, `router.urls` for one, by the
    /// range of the attribute
    Members { file: File, attribute: TextRange },
    /// a `path()` or `re_path()` call given an `include()`, with what it includes where that can
    /// be found
    Include {
        file: File,
        call: TextRange,
        included: Option<IncludedPatterns>,
    },
}

/// what an `include()` brings
pub(crate) enum IncludedPatterns {
    /// the `urlpatterns` of a module
    Module(File),
    /// a list of patterns
    Patterns(Vec<UrlPattern>),
    /// an attribute of a name that is no module, `router.urls` for one, by the range of the
    /// attribute, written in the module of the `include()`
    Members(TextRange),
}

/// every pattern the `urlpatterns` of the url configuration module `file` holds that can be read
pub(crate) fn urlconf_patterns(db: &dyn Db, file: File) -> Vec<UrlPattern> {
    url_patterns(db, PatternReader::named(db, file, URLPATTERNS))
}

/// whether `file` binds `urlpatterns`, as a url configuration module does
pub(crate) fn binds_urlpatterns(db: &dyn Db, file: File) -> bool {
    project::mentions(db, file, &[URLPATTERNS]) && !url_module(db, file).of(URLPATTERNS).is_empty()
}

fn url_patterns(db: &dyn Db, held: Vec<Held<'_>>) -> Vec<UrlPattern> {
    held.into_iter()
        .filter_map(|held| match held {
            Held::Route(file, route) => Some(UrlPattern::Route {
                file,
                call: route.call,
            }),
            Held::Admin(file, call) => Some(UrlPattern::Route { file, call }),
            Held::Include(file, include) => Some(UrlPattern::Include {
                file,
                call: include.call,
                included: match applied(&include.target).0 {
                    Target::Members(_, attribute) => Some(IncludedPatterns::Members(*attribute)),
                    target => included_by(db, file, target).map(|(included, _)| match included {
                        Included::Module(module) => IncludedPatterns::Module(module),
                        Included::Patterns(patterns) => IncludedPatterns::Patterns(url_patterns(
                            db,
                            PatternReader::value(db, file, patterns),
                        )),
                    }),
                },
            }),
            Held::Members(file, _, attribute) => Some(UrlPattern::Members { file, attribute }),
            Held::Unknown => None,
        })
        .collect()
}
