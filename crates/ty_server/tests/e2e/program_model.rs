//! `by/entryPoint`, `by/testItems` and `by/runModules`: what a module runs as, which tests a file
//! holds, and which file a module name runs — the model an editor's run configurations are built
//! from, answered by the server so the editor never re-derives it from text.

use anyhow::Result;
use lsp_types::{LspRequestMethod, MessageDirection, Request, Uri};
use ruff_db::system::SystemPath;
use serde_json::{Value, json};

use crate::TestServerBuilder;

enum EntryPoint {}

impl Request for EntryPoint {
    type Params = Value;
    type Result = Option<Value>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/entryPoint");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

pub(crate) enum TestItems {}

impl Request for TestItems {
    type Params = Value;
    type Result = Option<Value>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/testItems");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

enum RunModules {}

impl Request for RunModules {
    type Params = Value;
    type Result = Option<Value>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/runModules");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// A generic `main` is `main`, a `main(` inside a docstring is not a call, and every parameter
/// comes back as the generated parser registers it — for a file the editor never opened.
#[test]
fn entry_point_is_the_transpilers_reading_of_main() -> Result<()> {
    let root = SystemPath::new("project");
    let main = SystemPath::new("project/main.by");
    let content = r#""""
main()
"""

def main[T](out_dir: Path, /, count: int = 1, *, mode: "fast" | "slow" = "fast", verbose: bool = False):
    """Does the thing."""
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(root, None)?
        .with_file(main, content)?
        .build()
        .wait_until_workspaces_are_initialized();

    let uri = server.file_uri(main);
    let response = server
        .send_request_await::<EntryPoint>(json!({ "uri": uri }))
        .expect("the server answered nothing at all");

    assert_eq!(response["guards"], json!([]));
    let main = &response["main"];
    assert_eq!(main["entryPoint"], true, "{response:#}");
    assert_eq!(main["moduleInvokesMain"], false);
    assert_eq!(main["blockedBy"], Value::Null);
    assert_eq!(main["docstring"], "Does the thing.");
    assert_eq!(
        main["nameRange"]["start"],
        json!({ "line": 4, "character": 4 })
    );
    assert_eq!(
        main["parameters"],
        json!([
            {
                "name": "out_dir", "kind": "positional", "required": true,
                "annotation": "Path", "default": null,
                "cli": {
                    "converter": "Path", "choices": null,
                    "flags": ["--out-dir", "--out_dir"], "negativeFlags": [],
                },
            },
            {
                "name": "count", "kind": "any", "required": false,
                "annotation": "int", "default": "1",
                "cli": { "converter": "int", "choices": null, "flags": ["--count"], "negativeFlags": [] },
            },
            {
                "name": "mode", "kind": "keyword", "required": false,
                "annotation": "\"fast\" | \"slow\"", "default": "\"fast\"",
                "cli": {
                    "converter": "str", "choices": ["fast", "slow"],
                    "flags": ["--mode"], "negativeFlags": [],
                },
            },
            {
                "name": "verbose", "kind": "keyword", "required": false,
                "annotation": "bool", "default": "False",
                "cli": {
                    "converter": null, "choices": null,
                    "flags": ["--verbose"], "negativeFlags": ["--no-verbose"],
                },
            },
        ])
    );
    Ok(())
}

/// A hand-written guard is reported as an entry point of its own, and it is what stops `main`
/// being one.
#[test]
fn a_hand_written_guard_keeps_its_own_entry_point() -> Result<()> {
    let root = SystemPath::new("project");
    let main = SystemPath::new("project/main.by");
    let content =
        "def main(name: str):\n    pass\n\nif __name__ == \"__main__\":\n    main(\"x\")\n";

    let mut server = TestServerBuilder::new()?
        .with_workspace(root, None)?
        .with_file(main, content)?
        .build()
        .wait_until_workspaces_are_initialized();

    let uri = server.file_uri(main);
    let response = server
        .send_request_await::<EntryPoint>(json!({ "uri": uri }))
        .expect("the server answered nothing at all");

    assert_eq!(
        response["guards"],
        json!([{ "start": { "line": 3, "character": 0 }, "end": { "line": 3, "character": 25 } }])
    );
    assert_eq!(response["main"]["entryPoint"], false);
    assert_eq!(response["main"]["moduleInvokesMain"], true);
    Ok(())
}

/// A test nested in a function is not one, however its enclosing class came before it, and the
/// answer follows the buffer rather than the disk.
#[test]
fn test_items_are_what_pytest_would_collect() -> Result<()> {
    let root = SystemPath::new("project");
    let tests = SystemPath::new("project/tests/test_math.by");
    let helper = SystemPath::new("project/main.by");
    let on_disk = "def test_old():\n    pass\n";
    let buffer = r#"class TestA:
    def test_one(self):
        pass

    class TestNested:
        def test_deep(self):
            pass

def outer():
    def test_inner():
        pass

def test_top():
    pass
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(root, None)?
        .with_file(tests, on_disk)?
        .with_file(helper, "def test_not_collected():\n    pass\n")?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(tests, buffer, 1);

    let uri = server.file_uri(tests);
    let one = server
        .send_request_await::<TestItems>(json!({ "uri": uri, "testCollection": "static" }))
        .expect("the server answered nothing at all");
    let ids = |items: &Value| -> Vec<String> {
        fn walk(items: &Value, out: &mut Vec<String>) {
            for item in items.as_array().into_iter().flatten() {
                out.push(item["id"].as_str().unwrap_or_default().to_owned());
                walk(&item["children"], out);
            }
        }
        let mut out = Vec::new();
        walk(items, &mut out);
        out
    };
    assert_eq!(
        ids(&one["files"][0]["tests"]),
        [
            "TestA",
            "TestA::test_one",
            "TestA::TestNested",
            "TestA::TestNested::test_deep",
            "test_top"
        ]
    );
    assert_eq!(
        one["files"][0]["tests"][1]["selectionRange"]["start"],
        json!({ "line": 12, "character": 4 })
    );

    let all = server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("the server answered nothing at all");
    let files = all["files"].as_array().expect("files");
    assert_eq!(files.len(), 1, "only the test module holds tests: {all:#}");
    assert_eq!(files[0]["uri"], json!(uri));
    Ok(())
}

/// a server for a django project, `manage.py` in `site` beside a `tools` outside it, both with a
/// `unittest` test. `pyproject` is the project's configuration, and `installed` names a
/// distribution of its environment
fn server_for_django_tests(pyproject: &str, installed: &str) -> Result<crate::TestServer> {
    let test = "from unittest import TestCase\n\n\nclass T(TestCase):\n    def test_a(self):\n        pass\n";
    Ok(TestServerBuilder::new()?
        .with_workspace(SystemPath::new("project"), None)?
        .with_file(
            SystemPath::new("project/pyproject.toml"),
            format!("{pyproject}\n[tool.ty.environment]\npython = \"env\"\n"),
        )?
        .with_file(SystemPath::new("project/env/pyvenv.cfg"), "home = bin\n")?
        .with_file(
            SystemPath::new(if cfg!(windows) {
                "project/env/Lib/site-packages"
            } else {
                "project/env/lib/python3.13/site-packages"
            })
            .join(format!("{installed}-1.0.dist-info/METADATA")),
            format!("Name: {installed}\nVersion: 1.0\n"),
        )?
        .with_file(
            SystemPath::new("project/site/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'app.settings')\n",
        )?
        .with_file(SystemPath::new("project/site/app/settings.py"), "")?
        .with_file(SystemPath::new("project/site/app/test_more.by"), test)?
        .with_file(SystemPath::new("project/tools/test_tool.py"), test)?
        .build()
        .wait_until_workspaces_are_initialized())
}

/// the ids of the tests `server` lists for each file, by the file's name
fn listed(server: &mut crate::TestServer) -> Vec<(String, Vec<String>)> {
    fn walk(items: &Value, out: &mut Vec<String>) {
        for item in items.as_array().into_iter().flatten() {
            if item["kind"] == "function" {
                assert_eq!(item["unittest"], true, "{item:#}");
                out.push(item["id"].as_str().unwrap_or_default().to_owned());
            }
            walk(&item["children"], out);
        }
    }
    let response = server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("the server answered nothing at all");
    response["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|file| {
            let mut ids = Vec::new();
            walk(&file["tests"], &mut ids);
            let uri = file["uri"].as_str().unwrap_or_default();
            (uri.rsplit('/').next().unwrap_or_default().to_owned(), ids)
        })
        .collect()
}

/// a server for a django project in which `settings` is the settings module and `app/tests.py` is
/// the module `startapp` writes tests in
fn server_for_django_discovery(settings: &str) -> Result<crate::TestServer> {
    let test = "from unittest import TestCase\n\n\nclass T(TestCase):\n    def test_a(self):\n        pass\n";
    let mixed = format!(
        "{test}\n\nclass Helper:\n    def test_no(self):\n        pass\n\n\nclass TestNotUnittest:\n    def test_no(self):\n        pass\n\n    class Nested(TestCase):\n        def test_no(self):\n            pass\n\n\nclass Flagged(TestCase):\n    __test__ = False\n\n    def test_flagged(self):\n        pass\n\n\ndef test_no():\n    pass\n"
    );
    Ok(TestServerBuilder::new()?
        .with_workspace(SystemPath::new("project"), None)?
        .with_file(
            SystemPath::new("project/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'app.settings')\n",
        )?
        .with_file(SystemPath::new("project/app/__init__.py"), "")?
        .with_file(SystemPath::new("project/app/settings.py"), settings)?
        .with_file(
            SystemPath::new("project/app/runner.py"),
            r#"from django.test.runner import DiscoverRunner


class Plain(DiscoverRunner):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.other = 1


class Sets(Plain):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.pattern = "check_*.py"


class Inherits(Sets):
    pass


class Passes(Plain):
    def __init__(self, **kwargs):
        kwargs.pop("pattern")
        super().__init__(pattern="check_*.py", **kwargs)


class Overwritten(Plain):
    def __init__(self, **kwargs):
        self.pattern = "check_*.py"
        super().__init__(**kwargs)


class Sometimes(Plain):
    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        if kwargs:
            self.pattern = "check_*.py"


class Elsewhere:
    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self.pattern = "check_*.py"
"#,
        )?
        .with_file(
            SystemPath::new("project/django/__init__.py"),
            "",
        )?
        .with_file(SystemPath::new("project/django/test/__init__.py"), "")?
        .with_file(
            SystemPath::new("project/django/test/runner.py"),
            "class DiscoverRunner:\n    def __init__(self, pattern=None, **kwargs):\n        self.pattern = pattern\n",
        )?
        .with_file(SystemPath::new("project/app/tests.py"), mixed)?
        .with_file(SystemPath::new("project/app/tests_by.by"), test)?
        .with_file(SystemPath::new("project/app/test-not-a-module.py"), test)?
        .with_file(SystemPath::new("project/app/view_test.py"), test)?
        .with_file(SystemPath::new("project/app/check_views.py"), test)?
        .build()
        .wait_until_workspaces_are_initialized())
}

/// the tests of a django project are those django's runner collects: `unittest`'s, of the files
/// whose names match `test*.py`, `tests.py` as `startapp` writes it among them, whatever pytest
/// would make of them
#[test]
fn test_items_of_a_django_project_are_what_its_runner_collects() -> Result<()> {
    let default = [
        (
            "tests.py".to_owned(),
            vec!["T::test_a".to_owned(), "Flagged::test_flagged".to_owned()],
        ),
        ("tests_by.by".to_owned(), vec!["T::test_a".to_owned()]),
    ];
    for settings in [
        "",
        "TEST_RUNNER = 'django.test.runner.DiscoverRunner'\n",
        "TEST_RUNNER = 'app.runner.Plain'\n",
        // set over by django's own, as it is constructed
        "TEST_RUNNER = 'app.runner.Overwritten'\n",
        // none of these says what it is
        "TEST_RUNNER = 'app.runner.Sometimes'\n",
        "TEST_RUNNER = 'app.runner.Elsewhere'\n",
        "TEST_RUNNER = 'app.missing.Runner'\n",
        "import os\n\nTEST_RUNNER = os.environ['RUNNER']\n",
    ] {
        let mut server = server_for_django_discovery(settings)?;
        assert_eq!(listed(&mut server), default, "{settings}");
    }

    let uri_of = |server: &crate::TestServer| server.file_uri("project/app/tests.py");
    let mut server = server_for_django_discovery("")?;
    let uri = uri_of(&server);
    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri, "testCollection": "static" }))
        .expect("the server answered nothing at all");
    assert_eq!(alone["files"][0]["runner"], "django");
    assert_eq!(alone["files"][0]["tests"][0]["name"], "T", "{alone:#}");
    Ok(())
}

/// a runner of the project's that sets the pattern it discovers by is discovered by that
#[test]
fn test_items_of_a_django_project_go_by_the_pattern_its_runner_sets() -> Result<()> {
    for runner in ["Sets", "Inherits", "Passes"] {
        let mut server =
            server_for_django_discovery(&format!("TEST_RUNNER = 'app.runner.{runner}'\n"))?;
        assert_eq!(
            listed(&mut server),
            [("check_views.py".to_owned(), vec!["T::test_a".to_owned()])],
            "{runner}"
        );
    }
    Ok(())
}

/// what `server` says runs the tests of each file it lists tests of, for the whole project, and
/// for each file asked about alone
fn runners(server: &mut crate::TestServer) -> Vec<(String, String)> {
    let response = server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("the server answered nothing at all");
    let mut runners = Vec::new();
    for file in response["files"].as_array().into_iter().flatten() {
        let alone = server
            .send_request_await::<TestItems>(
                json!({ "uri": file["uri"], "testCollection": "static" }),
            )
            .expect("the server answered nothing at all");
        assert_eq!(alone["files"][0]["runner"], file["runner"], "{file:#}");
        let uri = file["uri"].as_str().unwrap_or_default();
        runners.push((
            uri.rsplit('/').next().unwrap_or_default().to_owned(),
            file["runner"].as_str().unwrap_or_default().to_owned(),
        ));
    }
    runners
}

/// the tests of a django project are `manage.py test`'s when pytest-django, which sets django up
/// for pytest, is neither installed nor declared. a django project is `manage.py`'s directory: a
/// file of the workspace outside it is pytest's
#[test]
fn test_items_of_a_django_project_are_run_by_its_own_runner() -> Result<()> {
    let mut server = server_for_django_tests(
        "[project]\nname = \"site\"\nversion = \"0\"\ndependencies = [\"django\"]\n",
        "django",
    )?;
    assert_eq!(
        runners(&mut server),
        [
            ("test_more.by".to_owned(), "django".to_owned()),
            ("test_tool.py".to_owned(), "pytest".to_owned()),
        ]
    );
    Ok(())
}

/// installed is enough, whatever the project declares
#[test]
fn test_items_of_a_django_project_with_pytest_django_installed_are_run_by_pytest() -> Result<()> {
    let mut server = server_for_django_tests("", "pytest_django")?;
    for (file, runner) in runners(&mut server) {
        assert_eq!(runner, "pytest", "{file}");
    }
    Ok(())
}

/// and so is declared, in any group and by any spelling, for a project whose environment is not
/// synced yet
#[test]
fn test_items_of_a_django_project_declaring_pytest_django_are_run_by_pytest() -> Result<()> {
    let mut server = server_for_django_tests(
        "[project]\nname = \"site\"\nversion = \"0\"\n\n[dependency-groups]\ndev = [\"Pytest.Django>=4\"]\n",
        "django",
    )?;
    for (file, runner) in runners(&mut server) {
        assert_eq!(runner, "pytest", "{file}");
    }
    Ok(())
}

/// a workspace of `files`, each beside a `unittest` test at `tests`, answered for by what runs each of
/// those tests and the `manage.py` of the django project it is in, relative to the workspace
fn runners_of(
    files: &[(&str, &str)],
    tests: &[&str],
) -> Result<Vec<(String, String, Option<String>)>> {
    let test = "from unittest import TestCase\n\n\nclass T(TestCase):\n    def test_a(self):\n        pass\n";
    let mut builder = TestServerBuilder::new()?.with_workspace(SystemPath::new("project"), None)?;
    for (path, text) in files {
        builder = builder.with_file(SystemPath::new("project").join(path), text)?;
    }
    for path in tests {
        builder = builder.with_file(SystemPath::new("project").join(path), test)?;
    }
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let root = server.file_uri("project").to_string();
    let relative = |uri: &Value| {
        uri.as_str()
            .and_then(|uri| uri.strip_prefix(&root))
            .map(|path| path.trim_start_matches('/').to_owned())
    };
    let response = server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("the server answered nothing at all");
    Ok(response["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|file| {
            (
                relative(&file["uri"]).unwrap_or_default(),
                file["runner"].as_str().unwrap_or_default().to_owned(),
                relative(&file["manage"]),
            )
        })
        .collect())
}

const MANAGE: &str =
    "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'app.settings')\n";

/// the runner of `tests/test_a.py` of the django project `files` makes, whose `manage.py` is at its
/// top
fn runner_of(files: &[(&str, &str)]) -> Result<String> {
    let mut all = vec![("manage.py", MANAGE), ("app/settings.py", "")];
    all.extend(files);
    let answered = runners_of(&all, &["tests/test_a.py"])?;
    let [(_, runner, manage)] = answered.as_slice() else {
        panic!("one file holds tests: {answered:?}");
    };
    assert_eq!(manage.as_deref(), Some("manage.py"));
    Ok(runner.clone())
}

/// a file is in the nearest of several django projects, whose settings name its runner, and the
/// answer says which, whatever runs its tests
#[test]
fn test_items_name_the_django_project_of_each_file() -> Result<()> {
    let runner = "from django.test.runner import DiscoverRunner\n\n\nclass Checks(DiscoverRunner):\n    def __init__(self, **kwargs):\n        super().__init__(**kwargs)\n        self.pattern = 'check_*.py'\n";
    let manage = |settings: &str| {
        format!("import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', '{settings}')\n")
    };
    let (outer, one, two) = (
        manage("outer.settings"),
        manage("p1.settings"),
        manage("p2.settings"),
    );
    let answered = runners_of(
        &[
            ("manage.py", &outer),
            ("outer/settings.py", ""),
            ("one/manage.py", &one),
            ("one/p1/settings.py", ""),
            ("two/manage.py", &two),
            ("two/p2/settings.py", "TEST_RUNNER = 'p2.runner.Checks'\n"),
            ("two/p2/runner.py", runner),
            ("django/__init__.py", ""),
            ("django/test/__init__.py", ""),
            (
                "django/test/runner.py",
                "class DiscoverRunner:\n    def __init__(self, pattern=None, **kwargs): ...\n",
            ),
        ],
        &[
            "one/a/check_one.py",
            "one/a/test_one.py",
            "outer/test_outer.py",
            "two/b/check_two.py",
            "two/b/test_two.py",
        ],
    )?;
    let expected = [
        ("one/a/test_one.py", "one/manage.py"),
        ("outer/test_outer.py", "manage.py"),
        ("two/b/check_two.py", "two/manage.py"),
    ]
    .map(|(file, manage)| {
        (
            file.to_owned(),
            "django".to_owned(),
            Some(manage.to_owned()),
        )
    });
    assert_eq!(answered, expected);

    let answered = runners_of(&[], &["tests/test_a.py"])?;
    assert_eq!(
        answered,
        [("tests/test_a.py".to_owned(), "pytest".to_owned(), None)]
    );
    Ok(())
}

/// what a directory below `manage.py`'s says of its own tests: one pytest is configured in, or a
/// project's that declares pytest, is pytest's, and any other is the django project's
#[test]
fn test_items_of_a_directory_of_pytest_s_own_in_a_django_project_are_run_by_pytest() -> Result<()> {
    for (path, text, runner) in [
        ("pyproject.toml", "[tool.pytest.ini_options]\n", "pytest"),
        ("pytest.ini", "[pytest]\n", "pytest"),
        (
            "pyproject.toml",
            "[project]\nname = 'foo'\nversion = '0'\n\n[dependency-groups]\ndev = ['pytest']\n",
            "pytest",
        ),
        (
            "pyproject.toml",
            "[project]\nname = 'foo'\nversion = '0'\ndependencies = ['django']\n",
            "django",
        ),
        ("pyproject.toml", "[tool.ruff]\n", "django"),
    ] {
        let nested = format!("libs/foo/{path}");
        let answered = runners_of(
            &[
                ("manage.py", MANAGE),
                ("app/settings.py", ""),
                (&nested, text),
            ],
            &["app/test_app.py", "libs/foo/tests/test_foo.py"],
        )?;
        let found: Vec<_> = answered
            .iter()
            .map(|(file, runner, _)| (file.as_str(), runner.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("app/test_app.py", "django"),
                ("libs/foo/tests/test_foo.py", runner)
            ],
            "{text}"
        );
    }
    Ok(())
}

/// what sets a django project up for pytest beside pytest-django installed or declared in the
/// checked project: the settings module in pytest's own configuration, pytest-django declared by a
/// `pyproject.toml` of the django project's, or a `conftest` that calls `django.setup`
#[test]
fn test_items_of_a_django_project_set_up_for_pytest_are_run_by_pytest() -> Result<()> {
    let django = ("django/__init__.py", "def setup(): ...\n");
    for (files, runner) in [
        (
            &[(
                "pytest.ini",
                "[pytest]\nDJANGO_SETTINGS_MODULE = app.settings\n",
            )][..],
            "pytest",
        ),
        (
            &[(
                "pyproject.toml",
                "[tool.pytest.ini_options]\nDJANGO_SETTINGS_MODULE = 'app.settings'\n",
            )],
            "pytest",
        ),
        (
            &[(
                "setup.cfg",
                "[tool:pytest]\nDJANGO_SETTINGS_MODULE = app.settings\n",
            )],
            "pytest",
        ),
        (&[("pytest.ini", "[pytest]\naddopts = -q\n")], "django"),
        (
            &[
                django,
                (
                    "conftest.py",
                    "import django\n\n\ndef pytest_configure():\n    django.setup()\n",
                ),
            ],
            "pytest",
        ),
        (
            &[
                django,
                (
                    "tests/conftest.by",
                    "from django import setup as ready\n\nready()\n",
                ),
            ],
            "pytest",
        ),
        (
            &[django, ("conftest.py", "def setup(): ...\n\n\nsetup()\n")],
            "django",
        ),
        (
            &[
                django,
                ("other/conftest.py", "import django\n\ndjango.setup()\n"),
            ],
            "django",
        ),
        (
            &[
                django,
                ("conftest.py", "import django\n\nset_up = django.setup\n"),
            ],
            "django",
        ),
    ] {
        assert_eq!(runner_of(files)?, runner, "{files:?}");
    }

    let answered = runners_of(
        &[
            ("backend/manage.py", MANAGE),
            ("backend/app/settings.py", ""),
            (
                "backend/pyproject.toml",
                "[project]\nname = 'b'\nversion = '0'\n\n[dependency-groups]\ndev = ['pytest-django']\n",
            ),
        ],
        &["backend/app/test_app.py"],
    )?;
    assert_eq!(answered[0].1, "pytest", "{answered:?}");
    Ok(())
}

/// a `manage.py` that names no settings module is no django project's
#[test]
fn test_items_of_a_project_that_is_no_django_project_are_run_by_pytest() -> Result<()> {
    let mut server = server_for_django_tests("", "django")?;
    let manage = SystemPath::new("project/site/manage.py");
    server.write_file(manage, "print('not django')\n")?;
    server.did_change_watched_file(manage, lsp_types::FileChangeType::Changed);
    for (file, runner) in runners(&mut server) {
        assert_eq!(runner, "pytest", "{file}");
    }
    Ok(())
}

/// A name resolves the way the project resolves it: the configured `run.main` when none is given, a
/// package as its `__main__`, and a file another holds the name of runs under no name at all.
#[test]
fn run_modules_resolve_as_by_run_does() -> Result<()> {
    let root = SystemPath::new("project");
    let shadowed = SystemPath::new("project/main.by");
    let src_main = SystemPath::new("project/src/main.by");
    let app = SystemPath::new("project/src/app/__main__.by");

    let mut server = TestServerBuilder::new()?
        .with_workspace(root, None)?
        .with_file(
            SystemPath::new("project/ty.toml"),
            "[run]\nmain = \"app\"\n",
        )?
        .with_file(shadowed, "def main():\n    pass\n")?
        .with_file(src_main, "def main():\n    pass\n")?
        .with_file(SystemPath::new("project/src/app/__init__.by"), "")?
        .with_file(app, "def main():\n    pass\n")?
        .with_file(
            SystemPath::new("project/src/twin.by"),
            "def main():\n    pass\n",
        )?
        .with_file(SystemPath::new("project/src/twin.py"), "print(1)\n")?
        .build()
        .wait_until_workspaces_are_initialized();

    let response = server
        .send_request_await::<RunModules>(json!({ "module": "main" }))
        .expect("the server answered nothing at all");
    let project = &response["projects"][0];

    assert_eq!(
        project["main"],
        json!({ "module": "app", "uri": server.file_uri(app) })
    );
    let requested: Uri = serde_json::from_value(project["requested"]["uri"].clone())?;
    let modules = project["modules"].as_array().expect("modules");
    let named_main: Vec<&Value> = modules.iter().filter(|m| m["module"] == "main").collect();
    assert_eq!(named_main.len(), 1, "one file runs as `main`: {project:#}");
    assert_eq!(named_main[0]["uri"], json!(requested));
    // the resolver gives the name to the file in the root it searches first, and the other one runs
    // under none. (`by run` itself refuses to stage two files that build to one module, so neither
    // pair runs until one is renamed; what is pinned here is that one name never means two files.)
    assert_eq!(requested, server.file_uri(src_main));
    let twins: Vec<&Value> = modules.iter().filter(|m| m["module"] == "twin").collect();
    assert_eq!(
        twins,
        [&json!({ "module": "twin", "uri": server.file_uri("project/src/twin.py") })],
        "one of `twin.by` and `twin.py` holds the name: {project:#}"
    );
    assert!(
        modules.iter().any(|m| m["module"] == "app.__main__"),
        "{project:#}"
    );
    assert!(
        !modules.iter().any(|m| m["module"] == "app"),
        "a package's `__init__` is not what `by run app` runs: {project:#}"
    );
    Ok(())
}
