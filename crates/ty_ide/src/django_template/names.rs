//! the django names a python module writes as strings, held against the project
//!
//! `render(request, "blog/post.html")` names a template, and to python the name
//! is a string like any other: nothing says it is wrong until django fails to
//! load it. a template reports the same mistake in an `{% include %}`, and this
//! is the python side of it
//!
//! the rule is the one the template checks are written around: a diagnostic only
//! where django raises. so a name is read only where it is written out at a call
//! of django's own function, told by where the callee is defined rather than by
//! what it is called, and it is held against the project only where everything
//! django would search is known ([`super::templates`])

use compact_str::{CompactString, ToCompactString};
use ruff_db::diagnostic::{Annotation, Diagnostic, DiagnosticId, Span};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::file_to_module;
use ty_project::Db;
use ty_python_semantic::django_template::UNRESOLVED_TEMPLATE;
use ty_python_semantic::lint::{LintId, LintMetadata};
use ty_python_semantic::types::ide_support::{ClassLineage, class_lineage};
use ty_python_semantic::{HasType, SemanticModel};

use super::project::{callee_name, defined_as, mentions};
use super::templates::{self, Bound};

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
const AS_VIEW: (&str, &str) = ("django.views.generic.base", "as_view");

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

/// everything wrong with the django names `file` writes out
pub(crate) fn diagnostics(db: &dyn Db, file: File) -> Vec<Diagnostic> {
    let mut named: Vec<&str> = TEMPLATE_SITES.iter().map(|site| site.name).collect();
    named.push(TEMPLATE_NAME);
    if !mentions(db, file, &named) {
        return Vec::new();
    }

    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let mut checker = Checker {
        db,
        file,
        found: Vec::new(),
    };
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

    /// whether `func` is the callable django defines as `name` in `module`
    fn calls(&self, func: &Expr, module: &str, name: &str) -> bool {
        callee_name(func).is_some_and(|callee| callee == name)
            && defined_as(self.db, self.file, func)
                .is_some_and(|defined| (defined.0.as_str(), defined.1.as_str()) == (module, name))
    }

    fn template_call(&mut self, call: &ast::ExprCall) {
        let Some(site) = TEMPLATE_SITES
            .iter()
            .find(|site| self.calls(&call.func, site.module, site.name))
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

    /// `View.as_view(template_name="blog/post.html")`
    fn as_view_call(&mut self, call: &ast::ExprCall) {
        let Expr::Attribute(method) = &*call.func else {
            return;
        };
        if method.attr.as_str() != AS_VIEW.1 {
            return;
        }
        let Some(name) = call.arguments.find_keyword(TEMPLATE_NAME) else {
            return;
        };
        if !name.value.is_string_literal_expr()
            || defined_as(self.db, self.file, &call.func)
                .is_none_or(|defined| (defined.0.as_str(), defined.1.as_str()) != AS_VIEW)
        {
            return;
        }

        let model = SemanticModel::new(self.db, self.db.program_file(self.file));
        if method
            .value
            .inferred_type(&model)
            .and_then(|class| class_lineage(self.db, class))
            .is_some_and(|lineage| self.loads_the_named_template(&lineage))
        {
            self.templates(&name.value, true, false);
        }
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
        }

        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Call(call) = expr {
            self.template_call(call);
            self.as_view_call(call);
        }

        walk_expr(self, expr);
    }
}

/// whether anything in `body` assigns to an attribute named `name`: `self.name = …`
///
/// the name in a string is a store as well, for what something may store by it:
/// `setattr(self, "name", …)`, `self.__dict__["name"] = …`
fn stores_attribute(body: &[Stmt], name: &str) -> bool {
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
    use crate::django_template::tests::TemplateTest;

    /// as much of django as loads a template by its name, each callable in the
    /// module django defines it in, which is what a call is told by
    const DJANGO: &[(&str, &str)] = &[
        ("django/__init__.py", ""),
        (
            "django/shortcuts.py",
            "
            def render(request, template_name, context=None, content_type=None, status=None, using=None): ...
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
        ("django/views/__init__.py", ""),
        (
            "django/views/generic/__init__.py",
            "
            from .base import TemplateView, View
            from .detail import DetailView
            from .list import ListView
            ",
        ),
        (
            "django/views/generic/base.py",
            "
            class View:
                @classmethod
                def as_view(cls, **initkwargs): ...


            class TemplateResponseMixin:
                template_name = None
                response_class = None

                def render_to_response(self, context, **response_kwargs): ...

                def get_template_names(self): ...


            class TemplateView(TemplateResponseMixin, View): ...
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
        ("django/contrib/admin/__init__.py", ""),
        ("django/contrib/admin/templates/admin/base.html", ""),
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

        TemplateTest::with_site_packages(&sources, DJANGO)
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
}
