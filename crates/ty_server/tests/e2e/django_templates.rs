//! end-to-end coverage of the django template language services
//!
//! the unit tests in `ty_ide` cover what each feature answers; these cover that a
//! template document reaches those features at all — that the server recognises
//! the language, keeps the type checker away from it, and routes its requests to
//! the template implementations rather than the python ones.

use anyhow::Result;
use lsp_types::{
    DocumentDiagnosticReport, FileChangeType, FileEvent, LanguageKind, Position,
    TextDocumentIdentifier, TextDocumentPositionParams,
};
use ruff_db::system::SystemPath;

use crate::{TestServer, TestServerBuilder};

const VIEWS: &str = "\
from blog.models import Book


def post(request):
    return render(request, 'blog/post.html', {'book': Book()})
";

const MODELS: &str = "\
class Author:
    name: str


class Book:
    title: str
    author: Author
";

const URLS: &str = "\
app_name = 'blog'

urlpatterns = [path('books/', index, name='index')]
";

const BASE: &str = "{% block content %}{% endblock %}\n";

/// what a mock django needs beside what a test writes for its engines to be read: django's
/// default `TEMPLATES`, and the backend `BACKEND` names
const TEMPLATE_BACKENDS: &[(&str, &str)] = &[
    ("src/django/conf/__init__.py", ""),
    ("src/django/conf/global_settings.py", "TEMPLATES = []\n"),
    ("src/django/template/backends/__init__.py", ""),
    (
        "src/django/template/backends/base.py",
        "class BaseEngine:\n    def __init__(self, params): ...\n",
    ),
    (
        "src/django/template/backends/django.py",
        "from django.template.backends.base import BaseEngine\n\n\nclass DjangoTemplates(BaseEngine):\n    app_dirname = 'templates'\n",
    ),
];

/// the engine of a settings module that renders every installed app's `templates` directory
const DJANGO_ENGINE: &str = "TEMPLATES = [{'BACKEND': 'django.template.backends.django.DjangoTemplates', 'DIRS': [], 'APP_DIRS': True, 'OPTIONS': {}}]";

/// a project with a view, a model, a url configuration and a base template, plus
/// the template under test
fn server(template: &str) -> Result<TestServer> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(SystemPath::new("src/blog/models.py"), MODELS)?
        .with_file(SystemPath::new("src/blog/views.py"), VIEWS)?
        .with_file(SystemPath::new("src/blog/urls.py"), URLS)?
        .with_file(SystemPath::new("src/blog/templates/blog/base.html"), BASE)?
        .with_file(
            SystemPath::new("src/blog/templates/blog/post.html"),
            template,
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document_as(
        SystemPath::new("src/blog/templates/blog/post.html"),
        template,
        1,
        LanguageKind::new("django-html"),
    );

    Ok(server)
}

fn template_uri(server: &TestServer) -> lsp_types::Uri {
    server.file_uri(SystemPath::new("src/blog/templates/blog/post.html"))
}

#[test]
fn a_template_completes_the_views_context() -> Result<()> {
    let mut server = server("{{  }}\n")?;
    let uri = template_uri(&server);

    let completions = server.completion_request(&uri, Position::new(0, 3));
    let labels: Vec<_> = completions
        .iter()
        .map(|completion| completion.label.as_str())
        .collect();

    assert_eq!(labels, ["book"]);

    Ok(())
}

#[test]
fn a_template_completes_the_attributes_of_a_context_variable() -> Result<()> {
    let mut server = server("{{ book. }}\n")?;
    let uri = template_uri(&server);

    let completions = server.completion_request(&uri, Position::new(0, 8));
    let labels: Vec<_> = completions
        .iter()
        .map(|completion| completion.label.as_str())
        .collect();

    assert_eq!(labels, ["author", "title"]);

    Ok(())
}

#[test]
fn a_template_completes_tag_names() -> Result<()> {
    let mut server = server("{%  %}\n")?;
    let uri = template_uri(&server);

    let completions = server.completion_request(&uri, Position::new(0, 3));
    let labels: Vec<_> = completions
        .iter()
        .map(|completion| completion.label.as_str())
        .collect();

    assert!(labels.contains(&"extends"), "got {labels:?}");
    assert!(labels.contains(&"partialdef"), "got {labels:?}");

    Ok(())
}

#[test]
fn a_template_completion_replaces_an_explicit_range() -> Result<()> {
    // the client is told exactly what to replace, because a template name is not
    // a word by any client's definition of one
    let mut server = server("{% extends '' %}\n")?;
    let uri = template_uri(&server);

    let completions = server.completion_request(&uri, Position::new(0, 12));
    let first = completions.first().expect("a template to be offered");

    assert!(
        matches!(
            first.text_edit,
            Some(lsp_types::CompletionItemTextEdit::TextEdit(_))
        ),
        "got {:?}",
        first.text_edit
    );

    Ok(())
}

#[test]
fn a_template_produces_semantic_tokens() -> Result<()> {
    let mut server = server("<p>{{ book.title }}</p>\n")?;
    let uri = template_uri(&server);

    let tokens = server
        .semantic_tokens_full_request(&uri)
        .expect("a template to be highlighted");

    // `{{`, `book`, `.`, `title`, `}}` — the markup around them is the client's
    assert_eq!(tokens.data.len(), 5);

    Ok(())
}

#[test]
fn a_template_navigates_to_the_template_it_extends() -> Result<()> {
    let mut server = server("{% extends 'blog/base.html' %}\n")?;
    let uri = template_uri(&server);

    let response = server
        .send_request_await::<lsp_types::DefinitionRequest>(lsp_types::DefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: Position::new(0, 15),
            },
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
            partial_result_params: lsp_types::PartialResultParams::default(),
        })
        .expect("a definition response");

    let rendered = format!("{response:?}");
    assert!(rendered.contains("base.html"), "got {rendered}");

    Ok(())
}

#[test]
fn a_template_hovers_a_context_variables_attribute_as_its_type() -> Result<()> {
    let mut server = server("<p>{{ book.title }}</p>\n")?;

    let hover = server
        .hover_request(
            SystemPath::new("src/blog/templates/blog/post.html"),
            Position::new(0, 13),
        )
        .expect("a hover response");

    let rendered = format!("{:?}", hover.contents);
    assert!(rendered.contains("title: str"), "got {rendered}");

    Ok(())
}

#[test]
fn a_template_hovers_a_filter_as_its_documentation() -> Result<()> {
    let mut server = server("<p>{{ book.title|upper }}</p>\n")?;

    let hover = server
        .hover_request(
            SystemPath::new("src/blog/templates/blog/post.html"),
            Position::new(0, 19),
        )
        .expect("a hover response");

    let rendered = format!("{:?}", hover.contents);
    assert!(rendered.contains("|upper"), "got {rendered}");

    Ok(())
}

#[test]
fn a_template_outlines_its_blocks() -> Result<()> {
    let mut server =
        server("{% block content %}\n{% block inner %}\na\n{% endblock %}\n{% endblock %}\n")?;
    let uri = template_uri(&server);

    let response = server
        .document_symbol_request(&uri)
        .expect("a document symbol response");

    let rendered = format!("{response:?}");
    assert!(rendered.contains("content"), "got {rendered}");
    assert!(rendered.contains("inner"), "got {rendered}");

    Ok(())
}

#[test]
fn a_template_folds_its_block_tags() -> Result<()> {
    let mut server = server("{% for book in books %}\n<p>{{ book.title }}</p>\n{% endfor %}\n")?;
    let uri = template_uri(&server);

    let ranges = server
        .folding_range_request(&uri)
        .expect("a folding range response");

    assert_eq!(ranges.len(), 1, "got {ranges:?}");
    assert_eq!(ranges[0].start_line, 0);
    assert_eq!(ranges[0].end_line, 2);

    Ok(())
}

#[test]
fn a_template_created_during_the_session_is_offered_to_an_extends() -> Result<()> {
    // discovering templates means walking the file system, which salsa cannot
    // see into: without something to invalidate the walk the server would go on
    // offering the set of templates that existed when it started
    let mut server = server("{% extends '' %}\n")?;
    let uri = template_uri(&server);

    let offered = |server: &mut TestServer| -> Vec<String> {
        server
            .completion_request(&uri, Position::new(0, 12))
            .iter()
            .map(|completion| completion.label.clone())
            .collect()
    };

    assert!(!offered(&mut server).contains(&"blog/card.html".to_string()));

    let created = SystemPath::new("src/blog/templates/blog/card.html");
    server.write_file(created, "<p>a card</p>\n")?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(created),
        kind: FileChangeType::Created,
    }]);

    assert!(
        offered(&mut server).contains(&"blog/card.html".to_string()),
        "a template created after the server started is still a template"
    );

    Ok(())
}

/// a client watching for files reports the file alone, and not the directory it was
/// written into along with it: the walk that found the templates listed the directory
/// above the new one, and that is the directory whose entries changed
#[test]
fn a_template_created_in_a_new_directory_is_offered_to_an_extends() -> Result<()> {
    let mut server = server("{% extends '' %}\n")?;
    let uri = template_uri(&server);

    let offered = |server: &mut TestServer| -> Vec<String> {
        server
            .completion_request(&uri, Position::new(0, 12))
            .iter()
            .map(|completion| completion.label.clone())
            .collect()
    };

    assert!(!offered(&mut server).contains(&"blog/cards/card.html".to_string()));

    let created = SystemPath::new("src/blog/templates/blog/cards/card.html");
    server.write_file(created, "<p>a card</p>\n")?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(created),
        kind: FileChangeType::Created,
    }]);

    assert!(
        offered(&mut server).contains(&"blog/cards/card.html".to_string()),
        "a template in a directory created after the server started is still a template"
    );

    Ok(())
}

const BUILD_MANIFEST: &str = "src/build/.by-manifest";

/// a project holding a build's output, with a template of its own under `build/`
fn server_with_a_build_output() -> Result<TestServer> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(SystemPath::new("src/blog/views.py"), VIEWS)?
        .with_file(SystemPath::new("src/blog/templates/blog/base.html"), BASE)?
        .with_file(
            SystemPath::new("src/blog/templates/blog/post.html"),
            "{% extends '' %}\n",
        )?
        .with_file(SystemPath::new(BUILD_MANIFEST), "blog/views.py\n")?
        .with_file(
            SystemPath::new("src/build/blog/templates/blog/built.html"),
            BASE,
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as(
        SystemPath::new("src/blog/templates/blog/post.html"),
        "{% extends '' %}\n",
        1,
        LanguageKind::new("django-html"),
    );
    Ok(server)
}

/// the names an `{% extends '' %}` in the template under test is offered
fn offered_to_the_extends(server: &mut TestServer) -> Vec<String> {
    let uri = template_uri(server);
    server
        .completion_request(&uri, Position::new(0, 12))
        .iter()
        .map(|completion| completion.label.clone())
        .collect()
}

/// a build's output is a copy of the project, templates and all, and none of it is the
/// project's own: a template there is not one the project can load by that name
#[test]
fn a_template_in_a_build_output_is_not_offered_to_an_extends() -> Result<()> {
    let mut server = server_with_a_build_output()?;

    let offered = offered_to_the_extends(&mut server);
    assert!(
        offered.contains(&"blog/base.html".to_string()),
        "{offered:#?}"
    );
    assert!(
        !offered.contains(&"blog/built.html".to_string()),
        "{offered:#?}"
    );

    Ok(())
}

/// deleting the manifest makes the directory an ordinary one of the project's, and the
/// templates in it the project's own
#[test]
fn a_template_in_a_former_build_output_is_offered_to_an_extends() -> Result<()> {
    let mut server = server_with_a_build_output()?;
    let offered = offered_to_the_extends(&mut server);
    assert!(
        !offered.contains(&"blog/built.html".to_string()),
        "{offered:#?}"
    );

    std::fs::remove_file(server.file_path(BUILD_MANIFEST).as_std_path())?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(BUILD_MANIFEST),
        kind: FileChangeType::Deleted,
    }]);

    let offered = offered_to_the_extends(&mut server);
    assert!(
        offered.contains(&"blog/built.html".to_string()),
        "{offered:#?}"
    );

    Ok(())
}

#[test]
fn a_template_is_never_type_checked_as_python() -> Result<()> {
    // every line of this would be a python syntax error
    let mut server = server("<!doctype html>\n<p>{{ book.title }}</p>\n")?;

    let report = server
        .document_diagnostic_request(SystemPath::new("src/blog/templates/blog/post.html"), None);

    let DocumentDiagnosticReport::RelatedFullDocumentDiagnosticReport(report) = report else {
        panic!("expected a full report, got {report:?}");
    };
    assert!(
        report.full_document_diagnostic_report.items.is_empty(),
        "got {:?}",
        report.full_document_diagnostic_report.items
    );

    Ok(())
}

#[test]
fn an_html_file_outside_a_templates_directory_is_not_a_template() -> Result<()> {
    // the client called it `html`, and nothing about its path says otherwise, so
    // the server must not read it as a django template
    let page = SystemPath::new("src/static/index.html");
    let content = "{%  %}\n";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(SystemPath::new("src/blog/models.py"), MODELS)?
        .with_file(SystemPath::new("src/blog/views.py"), VIEWS)?
        .with_file(page, content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document_as(page, content, 1, LanguageKind::new("html"));

    let completions = server.completion_request(&server.file_uri(page), Position::new(0, 3));
    let labels: Vec<_> = completions
        .iter()
        .map(|completion| completion.label.as_str())
        .collect();

    assert!(
        !labels.contains(&"partialdef"),
        "django tags were offered in a plain html file: {labels:?}"
    );

    Ok(())
}

#[test]
fn an_html_file_inside_a_templates_directory_is_a_template_whatever_the_client_calls_it()
-> Result<()> {
    // vs code reports a plain `.html` language for most django projects, so the
    // path has to be enough on its own
    let template = "{%  %}\n";
    let path = SystemPath::new("src/blog/templates/blog/post.html");

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(SystemPath::new("src/blog/models.py"), MODELS)?
        .with_file(SystemPath::new("src/blog/views.py"), VIEWS)?
        .with_file(path, template)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document_as(path, template, 1, LanguageKind::new("html"));

    let completions = server.completion_request(&server.file_uri(path), Position::new(0, 3));
    let labels: Vec<_> = completions
        .iter()
        .map(|completion| completion.label.as_str())
        .collect();

    assert!(labels.contains(&"partialdef"), "got {labels:?}");

    Ok(())
}

/// a view that names a template and reverses a route, both as plain strings
const WHOLE_VIEWS: &str = "\
from django.shortcuts import render
from django.urls import reverse


def post(request):
    reverse('blog:detail')
    return render(request, 'blog/post.html', {})
";

/// the same project, with a settings module that makes the indexes authoritative
///
/// a rename refuses outright unless the whole project can be read, so nothing
/// below can share the smaller fixture above.
fn whole_project(templates: &[(&str, &str)]) -> Result<TestServer> {
    let mut builder = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(
            SystemPath::new("src/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')\n",
        )?
        .with_file(SystemPath::new("src/project/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/project/settings.py"),
            format!("INSTALLED_APPS = ['blog']\n\n{DJANGO_ENGINE}\n\nROOT_URLCONF = 'project.urls'\n"),
        )?
        .with_file(
            SystemPath::new("src/project/urls.py"),
            "from django.urls import include, path\n\nurlpatterns = [path('blog/', include('blog.urls'))]\n",
        )?
        .with_file(SystemPath::new("src/blog/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/blog/urls.py"),
            "from django.urls import path\nfrom blog.pages import detail\napp_name = 'blog'\n\nurlpatterns = [path('<int:pk>/', detail, name='detail')]\n",
        )?
        .with_file(
            SystemPath::new("src/blog/pages.py"),
            "def detail(request, pk): ...\n",
        )?
        .with_file(SystemPath::new("src/blog/views.py"), WHOLE_VIEWS)?
        .with_file(SystemPath::new("src/django/__init__.py"), "")?
        .with_files(TEMPLATE_BACKENDS.iter().copied())?
        .with_file(
            SystemPath::new("src/django/urls/__init__.py"),
            "from .base import reverse\nfrom .conf import include, path\n",
        )?
        .with_file(
            SystemPath::new("src/django/urls/base.py"),
            "def reverse(viewname, urlconf=None, args=None, kwargs=None, current_app=None): ...\n",
        )?
        .with_file(
            SystemPath::new("src/django/urls/conf.py"),
            "def include(arg, namespace=None): ...\n\n\ndef path(route, view, kwargs=None, name=None): ...\n",
        )?;

    for (path, contents) in templates {
        builder = builder.with_file(SystemPath::new(path), contents)?;
    }

    let mut server = builder.build().wait_until_workspaces_are_initialized();

    for (path, contents) in templates {
        server.open_text_document_as(
            SystemPath::new(path),
            contents,
            1,
            LanguageKind::new("django-html"),
        );
    }

    Ok(server)
}

/// a uri as the path below the workspace root, so that a test reads the same
/// wherever it was run
fn relative(uri: &lsp_types::Uri) -> String {
    let path = uri.as_str();
    match path.split_once("/src/") {
        Some((_, below)) => below.to_string(),
        None => path.to_string(),
    }
}

/// every edit of a workspace edit, as `path:line:column-column -> text`, sorted
fn rendered(edit: &lsp_types::WorkspaceEdit) -> Vec<String> {
    let render = |uri: &lsp_types::Uri, edits: &[lsp_types::TextEdit]| -> Vec<String> {
        edits
            .iter()
            .map(|edit| {
                format!(
                    "{}:{:03}:{:03}-{:03} -> {}",
                    relative(uri),
                    edit.range.start.line,
                    edit.range.start.character,
                    edit.range.end.character,
                    edit.new_text,
                )
            })
            .collect()
    };

    let mut lines = Vec::new();

    if let Some(changes) = &edit.changes {
        let mut by_file: Vec<_> = changes.iter().collect();
        by_file.sort_by_key(|(uri, _)| uri.as_str());

        for (uri, edits) in by_file {
            lines.extend(render(uri, edits));
        }
    }

    for change in edit.document_changes.iter().flatten() {
        match change {
            lsp_types::DocumentChange::TextDocumentEdit(document) => {
                let edits: Vec<lsp_types::TextEdit> = document
                    .edits
                    .iter()
                    .map(|edit| match edit {
                        lsp_types::Edit::TextEdit(edit) => edit.clone(),
                        other => panic!("expected a plain text edit, got {other:?}"),
                    })
                    .collect();
                lines.extend(render(
                    &document.text_document.text_document_identifier.uri,
                    &edits,
                ));
            }
            lsp_types::DocumentChange::RenameFile(rename) => lines.push(format!(
                "move {} -> {}",
                relative(&rename.old_uri),
                relative(&rename.new_uri),
            )),
            other => panic!("expected only edits and a file rename, got {other:?}"),
        }
    }

    lines.sort();
    lines
}

fn rename_request(
    server: &mut TestServer,
    uri: &lsp_types::Uri,
    position: Position,
    new_name: &str,
) -> lsp_types::WorkspaceEdit {
    server
        .send_request_await::<lsp_types::RenameRequest>(lsp_types::RenameParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position,
            },
            new_name: new_name.to_string(),
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        })
        .expect("a workspace edit")
}

#[test]
fn a_block_rename_reaches_the_base_and_every_child() -> Result<()> {
    let mut server = whole_project(&[
        (
            "src/blog/templates/blog/base.html",
            "{% block content %}{% endblock content %}\n",
        ),
        (
            "src/blog/templates/blog/post.html",
            "{% extends 'blog/base.html' %}{% block content %}a{% endblock %}\n",
        ),
    ])?;
    let uri = server.file_uri(SystemPath::new("src/blog/templates/blog/post.html"));

    let prepared = server
        .send_request_await::<lsp_types::PrepareRenameRequest>(lsp_types::PrepareRenameParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position::new(0, 40),
            },
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        })
        .expect("a prepare rename response");

    assert!(
        matches!(
            &prepared,
            lsp_types::PrepareRenameResult::PrepareRenamePlaceholder(placeholder)
                if placeholder.placeholder == "content"
        ),
        "got {prepared:?}"
    );

    let edit = rename_request(&mut server, &uri, Position::new(0, 40), "body");
    assert_eq!(
        rendered(&edit),
        [
            "blog/templates/blog/base.html:000:009-016 -> body",
            "blog/templates/blog/base.html:000:031-038 -> body",
            "blog/templates/blog/post.html:000:039-046 -> body",
        ]
    );

    Ok(())
}

/// a new name for a django name is judged by the django rename's own rule, and a symbol it
/// refuses to rename is refused whatever the name
#[test]
fn a_django_name_is_validated_by_the_django_renames_rule() -> Result<()> {
    let mut server = whole_project(&[
        (
            "src/blog/templates/blog/base.html",
            "{% block content %}{% endblock content %}\n",
        ),
        (
            "src/blog/templates/blog/post.html",
            "{% extends 'blog/base.html' %}{% block content %}a{% endblock %}\n",
        ),
    ])?;
    let uri = server.file_uri(SystemPath::new("src/blog/templates/blog/post.html"));
    let mut validate = |new_name: &str| {
        let id = server.send_request_named(
            "by/validateRenameName",
            serde_json::json!({
                "textDocument": { "uri": uri },
                "position": { "line": 0, "character": 40 },
                "newName": new_name,
            }),
        );
        server.await_response::<crate::rename::RawResponse>(&id)
    };

    assert_eq!(validate("body"), serde_json::json!({ "valid": true }));
    assert_eq!(validate("two words")["valid"], false);
    assert_eq!(validate("")["valid"], false);
    assert_eq!(validate("{body}")["valid"], false);
    Ok(())
}

#[test]
fn a_route_rename_reaches_the_declaration_the_python_and_the_template() -> Result<()> {
    let mut server = whole_project(&[(
        "src/blog/templates/blog/post.html",
        "{% url 'blog:detail' pk=1 %}\n",
    )])?;
    let uri = server.file_uri(SystemPath::new("src/blog/templates/blog/post.html"));

    let edit = rename_request(&mut server, &uri, Position::new(0, 15), "entry");
    assert_eq!(
        rendered(&edit),
        [
            "blog/templates/blog/post.html:000:013-019 -> entry",
            "blog/urls.py:004:047-053 -> entry",
            "blog/views.py:005:018-024 -> entry",
        ]
    );

    Ok(())
}

#[test]
fn a_template_rename_moves_the_file_as_well_as_rewriting_its_name() -> Result<()> {
    let mut server = whole_project(&[
        ("src/blog/templates/blog/post.html", "<p>a post</p>\n"),
        (
            "src/blog/templates/blog/list.html",
            "{% include 'blog/post.html' %}\n",
        ),
    ])?;
    let uri = server.file_uri(SystemPath::new("src/blog/templates/blog/list.html"));

    let edit = rename_request(&mut server, &uri, Position::new(0, 15), "blog/entry.html");
    assert_eq!(
        rendered(&edit),
        [
            "blog/templates/blog/list.html:000:012-026 -> blog/entry.html",
            "blog/views.py:006:028-042 -> blog/entry.html",
            "move blog/templates/blog/post.html -> blog/templates/blog/entry.html",
        ]
    );

    Ok(())
}

#[test]
fn a_rename_that_cannot_be_completed_comes_back_as_an_error() -> Result<()> {
    let mut server = whole_project(&[
        (
            "src/blog/templates/blog/dynamic.html",
            "{% extends parent %}{% block content %}a{% endblock %}\n",
        ),
        (
            "src/blog/templates/blog/base.html",
            "{% block content %}{% endblock %}\n",
        ),
    ])?;
    let uri = server.file_uri(SystemPath::new("src/blog/templates/blog/base.html"));

    let id =
        server.send_request::<lsp_types::PrepareRenameRequest>(lsp_types::PrepareRenameParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: Position::new(0, 12),
            },
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        });

    let failure = server
        .try_await_response::<lsp_types::PrepareRenameRequest>(&id, None)
        .expect_err("a refusal rather than a rename the editor could not finish");

    assert!(
        format!("{failure}").contains("render time"),
        "got {failure}"
    );

    Ok(())
}

#[test]
fn a_route_renamed_from_python_leaves_the_python_services_alone() -> Result<()> {
    // `reverse('blog:detail')` is a string to python, so the python rename
    // declines it and the django one answers — while the class beside it is
    // still renamed the way it always was
    let mut server = whole_project(&[(
        "src/blog/templates/blog/post.html",
        "{% url 'blog:detail' pk=1 %}\n",
    )])?;
    let views = SystemPath::new("src/blog/views.py");
    server.open_text_document(views, WHOLE_VIEWS, 1);
    let uri = server.file_uri(views);

    let edit = rename_request(&mut server, &uri, Position::new(5, 20), "entry");
    assert_eq!(
        rendered(&edit),
        [
            "blog/templates/blog/post.html:000:013-019 -> entry",
            "blog/urls.py:004:047-053 -> entry",
            "blog/views.py:005:018-024 -> entry",
        ]
    );

    Ok(())
}

/// every location a references request answers with, as `path:line:column`, sorted
fn located(locations: Option<Vec<lsp_types::Location>>) -> Vec<String> {
    let mut lines: Vec<String> = locations
        .unwrap_or_default()
        .iter()
        .map(|location| {
            format!(
                "{}:{:03}:{:03}",
                relative(&location.uri),
                location.range.start.line,
                location.range.start.character,
            )
        })
        .collect();

    lines.sort();
    lines
}

fn references_request(
    server: &mut TestServer,
    uri: &lsp_types::Uri,
    position: Position,
    include_declaration: bool,
) -> Vec<String> {
    located(
        server.send_request_await::<lsp_types::ReferencesRequest>(lsp_types::ReferenceParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position,
            },
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
            partial_result_params: lsp_types::PartialResultParams::default(),
            context: lsp_types::ReferenceContext {
                include_declaration,
            },
        }),
    )
}

#[test]
fn a_blocks_references_are_every_template_of_the_family_that_declares_it() -> Result<()> {
    let mut server = whole_project(&[
        (
            "src/blog/templates/blog/base.html",
            "{% block content %}{% endblock content %}\n",
        ),
        (
            "src/blog/templates/blog/post.html",
            "{% extends 'blog/base.html' %}{% block content %}a{% endblock %}\n",
        ),
        (
            "src/blog/templates/blog/list.html",
            "{% extends 'blog/base.html' %}{% block content %}b{% endblock %}\n",
        ),
    ])?;
    let uri = server.file_uri(SystemPath::new("src/blog/templates/blog/base.html"));

    assert_eq!(
        references_request(&mut server, &uri, Position::new(0, 12), true),
        [
            "blog/templates/blog/base.html:000:009",
            "blog/templates/blog/base.html:000:031",
            "blog/templates/blog/list.html:000:039",
            "blog/templates/blog/post.html:000:039",
        ]
    );
    assert_eq!(
        references_request(&mut server, &uri, Position::new(0, 12), false),
        [
            "blog/templates/blog/list.html:000:039",
            "blog/templates/blog/post.html:000:039",
        ]
    );

    Ok(())
}

#[test]
fn a_templates_references_are_everything_that_renders_it() -> Result<()> {
    // the cursor is in the template's own text, which names nothing in
    // particular — "what renders this file" is what is left to answer
    let mut server = whole_project(&[
        ("src/blog/templates/blog/post.html", "<p>a post</p>\n"),
        (
            "src/blog/templates/blog/list.html",
            "{% include 'blog/post.html' %}\n",
        ),
    ])?;
    let uri = server.file_uri(SystemPath::new("src/blog/templates/blog/post.html"));

    assert_eq!(
        references_request(&mut server, &uri, Position::new(0, 5), false),
        [
            "blog/templates/blog/list.html:000:012",
            "blog/views.py:006:028",
        ]
    );

    Ok(())
}

#[test]
fn a_routes_references_reach_both_languages() -> Result<()> {
    let mut server = whole_project(&[(
        "src/blog/templates/blog/post.html",
        "{% url 'blog:detail' pk=1 %}\n",
    )])?;
    let uri = server.file_uri(SystemPath::new("src/blog/templates/blog/post.html"));

    assert_eq!(
        references_request(&mut server, &uri, Position::new(0, 15), true),
        [
            "blog/templates/blog/post.html:000:008",
            "blog/urls.py:004:047",
            "blog/views.py:005:013",
        ]
    );

    Ok(())
}

#[test]
fn a_python_symbols_references_are_found_the_way_they_always_were() -> Result<()> {
    // `reverse('blog:detail')` is a string to python, so the python references
    // decline it and the django ones answer — while the parameter beside it is
    // still found the way it always was
    let mut server = whole_project(&[(
        "src/blog/templates/blog/post.html",
        "{% url 'blog:detail' pk=1 %}\n",
    )])?;
    let views = SystemPath::new("src/blog/views.py");
    server.open_text_document(views, WHOLE_VIEWS, 1);
    let uri = server.file_uri(views);

    assert_eq!(
        references_request(&mut server, &uri, Position::new(5, 20), true),
        [
            "blog/templates/blog/post.html:000:008",
            "blog/urls.py:004:047",
            "blog/views.py:005:013",
        ]
    );
    assert_eq!(
        references_request(&mut server, &uri, Position::new(4, 10), true),
        ["blog/views.py:004:009", "blog/views.py:006:018"]
    );

    Ok(())
}

const SHELF_VIEWS: &str = "\
from blog.models import Book


def shelf(request):
    return render(request, 'blog/shelf.html', {'shelf': [Book()]})
";

const EXTRAS: &str = "\
from django import template

register = template.Library()


@register.filter
def shout(value, suffix: str):
    'shouts it.'
    return value
";

const CARD: &str = "{{ book.title }}\n";

/// a project whose view renders a list and whose app registers a filter taking an
/// argument — neither of which the smaller fixture above has
fn shelf_server(template: &str) -> Result<TestServer> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(SystemPath::new("src/blog/models.py"), MODELS)?
        .with_file(SystemPath::new("src/blog/views.py"), SHELF_VIEWS)?
        .with_file(
            SystemPath::new("src/blog/templatetags/blog_extras.py"),
            EXTRAS,
        )?
        .with_file(SystemPath::new("src/blog/templates/blog/card.html"), CARD)?
        .with_file(
            SystemPath::new("src/blog/templates/blog/shelf.html"),
            template,
        )?
        .enable_inlay_hints(true)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document_as(
        SystemPath::new("src/blog/templates/blog/shelf.html"),
        template,
        1,
        LanguageKind::new("django-html"),
    );

    Ok(server)
}

fn shelf_uri(server: &TestServer) -> lsp_types::Uri {
    server.file_uri(SystemPath::new("src/blog/templates/blog/shelf.html"))
}

#[test]
fn a_template_offers_a_project_filters_argument_as_its_signature() -> Result<()> {
    let mut server = shelf_server("{{ book.title|shout:\"\" }}\n")?;
    let uri = shelf_uri(&server);

    let help = server
        .signature_help_request(&uri, Position::new(0, 21))
        .expect("a signature");
    let signature = help.signatures.first().expect("one signature");

    assert_eq!(signature.label, "|shout:suffix: str");
    assert_eq!(
        signature.documentation,
        Some(lsp_types::Documentation::String("shouts it.".to_string()))
    );

    Ok(())
}

#[test]
fn a_template_offers_a_django_filters_documentation_as_its_signature() -> Result<()> {
    // nothing installs django here, so the builtin table is all there is — and
    // what a filter is documented to do is still more than the template says
    let mut server = server("{{ book.title|date:\"\" }}\n")?;
    let uri = template_uri(&server);

    let help = server
        .signature_help_request(&uri, Position::new(0, 20))
        .expect("a signature");
    let signature = help.signatures.first().expect("one signature");

    assert_eq!(signature.label, "|date");
    assert_eq!(
        signature.documentation,
        Some(lsp_types::Documentation::String(
            "formats a date with the given format string.".to_string()
        ))
    );

    Ok(())
}

#[test]
fn a_template_position_that_is_not_a_filter_argument_offers_no_signature() -> Result<()> {
    let mut server = server("{{ book.title }}\n")?;
    let uri = template_uri(&server);

    assert!(
        server
            .signature_help_request(&uri, Position::new(0, 10))
            .is_none()
    );

    Ok(())
}

/// a signature help request as the client sends one after the user typed `:`
fn colon_triggered_signature_help(
    server: &mut TestServer,
    uri: &lsp_types::Uri,
    position: Position,
) -> Option<lsp_types::SignatureHelp> {
    server.send_request_await::<lsp_types::SignatureHelpRequest>(lsp_types::SignatureHelpParams {
        text_document_position_params: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position,
        },
        work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        context: Some(lsp_types::SignatureHelpContext {
            trigger_kind: lsp_types::SignatureHelpTriggerKind::TriggerCharacter,
            trigger_character: Some(":".to_string()),
            is_retrigger: false,
            active_signature_help: None,
        }),
    })
}

#[test]
fn a_colon_is_what_opens_a_filter_argument_and_triggers_the_request() -> Result<()> {
    let mut server = shelf_server("{{ book.title|shout: }}\n")?;
    let uri = shelf_uri(&server);

    let help = colon_triggered_signature_help(&mut server, &uri, Position::new(0, 20))
        .expect("a signature");

    assert_eq!(help.signatures[0].label, "|shout:suffix: str");

    Ok(())
}

#[test]
fn a_colon_typed_in_python_is_not_a_filter_argument() -> Result<()> {
    // `:` is a trigger character for the sake of templates alone, and LSP has no
    // way to register it for one language only
    let mut server = shelf_server("{{ book.title }}\n")?;
    let views = SystemPath::new("src/blog/views.py");
    server.open_text_document(views, SHELF_VIEWS, 1);
    let uri = server.file_uri(views);

    assert!(colon_triggered_signature_help(&mut server, &uri, Position::new(4, 45)).is_none());

    Ok(())
}

#[test]
fn a_template_hints_a_loop_binding_and_the_file_an_include_resolves_to() -> Result<()> {
    let mut server =
        shelf_server("{% for book in shelf %}{% include 'blog/card.html' %}{% endfor %}\n")?;

    let hints = server
        .inlay_hints_request(
            SystemPath::new("src/blog/templates/blog/shelf.html"),
            lsp_types::Range::new(Position::new(0, 0), Position::new(1, 0)),
        )
        .expect("hints");

    let rendered: Vec<_> = hints
        .iter()
        .map(|hint| match &hint.label {
            // a resolved template reads as a path, so it carries the host's separator.
            // the space that sets the hint off from the literal is padding the
            // client draws rather than part of the label, so it is read from there
            lsp_types::Label::String(label) => {
                let padding = if hint.padding_left == Some(true) {
                    " "
                } else {
                    ""
                };

                format!("{:?} {padding}{label}", hint.position.character).replace('\\', "/")
            }
            parts @ lsp_types::Label::InlayHintLabelPartList(_) => format!("{parts:?}"),
        })
        .collect();

    assert_eq!(
        rendered,
        ["11 : Book", "50  → blog/templates/blog/card.html"]
    );

    // each is tagged with the `inlayHints` option that switches it, as a python
    // hint is
    let kinds: Vec<_> = hints.iter().map(|hint| hint.data.clone()).collect();
    assert_eq!(
        kinds,
        [
            Some(serde_json::json!({ "kind": "templateBindingTypes" })),
            Some(serde_json::json!({ "kind": "resolvedTemplates" })),
        ]
    );

    Ok(())
}

#[test]
fn a_template_is_never_hinted_as_python() -> Result<()> {
    // the python hints would need the template parsed as python; a template that
    // says nothing django knows says nothing at all
    let mut server = shelf_server("<p>a = 1</p>\n")?;

    assert_eq!(
        server.inlay_hints_request(
            SystemPath::new("src/blog/templates/blog/shelf.html"),
            lsp_types::Range::new(Position::new(0, 0), Position::new(1, 0)),
        ),
        Some(Vec::new())
    );

    Ok(())
}

/// what a lens says and what it would do, as `title -> command(arguments)`
///
/// a run lens carries its `manage.py` arguments and a navigating one carries the
/// locations it offers, so the two render differently on purpose.
fn code_lenses(server: &mut TestServer, path: &SystemPath) -> Vec<String> {
    let lenses = server
        .send_request_await::<lsp_types::CodeLensRequest>(lsp_types::CodeLensParams {
            text_document: TextDocumentIdentifier {
                uri: server.file_uri(path),
            },
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
            partial_result_params: lsp_types::PartialResultParams::default(),
        })
        .unwrap_or_default();

    lenses
        .iter()
        .map(|lens| {
            let command = lens.command.as_ref().expect("a lens to carry its command");
            let arguments = command.arguments.clone().unwrap_or_default();

            let rendered = if command.command == "ty.runManageCommand" {
                let argument = arguments.first();
                let manage = argument
                    .and_then(|argument| argument.get("manage"))
                    .and_then(serde_json::Value::as_str)
                    .map_or("<no manage.py>".to_string(), |manage| {
                        relative(&server.file_uri(SystemPath::new(manage)))
                    });
                let arguments: Vec<String> = argument
                    .and_then(|argument| argument.get("arguments").cloned())
                    .and_then(|arguments| serde_json::from_value(arguments).ok())
                    .unwrap_or_default();
                format!("{manage} {}", arguments.join(" "))
            } else {
                let locations: Vec<lsp_types::Location> = arguments
                    .get(2)
                    .and_then(|argument| serde_json::from_value(argument.clone()).ok())
                    .unwrap_or_default();
                let rendered: Vec<String> = locations
                    .iter()
                    .map(|location| {
                        format!("{}:{}", relative(&location.uri), location.range.start.line)
                    })
                    .collect();
                format!("{} {}", command.command, rendered.join(", "))
            };

            format!("{} -> {rendered}", command.title)
        })
        .collect()
}

/// the python modules the runnable lenses are asked about
///
/// django's own `TestCase` is written out because a test class is recognised by
/// the base chain it reaches, and there is no installed django here for it to
/// reach otherwise.
const RUNNABLE_SOURCES: &[(&str, &str)] = &[
    ("src/django/__init__.py", ""),
    (
        "src/django/test/__init__.py",
        "import unittest\n\n\nclass TestCase(unittest.TestCase):\n    pass\n",
    ),
    (
        "src/blog/tests.py",
        "from django.test import TestCase\n\n\nclass BookTest(TestCase):\n    def setUp(self):\n        pass\n\n    def test_detail(self):\n        pass\n",
    ),
    ("src/blog/plain.py", "value = 1\n"),
];

/// the whole project, plus the python modules a runnable lens applies to
fn runnable_project() -> Result<TestServer> {
    let mut builder = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(
            SystemPath::new("src/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')\n",
        )?
        .with_file(SystemPath::new("src/project/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/project/settings.py"),
            format!("INSTALLED_APPS = ['blog']\n\n{DJANGO_ENGINE}\n"),
        )?
        .with_file(SystemPath::new("src/blog/__init__.py"), "")?;

    for (path, contents) in RUNNABLE_SOURCES.iter().chain(TEMPLATE_BACKENDS) {
        builder = builder.with_file(SystemPath::new(path), contents)?;
    }

    let mut server = builder.build().wait_until_workspaces_are_initialized();

    for (path, contents) in RUNNABLE_SOURCES {
        server.open_text_document(SystemPath::new(path), contents, 1);
    }

    Ok(server)
}

#[test]
fn a_template_names_the_view_that_renders_it() -> Result<()> {
    let mut server = whole_project(&[("src/blog/templates/blog/post.html", "<p>a</p>\n")])?;

    assert_eq!(
        code_lenses(
            &mut server,
            SystemPath::new("src/blog/templates/blog/post.html")
        ),
        ["rendered by blog.views.post -> editor.action.showReferences blog/views.py:4"]
    );

    Ok(())
}

#[test]
fn a_template_nothing_renders_has_no_lens() -> Result<()> {
    let mut server = whole_project(&[("src/blog/templates/blog/orphan.html", "<p>a</p>\n")])?;

    assert!(
        code_lenses(
            &mut server,
            SystemPath::new("src/blog/templates/blog/orphan.html")
        )
        .is_empty()
    );

    Ok(())
}

#[test]
fn a_test_module_offers_the_management_command_that_runs_it() -> Result<()> {
    let mut server = runnable_project()?;

    assert_eq!(
        code_lenses(&mut server, SystemPath::new("src/blog/tests.py")),
        [
            "run BookTest -> manage.py test blog.tests.BookTest",
            "run test -> manage.py test blog.tests.BookTest.test_detail",
        ]
    );

    Ok(())
}

#[test]
fn an_ordinary_python_module_of_a_django_project_has_no_lens() -> Result<()> {
    let mut server = runnable_project()?;

    assert!(code_lenses(&mut server, SystemPath::new("src/blog/plain.py")).is_empty());

    Ok(())
}

#[test]
fn a_management_command_that_wants_a_terminal_is_refused_rather_than_spawned() -> Result<()> {
    // a `runserver` the server spawned would run until the editor was closed with
    // nothing able to stop it, so it is turned away instead
    let mut server = runnable_project()?;

    let id =
        server.send_request::<lsp_types::ExecuteCommandRequest>(lsp_types::ExecuteCommandParams {
            command: "ty.runManageCommand".to_string(),
            arguments: Some(vec![serde_json::json!({
                "manage": server.file_path("src/manage.py"),
                "arguments": ["runserver"],
            })]),
            work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        });

    assert_eq!(
        server.await_response::<lsp_types::ExecuteCommandRequest>(&id),
        None
    );

    // the refusal is shown, since an error answer to a click is one an editor need not show
    // anyone
    let shown = server.await_notification::<lsp_types::ShowMessageNotification>();
    assert_eq!(shown.kind, lsp_types::MessageType::Error);
    assert!(shown.message.contains("needs a terminal"), "got {shown:?}");
    // and logged, with what the server's commands log
    let logged = server.await_notification::<lsp_types::LogMessageNotification>();
    assert_eq!(logged.message, shown.message);

    Ok(())
}

#[test]
fn a_setting_hovers_as_the_type_the_settings_module_gives_it() -> Result<()> {
    // the type checker reaches the settings module through the same registered
    // project checker the command line registers, and this is what says the server
    // registers it too: the same file checked either way says `str` either way
    const READER: &str = "\
from django.conf import settings

value = settings.ROOT_URLCONF
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(
            SystemPath::new("src/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')\n",
        )?
        .with_file(SystemPath::new("src/project/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/project/settings.py"),
            "ROOT_URLCONF = 'project.urls'\n",
        )?
        .with_file(
            SystemPath::new("src/django/conf/__init__.py"),
            "from typing import Any\n\
             \n\
             class LazySettings:\n\
             \x20   def __getattr__(self, name: str) -> Any: ...\n\
             \n\
             settings = LazySettings()\n",
        )?
        .with_file(SystemPath::new("src/blog/reads_settings.py"), READER)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(SystemPath::new("src/blog/reads_settings.py"), READER, 1);

    let hover = server
        .hover_request(
            SystemPath::new("src/blog/reads_settings.py"),
            Position::new(2, 20),
        )
        .expect("a hover response");

    let rendered = format!("{:?}", hover.contents);
    assert!(rendered.contains(r#"value: "str""#), "got {rendered}");

    Ok(())
}

const NAMING_VIEWS: &str = "\
from django.shortcuts import render


def card(request):
    return render(request, 'blog/card.html')
";

/// a project whose view names a template that isn't there, with settings that write out
/// every directory django searches and as much of django as the call is told by
fn server_naming_a_template() -> Result<TestServer> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(
            SystemPath::new("src/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')\n",
        )?
        .with_file(SystemPath::new("src/project/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/project/settings.py"),
            "from pathlib import Path\n\
             \n\
             BASE_DIR = Path(__file__).resolve().parent.parent\n\
             \n\
             INSTALLED_APPS = ['blog']\n\
             \n\
             TEMPLATES = [\n\
             \x20   {\n\
             \x20       'BACKEND': 'django.template.backends.django.DjangoTemplates',\n\
             \x20       'DIRS': [BASE_DIR / 'templates'],\n\
             \x20       'APP_DIRS': True,\n\
             \x20   },\n\
             ]\n",
        )?
        .with_file(SystemPath::new("src/django/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/django/shortcuts.py"),
            "def render(request, template_name, context=None): ...\n",
        )?
        .with_file(SystemPath::new("src/blog/__init__.py"), "")?
        .with_file(SystemPath::new("src/blog/views.py"), NAMING_VIEWS)?
        .with_file(SystemPath::new("src/blog/templates/blog/base.html"), BASE)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(SystemPath::new("src/blog/views.py"), NAMING_VIEWS, 1);

    Ok(server)
}

/// the template names the server reports in the view module
fn unresolved_templates(server: &mut TestServer) -> Vec<String> {
    reported_in_views(server, "unresolved-template")
}

/// what the server reports of `rule` in the view module
fn reported_in_views(server: &mut TestServer, rule: &str) -> Vec<String> {
    let report = server.document_diagnostic_request(SystemPath::new("src/blog/views.py"), None);
    let DocumentDiagnosticReport::RelatedFullDocumentDiagnosticReport(report) = report else {
        panic!("expected a full report, got {report:?}");
    };

    report
        .full_document_diagnostic_report
        .items
        .into_iter()
        .filter(|diagnostic| diagnostic.code == Some(lsp_types::Code::String(rule.to_string())))
        .map(|diagnostic| match diagnostic.message {
            lsp_types::Message::String(message) => message,
            lsp_types::Message::MarkupContent(message) => message.value,
        })
        .collect()
}

#[test]
fn a_template_named_in_python_is_reported_until_it_is_created() -> Result<()> {
    let mut server = server_naming_a_template()?;

    assert_eq!(
        unresolved_templates(&mut server),
        ["no template named `blog/card.html`"]
    );

    // in a directory of the app, and for a second server in one of `DIRS`, which is
    // not there until the template is
    let created = SystemPath::new("src/blog/templates/blog/card.html");
    server.write_file(created, "<p>a card</p>\n")?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(created),
        kind: FileChangeType::Created,
    }]);

    assert_eq!(unresolved_templates(&mut server), Vec::<String>::new());

    let mut server = server_naming_a_template()?;
    let created = SystemPath::new("src/templates/blog/card.html");
    server.write_file(created, "<p>a card</p>\n")?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(created),
        kind: FileChangeType::Created,
    }]);

    assert_eq!(unresolved_templates(&mut server), Vec::<String>::new());

    Ok(())
}

#[test]
fn a_template_named_in_python_is_not_reported_once_the_settings_stop_saying_where_to_look()
-> Result<()> {
    let mut server = server_naming_a_template()?;
    assert_eq!(
        unresolved_templates(&mut server),
        ["no template named `blog/card.html`"]
    );

    let settings = SystemPath::new("src/project/settings.py");
    server.write_file(
        settings,
        "import os\n\
         \n\
         INSTALLED_APPS = ['blog']\n\
         \n\
         TEMPLATES = [\n\
         \x20   {\n\
         \x20       'BACKEND': 'django.template.backends.django.DjangoTemplates',\n\
         \x20       'DIRS': [os.environ['TEMPLATE_DIR']],\n\
         \x20       'APP_DIRS': True,\n\
         \x20   },\n\
         ]\n",
    )?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(settings),
        kind: FileChangeType::Changed,
    }]);

    assert_eq!(unresolved_templates(&mut server), Vec::<String>::new());

    Ok(())
}

const REVERSING_VIEWS: &str = "\
from django.urls import reverse


def card(request):
    return reverse('blog:card')
";

const REVERSED_URLS: &str = "\
from django.urls import include, path

urlpatterns = [path('blog/', include('blog.urls'))]
";

/// a project whose view reverses a route no pattern names, with a url tree that is
/// written out and as much of django as its calls are told by
fn server_reversing_a_route() -> Result<TestServer> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(
            SystemPath::new("src/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')\n",
        )?
        .with_file(SystemPath::new("src/project/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/project/settings.py"),
            "INSTALLED_APPS = ['blog']\n\nROOT_URLCONF = 'project.urls'\n",
        )?
        .with_file(SystemPath::new("src/project/urls.py"), REVERSED_URLS)?
        .with_file(SystemPath::new("src/django/__init__.py"), "")?
        .with_files(TEMPLATE_BACKENDS.iter().copied())?
        .with_file(
            SystemPath::new("src/django/urls/__init__.py"),
            "from .base import reverse\nfrom .conf import include, path\n",
        )?
        .with_file(
            SystemPath::new("src/django/urls/base.py"),
            "def reverse(viewname, urlconf=None, args=None, kwargs=None, current_app=None): ...\n",
        )?
        .with_file(
            SystemPath::new("src/django/urls/conf.py"),
            "def include(arg, namespace=None): ...\n\n\ndef path(route, view, kwargs=None, name=None): ...\n",
        )?
        .with_file(SystemPath::new("src/blog/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/blog/urls.py"),
            "from django.urls import path\n\
             \n\
             from . import views\n\
             \n\
             app_name = 'blog'\n\
             urlpatterns = [path('', views.card, name='index')]\n",
        )?
        .with_file(SystemPath::new("src/blog/views.py"), REVERSING_VIEWS)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(SystemPath::new("src/blog/views.py"), REVERSING_VIEWS, 1);

    Ok(server)
}

#[test]
fn a_route_named_in_python_is_reported_until_a_url_configuration_names_it() -> Result<()> {
    let mut server = server_reversing_a_route()?;
    assert_eq!(
        reported_in_views(&mut server, "unresolved-route"),
        ["no route named `blog:card`"]
    );

    let urls = SystemPath::new("src/blog/urls.py");
    server.write_file(
        urls,
        "from django.urls import path\n\
         \n\
         from . import views\n\
         \n\
         app_name = 'blog'\n\
         urlpatterns = [\n\
         \x20   path('', views.card, name='index'),\n\
         \x20   path('card/', views.card, name='card'),\n\
         ]\n",
    )?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(urls),
        kind: FileChangeType::Changed,
    }]);

    assert_eq!(
        reported_in_views(&mut server, "unresolved-route"),
        Vec::<String>::new()
    );

    Ok(())
}

#[test]
fn a_route_named_in_python_is_not_reported_once_the_url_tree_stops_being_written_out() -> Result<()>
{
    let mut server = server_reversing_a_route()?;
    assert_eq!(
        reported_in_views(&mut server, "unresolved-route"),
        ["no route named `blog:card`"]
    );

    // the root starts adding patterns a function builds, under any namespace
    let urls = SystemPath::new("src/project/urls.py");
    server.write_file(
        urls,
        "from django.urls import include, path\n\
         \n\
         from project.plugins import plugin_patterns\n\
         \n\
         urlpatterns = [path('blog/', include('blog.urls'))]\n\
         urlpatterns += plugin_patterns()\n",
    )?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(urls),
        kind: FileChangeType::Changed,
    }]);

    assert_eq!(
        reported_in_views(&mut server, "unresolved-route"),
        Vec::<String>::new()
    );

    Ok(())
}

#[test]
fn the_arguments_of_a_route_are_reported_until_its_pattern_takes_them() -> Result<()> {
    let views = "\
from django.urls import reverse


def card(request):
    return reverse('blog:index', args=[1])
";
    let mut server = server_reversing_a_route()?;
    server.change_text_document(
        SystemPath::new("src/blog/views.py"),
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                lsp_types::TextDocumentContentChangeWholeDocument {
                    text: views.to_string(),
                },
            ),
        ],
        2,
    );
    assert_eq!(
        reported_in_views(&mut server, "invalid-route-arguments"),
        ["`blog:index` takes 0 arguments, not 1"]
    );

    let urls = SystemPath::new("src/blog/urls.py");
    server.write_file(
        urls,
        "from django.urls import path\n\
         \n\
         from . import views\n\
         \n\
         app_name = 'blog'\n\
         urlpatterns = [path('<int:pk>/', views.card, name='index')]\n",
    )?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(urls),
        kind: FileChangeType::Changed,
    }]);

    assert_eq!(
        reported_in_views(&mut server, "invalid-route-arguments"),
        Vec::<String>::new()
    );

    Ok(())
}

/// a project whose one engine is django's, with a django that registers
/// `{% block %}` the way the real one does, and `template` open in the editor
fn server_compiling_a_template(template: &str) -> Result<TestServer> {
    const LIBRARY: &str = "from django.template.library import Library\n\nregister = Library()\n";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(
            SystemPath::new("src/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')\n",
        )?
        .with_file(SystemPath::new("src/project/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/project/settings.py"),
            "INSTALLED_APPS = ['blog']\n\
             \n\
             TEMPLATES = [\n\
             \x20   {\n\
             \x20       'BACKEND': 'django.template.backends.django.DjangoTemplates',\n\
             \x20       'DIRS': [],\n\
             \x20       'APP_DIRS': True,\n\
             \x20   },\n\
             ]\n",
        )?
        .with_file(SystemPath::new("src/django/__init__.py"), "")?
        .with_files(TEMPLATE_BACKENDS.iter().copied())?
        .with_file(
            SystemPath::new("src/django/template/__init__.py"),
            "from django.template.library import Library\n",
        )?
        .with_file(
            SystemPath::new("src/django/template/library.py"),
            "class Library: ...\n",
        )?
        .with_file(
            SystemPath::new("src/django/template/defaulttags.py"),
            LIBRARY,
        )?
        .with_file(
            SystemPath::new("src/django/template/defaultfilters.py"),
            LIBRARY,
        )?
        .with_file(
            SystemPath::new("src/django/template/loader_tags.py"),
            format!("{LIBRARY}\n\n@register.tag('block')\ndef do_block(parser, token): ...\n"),
        )?
        .with_file(SystemPath::new("src/blog/__init__.py"), "")?
        .with_file(
            SystemPath::new("src/blog/templates/blog/post.html"),
            template,
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document_as(
        SystemPath::new("src/blog/templates/blog/post.html"),
        template,
        1,
        LanguageKind::new("django-html"),
    );

    Ok(server)
}

/// what the server reports in the template, as `rule: message`
fn reported_in_the_template(server: &mut TestServer) -> Vec<String> {
    let report = server
        .document_diagnostic_request(SystemPath::new("src/blog/templates/blog/post.html"), None);
    let DocumentDiagnosticReport::RelatedFullDocumentDiagnosticReport(report) = report else {
        panic!("expected a full report, got {report:?}");
    };

    report
        .full_document_diagnostic_report
        .items
        .into_iter()
        .map(|diagnostic| {
            let rule = match diagnostic.code {
                Some(lsp_types::Code::String(rule)) => rule,
                code => format!("{code:?}"),
            };
            let message = match diagnostic.message {
                lsp_types::Message::String(message) => message,
                lsp_types::Message::MarkupContent(message) => message.value,
            };
            // the help a diagnostic carries follows its message
            format!("{rule}: {}", message.lines().next().unwrap_or_default())
        })
        .collect()
}

#[test]
fn a_template_django_refuses_to_compile_is_reported_until_it_is_fixed() -> Result<()> {
    let mut server = server_compiling_a_template("{% block a %}x{% endblock b %}\n")?;

    assert_eq!(
        reported_in_the_template(&mut server),
        ["unmatched-template-close: this closes nothing: the block open here is `a`"]
    );

    server.change_text_document(
        SystemPath::new("src/blog/templates/blog/post.html"),
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                lsp_types::TextDocumentContentChangeWholeDocument {
                    text: "{% block a %}x{% endblock a %}\n".to_string(),
                },
            ),
        ],
        2,
    );
    assert_eq!(reported_in_the_template(&mut server), Vec::<String>::new());

    server.change_text_document(
        SystemPath::new("src/blog/templates/blog/post.html"),
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                lsp_types::TextDocumentContentChangeWholeDocument {
                    text: "{% block a %}x{% endblock a %}{% block a %}{% endblock %}\n".to_string(),
                },
            ),
        ],
        3,
    );
    assert_eq!(
        reported_in_the_template(&mut server),
        ["duplicate-template-block: block `a` is defined more than once"]
    );

    Ok(())
}
