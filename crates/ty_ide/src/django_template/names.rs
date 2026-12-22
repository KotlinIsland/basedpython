//! the django names a python module writes as strings, held against the project
//!
//! `render(request, "blog/post.html")` names a template, and to python the name
//! is a string like any other: nothing says it is wrong until django fails to
//! load it. a template reports the same mistake in an `{% include %}`, and this
//! is the python side of it. `reverse("blog:detail")` names a route the same way
//!
//! the rule is the one the template checks are written around: a diagnostic only
//! where django raises. so a name is read only where it is written out at a call
//! of django's own function, told by where the callee is defined rather than by
//! what it is called, and it is held against the project only where everything
//! django would search is known ([`super::templates`], [`super::url_tree`])

use compact_str::{CompactString, ToCompactString};
use ruff_db::diagnostic::{Annotation, Diagnostic, DiagnosticId, Span};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::file_to_module;
use ty_project::Db;
use ty_python_semantic::django_template::{
    INVALID_ROUTE_ARGUMENTS, UNRESOLVED_ROUTE, UNRESOLVED_TEMPLATE,
};
use ty_python_semantic::lint::{LintId, LintMetadata};
use ty_python_semantic::types::ide_support::{ClassLineage, class_lineage};
use ty_python_semantic::{HasType, SemanticModel};

use super::project::defined_as;
use super::settings::{self, Settings};
use super::templates::{self, Bound};
use super::url_arguments::{Given, Takes, complaint};
use super::url_tree::{self, spreads};

/// a callable of django's that loads the template it is given the name of
struct TemplateSite {
    module: &'static str,
    name: &'static str,
    /// where the name is given: by position, and by keyword
    position: usize,
    keyword: &'static str,
    /// whether one name is taken, and whether a list of them, the first that loads being used
    one: bool,
    several: bool,
}

const TEMPLATE_SITES: &[TemplateSite] = &[
    TemplateSite {
        module: "django.shortcuts",
        name: "render",
        position: 1,
        keyword: "template_name",
        one: true,
        several: true,
    },
    TemplateSite {
        module: "django.template.loader",
        name: "render_to_string",
        position: 0,
        keyword: "template_name",
        one: true,
        several: true,
    },
    TemplateSite {
        module: "django.template.loader",
        name: "get_template",
        position: 0,
        keyword: "template_name",
        one: true,
        several: false,
    },
    TemplateSite {
        module: "django.template.loader",
        name: "select_template",
        position: 0,
        keyword: "template_name_list",
        one: false,
        several: true,
    },
    TemplateSite {
        module: "django.template.response",
        name: "TemplateResponse",
        position: 1,
        keyword: "template",
        one: true,
        several: true,
    },
    TemplateSite {
        module: "django.template.response",
        name: "SimpleTemplateResponse",
        position: 0,
        keyword: "template",
        one: true,
        several: true,
    },
];

/// the attribute a view names its template in, and the keyword `as_view()` takes for it
const TEMPLATE_NAME: &str = "template_name";

/// what a view class is made into a view with
pub(super) const AS_VIEW: (&str, &str) = ("django.views.generic.base", "as_view");

/// the class that reads `template_name`, and loads the template it names and no other
const TEMPLATE_RESPONSE_MIXIN: (&str, &str) =
    ("django.views.generic.base", "TemplateResponseMixin");

/// the mixin of the views of one object, which names templates of its own only
/// where `template_name` names none
const SINGLE_OBJECT_MIXIN: (&str, &str) = (
    "django.views.generic.detail",
    "SingleObjectTemplateResponseMixin",
);

/// what `TemplateResponseMixin` picks and loads a view's templates with
const GET_TEMPLATE_NAMES: &str = "get_template_names";
const LOADING_MEMBERS: [&str; 2] = ["render_to_response", "response_class"];

/// a callable of django's that reverses the route it is given the name of
struct RouteSite {
    module: &'static str,
    name: &'static str,
    /// the keyword the name may be given by, which is the first argument too
    keyword: &'static str,
    reversal: Reversal,
}

/// how a callable reverses the name it is given
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reversal {
    /// `reverse(viewname, urlconf, args, kwargs)`: in the url configuration it
    /// may be given, with the arguments it is given as a sequence or as a mapping
    Passed,
    /// `redirect(to, *args, **kwargs)`: with the arguments of the call itself,
    /// and only where the name doesn't read as a url
    Own,
}

/// where `reverse()` takes the url configuration to reverse in and the
/// arguments to reverse with, each by position and by keyword
const REVERSE_URLCONF: (usize, &str) = (1, "urlconf");
const REVERSE_ARGS: (usize, &str) = (2, "args");
const REVERSE_KWARGS: (usize, &str) = (3, "kwargs");

const ROUTE_SITES: &[RouteSite] = &[
    RouteSite {
        module: "django.urls.base",
        name: "reverse",
        keyword: "viewname",
        reversal: Reversal::Passed,
    },
    RouteSite {
        module: "django.urls.base",
        name: "reverse_lazy",
        keyword: "viewname",
        reversal: Reversal::Passed,
    },
    RouteSite {
        module: "django.shortcuts",
        name: "redirect",
        keyword: "to",
        reversal: Reversal::Own,
    },
    RouteSite {
        module: "django.shortcuts",
        name: "resolve_url",
        keyword: "to",
        reversal: Reversal::Own,
    },
];

/// the view that redirects to the route its `pattern_name` names, where its `url` is unset, and
/// the method that reverses it
const REDIRECT_VIEW: (&str, &str) = ("django.views.generic.base", "RedirectView");
const PATTERN_NAME: &str = "pattern_name";
const REDIRECT_URL: &str = "url";
const GET_REDIRECT_URL: &str = "get_redirect_url";

/// a callable of `django.contrib.auth` that sends a request to the login page, through
/// `resolve_url()`, and where it takes the login page's url, by position and as `login_url`
struct LoginSite {
    module: &'static str,
    name: &'static str,
    position: usize,
}

const LOGIN_SITES: &[LoginSite] = &[
    LoginSite {
        module: "django.contrib.auth.decorators",
        name: "login_required",
        position: 2,
    },
    LoginSite {
        module: "django.contrib.auth.decorators",
        name: "user_passes_test",
        position: 1,
    },
    LoginSite {
        module: "django.contrib.auth.decorators",
        name: "permission_required",
        position: 1,
    },
    LoginSite {
        module: "django.contrib.auth.views",
        name: "redirect_to_login",
        position: 1,
    },
];

const LOGIN_URL: &str = "login_url";

/// what makes `permission_required()` and an access mixin refuse a request with
/// `PermissionDenied` rather than send it to the login page, by position and by keyword
const RAISE_EXCEPTION: (usize, &str) = (2, "raise_exception");

/// the mixin of the views that send a request to the login page its `login_url` names, and the
/// methods that decide where that is
const ACCESS_MIXIN: (&str, &str) = ("django.contrib.auth.mixins", "AccessMixin");
const LOGIN_URL_MEMBERS: [&str; 2] = ["get_login_url", "handle_no_permission"];

/// the settings `django.contrib.auth` hands to `resolve_url()`: the login page a request goes to
/// where it is given none, and where a login and a logout go on to
const LOGIN_SETTINGS: [&str; 3] = ["LOGIN_URL", "LOGIN_REDIRECT_URL", "LOGOUT_REDIRECT_URL"];

/// what `resolve_url()` returns as it is given: a path relative to the page
const RELATIVE_URL_PREFIXES: [&str; 2] = ["./", "../"];

/// what makes `resolve_url()` take a string that names no route for a url
const URL_CHARACTERS: [char; 2] = ['/', '.'];

/// everything wrong with the django names `file` writes out
pub(crate) fn diagnostics(db: &dyn Db, file: File) -> Vec<Diagnostic> {
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let mut checker = Checker {
        db,
        file,
        found: Vec::new(),
    };
    checker.settings(parsed.suite());
    checker.visit_body(parsed.suite());

    checker.found
}

struct Checker<'db> {
    db: &'db dyn Db,
    file: File,
    found: Vec<Diagnostic>,
}

impl Checker<'_> {
    fn report(
        &mut self,
        lint: &'static LintMetadata,
        range: TextRange,
        message: impl std::fmt::Display,
    ) {
        let Some(severity) = self.db.rule_selection(self.file).severity(LintId::of(lint)) else {
            return;
        };

        let mut diagnostic = Diagnostic::new(DiagnosticId::Lint(lint.name()), severity, message);
        diagnostic.annotate(Annotation::primary(Span::from(self.file).with_range(range)));
        self.found.push(diagnostic);
    }

    /// whether `callee`, where a callee is defined, is the callable django defines as `name` in
    /// `module`. a callee is told by where what it names is defined, whatever it is called where
    /// it is called: `reverse as r`, `urls.reverse`
    fn is(callee: Option<&(CompactString, CompactString)>, module: &str, name: &str) -> bool {
        callee.is_some_and(|defined| (defined.0.as_str(), defined.1.as_str()) == (module, name))
    }

    fn template_call(
        &mut self,
        call: &ast::ExprCall,
        callee: Option<&(CompactString, CompactString)>,
    ) {
        let Some(site) = TEMPLATE_SITES
            .iter()
            .find(|site| Self::is(callee, site.module, site.name))
        else {
            return;
        };
        let Some(argument) = call
            .arguments
            .find_argument_value(site.keyword, site.position)
        else {
            return;
        };

        self.templates(argument, site.one, site.several);
    }

    /// `reverse("blog:detail", kwargs={"pk": 1})`, `redirect("home")`
    fn route_call(
        &mut self,
        call: &ast::ExprCall,
        callee: Option<&(CompactString, CompactString)>,
    ) {
        let Some(site) = ROUTE_SITES
            .iter()
            .find(|site| Self::is(callee, site.module, site.name))
        else {
            return;
        };
        let arguments = &call.arguments;
        let Some(Expr::StringLiteral(literal)) = arguments.find_argument_value(site.keyword, 0)
        else {
            return;
        };
        let name = literal.value.to_str();
        if site.reversal == Reversal::Own
            && (RELATIVE_URL_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || name.contains(URL_CHARACTERS))
        {
            return;
        }

        let written = self.written(site, call);
        // django refuses arguments of both kinds before it looks for the route
        if let Some(written) = &written
            && written.positional > 0
            && !written.named.is_empty()
        {
            self.report(
                &INVALID_ROUTE_ARGUMENTS,
                written.range.unwrap_or_else(|| contents(literal)),
                format_args!("`{name}` cannot take positional and keyword arguments at once"),
            );
            return;
        }

        if site.reversal == Reversal::Passed {
            // the url configuration may be among arguments this can't count
            if spreads(arguments) {
                return;
            }
            // and one that is given is another tree than the project's
            if arguments
                .find_argument_value(REVERSE_URLCONF.1, REVERSE_URLCONF.0)
                .is_some_and(|urlconf| !urlconf.is_none_literal_expr())
            {
                return;
            }
        }

        let Some(routes) = self.routes(literal) else {
            return;
        };

        let Some(written) = written else {
            return;
        };
        let given = if written.positional > 0 {
            Given::ByPosition(written.positional)
        } else {
            Given::ByName(written.named)
        };
        // several routes may share the name, and django takes the first that
        // takes the arguments. one that may take anything may take these
        if routes
            .iter()
            .any(|route| route.accepts(&given) != Some(false))
        {
            return;
        }
        self.report(
            &INVALID_ROUTE_ARGUMENTS,
            written.range.unwrap_or_else(|| contents(literal)),
            format_args!("`{name}` {}", complaint(&routes, &given)),
        );
    }

    /// the route `resolve_url()` reverses the string `literal` as, where it reads it as a route
    /// name rather than a url. an empty string is no url at all: the login sites read it as not
    /// given
    fn resolved_route(&mut self, literal: &ast::ExprStringLiteral) {
        let name = literal.value.to_str();
        if name.is_empty()
            || RELATIVE_URL_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
            || name.contains(URL_CHARACTERS)
        {
            return;
        }
        self.routes(literal);
    }

    /// `login_required(login_url="login")`, `redirect_to_login(next, "login")`
    fn login_call(
        &mut self,
        call: &ast::ExprCall,
        callee: Option<&(CompactString, CompactString)>,
    ) {
        let Some(site) = LOGIN_SITES
            .iter()
            .find(|site| Self::is(callee, site.module, site.name))
        else {
            return;
        };
        let arguments = &call.arguments;
        let Some(Expr::StringLiteral(literal)) =
            arguments.find_argument_value(LOGIN_URL, site.position)
        else {
            return;
        };
        if site.name == "permission_required" && !redirects_to_login(arguments) {
            return;
        }
        self.resolved_route(literal);
    }

    /// the settings module's own `LOGIN_URL = "login"`, where that is the value it settles on
    fn settings(&mut self, suite: &[Stmt]) {
        let Some(files) = settings::settings_files(self.db, self.db.project()) else {
            return;
        };
        if !files.contains(&self.file) {
            return;
        }
        let mut reader = Settings::new(self.db);
        for name in LOGIN_SETTINGS {
            let Some(Bound::To(Expr::StringLiteral(literal))) = templates::assigned(suite, name)
            else {
                continue;
            };
            if reader
                .named_strings(self.file, name)
                .is_some_and(|values| values == [literal.value.to_str()])
            {
                self.resolved_route(literal);
            }
        }
    }

    /// the routes the name `literal` holds names, `None` where it names none, which is reported,
    /// or where the routes can't all be known
    fn routes(&mut self, literal: &ast::ExprStringLiteral) -> Option<Vec<Takes>> {
        let name = literal.value.to_str();
        let roots = url_tree::url_roots(self.db, self.db.project())?;
        let routes = url_tree::routes_named(roots, name)?;
        if routes.is_empty() {
            self.report(
                &UNRESOLVED_ROUTE,
                contents(literal),
                format_args!("no route named `{name}`"),
            );
            return None;
        }
        Some(routes)
    }

    /// the arguments a call reverses its route with, or `None` where they
    /// aren't all written out at the call
    fn written(&self, site: &RouteSite, call: &ast::ExprCall) -> Option<Written> {
        let arguments = &call.arguments;
        if spreads(arguments) {
            return None;
        }

        match site.reversal {
            Reversal::Passed => {
                let args = arguments
                    .find_argument_value(REVERSE_ARGS.1, REVERSE_ARGS.0)
                    .filter(|args| !args.is_none_literal_expr());
                let kwargs = arguments
                    .find_argument_value(REVERSE_KWARGS.1, REVERSE_KWARGS.0)
                    .filter(|kwargs| !kwargs.is_none_literal_expr());

                let positional = match args {
                    None => 0,
                    Some(
                        Expr::List(ast::ExprList { elts, .. })
                        | Expr::Tuple(ast::ExprTuple { elts, .. }),
                    ) if !elts.iter().any(Expr::is_starred_expr) => elts.len(),
                    Some(_) => return None,
                };
                let named = match kwargs {
                    None => Vec::new(),
                    Some(Expr::Dict(dict)) => dict
                        .items
                        .iter()
                        .map(|item| match &item.key {
                            Some(Expr::StringLiteral(key)) => {
                                Some(key.value.to_str().to_compact_string())
                            }
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>()?,
                    Some(_) => return None,
                };

                Some(Written {
                    positional,
                    named,
                    range: covering(args.into_iter().chain(kwargs).map(Ranged::range)),
                })
            }
            Reversal::Own => {
                let own = declared_parameters(self.db, self.file, site.module, site.name)?;
                let positional = if arguments.find_keyword(site.keyword).is_some() {
                    arguments.args.as_ref()
                } else {
                    arguments.args.get(1..)?
                };
                let named: Vec<&ast::Keyword> = arguments
                    .keywords
                    .iter()
                    .filter(|keyword| {
                        keyword
                            .arg
                            .as_ref()
                            .is_some_and(|name| !own.iter().any(|own| own == name.as_str()))
                    })
                    .collect();

                Some(Written {
                    positional: positional.len(),
                    named: named
                        .iter()
                        .filter_map(|keyword| keyword.arg.as_ref())
                        .map(|name| name.to_compact_string())
                        .collect(),
                    range: covering(
                        positional
                            .iter()
                            .map(Ranged::range)
                            .chain(named.iter().map(Ranged::range)),
                    ),
                })
            }
        }
    }

    /// `View.as_view(template_name="blog/post.html")`, `RedirectView.as_view(pattern_name="home")`,
    /// `LoginRequiredView.as_view(login_url="login")`
    fn as_view_call(
        &mut self,
        call: &ast::ExprCall,
        callee: Option<&(CompactString, CompactString)>,
    ) {
        let Expr::Attribute(method) = &*call.func else {
            return;
        };
        let template = call
            .arguments
            .find_keyword(TEMPLATE_NAME)
            .filter(|name| name.value.is_string_literal_expr());
        // `get_redirect_url()` reverses `pattern_name` only where `url` is unset
        let pattern = call
            .arguments
            .find_keyword(PATTERN_NAME)
            .and_then(|name| name.value.as_string_literal_expr())
            .filter(|_| {
                call.arguments
                    .find_keyword(REDIRECT_URL)
                    .is_none_or(|url| url.value.is_none_literal_expr())
            });
        let login = call
            .arguments
            .find_keyword(LOGIN_URL)
            .and_then(|url| url.value.as_string_literal_expr())
            .filter(|_| redirects_to_login(&call.arguments));
        if (template.is_none() && pattern.is_none() && login.is_none())
            || !Self::is(callee, AS_VIEW.0, AS_VIEW.1)
        {
            return;
        }

        let model = SemanticModel::new(self.db, self.db.program_file(self.file));
        let Some(lineage) = method
            .value
            .inferred_type(&model)
            .and_then(|class| class_lineage(self.db, class))
        else {
            return;
        };
        if let Some(name) = template
            && self.loads_the_named_template(&lineage)
        {
            self.templates(&name.value, true, false);
        }
        if let Some(name) = pattern
            && self.reverses_the_pattern_name(&lineage)
        {
            self.routes(name);
        }
        if let Some(url) = login
            && self.resolves_the_login_url(&lineage)
        {
            self.resolved_route(url);
        }
    }

    /// `login_url = "login"` in the body of a view class of django's access mixins
    fn login_class(&mut self, class: &ast::StmtClassDef) {
        let Some(Bound::To(Expr::StringLiteral(url))) = templates::assigned(&class.body, LOGIN_URL)
        else {
            return;
        };

        let model = SemanticModel::new(self.db, self.db.program_file(self.file));
        if class
            .inferred_type(&model)
            .and_then(|class| class_lineage(self.db, class))
            .is_some_and(|lineage| self.resolves_the_login_url(&lineage))
        {
            self.resolved_route(url);
        }
    }

    /// whether a view of this class sends a request it refuses to the url its `login_url` names
    ///
    /// `AccessMixin.handle_no_permission()` does, with `resolve_url()`, unless something else in
    /// the class decides: a `get_login_url()` or `handle_no_permission()` of its own, a
    /// `raise_exception` it sets, which refuses the request with `PermissionDenied` instead, or a
    /// method that gives the view another `login_url` or `raise_exception` as it runs
    fn resolves_the_login_url(&self, lineage: &ClassLineage<'_>) -> bool {
        if !lineage.complete {
            return false;
        }
        let mut resolves = false;

        for class in &lineage.classes {
            let Some(module) = file_to_module(self.db, class.file) else {
                return false;
            };
            let identity = (module.name(self.db).as_str(), class.name.as_str());
            if identity == ("builtins", "object") {
                continue;
            }
            if identity == ACCESS_MIXIN {
                resolves = true;
                continue;
            }

            let Some(decides) = templates::class_body(self.db, self.file, class, |body| {
                LOGIN_URL_MEMBERS
                    .iter()
                    .any(|member| templates::assigned(body, member).is_some())
                    || templates::assigned(body, RAISE_EXCEPTION.1).is_some_and(|raises| {
                        !matches!(
                            raises,
                            Bound::To(Expr::BooleanLiteral(ast::ExprBooleanLiteral {
                                value: false,
                                ..
                            }))
                        )
                    })
                    || stores_attribute(body, LOGIN_URL)
                    || stores_attribute(body, RAISE_EXCEPTION.1)
            }) else {
                return false;
            };
            if decides {
                return false;
            }
        }

        resolves
    }

    /// `pattern_name = "home"` in the body of a redirect view class
    fn redirect_class(&mut self, class: &ast::StmtClassDef) {
        let Some(Bound::To(Expr::StringLiteral(name))) =
            templates::assigned(&class.body, PATTERN_NAME)
        else {
            return;
        };

        let model = SemanticModel::new(self.db, self.db.program_file(self.file));
        if class
            .inferred_type(&model)
            .and_then(|class| class_lineage(self.db, class))
            .is_some_and(|lineage| self.reverses_the_pattern_name(&lineage))
        {
            self.routes(name);
        }
    }

    /// whether a view of this class reverses the route its `pattern_name` names
    ///
    /// `RedirectView.get_redirect_url()` does where `url` is unset, unless something else in the
    /// class decides: a `get_redirect_url()` of its own, a `url` it sets, or a method that gives
    /// the view another `url` or `pattern_name` as it runs
    fn reverses_the_pattern_name(&self, lineage: &ClassLineage<'_>) -> bool {
        if !lineage.complete {
            return false;
        }
        let mut reverses = false;

        for class in &lineage.classes {
            let Some(module) = file_to_module(self.db, class.file) else {
                return false;
            };
            let identity = (module.name(self.db).as_str(), class.name.as_str());
            if identity == ("builtins", "object") {
                continue;
            }
            if identity == REDIRECT_VIEW {
                reverses = true;
                continue;
            }

            let Some(decides) = templates::class_body(self.db, self.file, class, |body| {
                templates::assigned(body, GET_REDIRECT_URL).is_some()
                    || templates::assigned(body, REDIRECT_URL)
                        .is_some_and(|url| !matches!(url, Bound::To(Expr::NoneLiteral(_))))
                    || stores_attribute(body, REDIRECT_URL)
                    || stores_attribute(body, PATTERN_NAME)
            }) else {
                return false;
            };
            if decides {
                return false;
            }
        }

        reverses
    }

    /// `template_name = "blog/post.html"` in the body of a view class
    fn view_class(&mut self, class: &ast::StmtClassDef) {
        let Some(Bound::To(name @ Expr::StringLiteral(_))) =
            templates::assigned(&class.body, TEMPLATE_NAME)
        else {
            return;
        };

        let model = SemanticModel::new(self.db, self.db.program_file(self.file));
        if class
            .inferred_type(&model)
            .and_then(|class| class_lineage(self.db, class))
            .is_some_and(|lineage| self.loads_the_named_template(&lineage))
        {
            self.templates(name, true, false);
        }
    }

    /// whether a view of this class loads the template its `template_name` names
    ///
    /// `TemplateResponseMixin` does, unless something else in the class decides:
    /// a `get_template_names()` or a `render_to_response()` of its own, a response
    /// class of its own, a method that gives the view another name as it runs.
    /// django's list views are such a class, adding a name made from the model to
    /// the one they are given, so that a missing template is no error there
    fn loads_the_named_template(&self, lineage: &ClassLineage<'_>) -> bool {
        if !lineage.complete {
            return false;
        }
        let mut reads_the_name = false;

        for class in &lineage.classes {
            let Some(module) = file_to_module(self.db, class.file) else {
                return false;
            };
            let identity = (module.name(self.db).as_str(), class.name.as_str());
            if identity == ("builtins", "object") {
                continue;
            }
            let is_mixin = identity == TEMPLATE_RESPONSE_MIXIN;
            reads_the_name |= is_mixin;

            let Some(decides) = templates::class_body(self.db, self.file, class, |body| {
                (!is_mixin
                    && identity != SINGLE_OBJECT_MIXIN
                    && templates::assigned(body, GET_TEMPLATE_NAMES).is_some())
                    || (!is_mixin
                        && LOADING_MEMBERS
                            .iter()
                            .any(|member| templates::assigned(body, member).is_some()))
                    || stores_attribute(body, TEMPLATE_NAME)
            }) else {
                return false;
            };
            if decides {
                return false;
            }
        }

        reads_the_name
    }

    /// check the template `expr` names, or the templates it lists
    ///
    /// django loads the first of a list that is there, so a list is wrong only
    /// where none of it is
    fn templates(&mut self, expr: &Expr, one: bool, several: bool) {
        let names: Vec<&ast::ExprStringLiteral> = match expr {
            Expr::StringLiteral(name) if one => vec![name],
            Expr::List(ast::ExprList { elts, .. }) | Expr::Tuple(ast::ExprTuple { elts, .. })
                if several =>
            {
                let Some(names) = elts
                    .iter()
                    .map(Expr::as_string_literal_expr)
                    .collect::<Option<Vec<_>>>()
                else {
                    return;
                };
                names
            }
            _ => return,
        };
        let values: Vec<CompactString> = names
            .iter()
            .map(|name| name.value.to_str().to_compact_string())
            .collect();

        let Some(directories) = templates::template_directories(self.db, self.db.project()) else {
            return;
        };
        if !values.iter().all(|name| templates::is_plain(name))
            || values
                .iter()
                .any(|name| templates::exists(self.db, directories, name))
        {
            return;
        }

        match (names.as_slice(), values.as_slice()) {
            ([name], [value]) => self.report(
                &UNRESOLVED_TEMPLATE,
                contents(name),
                format_args!("no template named `{value}`"),
            ),
            // an empty list is refused for being empty, whatever the project holds
            ([], _) => {}
            _ => self.report(
                &UNRESOLVED_TEMPLATE,
                expr.range(),
                format_args!(
                    "no template named {}",
                    values
                        .iter()
                        .map(|value| format!("`{value}`"))
                        .collect::<Vec<_>>()
                        .join(" or ")
                ),
            ),
        }
    }
}

impl<'ast> Visitor<'ast> for Checker<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::ClassDef(class) = stmt {
            self.view_class(class);
            self.redirect_class(class);
            self.login_class(class);
        }

        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Call(call) = expr {
            let callee = defined_as(self.db, self.file, &call.func);
            self.template_call(call, callee.as_ref());
            self.as_view_call(call, callee.as_ref());
            self.route_call(call, callee.as_ref());
            self.login_call(call, callee.as_ref());
        }

        walk_expr(self, expr);
    }
}

/// the arguments a call reverses a route with
struct Written {
    /// how many are given by position, and the names of the ones given by name
    positional: usize,
    named: Vec<CompactString>,
    /// where they are written, where any is
    range: Option<TextRange>,
}

/// whether a call leaves `raise_exception` unset or `False`, so that a request it refuses goes to
/// the login page rather than raising `PermissionDenied`
fn redirects_to_login(arguments: &ast::Arguments) -> bool {
    arguments
        .find_argument_value(RAISE_EXCEPTION.1, RAISE_EXCEPTION.0)
        .is_none_or(|raises| {
            matches!(
                raises,
                Expr::BooleanLiteral(ast::ExprBooleanLiteral { value: false, .. })
            )
        })
}

/// the range from the first of `ranges` to the last
fn covering(ranges: impl Iterator<Item = TextRange>) -> Option<TextRange> {
    ranges.reduce(TextRange::cover)
}

/// the parameters the function `module.name` declares by name, where it takes
/// any other argument too: `to` and `permanent` of
/// `redirect(to, *args, permanent=False, **kwargs)`
///
/// read off the module that runs: a stub may be of another django than the one
/// installed, and a keyword the installed one doesn't declare is an argument
/// of the route
fn declared_parameters(
    db: &dyn Db,
    importing: File,
    module: &str,
    name: &str,
) -> Option<Vec<CompactString>> {
    let file = url_tree::real_module(db, importing, module)?;
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let mut functions = parsed.suite().iter().filter_map(|stmt| match stmt {
        Stmt::FunctionDef(function) if function.name.as_str() == name => Some(function),
        _ => None,
    });
    let (Some(function), None) = (functions.next(), functions.next()) else {
        return None;
    };

    let parameters = &function.parameters;
    if parameters.vararg.is_none() || parameters.kwarg.is_none() {
        return None;
    }

    Some(
        parameters
            .args
            .iter()
            .chain(&parameters.kwonlyargs)
            .map(|parameter| parameter.name().to_compact_string())
            .collect(),
    )
}

/// whether anything in `body` assigns to an attribute named `name`: `self.name = …`
///
/// the name in a string is a store as well, for what something may store by it:
/// `setattr(self, "name", …)`, `self.__dict__["name"] = …`
pub(super) fn stores_attribute(body: &[Stmt], name: &str) -> bool {
    struct Finder<'a> {
        name: &'a str,
        found: bool,
    }

    impl Finder<'_> {
        fn names(&self, expr: &Expr) -> bool {
            matches!(expr, Expr::StringLiteral(string) if string.value.to_str() == self.name)
        }
    }

    impl<'ast> Visitor<'ast> for Finder<'_> {
        fn visit_expr(&mut self, expr: &'ast Expr) {
            self.found |= match expr {
                Expr::Attribute(attribute) => {
                    attribute.attr.as_str() == self.name
                        && !matches!(attribute.ctx, ExprContext::Load)
                }
                Expr::Call(call) => call
                    .arguments
                    .args
                    .iter()
                    .any(|argument| self.names(argument)),
                Expr::Subscript(subscript) => self.names(&subscript.slice),
                _ => false,
            };
            walk_expr(self, expr);
        }
    }

    let mut finder = Finder { name, found: false };
    finder.visit_body(body);
    finder.found
}

/// the range of a literal's contents, or of the whole literal where it is written in pieces
fn contents(string: &ast::ExprStringLiteral) -> TextRange {
    match string.value.as_slice() {
        [part] => part.content_range(),
        _ => string.range(),
    }
}

#[cfg(test)]
mod tests {
    use ruff_python_trivia::textwrap::dedent;

    use crate::django_template::tests::TemplateTest;

    /// as much of django as loads a template by its name, each callable in the
    /// module django defines it in, which is what a call is told by
    const DJANGO: &[(&str, &str)] = &[
        ("django/__init__.py", ""),
        (
            "django/shortcuts.py",
            "
            def render(request, template_name, context=None, content_type=None, status=None, using=None): ...

            def redirect(to, *args, permanent=False, preserve_request=False, **kwargs): ...

            def resolve_url(to, *args, **kwargs): ...
            ",
        ),
        (
            "django/urls/__init__.py",
            "
            from .base import reverse, reverse_lazy, set_urlconf
            from .conf import include, path, re_path
            ",
        ),
        (
            "django/urls/base.py",
            "
            def reverse(viewname, urlconf=None, args=None, kwargs=None, current_app=None): ...

            def reverse_lazy(viewname, urlconf=None, args=None, kwargs=None, current_app=None): ...

            def set_urlconf(urlconf_name): ...
            ",
        ),
        (
            "django/urls/conf.py",
            "
            def include(arg, namespace=None): ...

            def path(route, view, kwargs=None, name=None): ...

            def re_path(route, view, kwargs=None, name=None): ...
            ",
        ),
        (
            "django/conf/__init__.py",
            "
            class LazySettings: ...


            settings = LazySettings()
            ",
        ),
        ("django/conf/urls/__init__.py", ""),
        (
            "django/conf/urls/i18n.py",
            "
            def i18n_patterns(*urls, prefix_default_language=True): ...
            ",
        ),
        (
            "django/conf/urls/static.py",
            "
            def static(prefix, view=None, **kwargs): ...
            ",
        ),
        (
            "django/test/__init__.py",
            "
            def override_settings(**kwargs): ...
            ",
        ),
        ("django/template/__init__.py", ""),
        (
            "django/template/loader.py",
            "
            def get_template(template_name, using=None): ...

            def select_template(template_name_list, using=None): ...

            def render_to_string(template_name, context=None, request=None, using=None): ...
            ",
        ),
        (
            "django/template/response.py",
            "
            class SimpleTemplateResponse:
                def __init__(self, template, context=None, content_type=None, status=None): ...


            class TemplateResponse(SimpleTemplateResponse):
                def __init__(self, request, template, context=None, content_type=None, status=None): ...
            ",
        ),
        ("django/apps/__init__.py", "from .config import AppConfig\n"),
        (
            "django/apps/config.py",
            "
            class AppConfig:
                name = None
            ",
        ),
        ("django/utils/__init__.py", ""),
        (
            "django/utils/decorators.py",
            "
            class classonlymethod(classmethod):
                def __get__(self, instance, cls=None):
                    return super().__get__(instance, cls)
            ",
        ),
        ("django/views/__init__.py", ""),
        (
            "django/views/generic/__init__.py",
            "
            from .base import RedirectView, TemplateView, View
            from .detail import DetailView
            from .list import ListView
            ",
        ),
        (
            "django/views/generic/base.py",
            "
            from django.utils.decorators import classonlymethod


            class View:
                @classonlymethod
                def as_view(cls, **initkwargs): ...


            class TemplateResponseMixin:
                template_name = None
                response_class = None

                def render_to_response(self, context, **response_kwargs): ...

                def get_template_names(self): ...


            class TemplateView(TemplateResponseMixin, View): ...


            class RedirectView(View):
                url = None
                pattern_name = None

                def get_redirect_url(self, *args, **kwargs): ...
            ",
        ),
        (
            "django/views/generic/detail.py",
            "
            from .base import TemplateResponseMixin, View


            class SingleObjectTemplateResponseMixin(TemplateResponseMixin):
                def get_template_names(self): ...


            class DetailView(SingleObjectTemplateResponseMixin, View): ...
            ",
        ),
        (
            "django/views/generic/list.py",
            "
            from .base import TemplateResponseMixin, View


            class MultipleObjectTemplateResponseMixin(TemplateResponseMixin):
                def get_template_names(self): ...


            class ListView(MultipleObjectTemplateResponseMixin, View): ...
            ",
        ),
        ("django/contrib/__init__.py", ""),
        (
            "django/contrib/admin/__init__.py",
            "from .sites import AdminSite, site\n",
        ),
        (
            "django/contrib/admin/sites.py",
            "
            class AdminSite:
                def __init__(self, name='admin'):
                    self.name = name

                @property
                def urls(self):
                    return [], 'admin', self.name


            site = AdminSite()
            ",
        ),
        (
            "django/contrib/admin/apps.py",
            "
            from django.apps import AppConfig


            class SimpleAdminConfig(AppConfig):
                name = 'django.contrib.admin'
                default_site = 'django.contrib.admin.sites.AdminSite'


            class AdminConfig(SimpleAdminConfig): ...
            ",
        ),
        ("django/contrib/admin/templates/admin/base.html", ""),
        ("django/contrib/auth/__init__.py", ""),
        (
            "django/contrib/auth/decorators.py",
            "
            def user_passes_test(test_func, login_url=None, redirect_field_name='next'): ...

            def login_required(function=None, redirect_field_name='next', login_url=None): ...

            def permission_required(perm, login_url=None, raise_exception=False): ...
            ",
        ),
        (
            "django/contrib/auth/views.py",
            "
            def redirect_to_login(next, login_url=None, redirect_field_name='next'): ...
            ",
        ),
        (
            "django/contrib/auth/mixins.py",
            "
            class AccessMixin:
                login_url = None
                raise_exception = False

                def get_login_url(self): ...

                def handle_no_permission(self): ...


            class LoginRequiredMixin(AccessMixin):
                def dispatch(self, request, *args, **kwargs): ...
            ",
        ),
    ];

    const MANAGE: &str = "
        import os

        os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')
        ";

    /// settings whose engines, directories and apps are all written out
    const SETTINGS: &str = "
        from pathlib import Path

        BASE_DIR = Path(__file__).resolve().parent.parent

        INSTALLED_APPS = ['django.contrib.admin', 'blog']

        TEMPLATES = [
            {
                'BACKEND': 'django.template.backends.django.DjangoTemplates',
                'DIRS': [BASE_DIR / 'templates'],
                'APP_DIRS': True,
            },
        ]
        ";

    /// a project with the given settings, and `views` as the module under test
    fn project(settings: &str, views: &str) -> TemplateTest {
        project_with(settings, views, &[])
    }

    fn project_with(settings: &str, views: &str, more: &[(&str, &str)]) -> TemplateTest {
        project_installing(settings, views, more, &[])
    }

    /// a project with the packages `installed` beside django
    fn project_installing(
        settings: &str,
        views: &str,
        more: &[(&str, &str)],
        installed: &[(&str, &str)],
    ) -> TemplateTest {
        let mut sources = vec![
            ("manage.py", MANAGE),
            ("project/__init__.py", ""),
            ("project/settings.py", settings),
            ("templates/base.html", ""),
            ("blog/__init__.py", ""),
            ("blog/templates/blog/post.html", ""),
        ];
        sources.extend_from_slice(more);
        sources.push(("blog/views.py", views));
        let installed: Vec<_> = DJANGO.iter().chain(installed).copied().collect();

        TemplateTest::with_site_packages(&sources, &installed)
    }

    fn check(settings: &str, views: &str) -> Vec<String> {
        project(settings, views).python_diagnostics("blog/views.py")
    }

    // ---- a name at one of django's own calls ---------------------------------

    #[test]
    fn a_template_no_directory_holds_is_reported_where_django_is_asked_to_load_it() {
        assert_eq!(
            check(
                SETTINGS,
                "
                from django.shortcuts import render
                from django.template import loader
                from django.template.loader import get_template, render_to_string
                from django.template.response import SimpleTemplateResponse, TemplateResponse


                def views(request):
                    render(request, 'blog/nope.html')
                    render(request, template_name='blog/nope_keyword.html')
                    get_template('blog/nope_get.html')
                    loader.get_template('blog/nope_attribute.html')
                    render_to_string('blog/nope_string.html')
                    TemplateResponse(request, 'blog/nope_response.html')
                    SimpleTemplateResponse('blog/nope_simple.html')
                ",
            ),
            [
                "unresolved-template Error: no template named `blog/nope.html` [blog/nope.html]",
                "unresolved-template Error: no template named `blog/nope_keyword.html` [blog/nope_keyword.html]",
                "unresolved-template Error: no template named `blog/nope_get.html` [blog/nope_get.html]",
                "unresolved-template Error: no template named `blog/nope_attribute.html` [blog/nope_attribute.html]",
                "unresolved-template Error: no template named `blog/nope_string.html` [blog/nope_string.html]",
                "unresolved-template Error: no template named `blog/nope_response.html` [blog/nope_response.html]",
                "unresolved-template Error: no template named `blog/nope_simple.html` [blog/nope_simple.html]",
            ]
        );
    }

    #[test]
    fn a_template_one_of_the_directories_holds_is_not_reported() {
        assert_eq!(
            check(
                SETTINGS,
                "
                from django.shortcuts import render
                from django.template.loader import get_template


                def views(request):
                    render(request, 'blog/post.html')  # the app's own
                    get_template('base.html')  # one of `DIRS`
                    get_template('admin/base.html')  # an installed app's
                ",
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_list_of_templates_is_reported_where_none_of_them_is_there() {
        assert_eq!(
            check(
                SETTINGS,
                "
                from django.shortcuts import render
                from django.template.loader import select_template


                def views(request):
                    select_template(['nope.html', 'blog/post.html'])
                    select_template(['nope.html', 'nope_too.html'])
                    render(request, ('nope.html', 'base.html'))
                    render(request, ('nope.html', 'nope_again.html'))
                ",
            ),
            [
                "unresolved-template Error: no template named `nope.html` or `nope_too.html` [['nope.html', 'nope_too.html']]",
                "unresolved-template Error: no template named `nope.html` or `nope_again.html` [('nope.html', 'nope_again.html')]",
            ]
        );
    }

    #[test]
    fn a_name_that_is_not_written_out_at_the_call_is_not_read() {
        assert_eq!(
            check(
                SETTINGS,
                "
                from django.shortcuts import render
                from django.template.loader import get_template, select_template

                NAME = 'blog/nope.html'


                def views(request, kind):
                    render(request, NAME)
                    get_template('blog/' + 'nope.html')
                    get_template(f'blog/{kind}.html')
                    select_template([NAME, 'nope.html'])
                    # found by where the join lands, not by the name
                    get_template('../nope.html')
                    get_template('/nope.html')
                    get_template('')
                ",
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_call_is_told_by_where_its_callee_is_defined() {
        assert_eq!(
            check(
                SETTINGS,
                "
                from django import shortcuts


                def render(request, name): ...


                class Loader:
                    def get_template(self, name): ...


                def views(request):
                    render(request, 'blog/nope.html')
                    Loader().get_template('blog/nope.html')
                    shortcuts.render(request, 'blog/nope_django.html')
                ",
            ),
            [
                "unresolved-template Error: no template named `blog/nope_django.html` [blog/nope_django.html]"
            ]
        );
    }

    // ---- what the settings have to say before a name can be missing ----------

    /// the views every settings test checks: a name no directory holds
    const TYPO: &str = "
        from django.shortcuts import render


        def view(request):
            return render(request, 'blog/nope.html')
        ";

    const REPORTED: &[&str] =
        &["unresolved-template Error: no template named `blog/nope.html` [blog/nope.html]"];

    /// [`SETTINGS`] with its `TEMPLATES` and what follows replaced
    fn settings_with(engines: &str) -> String {
        format!(
            "
from pathlib import Path
import os

BASE_DIR = Path(__file__).resolve().parent.parent

INSTALLED_APPS = ['django.contrib.admin', 'blog']
{}
",
            ruff_python_trivia::textwrap::dedent(engines)
        )
    }

    #[test]
    fn settings_written_in_other_ways_are_read() {
        for engines in [
            // a directory joined by hand, and one found through `os.path`
            "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [
                        os.path.join(BASE_DIR, 'templates'),
                        os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'templates'),
                    ],
                    'APP_DIRS': True,
                    'OPTIONS': {'context_processors': []},
                },
            ]
            ",
            // the engine and its directories behind names, the apps added to
            "
            DIRS = [BASE_DIR / 'templates']
            ENGINE = {
                'BACKEND': 'django.template.backends.django.DjangoTemplates',
                'DIRS': DIRS,
                'APP_DIRS': True,
            }
            TEMPLATES = [ENGINE]
            INSTALLED_APPS += ['django.contrib.admin']
            if os.environ.get('DEBUG'):
                INSTALLED_APPS.append('blog')
            ",
        ] {
            assert_eq!(check(&settings_with(engines), TYPO), REPORTED, "{engines}");
        }
    }

    #[test]
    fn a_directory_written_as_an_f_string_is_read_where_each_part_can_be() {
        let views = "
            from django.template.loader import get_template


            def view(request):
                get_template('base.html')  # only `DIRS` holds it
                get_template('blog/nope.html')
            ";
        let engines = |directory: &str| {
            settings_with(&format!(
                "
                SUB = 'templates'
                TEMPLATES = [
                    {{
                        'BACKEND': 'django.template.backends.django.DjangoTemplates',
                        'DIRS': [{directory}],
                        'APP_DIRS': True,
                    }},
                ]
                "
            ))
        };

        for directory in [
            "f'{BASE_DIR}/templates'",
            "f\"{BASE_DIR / 'templates'}\"",
            "f'{BASE_DIR}/{SUB}'",
            "f'{BASE_DIR!s}' '/templates'",
            "f'{os.path.join(BASE_DIR, SUB)}'",
            "f\"{''}{BASE_DIR}/templates\"",
        ] {
            assert_eq!(check(&engines(directory), views), REPORTED, "{directory}");
        }

        // `repr()` and a format spec give other text, and the text of a path is
        // left unread where pathlib and `os.path` would write it apart: pathlib
        // makes `/templates` of the last, `os.path` `/tem/plates`
        for directory in [
            "f'{BASE_DIR!r}/templates'",
            "f'{BASE_DIR:>4}/templates'",
            "f\"{os.environ['ROOT']}/templates\"",
            "f\"{BASE_DIR / 'tem/'}plates\"",
            "f'{SUB}'",
            "f'{SUB}{BASE_DIR}'",
        ] {
            assert_eq!(
                check(&engines(directory), views),
                Vec::<String>::new(),
                "{directory}"
            );
        }
    }

    #[test]
    fn a_setting_assigned_again_holds_only_what_it_was_assigned_last() {
        let base_dir =
            "from pathlib import Path\nBASE_DIR = Path(__file__).resolve().parent.parent\n";
        let django = "TEMPLATES = [{'BACKEND': 'django.template.backends.django.DjangoTemplates', \
                      'DIRS': [BASE_DIR / 'templates'], 'APP_DIRS': True}]\n";
        let jinja =
            "TEMPLATES = [{'BACKEND': 'django.template.backends.jinja2.Jinja2', 'DIRS': []}]\n";
        let views = "
            from django.shortcuts import render


            def view(request):
                render(request, 'blog/nope.html')
            ";
        let base = format!("{base_dir}INSTALLED_APPS = ['nothing']\n");
        for (case, settings, more) in [
            (
                "an app nothing installs, then the apps",
                format!(
                    "{base_dir}INSTALLED_APPS = ['nothing']\nINSTALLED_APPS = ['blog']\n{django}"
                ),
                vec![],
            ),
            (
                "a jinja engine, then django's",
                format!("{base_dir}INSTALLED_APPS = ['blog']\n{jinja}{django}"),
                vec![],
            ),
            (
                "an app nothing installs, star-imported, then the apps",
                format!("from project.base import *\nINSTALLED_APPS = ['blog']\n{django}"),
                vec![("project/base.py", base.as_str())],
            ),
        ] {
            assert_eq!(
                project_with(&settings, views, &more).python_diagnostics("blog/views.py"),
                ["unresolved-template Error: no template named `blog/nope.html` [blog/nope.html]"],
                "{case}"
            );
        }
    }

    #[test]
    fn nothing_is_reported_where_a_directory_django_searches_cannot_be_named() {
        let reported: Vec<_> = [
            (
                "loaders named by hand",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [BASE_DIR / 'templates'],
                    'OPTIONS': {'loaders': ['project.loaders.Database']},
                },
            ]
            ",
            ),
            (
                "an engine that isn't django's own",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [BASE_DIR / 'templates'],
                    'APP_DIRS': True,
                },
                {'BACKEND': 'django.template.backends.jinja2.Jinja2', 'DIRS': [BASE_DIR / 'jinja']},
            ]
            ",
            ),
            (
                "a directory out of the environment",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [os.environ['TEMPLATE_DIR']],
                    'APP_DIRS': True,
                },
            ]
            ",
            ),
            (
                "a directory relative to wherever django is started",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': ['templates'],
                    'APP_DIRS': True,
                },
            ]
            ",
            ),
            (
                "the engines changed after they are written",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [BASE_DIR / 'templates'],
                    'APP_DIRS': True,
                },
            ]
            TEMPLATES[0]['DIRS'].append(BASE_DIR / 'more')
            ",
            ),
            (
                "apps that are computed",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [BASE_DIR / 'templates'],
                    'APP_DIRS': True,
                },
            ]
            INSTALLED_APPS += [name for name in os.environ['APPS'].split()]
            ",
            ),
            (
                "the apps changed through another name",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [BASE_DIR / 'templates'],
                    'APP_DIRS': True,
                },
            ]
            APPS = INSTALLED_APPS
            APPS.append('plugin')
            ",
            ),
            (
                "the apps changed through a list that holds them",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [BASE_DIR / 'templates'],
                    'APP_DIRS': True,
                },
            ]
            EVERYTHING = [INSTALLED_APPS]
            EVERYTHING[0].append('plugin')
            ",
            ),
            (
                "an app that can't be found",
                "
            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [BASE_DIR / 'templates'],
                    'APP_DIRS': True,
                },
            ]
            INSTALLED_APPS += ['not_installed']
            ",
            ),
            (
                "no engines at all, which a settings module django runs can't be left with",
                "",
            ),
        ]
        .into_iter()
        .map(|(what, engines)| (what, check(&settings_with(engines), TYPO)))
        .filter(|(_, reported)| !reported.is_empty())
        .collect();

        assert_eq!(reported, Vec::new());
    }

    #[test]
    fn nothing_is_reported_where_no_script_names_the_settings_module() {
        let test = TemplateTest::with_site_packages(
            &[
                ("project/__init__.py", ""),
                ("project/settings.py", SETTINGS),
                ("blog/__init__.py", ""),
                ("blog/views.py", TYPO),
            ],
            DJANGO,
        );

        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn nothing_is_reported_where_the_project_overrides_its_engines() {
        let reported: Vec<_> = [
            (
                "blog/tests.py",
                "
                from django.test import override_settings


                @override_settings(TEMPLATES=[])
                def test(): ...
                ",
            ),
            (
                "conftest.py",
                "
                def configure(settings):
                    settings.INSTALLED_APPS = [*settings.INSTALLED_APPS, 'plugin']
                ",
            ),
            (
                "runtests.py",
                "
                OVERRIDES = {'TEMPLATES': []}
                ",
            ),
        ]
        .into_iter()
        .map(|(path, overriding)| {
            let test = project_with(SETTINGS, TYPO, &[(path, overriding)]);
            (path, test.python_diagnostics("blog/views.py"))
        })
        .filter(|(_, reported)| !reported.is_empty())
        .collect();

        assert_eq!(reported, Vec::new());
    }

    #[test]
    fn the_apps_of_every_settings_module_of_the_project_are_searched() {
        let views = "
            from django.template.loader import get_template

            get_template('staging/banner.html')
            get_template('staging/nope.html')
            ";
        let test = project_with(
            SETTINGS,
            views,
            &[
                (
                    "project/staging.py",
                    "
                    from .settings import *

                    INSTALLED_APPS += ['staging']
                    ",
                ),
                ("staging/__init__.py", ""),
                ("staging/templates/staging/banner.html", ""),
            ],
        );

        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            [
                "unresolved-template Error: no template named `staging/nope.html` [staging/nope.html]"
            ],
            "which module django runs under is the environment's to say"
        );
    }

    #[test]
    fn an_app_is_the_module_its_configuration_names() {
        let views = "
            from django.template.loader import get_template

            get_template('shop/cart.html')
            get_template('shop/nope.html')
            ";
        let settings = SETTINGS.replace("'blog'", "'blog', 'plugins.shop.apps.ShopConfig'");
        let configuration = |body: &str| {
            format!(
                "
from django.apps import AppConfig


class ShopConfig(AppConfig):
{body}
"
            )
        };
        let project = |configuration: &str| {
            project_with(
                &settings,
                views,
                &[
                    ("plugins/__init__.py", ""),
                    ("plugins/shop/__init__.py", ""),
                    ("plugins/shop/apps.py", configuration),
                    ("vendor/__init__.py", ""),
                    ("vendor/shop/__init__.py", ""),
                    ("vendor/shop/templates/shop/cart.html", ""),
                ],
            )
        };

        assert_eq!(
            project(&configuration("    name = 'vendor.shop'")).python_diagnostics("blog/views.py"),
            ["unresolved-template Error: no template named `shop/nope.html` [shop/nope.html]"]
        );
        assert_eq!(
            project(&configuration(
                "    name = 'vendor.shop'\n    path = '/elsewhere'"
            ))
            .python_diagnostics("blog/views.py"),
            Vec::<String>::new(),
            "a configuration that says where its app lives is not followed there"
        );
        assert_eq!(
            project(&configuration("    name = '.'.join(['vendor', 'shop'])"))
                .python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_template_added_to_a_directory_is_found_there() {
        let mut test = project(SETTINGS, TYPO);
        assert_eq!(test.python_diagnostics("blog/views.py"), REPORTED);

        test.rewrite("blog/templates/blog/nope.html", "");
        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );
    }

    // ---- a view class -------------------------------------------------------

    #[test]
    fn a_view_class_is_reported_for_the_template_it_names() {
        assert_eq!(
            check(
                SETTINGS,
                "
                from django.views.generic import DetailView, TemplateView
                from django.views.generic.base import TemplateResponseMixin, View


                class Found(TemplateView):
                    template_name = 'blog/post.html'


                class Page(TemplateView):
                    template_name = 'blog/nope_page.html'


                class Detail(DetailView):
                    template_name = 'blog/nope_detail.html'


                class Mixed(TemplateResponseMixin, View):
                    template_name = 'blog/nope_mixed.html'


                class Inherited(Page):
                    template_name = 'blog/nope_inherited.html'


                urlpatterns = [
                    TemplateView.as_view(template_name='blog/post.html'),
                    TemplateView.as_view(template_name='blog/nope_keyword.html'),
                ]
                ",
            ),
            [
                "unresolved-template Error: no template named `blog/nope_page.html` [blog/nope_page.html]",
                "unresolved-template Error: no template named `blog/nope_detail.html` [blog/nope_detail.html]",
                "unresolved-template Error: no template named `blog/nope_mixed.html` [blog/nope_mixed.html]",
                "unresolved-template Error: no template named `blog/nope_inherited.html` [blog/nope_inherited.html]",
                "unresolved-template Error: no template named `blog/nope_keyword.html` [blog/nope_keyword.html]",
            ]
        );
    }

    #[test]
    fn a_class_that_stores_its_template_name_by_a_string_is_not_read() {
        assert_eq!(
            check(
                SETTINGS,
                "
                from django.views.generic import TemplateView


                class Set(TemplateView):
                    template_name = 'blog/nope.html'

                    def setup(self, request):
                        setattr(self, 'template_name', 'blog/post.html')


                class Written(TemplateView):
                    template_name = 'blog/nope.html'

                    def setup(self, request):
                        self.__dict__['template_name'] = 'blog/post.html'
                ",
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_class_that_decides_its_template_another_way_is_not_read() {
        assert_eq!(
            check(
                SETTINGS,
                "
                from django.views.generic import ListView, TemplateView
                from plugins import PluginView


                class NotAView:
                    template_name = 'blog/nope.html'


                # a list view adds a name made from its model to the one it is given
                class Listing(ListView):
                    template_name = 'blog/nope.html'


                class Chooses(TemplateView):
                    template_name = 'blog/nope.html'

                    def get_template_names(self):
                        return ['blog/post.html']


                class InheritsTheChoice(Chooses):
                    template_name = 'blog/nope.html'


                class Renders(TemplateView):
                    template_name = 'blog/nope.html'

                    def render_to_response(self, context, **response_kwargs): ...


                class Renames(TemplateView):
                    template_name = 'blog/nope.html'

                    def dispatch(self, request):
                        self.template_name = 'blog/post.html'


                # a base nothing can read may do any of these
                class Unknown(PluginView, TemplateView):
                    template_name = 'blog/nope.html'


                class Computed(TemplateView):
                    template_name = 'blog/' + 'nope.html'


                urlpatterns = [
                    ListView.as_view(template_name='blog/nope.html'),
                    Chooses.as_view(template_name='blog/nope.html'),
                    NotAView.as_view(template_name='blog/nope.html'),
                ]
                ",
            ),
            Vec::<String>::new()
        );
    }

    // ---- a route name --------------------------------------------------------

    /// a url configuration that is written out: routes of its own, modules it
    /// includes with a namespace and without one, the admin
    const URLS: &str = "
        from django.conf.urls.i18n import i18n_patterns
        from django.contrib import admin
        from django.urls import include, path, re_path

        import shop.urls
        from blog import pages

        listed = [path('listed/', pages.index, name='listed')]
        home = path('', pages.index, name='home')

        urlpatterns = [
            home,
            path('admin/', admin.site.urls),
            path('blog/', include('blog.urls')),
            path('second/', include('blog.urls', namespace='second')),
            path('shop/', include(shop.urls)),
            path('listed/', include(listed)),
            path('tupled/', include((listed, 'tupled'))),
            re_path(r'^year/(?P<year>[0-9]{4})/$', pages.index, name='year'),
            path('unnamed/', pages.index),
        ]
        urlpatterns += i18n_patterns(path('about/', pages.Page.as_view(), name='about'))
        ";

    const BLOG_URLS: &str = "
        from django.urls import include, path

        from . import pages

        app_name = 'blog'
        urlpatterns = [
            path('', pages.index, name='index'),
            path('inner/', include('blog.inner')),
        ]
        ";

    /// a project whose root url configuration is `urls`, with `views` as the module under test
    fn routed(urls: &str, views: &str, more: &[(&str, &str)]) -> TemplateTest {
        routed_installing(&routed_settings(), urls, views, more, &[])
    }

    /// [`routed`] under `settings`, with the packages `installed` beside django
    fn routed_installing(
        settings: &str,
        urls: &str,
        views: &str,
        more: &[(&str, &str)],
        installed: &[(&str, &str)],
    ) -> TemplateTest {
        let mut sources = vec![
            ("project/urls.py", urls),
            (
                "blog/pages.py",
                "
                from django.views.generic import TemplateView


                def index(request): ...


                class Page(TemplateView): ...
                ",
            ),
            ("blog/urls.py", BLOG_URLS),
            (
                "blog/inner.py",
                "
                from django.urls import path

                from . import pages

                app_name = 'inner'
                urlpatterns = [path('leaf/', pages.index, name='leaf')]
                ",
            ),
            ("shop/__init__.py", ""),
            (
                "shop/urls.py",
                "
                from django.urls import path

                from blog import pages

                urlpatterns = [path('', pages.index, name='shop-index')]
                ",
            ),
        ];
        sources.extend_from_slice(more);

        project_installing(settings, views, &sources, installed)
    }

    /// [`SETTINGS`] naming `project.urls` as the root url configuration
    fn routed_settings() -> String {
        format!("{}\nROOT_URLCONF = 'project.urls'\n", dedent(SETTINGS))
    }

    fn check_routes(views: &str) -> Vec<String> {
        routed(URLS, views, &[]).python_diagnostics("blog/views.py")
    }

    #[test]
    fn a_route_no_pattern_names_is_reported_where_django_is_asked_to_reverse_it() {
        assert_eq!(
            check_routes(
                "
                from django import urls
                from django.shortcuts import redirect, resolve_url
                from django.urls import reverse, reverse_lazy


                def view(request):
                    reverse('nope')
                    reverse(viewname='nope_keyword')
                    reverse('nope_none', None)
                    urls.reverse('nope_attribute')
                    resolve_url('nope_resolved')
                    return redirect('nope_redirect', permanent=True)


                class View:
                    success_url = reverse_lazy('nope_lazy')
                "
            ),
            [
                "unresolved-route Error: no route named `nope` [nope]",
                "unresolved-route Error: no route named `nope_keyword` [nope_keyword]",
                "unresolved-route Error: no route named `nope_none` [nope_none]",
                "unresolved-route Error: no route named `nope_attribute` [nope_attribute]",
                "unresolved-route Error: no route named `nope_resolved` [nope_resolved]",
                "unresolved-route Error: no route named `nope_redirect` [nope_redirect]",
                "unresolved-route Error: no route named `nope_lazy` [nope_lazy]",
            ]
        );
    }

    #[test]
    fn a_route_the_url_tree_names_is_not_reported() {
        assert_eq!(
            check_routes(
                "
                from django.shortcuts import redirect
                from django.urls import reverse


                def view(request):
                    reverse('home')
                    reverse('year', kwargs={'year': 2024})
                    reverse('about')
                    reverse('shop-index')
                    reverse('listed')
                    reverse('blog:index')
                    reverse('second:index')
                    reverse('tupled:listed')
                    reverse('blog:inner:leaf')
                    reverse('second:inner:leaf')
                    reverse('admin:index')
                    reverse('admin:auth_user_changelist')
                    return redirect('home')
                "
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_route_is_looked_for_under_the_namespace_it_is_named_with() {
        assert_eq!(
            check_routes(
                "
                from django.urls import reverse


                def view(request):
                    reverse('index')
                    reverse('blog:home')
                    reverse('nope:index')
                    reverse('inner:leaf')
                    reverse('blog:nope:leaf')
                    reverse('tupled:home')
                "
            ),
            [
                "unresolved-route Error: no route named `index` [index]",
                "unresolved-route Error: no route named `blog:home` [blog:home]",
                "unresolved-route Error: no route named `nope:index` [nope:index]",
                "unresolved-route Error: no route named `inner:leaf` [inner:leaf]",
                "unresolved-route Error: no route named `blog:nope:leaf` [blog:nope:leaf]",
                "unresolved-route Error: no route named `tupled:home` [tupled:home]",
            ]
        );
    }

    #[test]
    fn what_redirect_takes_for_a_url_is_not_a_route() {
        assert_eq!(
            check_routes(
                "
                from django.shortcuts import redirect, resolve_url
                from django.urls import reverse

                NAME = 'nope_variable'


                def view(request, post):
                    redirect('/nope/')
                    redirect('nope.html')
                    redirect('./nope')
                    redirect('../nope')
                    redirect('https://example.com/')
                    redirect(post)
                    redirect(NAME)
                    resolve_url('nope/')
                    reverse(NAME)
                    reverse(post)
                    # reverse() takes nothing for a url
                    reverse('nope.html')
                "
            ),
            ["unresolved-route Error: no route named `nope.html` [nope.html]"]
        );
    }

    #[test]
    fn a_name_reversed_in_another_url_configuration_is_not_read() {
        assert_eq!(
            check_routes(
                "
                from django.urls import reverse

                ARGUMENTS = ['shop.urls']


                def view(request):
                    reverse('shop-index', urlconf='shop.urls')
                    reverse('nope', 'shop.urls')
                    reverse('nope', *ARGUMENTS)
                    reverse('nope', **{'urlconf': 'shop.urls'})
                "
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_reversing_call_is_told_by_where_its_callee_is_defined() {
        assert_eq!(
            check_routes(
                "
                from django.urls import reverse as django_reverse


                def reverse(name):
                    return name


                def redirect(name):
                    return name


                def view(request):
                    reverse('nope')
                    return redirect('nope')
                "
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_redirect_view_is_reported_for_the_route_its_pattern_name_names() {
        assert_eq!(
            check_routes(
                "
                from django.views.generic import RedirectView


                class Missing(RedirectView):
                    pattern_name = 'nope_class'


                class Present(RedirectView):
                    pattern_name = 'home'


                class WithUrl(RedirectView):
                    url = '/elsewhere/'
                    pattern_name = 'nope_with_url'


                class WithoutUrl(RedirectView):
                    url = None
                    pattern_name = 'nope_without_url'


                class Decides(RedirectView):
                    pattern_name = 'nope_decides'

                    def get_redirect_url(self, *args, **kwargs):
                        return '/elsewhere/'


                class Stores(RedirectView):
                    pattern_name = 'nope_stores'

                    def setup(self, request, *args, **kwargs):
                        self.url = '/elsewhere/'


                missing = RedirectView.as_view(pattern_name='nope_as_view')
                present = RedirectView.as_view(pattern_name='home')
                url_given = RedirectView.as_view(pattern_name='nope_url_given', url='/elsewhere/')
                url_inherited = WithUrl.as_view(pattern_name='nope_url_inherited')
                "
            ),
            [
                "unresolved-route Error: no route named `nope_class` [nope_class]",
                "unresolved-route Error: no route named `nope_without_url` [nope_without_url]",
                "unresolved-route Error: no route named `nope_as_view` [nope_as_view]",
            ]
        );
    }

    #[test]
    fn a_login_url_that_names_no_route_is_reported() {
        assert_eq!(
            check_routes(
                "
                from django.contrib.auth import decorators
                from django.contrib.auth.decorators import login_required, permission_required
                from django.contrib.auth.mixins import LoginRequiredMixin
                from django.contrib.auth.views import redirect_to_login
                from django.views.generic import View


                @login_required(login_url='nope_decorator')
                def decorated(request): ...


                @decorators.user_passes_test(lambda user: False, 'nope_test')
                def tested(request): ...


                @permission_required('blog.view', login_url='nope_permission')
                def permitted(request): ...


                @permission_required('blog.view', login_url='nope_raises', raise_exception=True)
                def raising(request): ...


                @login_required(login_url='home')
                def routed(request): ...


                @login_required(login_url='/login/')
                def by_url(request): ...


                @login_required(login_url='')
                def by_setting(request): ...


                def view(request):
                    return redirect_to_login('/next/', 'nope_redirect')


                class Missing(LoginRequiredMixin, View):
                    login_url = 'nope_class'


                class Raises(LoginRequiredMixin, View):
                    login_url = 'nope_class_raises'
                    raise_exception = True


                class Decides(LoginRequiredMixin, View):
                    login_url = 'nope_class_decides'

                    def get_login_url(self):
                        return '/login/'


                class Plain(View):
                    login_url = 'nope_not_a_mixin'


                class Page(LoginRequiredMixin, View): ...


                missing = Page.as_view(login_url='nope_as_view')
                raises = Page.as_view(login_url='nope_as_view_raises', raise_exception=True)
                decides = Decides.as_view(login_url='nope_as_view_decides')
                "
            ),
            [
                "unresolved-route Error: no route named `nope_decorator` [nope_decorator]",
                "unresolved-route Error: no route named `nope_test` [nope_test]",
                "unresolved-route Error: no route named `nope_permission` [nope_permission]",
                "unresolved-route Error: no route named `nope_redirect` [nope_redirect]",
                "unresolved-route Error: no route named `nope_class` [nope_class]",
                "unresolved-route Error: no route named `nope_as_view` [nope_as_view]",
            ]
        );
    }

    #[test]
    fn a_login_setting_that_names_no_route_is_reported_where_the_settings_module_sets_it() {
        let settings = format!(
            "{}\nLOGIN_URL = 'nope_login'\nLOGIN_REDIRECT_URL = 'home'\nLOGOUT_REDIRECT_URL = '/'\n",
            routed_settings()
        );
        let test = routed_installing(&settings, URLS, "", &[], &[]);
        assert_eq!(
            test.python_diagnostics("project/settings.py"),
            ["unresolved-route Error: no route named `nope_login` [nope_login]"]
        );

        // a value the module goes on to replace is not the one django reads
        let replaced = format!(
            "{}\nLOGIN_URL = 'nope_login'\nif DEBUG:\n    LOGIN_URL = '/login/'\n",
            routed_settings().replace(
                "from pathlib import Path",
                "from pathlib import Path\nDEBUG = True"
            )
        );
        let test = routed_installing(&replaced, URLS, "", &[], &[]);
        assert_eq!(
            test.python_diagnostics("project/settings.py"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_callee_imported_under_another_name_is_told_by_what_it_is() {
        let test = routed(
            URLS,
            "
            import django.urls as urls_module
            from django import shortcuts
            from django.shortcuts import render as draw
            from django.urls import reverse as r

            from blog.helpers import back


            def view(request):
                r('nope_as')
                urls_module.reverse('nope_module_as')
                shortcuts.redirect('nope_module')
                back('nope_reexported')
                r('home')
                return draw(request, 'blog/nope.html')
            ",
            &[(
                "blog/helpers.py",
                "
                from django.urls import reverse as back
                ",
            )],
        );
        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            [
                "unresolved-route Error: no route named `nope_as` [nope_as]",
                "unresolved-route Error: no route named `nope_module_as` [nope_module_as]",
                "unresolved-route Error: no route named `nope_module` [nope_module]",
                "unresolved-route Error: no route named `nope_reexported` [nope_reexported]",
                "unresolved-template Error: no template named `blog/nope.html` [blog/nope.html]",
            ]
        );
    }

    const ROUTE_TYPO: &str = "
        from django.urls import reverse


        def view(request):
            return reverse('nope')
        ";

    const ROUTE_REPORTED: &[&str] = &["unresolved-route Error: no route named `nope` [nope]"];

    /// [`URLS`] with more statements after it
    fn urls_with(more: &str) -> String {
        format!("{}\n{}", dedent(URLS), dedent(more))
    }

    #[test]
    fn nothing_is_reported_where_a_part_of_the_url_tree_cannot_be_read() {
        let reported: Vec<_> = [
            (
                "a list a function built",
                "
                def more():
                    return [path('more/', pages.index, name='nope')]

                urlpatterns += more()
                ",
            ),
            (
                "the urls of a router",
                "
                class Router:
                    @property
                    def urls(self):
                        return [path('routed/', pages.index, name='nope')]

                urlpatterns += [path('api/', include(Router().urls))]
                ",
            ),
            (
                "a name that is computed",
                "
                PREFIX = 'no'
                urlpatterns += [path('computed/', pages.index, name=PREFIX + 'pe')]
                ",
            ),
            (
                "patterns added in a loop",
                "
                for name in ['nope']:
                    urlpatterns.append(path(name, pages.index, name=name))
                ",
            ),
            (
                "patterns a comprehension makes",
                "
                urlpatterns += [path(name, pages.index, name=name) for name in ['nope']]
                ",
            ),
            (
                "a list handed to a function",
                "
                def register(patterns):
                    patterns.append(path('nope/', pages.index, name='nope'))

                register(urlpatterns)
                ",
            ),
            (
                "a list changed under another name",
                "
                same = urlpatterns
                same.append(path('nope/', pages.index, name='nope'))
                ",
            ),
            (
                "a view that may be what an include() returned",
                "
                included = ([path('nope/', pages.index, name='nope')], None, None)
                urlpatterns += [path('included/', included)]
                ",
            ),
            (
                "a view of no known type",
                "
                urlpatterns += [path('unknown/', getattr(pages, 'included'))]
                ",
            ),
            (
                "a view made by an as_view() that isn't django's own",
                "
                from django.utils.decorators import classonlymethod


                class Included(pages.Page):
                    @classonlymethod
                    def as_view(cls, **initkwargs):
                        return ([path('nope/', pages.index, name='nope')], None, None)

                urlpatterns += [path('made/', Included.as_view())]
                ",
            ),
            (
                "a pattern made with arguments that can't be counted",
                "
                ARGUMENTS = {'name': 'nope'}
                urlpatterns += [path('spread/', pages.index, **ARGUMENTS)]
                ",
            ),
            (
                "an included module that can't be found",
                "
                urlpatterns += [path('missing/', include('missing.urls'))]
                ",
            ),
            (
                "an include whose target is computed",
                "
                urlpatterns += [path('computed/', include('.'.join(['blog', 'more'])))]
                ",
            ),
            (
                "a namespace given to patterns that have no app name",
                "
                urlpatterns += [path('odd/', include(listed, namespace='odd'))]
                ",
            ),
            (
                "patterns another callable wraps",
                "
                def wrapped(*patterns):
                    return [path('nope/', pages.index, name='nope'), *patterns]

                urlpatterns = wrapped(*urlpatterns)
                ",
            ),
        ]
        .into_iter()
        .filter(|(_, more)| {
            !routed(&urls_with(more), ROUTE_TYPO, &[])
                .python_diagnostics("blog/views.py")
                .is_empty()
        })
        .map(|(why, _)| why)
        .collect();

        assert_eq!(reported, Vec::<&str>::new());
    }

    #[test]
    fn what_cannot_be_read_under_a_namespace_leaves_the_names_outside_it_known() {
        let test = routed(
            &urls_with("urlpatterns += [path('built/', include('built.urls'))]"),
            "
            from django.urls import reverse


            def view(request):
                reverse('built:anything')
                reverse('nope')
            ",
            &[
                ("built/__init__.py", ""),
                (
                    "built/urls.py",
                    "
                    app_name = 'built'
                    urlpatterns = make()
                    ",
                ),
            ],
        );

        assert_eq!(test.python_diagnostics("blog/views.py"), ROUTE_REPORTED);
    }

    #[test]
    fn nothing_is_reported_where_an_included_module_names_its_namespace_another_way() {
        let reported: Vec<_> = [
            ("computed", "app_name = 'BLOG'.lower()"),
            ("imported from nowhere", "from missing import app_name"),
            (
                "bound in a function",
                "def name():\n    global app_name\n    app_name = 'x'",
            ),
        ]
        .into_iter()
        .filter(|(_, app_name)| {
            let urls = format!(
                "from django.urls import path\n\nfrom . import pages\n\n{app_name}\nurlpatterns = [path('', pages.index, name='index')]\n"
            );
            !routed(URLS, ROUTE_TYPO, &[("blog/urls.py", &urls)])
                .python_diagnostics("blog/views.py")
                .is_empty()
        })
        .map(|(why, _)| why)
        .collect();

        assert_eq!(reported, Vec::<&str>::new());
    }

    #[test]
    fn nothing_is_reported_where_django_may_run_under_another_url_configuration() {
        let reported: Vec<_> = [
            (
                "an override that isn't written out",
                "
                from django.test import override_settings

                URLS = 'blog.' + 'test_urls'


                @override_settings(ROOT_URLCONF=URLS)
                class Test: ...
                ",
            ),
            (
                "set_urlconf()",
                "
                from django.urls import set_urlconf


                def enter(tenant):
                    set_urlconf(tenant)
                ",
            ),
            (
                "a request given one of its own",
                "
                def middleware(request):
                    request.urlconf = 'blog.tenant_urls'
                ",
            ),
            (
                "the setting assigned",
                "
                from django.conf import settings


                def use(module):
                    settings.ROOT_URLCONF = module
                ",
            ),
            (
                "the setting named for a callee to set",
                "
                from django.conf import settings


                def use(module):
                    setattr(settings, 'ROOT_URLCONF', module)
                ",
            ),
            (
                "another settings module that computes it",
                "
                ROOT_URLCONF = '.'.join(['project', 'urls'])
                ",
            ),
        ]
        .into_iter()
        .filter(|(_, tests)| {
            !routed(URLS, ROUTE_TYPO, &[("blog/tests.py", tests)])
                .python_diagnostics("blog/views.py")
                .is_empty()
        })
        .map(|(why, _)| why)
        .collect();

        assert_eq!(reported, Vec::<&str>::new());
    }

    #[test]
    fn nothing_is_reported_where_the_settings_do_not_name_the_root() {
        let views = "
            from django.urls import reverse


            def view(request):
                return reverse('nope')
            ";

        // the settings name no root at all, and then one that is computed
        assert_eq!(check(SETTINGS, views), Vec::<String>::new());
        assert_eq!(
            check(
                &format!(
                    "{}\nROOT_URLCONF = '.'.join(['project', 'urls'])\n",
                    dedent(SETTINGS)
                ),
                views
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_url_configuration_a_test_names_is_a_root_beside_the_settings_own() {
        let test = routed(
            URLS,
            "
            from django.urls import reverse


            def view(request):
                reverse('test-only')
                reverse('home')
                reverse('nope')
            ",
            &[
                (
                    "blog/tests.py",
                    "
                    from django.test import override_settings


                    @override_settings(ROOT_URLCONF='blog.test_urls')
                    class Test: ...
                    ",
                ),
                (
                    "blog/test_urls.py",
                    "
                    from django.urls import path

                    from . import pages

                    urlpatterns = [path('', pages.index, name='test-only')]
                    ",
                ),
            ],
        );

        assert_eq!(test.python_diagnostics("blog/views.py"), ROUTE_REPORTED);
    }

    #[test]
    fn the_admin_is_a_namespace_only_where_its_site_is_the_one_django_ships() {
        let views = "
            from django.urls import reverse


            def view(request):
                return reverse('nope:index')
            ";
        let reported = ["unresolved-route Error: no route named `nope:index` [nope:index]"];
        assert_eq!(check_routes(views), reported);

        // a configuration made from the admin's names another site, which names itself
        let settings = routed_settings().replace(
            "'django.contrib.admin'",
            "'project.apps.ProjectAdminConfig'",
        );
        let test = routed(
            URLS,
            views,
            &[
                ("project/settings.py", &settings),
                (
                    "project/apps.py",
                    "
                    from django.contrib.admin.apps import AdminConfig


                    class ProjectAdminConfig(AdminConfig):
                        default_site = 'project.sites.Site'
                    ",
                ),
            ],
        );
        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );

        // and a module may put another site in the place of django's
        let test = routed(
            URLS,
            views,
            &[(
                "project/sites.py",
                "
                from django.contrib import admin

                admin.site = admin.AdminSite(name='nope')
                ",
            )],
        );
        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_url_tag_is_told_a_route_is_missing_where_reverse_is() {
        let template = "
            <CURSOR>{% url 'admin:index' %}{% url 'admin:auth_user_changelist' %}
            {% url 'nope' %}{% url 'nope:index' %}
            ";
        let test = routed(URLS, "", &[("blog/templates/blog/page.html", template)]);
        assert_eq!(
            test.diagnostics(),
            [
                "unresolved-route Error: no route named `nope` [nope]",
                "unresolved-route Error: no route named `nope:index` [nope:index]",
            ]
        );

        // a site put in the place of django's may name itself `nope`
        let test = routed(
            URLS,
            "",
            &[
                (
                    "project/sites.py",
                    "
                    from django.contrib import admin

                    admin.site = admin.AdminSite(name='nope')
                    ",
                ),
                ("blog/templates/blog/page.html", template),
            ],
        );
        assert_eq!(test.diagnostics(), Vec::<String>::new());
    }

    // ---- the url configuration a middleware gives a request --------------------

    /// packages beside django: middleware that give a request a url
    /// configuration, each in a way of its own, and ones that give it none
    const MIDDLEWARE_PACKAGES: &[(&str, &str)] = &[
        ("tenants/__init__.py", ""),
        (
            "tenants/by_request.py",
            "
            class TenantMiddleware:
                def __init__(self, get_response):
                    self.get_response = get_response

                def __call__(self, request):
                    request.urlconf = request.tenant.urlconf
                    return self.get_response(request)
            ",
        ),
        (
            "tenants/by_call.py",
            "
            from django.urls import set_urlconf


            def activating(get_response):
                def middleware(request):
                    set_urlconf(request.tenant.urlconf)
                    return get_response(request)

                return middleware
            ",
        ),
        (
            "tenants/delegating.py",
            "
            class Middleware:
                def __init__(self, get_response):
                    self.get_response = get_response

                def __call__(self, request):
                    from .routing import route

                    route(request)
                    return self.get_response(request)
            ",
        ),
        (
            "tenants/routing.py",
            "
            def route(request):
                request.urlconf = request.tenant.urlconf
            ",
        ),
        ("headers/__init__.py", ""),
        (
            "headers/middleware.py",
            "
            import re

            from . import values


            class HeaderMiddleware:
                def __init__(self, get_response):
                    self.get_response = get_response

                def __call__(self, request):
                    return values.added(self.get_response(request))
            ",
        ),
        (
            "headers/values.py",
            "
            def added(response):
                return response
            ",
        ),
        ("broken/__init__.py", ""),
        (
            "broken/middleware.py",
            "
            import notinstalled


            class Middleware: ...
            ",
        ),
    ];

    /// what [`ROUTE_TYPO`] is reported with under `settings`, added to the
    /// settings module, in a project that holds `more`
    fn typo_under(settings: &str, more: &[(&str, &str)]) -> Vec<String> {
        let settings = format!("{}\n{}", routed_settings(), dedent(settings));

        routed_installing(&settings, URLS, ROUTE_TYPO, more, MIDDLEWARE_PACKAGES)
            .python_diagnostics("blog/views.py")
    }

    #[test]
    fn a_route_is_reported_under_middleware_that_give_a_request_no_url_configuration() {
        // what `startproject` writes, a middleware of another package and one of
        // the project's own
        assert_eq!(
            typo_under(
                "
                MIDDLEWARE = [
                    'django.middleware.security.SecurityMiddleware',
                    'django.contrib.sessions.middleware.SessionMiddleware',
                    'django.middleware.common.CommonMiddleware',
                    'django.middleware.csrf.CsrfViewMiddleware',
                    'django.contrib.auth.middleware.AuthenticationMiddleware',
                    'django.contrib.messages.middleware.MessageMiddleware',
                    'django.middleware.clickjacking.XFrameOptionsMiddleware',
                    'headers.middleware.HeaderMiddleware',
                ]
                MIDDLEWARE += ['blog.middleware.Timing']
                ",
                &[(
                    "blog/middleware.py",
                    "
                    from headers.middleware import HeaderMiddleware


                    class Timing(HeaderMiddleware): ...
                    ",
                )],
            ),
            ROUTE_REPORTED
        );
    }

    #[test]
    fn nothing_is_reported_where_a_middleware_may_give_the_request_a_url_configuration() {
        let inheriting: &[(&str, &str)] = &[
            (
                "blog/middleware.py",
                "
                from .tenancy import Base


                class Middleware(Base): ...
                ",
            ),
            (
                "blog/tenancy.py",
                "
                from tenants.by_request import TenantMiddleware


                class Base(TenantMiddleware): ...
                ",
            ),
        ];
        let overriding: &[(&str, &str)] = &[(
            "blog/tests.py",
            "
            from django.test import override_settings


            @override_settings(MIDDLEWARE=['headers.middleware.HeaderMiddleware'])
            class Test: ...
            ",
        )];
        let other_settings: &[(&str, &str)] = &[(
            "project/tenant_settings.py",
            "
            from .settings import *

            MIDDLEWARE = ['tenants.by_request.TenantMiddleware']
            ",
        )];

        let reported: Vec<_> = [
            (
                "a middleware of another package gives the request one",
                "MIDDLEWARE = ['tenants.by_request.TenantMiddleware']",
                &[][..],
            ),
            (
                "a middleware of another package calls set_urlconf()",
                "MIDDLEWARE = ['tenants.by_call.activating']",
                &[],
            ),
            (
                "a middleware gives it one through a module it imports",
                "MIDDLEWARE = ['tenants.delegating.Middleware']",
                &[],
            ),
            (
                "a middleware of the project inherits one that does",
                "MIDDLEWARE = ['blog.middleware.Middleware']",
                inheriting,
            ),
            (
                "a middleware is added to the list",
                "
                MIDDLEWARE = ['headers.middleware.HeaderMiddleware']
                MIDDLEWARE.append('tenants.by_request.TenantMiddleware')
                ",
                &[],
            ),
            (
                "the middleware are computed",
                "MIDDLEWARE = sorted(['headers.middleware.HeaderMiddleware'])",
                &[],
            ),
            (
                "a middleware can't be found",
                "MIDDLEWARE = ['missing.middleware.Middleware']",
                &[],
            ),
            (
                "a middleware imports a module that can't be found",
                "MIDDLEWARE = ['broken.middleware.Middleware']",
                &[],
            ),
            (
                "a test runs under middleware of its own",
                "MIDDLEWARE = []",
                overriding,
            ),
            (
                "another settings module lists a middleware that gives one",
                "MIDDLEWARE = []",
                other_settings,
            ),
        ]
        .into_iter()
        .filter(|(_, settings, more)| !typo_under(settings, more).is_empty())
        .map(|(why, ..)| why)
        .collect();

        assert_eq!(reported, Vec::<&str>::new());
    }

    // ---- patterns another module adds to a url configuration -------------------

    #[test]
    fn nothing_is_reported_where_another_module_may_change_the_patterns() {
        let reported: Vec<_> = [
            (
                "an app adds to them as it is made ready",
                "",
                "
                from django.urls import path


                class BlogConfig:
                    def ready(self):
                        from project import urls

                        from . import pages

                        urls.urlpatterns.append(path('late/', pages.index, name='nope'))
                ",
            ),
            (
                "a function imports the list and adds to it",
                "",
                "
                from django.urls import path


                def ready():
                    from project.urls import urlpatterns

                    from . import pages

                    urlpatterns.append(path('late/', pages.index, name='nope'))
                ",
            ),
            (
                "a function adds to the list its module imports",
                "",
                "
                from django.urls import path

                from project.urls import urlpatterns

                from . import pages


                def ready():
                    urlpatterns.append(path('late/', pages.index, name='nope'))
                ",
            ),
            (
                "the list is imported and handed to a function",
                "",
                "
                from project.urls import urlpatterns as patterns


                def register(patterns): ...


                register(patterns)
                ",
            ),
            (
                "the list is read off a module that isn't known",
                "",
                "
                from importlib import import_module


                def ready():
                    import_module('project.urls').urlpatterns.clear()
                ",
            ),
            (
                "the list is named for a callee to read",
                "",
                "
                import project.urls


                def ready():
                    getattr(project.urls, 'urlpatterns').clear()
                ",
            ),
            (
                "the module writes to its own namespace",
                "vars()['urlpatterns'] = [path('late/', pages.index, name='nope')]",
                "",
            ),
        ]
        .into_iter()
        .filter(|(_, urls, apps)| {
            !routed(&urls_with(urls), ROUTE_TYPO, &[("blog/apps.py", apps)])
                .python_diagnostics("blog/views.py")
                .is_empty()
        })
        .map(|(why, ..)| why)
        .collect();

        assert_eq!(reported, Vec::<&str>::new());
    }

    #[test]
    fn patterns_another_url_configuration_adds_in_place_are_read_with_the_list() {
        // `+=` adds to the list `project.urls` holds, which the star import bound
        let test = routed(
            URLS,
            "
            from django.urls import reverse


            def view(request):
                reverse('debug')
                return reverse('nope')
            ",
            &[(
                "project/debug_urls.py",
                "
                from django.urls import path

                from blog import pages
                from project.urls import *

                urlpatterns += [path('debug/', pages.index, name='debug')]
                ",
            )],
        );

        assert_eq!(test.python_diagnostics("blog/views.py"), ROUTE_REPORTED);
    }

    #[test]
    fn a_list_that_is_read_outside_its_module_and_not_changed_is_still_known() {
        let test = routed(
            &urls_with(
                "
                from shop.urls import urlpatterns as more

                urlpatterns += more
                ",
            ),
            ROUTE_TYPO,
            &[(
                "blog/routers.py",
                "
                class Router:
                    def __init__(self):
                        self.urlpatterns = []

                    def register(self, pattern):
                        self.urlpatterns.append(pattern)
                ",
            )],
        );

        assert_eq!(test.python_diagnostics("blog/views.py"), ROUTE_REPORTED);
    }

    #[test]
    fn a_route_added_to_the_url_configuration_is_found_there() {
        let mut test = routed(URLS, ROUTE_TYPO, &[]);
        assert_eq!(test.python_diagnostics("blog/views.py"), ROUTE_REPORTED);

        test.rewrite(
            "project/urls.py",
            &urls_with("urlpatterns += [path('nope/', pages.index, name='nope')]"),
        );
        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );
    }

    // ---- the arguments of a route ---------------------------------------------

    /// routes that take arguments: by a converter, by a group with a name and
    /// without one, under an include that takes one too
    const ARGUMENT_URLS: &str = "
        from django.urls import include, path, re_path

        from blog import pages

        urlpatterns = [
            path('', pages.index, name='home'),
            path('post/<int:pk>/', pages.index, name='detail'),
            path('archive/', pages.index, name='archive'),
            path('archive/<int:year>/', pages.index, name='archive'),
            path('first/', pages.index, {'pk': 1}, name='first'),
            re_path(r'^year/(?P<year>[0-9]{4})/(?:(?P<month>[0-9]{2})/)?$', pages.index, name='year'),
            re_path(r'^number/([0-9]+)/$', pages.index, name='number'),
            path('<slug:section>/', include('blog.urls')),
            path('shop/<int:shop>/', include('shop.urls'), {'tenant': 'a'}),
        ]
        ";

    #[test]
    fn arguments_a_route_does_not_take_are_reported() {
        let test = routed(
            ARGUMENT_URLS,
            "
            from django.shortcuts import redirect, resolve_url
            from django.urls import reverse, reverse_lazy


            def view(request):
                reverse('home', args=[1])
                reverse('detail')
                reverse('detail', kwargs={'id': 1})
                reverse('detail', args=[1, 2])
                reverse('archive', args=[1, 2])
                reverse('year', kwargs={'month': 1})
                reverse('number', kwargs={'number': 1})
                reverse('blog:index')
                reverse('blog:inner:leaf', args=[1, 2])
                reverse('shop-index', kwargs={'tenant': 'a'})
                reverse('detail', args=[1], kwargs={'pk': 1})
                reverse_lazy('detail', None, [1, 2])
                redirect('detail')
                redirect('detail', 1, 2)
                redirect('detail', id=1, permanent=True)
                resolve_url('detail', 1, pk=1)
            ",
            &[],
        );

        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            [
                "invalid-route-arguments Error: `home` takes 0 arguments, not 1 [[1]]",
                "invalid-route-arguments Error: `detail` needs an argument named `pk` [detail]",
                "invalid-route-arguments Error: `detail` takes no argument named `id` [{'id': 1}]",
                "invalid-route-arguments Error: `detail` takes 1 argument, not 2 [[1, 2]]",
                "invalid-route-arguments Error: `archive` takes 0 or 1 arguments, not 2 [[1, 2]]",
                "invalid-route-arguments Error: `year` needs an argument named `year` [{'month': 1}]",
                "invalid-route-arguments Error: `number` takes 1 argument by position [{'number': 1}]",
                "invalid-route-arguments Error: `blog:index` needs an argument named `section` [blog:index]",
                "invalid-route-arguments Error: `blog:inner:leaf` takes 1 argument, not 2 [[1, 2]]",
                "invalid-route-arguments Error: `shop-index` needs an argument named `shop` [{'tenant': 'a'}]",
                "invalid-route-arguments Error: `detail` cannot take positional and keyword arguments at once [[1], kwargs={'pk': 1}]",
                "invalid-route-arguments Error: `detail` takes 1 argument, not 2 [[1, 2]]",
                "invalid-route-arguments Error: `detail` needs an argument named `pk` [detail]",
                "invalid-route-arguments Error: `detail` takes 1 argument, not 2 [1, 2]",
                "invalid-route-arguments Error: `detail` takes no argument named `id` [id=1]",
                "invalid-route-arguments Error: `detail` cannot take positional and keyword arguments at once [1, pk=1]",
            ]
        );
    }

    #[test]
    fn arguments_one_of_the_routes_of_the_name_takes_are_not_reported() {
        let test = routed(
            ARGUMENT_URLS,
            "
            from django.shortcuts import redirect, resolve_url
            from django.urls import reverse


            def view(request, post):
                reverse('home')
                reverse('home', args=[], kwargs={})
                reverse('home', args=None, kwargs=None)
                reverse('detail', args=[post.pk])
                reverse('detail', args=(post.pk,))
                reverse('detail', kwargs={'pk': post.pk})
                reverse('detail', None, [post.pk])
                reverse('detail', None, None, {'pk': post.pk})
                reverse('archive')
                reverse('archive', args=[2024])
                reverse('archive', kwargs={'year': 2024})
                # a key of the pattern's own `kwargs` may be given or left out
                reverse('first')
                reverse('first', kwargs={'pk': 1})
                reverse('year', kwargs={'year': 2024})
                reverse('year', kwargs={'year': 2024, 'month': 1})
                reverse('year', args=[2024])
                reverse('year', args=[2024, 1])
                reverse('number', args=[1])
                reverse('blog:index', kwargs={'section': 'a'})
                reverse('blog:inner:leaf', args=['a'])
                reverse('shop-index', args=[1])
                reverse('shop-index', kwargs={'shop': 1})
                reverse('shop-index', kwargs={'shop': 1, 'tenant': 'a'})
                redirect('detail', post.pk)
                redirect('detail', pk=post.pk)
                # what redirect() declares for itself is no argument of the route
                redirect('detail', pk=post.pk, permanent=True)
                redirect('home', permanent=True, preserve_request=True)
                resolve_url('detail', pk=post.pk)
            ",
            &[],
        );

        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn arguments_that_are_not_written_out_at_the_call_are_not_read() {
        let test = routed(
            ARGUMENT_URLS,
            "
            from django.shortcuts import redirect
            from django.urls import reverse

            ARGS = [1]
            KWARGS = {'pk': 1}
            KEY = 'pk'


            def view(request):
                reverse('detail', args=ARGS)
                reverse('detail', kwargs=KWARGS)
                reverse('detail', args=[*ARGS])
                reverse('detail', kwargs={**KWARGS})
                reverse('detail', kwargs={KEY: 1})
                reverse('detail', kwargs=dict(pk=1))
                reverse('detail', *[None, ARGS])
                redirect('detail', *ARGS)
                redirect('detail', **KWARGS)
            ",
            &[],
        );

        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn nothing_is_said_of_the_arguments_of_a_route_whose_pattern_is_not_read() {
        let reported: Vec<_> = [
            (
                "a route that is computed",
                "urlpatterns += [path(PREFIX + '<int:a>/', pages.index, name='odd')]",
                "reverse('odd', args=[1])",
            ),
            (
                "an expression with an alternation, which django reverses to nothing",
                "urlpatterns += [re_path(r'^(?:a|b)/([0-9]+)/$', pages.index, name='odd')]",
                "reverse('odd', args=[1])",
            ),
            (
                "kwargs that are computed",
                "urlpatterns += [path('odd/', pages.index, dict(a=1), name='odd')]",
                "reverse('odd', kwargs={'a': 1})",
            ),
            (
                "an include under a route that is computed",
                "urlpatterns += [path(PREFIX, include([path('', pages.index, name='odd')]))]",
                "reverse('odd', args=[1])",
            ),
            (
                "an include under an expression that ends, where django stops reading",
                "urlpatterns += [re_path(r'^odd/$', include([path('<int:a>/', pages.index, name='odd')]))]",
                "reverse('odd')",
            ),
            (
                "a group given by the name django makes up for it",
                "urlpatterns += [re_path(r'^odd/([0-9]+)/$', pages.index, name='odd')]",
                "reverse('odd', kwargs={'_0': 1})",
            ),
            (
                "one route of the name that is read and one that is not",
                "urlpatterns += [path('odd/', pages.index, name='odd'), path(PREFIX, pages.index, name='odd')]",
                "reverse('odd', args=[1])",
            ),
        ]
        .into_iter()
        .filter(|(_, urls, call)| {
            let urls = format!("{}\nPREFIX = 'odd/'\n{urls}\n", dedent(ARGUMENT_URLS));
            let views = format!("from django.urls import reverse\n\n{call}\n");
            !routed(&urls, &views, &[])
                .python_diagnostics("blog/views.py")
                .is_empty()
        })
        .map(|(why, ..)| why)
        .collect();

        assert_eq!(reported, Vec::<&str>::new());
    }

    #[test]
    fn a_pattern_edited_to_take_an_argument_takes_it() {
        let views = "
            from django.urls import reverse


            def view(request):
                return reverse('home', args=[1])
            ";
        let mut test = routed(ARGUMENT_URLS, views, &[]);
        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            ["invalid-route-arguments Error: `home` takes 0 arguments, not 1 [[1]]"]
        );

        test.rewrite(
            "project/urls.py",
            &dedent(ARGUMENT_URLS).replace("path('', pages", "path('<int:page>/', pages"),
        );
        assert_eq!(
            test.python_diagnostics("blog/views.py"),
            Vec::<String>::new()
        );
    }

    // ---- the project check --------------------------------------------------

    /// what the project check reports of `rule` in the file at `path`
    fn checked(test: &TemplateTest, path: &str, rule: &str) -> Vec<String> {
        use ruff_db::files::system_path_to_file;
        use ty_python_semantic::{Db as _, ProgramEnvironment};

        let file = system_path_to_file(&test.db, format!("/src/{path}"))
            .expect("the file to have been written");
        let env = &ProgramEnvironment::from_file(test.db.program_file(file));
        let external = crate::django_template::django_python_diagnostics(&test.db, env, file);

        ty_python_semantic::check_file_with(&test.db, test.db.program_file(file), external)
            .expect("the file to be readable")
            .iter()
            .filter(|diagnostic| {
                diagnostic.id().as_lint().is_some_and(|name| {
                    name.as_str() == rule || name.as_str() == "unused-ignore-comment"
                })
            })
            .map(|diagnostic| format!("{}: {}", diagnostic.id(), diagnostic.headline_message()))
            .collect()
    }

    #[test]
    fn an_ignore_comment_silences_a_template_name_and_is_then_used() {
        let test = project(
            SETTINGS,
            "
            from django.shortcuts import render


            def view(request):
                return render(request, 'blog/nope.html')  # ty: ignore[unresolved-template]


            def other(request):
                return render(request, 'blog/nope.html')
            ",
        );

        assert_eq!(
            checked(&test, "blog/views.py", "unresolved-template"),
            ["unresolved-template: no template named `blog/nope.html`"]
        );
    }

    #[test]
    fn a_basedpython_module_is_checked_as_a_python_one_is() {
        let test = project_with(
            SETTINGS,
            "",
            &[(
                "blog/pages.by",
                "
                from django.shortcuts import render
                from django.views.generic import TemplateView


                def page(request):
                    return render(request, 'blog/nope.html')


                class Page(TemplateView):
                    template_name = 'blog/nope_page.html'
                ",
            )],
        );

        assert_eq!(
            test.python_diagnostics("blog/pages.by"),
            [
                "unresolved-template Error: no template named `blog/nope.html` [blog/nope.html]",
                "unresolved-template Error: no template named `blog/nope_page.html` [blog/nope_page.html]",
            ]
        );
    }

    #[test]
    fn an_ignore_comment_silences_a_route_name_and_is_then_used() {
        let test = routed(
            URLS,
            "
            from django.urls import reverse


            def view(request):
                return reverse('nope')  # ty: ignore[unresolved-route]


            def other(request):
                return reverse('nope')
            ",
            &[],
        );

        assert_eq!(
            checked(&test, "blog/views.py", "unresolved-route"),
            ["unresolved-route: no route named `nope`"]
        );
    }

    #[test]
    fn a_basedpython_module_has_its_route_names_checked_as_a_python_one_has() {
        let test = routed(
            URLS,
            "",
            &[(
                "blog/flows.by",
                "
                from django.shortcuts import redirect
                from django.urls import reverse


                def flow(request):
                    reverse('blog:index')
                    reverse('blog:nope')
                    return redirect('nope')
                ",
            )],
        );

        assert_eq!(
            test.python_diagnostics("blog/flows.by"),
            [
                "unresolved-route Error: no route named `blog:nope` [blog:nope]",
                "unresolved-route Error: no route named `nope` [nope]",
            ]
        );
    }

    #[test]
    fn a_basedpython_module_has_its_route_arguments_checked_and_an_ignore_comment_silences_them() {
        let test = routed(
            ARGUMENT_URLS,
            "",
            &[(
                "blog/flows.by",
                "
                from django.shortcuts import redirect
                from django.urls import reverse


                def flow(request):
                    reverse('detail', kwargs={'pk': 1})
                    reverse('detail', kwargs={'id': 1})  # ty: ignore[invalid-route-arguments]
                    return redirect('detail', 1, 2)
                ",
            )],
        );

        assert_eq!(
            checked(&test, "blog/flows.by", "invalid-route-arguments"),
            ["invalid-route-arguments: `detail` takes 1 argument, not 2"]
        );
    }
}
