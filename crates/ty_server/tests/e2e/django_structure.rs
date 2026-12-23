//! `by/djangoStructure`: a django project as django sees it, for an editor's django structure
//! view

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use lsp_types::{
    FileChangeType, FileEvent, LspRequestMethod, MessageDirection, Request,
    TextDocumentContentChangeEvent, TextDocumentContentChangeWholeDocument,
};
use ruff_db::system::SystemPath;
use serde_json::{Map, Value, json};
use ty_server::{ClientOptions, WorkspaceOptions};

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

/// the interpreter of the project's virtual environment, which holds nothing, and can't be run
const PYTHON: &str = if cfg!(windows) {
    "project/.venv/Scripts/python.exe"
} else {
    "project/.venv/bin/python"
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
    polls_with(POLLS_ADMIN)
}

/// [`polls`], with `admin` for its admin module
fn polls_with(admin: &str) -> Result<TestServer> {
    Ok(polls_files(admin)?
        .build()
        .wait_until_workspaces_are_initialized())
}

/// [`polls`], keeping its answers in `answers` for a later server
fn polls_keeping_answers() -> Result<TestServer> {
    Ok(polls_files(POLLS_ADMIN)?
        .with_answer_directory(SystemPath::new(ANSWERS))
        .build()
        .wait_until_workspaces_are_initialized())
}

/// where [`polls_keeping_answers`] keeps its answers, below the test's directory
const ANSWERS: &str = "answers";

const POLLS_ADMIN: &str = "from django.contrib import admin\n\nfrom .models import Question\n\nclass QuestionAdmin(admin.ModelAdmin): ...\n\nadmin.site.register(Question, QuestionAdmin)\n";

/// a server started on `server`'s files once `server` has stopped, with `options`, keeping its
/// answers where [`polls_keeping_answers`] does. with `mark`, the one answer `server` kept is
/// first changed to name the second app `kept`: an answer no computation gives, so that a server
/// giving it is seen to give the kept answer. it is changed once `server` has stopped, which is
/// once all `server` keeps is written
fn later(server: TestServer, options: Option<ClientOptions>, mark: bool) -> Result<TestServer> {
    let builder = server.later_server();
    drop(server);
    if mark {
        mark_the_kept_answer(&builder.file_path(ANSWERS))?;
    }
    Ok(builder
        .with_workspace(SystemPath::new("project"), options)?
        .with_answer_directory(SystemPath::new(ANSWERS))
        .build()
        .wait_until_workspaces_are_initialized())
}

/// the files of [`polls_with`], with `admin` for its admin module
fn polls_files(admin: &str) -> Result<TestServerBuilder> {
    let builder = TestServerBuilder::new()?;
    let home = builder.file_path("base/bin");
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
        .with_file(PYTHON, "")?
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
    Ok(builder)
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

/// what `admin.py` runs depends on `question.choices`, which the checker works out from the
/// modules django imports as it is set up, `admin.py` among them
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn a_module_whose_top_level_reads_a_reverse_accessor_is_read() -> Result<()> {
    let mut server = polls_with(
        "from django.contrib import admin\n\nfrom .models import Choice, Question\n\nif Question().choices:\n    admin.site.register(Choice)\n",
    )?;
    let response = server.send_request_await::<DjangoStructure>(json!({}));

    let models = &response["projects"][0]["apps"][1]["models"];
    assert_eq!(models[1]["symbol"]["name"], "Choice", "{response:#}");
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

/// every answer kept in `answers`
fn kept_answers(answers: &SystemPath) -> Vec<PathBuf> {
    let mut kept: Vec<PathBuf> = walkdir(answers.as_std_path())
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == "answers")
        })
        .collect();
    kept.sort();
    kept
}

fn walkdir(path: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walkdir(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// the one answer kept in `answers`
fn the_kept_answer(answers: &SystemPath) -> Result<PathBuf> {
    let [kept] = kept_answers(answers)
        .try_into()
        .map_err(|kept: Vec<PathBuf>| {
            anyhow::anyhow!("expected one kept answer, found {kept:?}")
        })?;
    Ok(kept)
}

/// changes the one answer kept in `answers` to name the second app `kept`, see [`later`]
fn mark_the_kept_answer(answers: &SystemPath) -> Result<()> {
    let kept = the_kept_answer(answers)?;
    let mut entry: Value = serde_json::from_slice(&std::fs::read(&kept)?)?;
    let mut answer: Value = serde_json::from_str(entry["answer"].as_str().unwrap_or_default())?;
    answer[0]["apps"][1]["label"] = json!("kept");
    entry["answer"] = json!(answer.to_string());
    std::fs::write(&kept, serde_json::to_vec(&entry)?)?;
    Ok(())
}

/// a server keeps the structure it worked out, and a later server gives it while nothing it was
/// worked out from has changed: the same answer, worked out once
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn a_later_server_gives_the_structure_an_earlier_one_kept() -> Result<()> {
    let mut server = polls_keeping_answers()?;
    let worked_out = server.send_request_await::<DjangoStructure>(json!({}));
    assert_eq!(worked_out["projects"][0]["apps"][1]["label"], "polls");
    // the second request is worked out in the server's own database, which works the structure
    // out after the first answer
    let again = server.send_request_await::<DjangoStructure>(json!({}));
    assert_eq!(again, worked_out);
    assert_eq!(kept_answers(&server.file_path(ANSWERS)).len(), 1);

    let mut server = later(server, None, false)?;
    let kept = server.send_request_await::<DjangoStructure>(json!({}));
    assert_eq!(kept, worked_out);

    let mut server = later(server, None, true)?;
    let kept = server.send_request_await::<DjangoStructure>(json!({}));
    assert_eq!(kept["projects"][0]["apps"][1]["label"], "kept");
    Ok(())
}

/// what makes a kept structure no answer: each is a change to something it was worked out from,
/// to a file it read, to where it found nothing, or to the settings
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn a_kept_structure_is_no_answer_once_what_it_read_has_changed() -> Result<()> {
    let edits: [(&str, &str, &str); 3] = [
        (
            "an edited module of the project",
            "project/polls/models.py",
            "from django.db import models\n\nclass Question(models.Model):\n    text = models.CharField(max_length=200)\n",
        ),
        (
            "an edited module of an installed package",
            "project/.venv/django-admin-apps",
            "from django.apps import AppConfig\n\nclass SimpleAdminConfig(AppConfig):\n    default = False\n    default_site = 'django.contrib.admin.sites.AdminSite'\n    name = 'django.contrib.admin'\n    label = 'site_admin'\n\nclass AdminConfig(SimpleAdminConfig):\n    default = True\n",
        ),
        (
            "a package of the project shadowing an installed one",
            "project/django/__init__.py",
            "",
        ),
    ];
    let mut given = Vec::new();
    for (change, path, text) in edits {
        let path = if path == "project/.venv/django-admin-apps" {
            format!("{SITE_PACKAGES}/django/contrib/admin/apps.py")
        } else {
            path.to_string()
        };
        let mut server = polls_keeping_answers()?;
        server.send_request_await::<DjangoStructure>(json!({}));
        let path = server.file_path(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent.as_std_path())?;
        }
        std::fs::write(path.as_std_path(), text)?;
        let mut server = later(server, None, true)?;
        let answer = server.send_request_await::<DjangoStructure>(json!({}));
        if answer["projects"][0]["apps"][1]["label"] == "kept" {
            given.push(change);
        }
    }

    let mut server = polls_keeping_answers()?;
    server.send_request_await::<DjangoStructure>(json!({}));
    let settings = ClientOptions {
        workspace: WorkspaceOptions {
            configuration: Some(
                Map::from_iter([("rules".to_string(), json!({"unresolved-reference": "warn"}))])
                    .into(),
            ),
            ..WorkspaceOptions::default()
        },
        ..ClientOptions::default()
    };
    let mut server = later(server, Some(settings), true)?;
    let answer = server.send_request_await::<DjangoStructure>(json!({}));
    if answer["projects"][0]["apps"][1]["label"] == "kept" {
        given.push("other settings");
    }
    assert_eq!(
        given,
        Vec::<&str>::new(),
        "the kept structure was given after these"
    );
    Ok(())
}

/// an answer that can't be read is worked out again, and kept again
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn a_damaged_kept_structure_is_worked_out_again() -> Result<()> {
    let mut server = polls_keeping_answers()?;
    let worked_out = server.send_request_await::<DjangoStructure>(json!({}));
    let kept = the_kept_answer(&server.file_path(ANSWERS))?;
    let held = std::fs::read(&kept)?;
    std::fs::write(&kept, &held[..held.len() / 2])?;

    let mut server = later(server, None, false)?;
    let answer = server.send_request_await::<DjangoStructure>(json!({}));
    assert_eq!(answer, worked_out);
    let entry: Value = serde_json::from_slice(&std::fs::read(&kept)?)?;
    assert!(entry["answer"].is_string(), "{entry:#}");
    Ok(())
}

/// the first structure is worked out from the open documents as the editor holds them, saved or
/// not, and one worked out from unsaved text is not kept for a later server, which reads the file
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn the_first_structure_reads_unsaved_documents() -> Result<()> {
    let mut server = polls_keeping_answers()?;
    server.open_text_document(
        "project/site_config/settings.py",
        "INSTALLED_APPS = ['polls']\n",
        1,
    );
    let response = server.send_request_await::<DjangoStructure>(json!({}));
    let labels: Vec<&Value> = response["projects"][0]["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|app| &app["label"])
        .collect();
    assert_eq!(labels, [&json!("polls")]);
    assert_eq!(
        kept_answers(&server.file_path(ANSWERS)),
        Vec::<PathBuf>::new()
    );
    Ok(())
}

/// a module that takes the checker a while to read, for the structure to be worked out over long
/// enough that the server reads the messages sent after asking for it
fn slow_module() -> String {
    let definition = "def fN(a: int, b: str = \"N\") -> list[int | str]:\n    return [a + N, b * a]\n\nyN = fN(len(str(fN(1))))\n\n";
    (0..1500)
        .map(|i| definition.replace('N', &i.to_string()))
        .collect()
}

/// an edit that lands while the first structure is worked out in a frozen copy of the project
/// is answered with the structure of the edited project, as one worked out in the project's own
/// database is
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn an_edit_while_the_first_structure_is_worked_out_is_answered_for_the_edited_project() -> Result<()>
{
    let mut server = polls_files(POLLS_ADMIN)?
        .with_file("project/polls/slow.py", slow_module())?
        .with_file(
            "project/polls/models.py",
            "from django.db import models\n\nfrom . import slow\n\nclass Question(models.Model):\n    text = models.CharField(max_length=200)\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    let settings = "project/site_config/settings.py";
    server.open_text_document(
        settings,
        "INSTALLED_APPS = ['django.contrib.admin', 'polls']\n",
        1,
    );
    let id = server.send_request::<DjangoStructure>(json!({}));
    server.change_text_document(
        settings,
        vec![
            TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: "INSTALLED_APPS = ['polls']\n".to_string(),
                },
            ),
        ],
        2,
    );
    let response = server
        .try_await_response::<DjangoStructure>(&id, Some(Duration::from_secs(300)))
        .map_err(|error| anyhow::anyhow!("the structure was refused: {error}"))?;
    let labels: Vec<&Value> = response["projects"][0]["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|app| &app["label"])
        .collect();
    assert_eq!(labels, [&json!("polls")]);
    Ok(())
}

/// every request but a server's first is answered by the server's own database, which starts
/// working the structure out as the first is asked: of two requests asked together, one is the
/// first and the other is answered while that work runs, for the session as it is, and so is one
/// asked after them, with no frozen copy of the project made for either
///
/// a frozen copy reads every file afresh. the session's database reads a file again only when told
/// it changed, which this test's server never is: the settings module changed on disk behind the
/// server's back tells which of the two answered
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn a_request_but_the_first_is_answered_by_the_session_s_own_database() -> Result<()> {
    let mut server = polls_files(POLLS_ADMIN)?
        .with_file("project/polls/slow.py", slow_module())?
        .with_file(
            "project/polls/models.py",
            "from django.db import models\n\nfrom . import slow\n\nclass Question(models.Model):\n    text = models.CharField(max_length=200)\n\nclass Choice(models.Model):\n    text = models.CharField(max_length=200)\n",
        )?
        .with_worker_threads(NonZeroUsize::new(2).expect("two is not zero"))
        .build()
        .wait_until_workspaces_are_initialized();
    // the session's database reads the settings module before anything is asked of the structure
    let settings = server.file_uri("project/site_config/settings.py");
    server.semantic_tokens_full_request(&settings);
    std::fs::write(
        server
            .file_path("project/site_config/settings.py")
            .as_std_path(),
        "INSTALLED_APPS = ['polls']\n",
    )?;
    // an edit the session holds, which every answer for the session as it is shows
    server.open_text_document(
        "project/polls/admin.py",
        format!("{POLLS_ADMIN}\nfrom .models import Choice\n\nadmin.site.register(Choice)\n"),
        1,
    );

    let first = server.send_request::<DjangoStructure>(json!({}));
    let beside = server.send_request::<DjangoStructure>(json!({}));
    let first = server
        .try_await_response::<DjangoStructure>(&first, Some(Duration::from_secs(300)))
        .map_err(|error| anyhow::anyhow!("the first structure was refused: {error}"))?;
    let beside = server
        .try_await_response::<DjangoStructure>(&beside, Some(Duration::from_secs(300)))
        .map_err(|error| anyhow::anyhow!("the structure beside it was refused: {error}"))?;
    let after = server.send_request_await::<DjangoStructure>(json!({}));

    // one of the two asked together is the first, worked out in a frozen copy, which read the
    // settings module afresh, and the other is answered by the session's database
    let apps = |answer: &Value| answer["projects"][0]["apps"].as_array().map(Vec::len);
    let (frozen, beside) = if apps(&first) == Some(1) {
        (first, beside)
    } else {
        (beside, first)
    };
    assert_eq!(
        apps(&frozen),
        Some(1),
        "no answer was worked out in a frozen copy"
    );
    for (which, answer) in [("beside the first", &beside), ("after the first", &after)] {
        let project = &answer["projects"][0];
        assert_eq!(
            apps(answer),
            Some(2),
            "{which}: the settings module was read afresh: {:#}",
            project["apps"]
        );
        let choice = &project["apps"][1]["models"][1];
        assert_eq!(choice["symbol"]["name"], "Choice", "{which}");
        assert_eq!(
            choice["inAdmin"], true,
            "{which}: the edit was not seen: {choice:#}"
        );
    }
    Ok(())
}

/// a structure the server's own database works out is kept for a later server too
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn a_structure_the_session_s_own_database_works_out_is_kept() -> Result<()> {
    let mut server = polls_keeping_answers()?;
    server.send_request_await::<DjangoStructure>(json!({}));
    let models = SystemPath::new("project/polls/models.py");
    server.write_file(
        models,
        "from django.db import models\n\nclass Question(models.Model):\n    text = models.CharField(max_length=200)\n",
    )?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(models),
        kind: FileChangeType::Changed,
    }]);
    let edited = server.send_request_await::<DjangoStructure>(json!({}));
    assert_eq!(
        edited["projects"][0]["apps"][1]["models"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );

    let mut server = later(server, None, true)?;
    let kept = server.send_request_await::<DjangoStructure>(json!({}));
    assert_eq!(kept["projects"][0]["apps"][1]["label"], "kept");
    Ok(())
}

/// a structure worked out where python gave no answer to a type function is not kept, as it can give
/// one to a later server with no file changed: neither the first, worked out in a copy of the
/// server's database, nor one the database itself works out after it
#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn a_structure_a_python_gave_no_answer_for_is_not_kept() -> Result<()> {
    for has_interpreter in [true, false] {
        let builder = polls_files(POLLS_ADMIN)?
            .with_file(
                "project/polls/fields.by",
                "from django.db import models\n\ntype def Same[T] -> object:\n    return T\n\nclass NumberField(models.Field):\n    def __get__(self, instance, owner) -> Same[int]:\n        raise NotImplementedError\n",
            )?
            .with_file(
                "project/polls/models.py",
                "from django.db import models\n\nfrom .fields import NumberField\n\nclass Question(models.Model):\n    number = NumberField()\n",
            )?;
        if !has_interpreter {
            std::fs::remove_file(builder.file_path(PYTHON))?;
        }
        let mut server = builder
            .with_answer_directory(SystemPath::new(ANSWERS))
            .build()
            .wait_until_workspaces_are_initialized();
        for _ in 0..2 {
            let answer = server.send_request_await::<DjangoStructure>(json!({}));
            let field = &answer["projects"][0]["apps"][1]["models"][0]["fields"][0];
            assert_eq!(field["type"], "object", "{answer}");
        }

        // everything a server keeps is written once it has stopped
        let builder = server.later_server();
        drop(server);
        let kept = kept_answers(&builder.file_path(ANSWERS));
        assert!(kept.is_empty(), "{has_interpreter}: {kept:?}");
    }
    Ok(())
}
