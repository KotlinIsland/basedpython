//! `by/djangoStructure`: a django project as django sees it, for an editor's django structure
//! view

use anyhow::Result;
use lsp_types::{
    LspRequestMethod, MessageDirection, Request, TextDocumentContentChangeEvent,
    TextDocumentContentChangeWholeDocument,
};
use ruff_db::system::SystemPath;
use serde_json::{Value, json};

use crate::{TestServer, TestServerBuilder};

enum DjangoStructure {}

impl Request for DjangoStructure {
    type Params = Value;
    type Result = Value;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/djangoStructure");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// the site-packages of the project's virtual environment
const SITE_PACKAGES: &str = if cfg!(windows) {
    "project/.venv/Lib/site-packages"
} else {
    "project/.venv/lib/python3.13/site-packages"
};

/// enough of django, as its source is with no stubs beside it, for the checker to know what the
/// project's code means
const DJANGO: &[(&str, &str)] = &[
    ("django/__init__.py", ""),
    ("django/apps/__init__.py", "from .config import AppConfig\n"),
    (
        "django/apps/config.py",
        "class AppConfig:\n    def __init__(self, app_name, app_module): ...\n",
    ),
    ("django/db/__init__.py", ""),
    (
        "django/db/models/__init__.py",
        "from .base import Model\nfrom .deletion import CASCADE\nfrom .fields import CharField, Field\nfrom .fields.related import ForeignKey\n",
    ),
    (
        "django/db/models/deletion.py",
        "def CASCADE(collector, field, sub_objs, using): ...\n",
    ),
    (
        "django/db/models/base.py",
        "class ModelBase(type):\n    def __new__(cls, name, bases, attrs, **kwargs):\n        return super().__new__(cls, name, bases, attrs, **kwargs)\n\nclass Model(metaclass=ModelBase):\n    def __init__(self, *args, **kwargs): ...\n",
    ),
    (
        "django/db/models/fields/__init__.py",
        "class Field:\n    def __init__(self, verbose_name=None, name=None, max_length=None, null=False): ...\n\nclass CharField(Field): ...\n",
    ),
    (
        "django/db/models/fields/related.py",
        "from django.db.models.fields import Field\n\nclass ForeignKey(Field):\n    def __init__(self, to, on_delete, related_name=None, related_query_name=None, limit_choices_to=None, parent_link=False, to_field=None, db_constraint=True, **kwargs): ...\n",
    ),
    ("django/contrib/__init__.py", ""),
    (
        "django/contrib/admin/__init__.py",
        "from django.contrib.admin.options import ModelAdmin\nfrom django.contrib.admin.sites import site\n",
    ),
    (
        "django/contrib/admin/apps.py",
        "from django.apps import AppConfig\n\nclass SimpleAdminConfig(AppConfig):\n    default = False\n    default_site = 'django.contrib.admin.sites.AdminSite'\n    name = 'django.contrib.admin'\n\nclass AdminConfig(SimpleAdminConfig):\n    default = True\n",
    ),
    ("django/utils/__init__.py", ""),
    (
        "django/utils/functional.py",
        "class LazyObject:\n    _wrapped = None\n\n    def __getattr__(self, name):\n        return getattr(self._wrapped, name)\n",
    ),
    (
        "django/contrib/admin/options.py",
        "class BaseModelAdmin: ...\nclass ModelAdmin(BaseModelAdmin): ...\n",
    ),
    // `admin.site` as django writes it: a `LazyObject` whose attributes the checker can't follow
    (
        "django/contrib/admin/sites.py",
        "from django.utils.functional import LazyObject\n\nclass AdminSite:\n    def register(self, model_or_iterable, admin_class=None, **options): ...\n\nclass DefaultAdminSite(LazyObject):\n    def _setup(self):\n        self._wrapped = AdminSite()\n\nsite = DefaultAdminSite()\n",
    ),
];

/// a project of one app, `polls`, beside django's admin, with a model pointing at another and an
/// admin registering it, in a virtual environment with django installed
fn polls() -> Result<TestServer> {
    polls_with(
        "from django.contrib import admin\n\nfrom .models import Question\n\nclass QuestionAdmin(admin.ModelAdmin): ...\n\nadmin.site.register(Question, QuestionAdmin)\n",
    )
}

/// [`polls`], with `admin` for its admin module
fn polls_with(admin: &str) -> Result<TestServer> {
    let builder = TestServerBuilder::new()?;
    let home = builder.file_path("base/bin");
    let python = if cfg!(windows) {
        "project/.venv/Scripts/python.exe"
    } else {
        "project/.venv/bin/python"
    };
    let mut builder = builder
        .with_workspace(SystemPath::new("project"), None)?
        .with_file(
            if cfg!(windows) {
                "base/bin/python.exe"
            } else {
                "base/bin/python"
            },
            "",
        )?
        .with_file(python, "")?
        .with_file("project/.venv/pyvenv.cfg", format!("home = {home}\n"))?
        .with_file(
            "project/manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'site_config.settings')\n",
        )?
        .with_file("project/site_config/__init__.py", "")?
        .with_file(
            "project/site_config/settings.py",
            "INSTALLED_APPS = ['django.contrib.admin', 'polls']\n\nDATABASES = {'default': {'ENGINE': 'django.db.backends.postgresql', 'NAME': 'polls', 'PASSWORD': 'not sent'}}\n",
        )?
        .with_file("project/polls/__init__.py", "")?
        .with_file(
            "project/polls/models.py",
            "from django.db import models\n\nclass Question(models.Model):\n    text = models.CharField(max_length=200)\n\nclass Choice(models.Model):\n    question = models.ForeignKey(Question, on_delete=models.CASCADE, related_name='choices')\n",
        )?
        .with_file("project/polls/admin.py", admin)?;
    for (path, contents) in DJANGO {
        builder = builder.with_file(format!("{SITE_PACKAGES}/{path}"), *contents)?;
    }
    Ok(builder.build().wait_until_workspaces_are_initialized())
}

/// a symbol as `name path:line`, its path below the workspace
fn symbol(server: &TestServer, symbol: &Value) -> String {
    let uri = symbol["uri"].as_str().unwrap_or_default();
    let root = server.file_uri(SystemPath::new("project")).to_string();
    format!(
        "{} {}:{}",
        symbol["name"].as_str().unwrap_or_default(),
        uri.strip_prefix(&root).unwrap_or(uri),
        symbol["selectionRange"]["start"]["line"]
    )
}

#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn a_django_project_lists_its_apps_with_their_models_and_admins() -> Result<()> {
    let mut server = polls()?;
    let response = server.send_request_await::<DjangoStructure>(json!({}));

    let project = &response["projects"][0];
    assert_eq!(
        symbol(&server, &project["settings"]),
        "site_config.settings /site_config/settings.py:0"
    );
    assert_eq!(
        symbol(&server, &project["manage"]),
        "manage.py /manage.py:0"
    );
    assert_eq!(
        project["databases"],
        json!([{
            "alias": "default",
            "engine": "django.db.backends.postgresql",
            "name": "polls",
            "symbol": project["databases"][0]["symbol"],
        }])
    );

    let polls = &project["apps"][1];
    assert_eq!(project["apps"].as_array().map(Vec::len), Some(2));
    assert_eq!(project["apps"][0]["label"], "admin");
    assert_eq!(project.get("undecided"), None);
    assert_eq!(polls["label"], "polls");
    assert_eq!(polls["external"], false);
    let models: Vec<String> = polls["models"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|model| symbol(&server, &model["symbol"]))
        .collect();
    assert_eq!(
        models,
        ["Question /polls/models.py:2", "Choice /polls/models.py:5"]
    );
    let question = &polls["models"][0];
    assert_eq!(question["inAdmin"], true);
    assert_eq!(question["abstract"], false);
    assert_eq!(
        symbol(&server, &question["admins"][0]),
        "QuestionAdmin /polls/admin.py:4"
    );
    let field = &polls["models"][1]["fields"][0];
    assert_eq!(
        symbol(&server, &field["symbol"]),
        "question /polls/models.py:6"
    );
    assert_eq!(field["kind"], "ForeignKey");
    // django's own source says nothing of what reading a field gives
    assert_eq!(field.get("type"), None);
    assert_eq!(
        field["relation"]["target"], "polls.Question",
        "{:#}",
        field["relation"]
    );
    assert_eq!(field["relation"]["kind"], "foreignKey");
    assert_eq!(field["relation"]["relatedName"], "choices");
    assert_eq!(
        polls["admins"],
        json!([{
            "symbol": polls["admins"][0]["symbol"],
            "models": ["polls.Question"],
            "registered": true,
            "inline": false,
        }])
    );
    Ok(())
}

#[test]
fn a_project_without_a_settings_module_answers_null() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("project"), None)?
        .with_file(
            SystemPath::new("project/main.py"),
            "print('no django here')\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    let response = server.send_request_await::<DjangoStructure>(json!({}));
    assert_eq!(response, Value::Null);
    Ok(())
}

#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn whether_a_model_is_in_the_admin_is_left_out_where_a_registration_cannot_be_read() -> Result<()> {
    let mut server = polls_with(
        "from django.contrib import admin\n\nfrom . import models\n\nadmin.site.register(models.Question)\nadmin.site.register(*[models.Choice])\n",
    )?;
    let response = server.send_request_await::<DjangoStructure>(json!({}));

    let models = &response["projects"][0]["apps"][1]["models"];
    assert_eq!(models[0]["symbol"]["name"], "Question");
    assert_eq!(models[0]["inAdmin"], true);
    assert_eq!(models[1]["symbol"]["name"], "Choice");
    assert_eq!(models[1].get("inAdmin"), None, "{:#}", models[1]);
    Ok(())
}

/// an edit that lands while the structure is worked out does not answer `content modified`:
/// the structure is worked out again on the edited project
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn an_edit_while_the_structure_is_worked_out_is_answered_with_a_structure() -> Result<()> {
    let mut server = polls()?;
    let settings = "project/site_config/settings.py";
    let text = "INSTALLED_APPS = ['django.contrib.admin', 'polls']\n";
    server.open_text_document(settings, text, 1);
    let id = server.send_request::<DjangoStructure>(json!({}));
    for version in 2..6 {
        server.change_text_document(
            settings,
            vec![
                TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                    TextDocumentContentChangeWholeDocument {
                        text: format!("{text}\nDEBUG = {}\n", version % 2 == 0),
                    },
                ),
            ],
            version,
        );
    }
    let response = server
        .try_await_response::<DjangoStructure>(&id, None)
        .map_err(|error| anyhow::anyhow!("the structure was refused: {error}"))?;
    assert_eq!(response["projects"][0]["apps"][1]["label"], "polls");
    Ok(())
}
