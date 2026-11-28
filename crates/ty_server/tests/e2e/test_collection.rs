//! `by/testItems` answered from pytest's own collection, over the wire
//!
//! the server collects through the `by` it was started as, with `by collect-tests`, which here is
//! a stand-in that writes the answer a test gives it and records how it was run. what pytest makes
//! of a real project is `by`'s own tests' to say (`by_e2e.rs`); these say what the server makes of
//! what was collected: which files are pytest's and which are read from the text, where each item
//! is, the errors, and when the client is told the answer changed

#![cfg(unix)]

use std::time::Duration;

use anyhow::Result;
use lsp_server::ErrorCode;
use lsp_types::{
    LspNotificationMethod, MessageDirection, Notification, TextDocumentContentChangeEvent,
    TextDocumentContentChangeWholeDocument, Uri,
};
use ruff_db::system::SystemPath;
use serde_json::{Value, json};

use crate::program_model::TestItems;
use crate::test_cases::with_pytest_environment;
use crate::{AwaitResponseError, TestServer, TestServerBuilder};

enum TestItemsChanged {}

impl Notification for TestItemsChanged {
    type Params = Value;
    const METHOD: LspNotificationMethod<'static> =
        LspNotificationMethod::Custom("by/testItemsChanged");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ServerToClient;
}

/// a stand-in for `by`: each `by collect-tests` is a line of `collections` beside it, with the
/// test files it was given, and writes `answer.<n>.json` for the `n`th, or `answer.json`
const COLLECT_STUB: &str = r#"#!/bin/sh
here="$(dirname "$0")"
out=""
files=""
while [ $# -gt 0 ]; do
    case "$1" in
        --out) out="$2"; shift 2 ;;
        --python) shift 2 ;;
        collect-tests | --until-stdin-closes) shift ;;
        *) files="$files $1"; shift ;;
    esac
done
echo "collect$files" >> "$here/collections"
n=$(wc -l < "$here/collections" | tr -d ' ')
if [ -f "$here/answer.$n.json" ]; then
    cp "$here/answer.$n.json" "$out"
else
    cp "$here/answer.json" "$out"
fi
"#;

const TEST_A: &str = "\
import pytest


def test_one():
    pass


def check_two():
    pass


def test_deselected():
    pass


@pytest.mark.parametrize(\"x\", [1, 2])
def test_cases(x):
    pass


class TestGroup:
    def test_method(self):
        pass
";

/// a project with `tests/test_a.py`, checked against an environment with pytest 9.2, started as
/// the `by` at `by/by`, a [`COLLECT_STUB`] that answers `answer`, with the initialization options
/// `options`
fn builder(answer: &Value, options: Option<Value>) -> Result<TestServerBuilder> {
    use std::os::unix::fs::PermissionsExt;

    let mut builder = with_pytest_environment(
        TestServerBuilder::new()?.with_workspace(SystemPath::new("project"), None)?,
        "(9, 2, 0)",
    )?
    .with_file(SystemPath::new("project/tests/test_a.py"), TEST_A)?
    .with_file(SystemPath::new("by/by"), COLLECT_STUB)?
    .with_file(SystemPath::new("by/answer.json"), answer.to_string())?;
    std::fs::set_permissions(
        builder.file_path(SystemPath::new("by/by")).as_std_path(),
        std::fs::Permissions::from_mode(0o755),
    )?;
    let by = builder.file_path(SystemPath::new("by/by"));
    builder = builder.with_by_executable(&by);
    if let Some(options) = options {
        builder = builder.with_raw_initialization_options(options);
    }
    Ok(builder)
}

/// the absolute path of `path`, below the test's directory, as pytest writes it
fn path(builder: &TestServerBuilder, path: &str) -> String {
    builder.file_path(SystemPath::new(path)).to_string()
}

/// what pytest collects from `tests/test_a.py`, as `by collect-tests` writes it: `check_two`,
/// which a plugin collects and no static reading sees, `test_cases` with the cases a
/// `pytest_generate_tests` hook adds, and none of `test_deselected`, which a
/// `pytest_collection_modifyitems` hook deselects
fn collected(builder: &TestServerBuilder) -> Value {
    let file = path(builder, "project/tests/test_a.py");
    json!({
        "items": [
            {"path": file, "id": "test_one", "name": "test_one", "parents": [], "line": 3, "unittest": false},
            {"path": file, "id": "check_two", "name": "check_two", "parents": [], "line": 7, "unittest": false},
            {"path": file, "id": "test_cases[1]", "name": "test_cases[1]", "parents": [], "line": 15, "unittest": false, "function": "test_cases", "functionId": "test_cases"},
            {"path": file, "id": "test_cases[2]", "name": "test_cases[2]", "parents": [], "line": 15, "unittest": false, "function": "test_cases", "functionId": "test_cases"},
            {"path": file, "id": "test_cases[hooked]", "name": "test_cases[hooked]", "parents": [], "line": 15, "unittest": false, "function": "test_cases", "functionId": "test_cases"},
            {"path": file, "id": "TestGroup::test_method", "name": "test_method", "parents": [{"id": "TestGroup", "name": "TestGroup", "line": 20}], "line": 21, "unittest": false},
        ],
        "errors": [],
    })
}

/// the answer to `params` once no collection is coming: asked again after the client is told
/// the one that was coming has come
fn settled(server: &mut TestServer, params: &Value) -> Value {
    let answer = server
        .send_request_await::<TestItems>(params.clone())
        .expect("an answer");
    if answer["collecting"] != json!(true) {
        return answer;
    }
    server.await_notification::<TestItemsChanged>();
    let answer = server
        .send_request_await::<TestItems>(params.clone())
        .expect("an answer");
    assert_eq!(answer["collecting"], json!(false), "{answer:#}");
    answer
}

/// each item of `items`, as `kind id @ line`, its children indented under it
fn outline(items: &Value) -> Vec<String> {
    fn walk(items: &Value, depth: usize, out: &mut Vec<String>) {
        for item in items.as_array().into_iter().flatten() {
            let line = item["range"]["start"]["line"]
                .as_u64()
                .map_or_else(|| "-".to_owned(), |line| line.to_string());
            let id = item["id"]
                .as_str()
                .unwrap_or(item["name"].as_str().unwrap_or_default());
            out.push(format!(
                "{}{} {id} @ {line}",
                "  ".repeat(depth),
                item["kind"].as_str().unwrap_or_default()
            ));
            walk(&item["children"], depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(items, 0, &mut out);
    out
}

/// the id of each item of `items` and of its children, in order
fn ids(items: &Value) -> Vec<String> {
    outline(items)
        .into_iter()
        .map(|line| line.split(" @ ").next().unwrap_or_default().to_owned())
        .collect()
}

/// how many collections the stand-in ran
fn collections(server: &TestServer) -> Vec<String> {
    std::fs::read_to_string(server.file_path("by/collections").as_std_path())
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// `initialize` says the server tells the client when the tests change, and takes
/// `testCollection` in `by/testItems`
#[test]
fn the_server_says_it_tells_when_the_tests_change() -> Result<()> {
    let builder = TestServerBuilder::new()?;
    let server = builder.build().wait_until_workspaces_are_initialized();
    let experimental = server
        .initialization_result()
        .and_then(|result| result.capabilities.experimental.clone())
        .unwrap_or_default();
    assert_eq!(experimental["testItemsChanged"], json!(true));
    Ok(())
}

/// the tests are what pytest collected, in its order and with its ids, the ones no static reading
/// sees among them, and without the ones a hook deselected. each is at the declaration the text has
/// for it, or at the one pytest says it is at, and a case no parameter set of the text makes is at
/// none
#[test]
fn the_tests_are_what_pytest_collected() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    std::fs::write(
        builder
            .file_path(SystemPath::new("by/answer.json"))
            .as_std_path(),
        answer.to_string(),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let all = settled(&mut server, &json!({}));
    let [file] = all["files"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    else {
        panic!("one file: {all:#}");
    };
    assert_eq!(file["source"], "pytest");
    assert_eq!(file["runner"], "pytest");
    assert_eq!(file.get("unsaved"), None);
    assert_eq!(
        outline(&file["tests"]),
        [
            "function test_one @ 3",
            "function check_two @ 7",
            "function test_cases @ 15",
            "  case test_cases[1] @ 15",
            "  case test_cases[2] @ 15",
            "  case test_cases[hooked] @ -",
            "class TestGroup @ 20",
            "  function TestGroup::test_method @ 21",
        ]
    );
    assert_eq!(all["collecting"], json!(false));
    assert_eq!(all["errors"], json!([]));
    assert_eq!(all.get("collectionUnavailable"), None);

    let uri = server.file_uri("project/tests/test_a.py");
    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(alone["files"][0]["tests"], file["tests"]);
    assert_eq!(collections(&server), ["collect"]);

    // the text's reading, which is another answer
    let read = server
        .send_request_await::<TestItems>(json!({ "uri": uri, "testCollection": "static" }))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static");
    assert_eq!(
        outline(&read["files"][0]["tests"]),
        [
            "function test_one @ 3",
            "function test_deselected @ 11",
            "function test_cases @ 15",
            "  case test_cases[1] @ 15",
            "  case test_cases[2] @ 15",
            "class TestGroup @ 20",
            "  function TestGroup::test_method @ 21",
        ]
    );
    Ok(())
}

/// `testCollection` in a request beats the client's setting, either way, and a field the request
/// does not have is still refused
#[test]
fn the_request_says_where_the_tests_are_from_over_the_setting() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?;
    let answer = collected(&builder);
    std::fs::write(
        builder
            .file_path(SystemPath::new("by/answer.json"))
            .as_std_path(),
        answer.to_string(),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let read = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    assert_eq!(read["collecting"], json!(false));
    assert!(collections(&server).is_empty());

    let collected = settled(&mut server, &json!({ "testCollection": "pytest" }));
    assert_eq!(collected["files"][0]["source"], "pytest", "{collected:#}");
    assert_eq!(collections(&server), ["collect"]);

    let id = server.send_request::<TestItems>(json!({ "testCollection": "pytest", "depth": 1 }));
    match server.try_await_response::<TestItems>(&id, None) {
        Err(AwaitResponseError::RequestFailed(error)) => {
            assert_eq!(error.code, ErrorCode::InvalidParams as i32, "{error:?}");
        }
        other => panic!("an unknown field is refused: {other:?}"),
    }

    let mut server = builder_pytest_setting_static_request()?;
    // the collection asked for as the server started is waited for first, so the server is let
    // go of with nothing it has yet to say
    let collected = settled(&mut server, &json!({}));
    assert_eq!(collected["files"][0]["source"], "pytest", "{collected:#}");
    let read = server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    Ok(())
}

/// a server collecting by its setting, the default
fn builder_pytest_setting_static_request() -> Result<TestServer> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    std::fs::write(
        builder
            .file_path(SystemPath::new("by/answer.json"))
            .as_std_path(),
        answer.to_string(),
    )?;
    Ok(builder.build().wait_until_workspaces_are_initialized())
}

/// a collector that failed is an error item of the file it failed in, at the line it failed at,
/// and an error of a directory or of the whole run is one of the answer's own
#[test]
fn errors_are_items_of_their_files_or_of_the_answer() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let file = path(&builder, "project/tests/test_a.py");
    let directory = path(&builder, "project/tests");
    std::fs::write(
        builder.file_path(SystemPath::new("by/answer.json")).as_std_path(),
        json!({
            "items": [],
            "errors": [
                {"path": file, "name": "test_a.py", "message": "E   NameError: name 'x' is not defined", "line": 3},
                {"path": directory, "name": "tests", "message": "a directory failed", "line": null},
                {"path": null, "name": null, "message": "ERROR: usage: pytest [options]", "line": null},
            ],
        })
        .to_string(),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let all = settled(&mut server, &json!({}));
    let tests = &all["files"][0]["tests"];
    assert_eq!(
        tests,
        &json!([{
            "kind": "error",
            "name": "test_a.py",
            "message": "E   NameError: name 'x' is not defined",
            "range": {"start": {"line": 3, "character": 0}, "end": {"line": 4, "character": 0}},
            "selectionRange": {"start": {"line": 3, "character": 0}, "end": {"line": 4, "character": 0}},
            "unittest": false,
            "children": [],
        }]),
        "{all:#}"
    );
    let directory: Uri = server.file_uri("project/tests");
    assert_eq!(
        all["errors"],
        json!([
            {"message": "a directory failed", "name": "tests", "uri": directory.as_str()},
            {"message": "ERROR: usage: pytest [options]"},
        ])
    );
    Ok(())
}

/// when pytest cannot collect, every file's tests are read from the text, and the answer says why
#[test]
fn an_unavailable_collection_reads_every_file() -> Result<()> {
    let reason = "pytest cannot be imported: No module named 'pytest'";
    let mut server = builder(&json!({ "unavailable": reason }), None)?
        .build()
        .wait_until_workspaces_are_initialized();

    let all = settled(&mut server, &json!({}));
    assert_eq!(all["collectionUnavailable"], reason, "{all:#}");
    assert_eq!(all["files"][0]["source"], "static");
    assert_eq!(
        all["files"][0]["tests"][1]["id"], "test_deselected",
        "{all:#}"
    );
    Ok(())
}

/// the tests of a file django's runner runs are read from the text, whatever pytest collected
#[test]
fn a_file_django_runs_is_read_from_the_text() -> Result<()> {
    let builder = builder(&json!({}), None)?
        .with_file(
            SystemPath::new("project/site/manage.py"),
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'app.settings')\n",
        )?
        .with_file(SystemPath::new("project/site/app/__init__.py"), "")?
        .with_file(SystemPath::new("project/site/app/settings.py"), "")?
        .with_file(
            SystemPath::new("project/site/app/tests.py"),
            "from unittest import TestCase\n\n\nclass T(TestCase):\n    def test_a(self):\n        pass\n",
        )?;
    let django = path(&builder, "project/site/app/tests.py");
    let mut answer = collected(&builder);
    if let Some(items) = answer["items"].as_array_mut() {
        items.push(json!({"path": django, "id": "T::test_pytest_only", "name": "test_pytest_only", "parents": [{"id": "T", "name": "T", "line": 3}], "line": 4, "unittest": true}));
    }
    std::fs::write(
        builder
            .file_path(SystemPath::new("by/answer.json"))
            .as_std_path(),
        answer.to_string(),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let all = settled(&mut server, &json!({}));
    let sources: Vec<(String, String, String)> = all["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|file| {
            let uri = file["uri"].as_str().unwrap_or_default();
            (
                uri.rsplit('/').next().unwrap_or_default().to_owned(),
                file["runner"].as_str().unwrap_or_default().to_owned(),
                file["source"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        sources,
        [
            (
                "test_a.py".to_owned(),
                "pytest".to_owned(),
                "pytest".to_owned()
            ),
            (
                "tests.py".to_owned(),
                "django".to_owned(),
                "static".to_owned()
            ),
        ],
        "{all:#}"
    );
    assert_eq!(
        outline(&all["files"][1]["tests"]),
        ["class T @ 3", "  function T::test_a @ 4"]
    );
    Ok(())
}

/// saving a test file collects it again, alone, and the client is told its tests changed. until
/// then, a text that differs from what was collected is `unsaved`, and still answered from the
/// collection
#[test]
fn a_save_collects_the_file_again_and_tells_the_client() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let first = collected(&builder);
    let file = path(&builder, "project/tests/test_a.py");
    std::fs::write(
        builder
            .file_path(SystemPath::new("by/answer.json"))
            .as_std_path(),
        first.to_string(),
    )?;
    std::fs::write(
        builder.file_path(SystemPath::new("by/answer.2.json")).as_std_path(),
        json!({
            "items": [
                {"path": file, "id": "test_one", "name": "test_one", "parents": [], "line": 3, "unittest": false},
                {"path": file, "id": "test_new", "name": "test_new", "parents": [], "line": 0, "unittest": false},
            ],
            "errors": [],
        })
        .to_string(),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let before = settled(&mut server, &json!({}));
    assert_eq!(
        before["files"][0]["tests"].as_array().map(Vec::len),
        Some(4)
    );

    let edited = format!("def test_new():\n    pass\n{TEST_A}");
    server.open_text_document("project/tests/test_a.py", &edited, 1);
    let unsaved = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(unsaved["files"][0]["unsaved"], json!(true), "{unsaved:#}");
    assert_eq!(
        ids(&unsaved["files"][0]["tests"]),
        ids(&before["files"][0]["tests"])
    );

    server.write_file("project/tests/test_a.py", &edited)?;
    server.save_text_document("project/tests/test_a.py");
    let changed = server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the file's tests changed");
    let uri = server.file_uri("project/tests/test_a.py");
    assert_eq!(changed, json!({ "uri": uri.as_str() }));
    assert_eq!(
        collections(&server),
        ["collect".to_owned(), format!("collect {file}")]
    );

    let after = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(after["files"][0].get("unsaved"), None, "{after:#}");
    assert_eq!(
        outline(&after["files"][0]["tests"]),
        ["function test_one @ 5", "function test_new @ 0"]
    );
    Ok(())
}

/// the files are in pytest's order, which a hook may have changed: each where its first test is,
/// whatever the files are called, and one that only failed to collect after them
#[test]
fn the_files_are_in_pytest_s_order() -> Result<()> {
    let builder = builder(&json!({}), None)?
        .with_file(
            SystemPath::new("project/tests/test_b.py"),
            "def test_b():\n    pass\n",
        )?
        .with_file(
            SystemPath::new("project/tests/test_c.py"),
            "import missing\n",
        )?;
    let a = path(&builder, "project/tests/test_a.py");
    let b = path(&builder, "project/tests/test_b.py");
    let c = path(&builder, "project/tests/test_c.py");
    std::fs::write(
        builder.file_path(SystemPath::new("by/answer.json")).as_std_path(),
        json!({
            "items": [
                {"path": b, "id": "test_b", "name": "test_b", "parents": [], "line": 0, "unittest": false},
                {"path": a, "id": "test_one", "name": "test_one", "parents": [], "line": 3, "unittest": false},
            ],
            "errors": [
                {"path": c, "name": "test_c.py", "message": "ModuleNotFoundError", "line": 0},
            ],
        })
        .to_string(),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let all = settled(&mut server, &json!({}));
    let files: Vec<&str> = all["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["uri"].as_str()?.rsplit('/').next())
        .collect();
    assert_eq!(files, ["test_b.py", "test_a.py", "test_c.py"], "{all:#}");
    Ok(())
}

/// in a workspace the client does not trust, nothing is ever collected, as collecting runs the
/// project's code: not as the server starts, not for a request that asks for it and not once a
/// file is saved, and the answer says why the tests are read from the text
#[test]
fn an_untrusted_workspace_is_never_collected() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"untrustedWorkspace": true})))?;
    let answer = collected(&builder);
    std::fs::write(
        builder
            .file_path(SystemPath::new("by/answer.json"))
            .as_std_path(),
        answer.to_string(),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    for params in [json!({}), json!({ "testCollection": "pytest" })] {
        let read = server
            .send_request_await::<TestItems>(params)
            .expect("an answer");
        assert_eq!(read["files"][0]["source"], "static", "{read:#}");
        assert_eq!(read["collecting"], json!(false));
        assert!(read["collectionUnavailable"].is_string(), "{read:#}");
    }
    server.save_text_document("project/tests/test_a.py");
    std::thread::sleep(Duration::from_secs(1));
    let read = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(read["collecting"], json!(false));
    assert!(collections(&server).is_empty());
    Ok(())
}

/// an edit that changes the tests read from the text tells the client, for the file they changed in
#[test]
fn an_edit_that_changes_the_tests_read_from_the_text_tells_the_client() -> Result<()> {
    let mut server = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .build()
        .wait_until_workspaces_are_initialized();
    let before = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(before["files"][0]["source"], "static");

    server.open_text_document("project/tests/test_a.py", TEST_A, 1);
    server.change_text_document(
        "project/tests/test_a.py",
        vec![
            TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: format!("{TEST_A}\n\ndef test_added():\n    pass\n"),
                },
            ),
        ],
        2,
    );
    let changed = server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the file's tests changed");
    let uri = server.file_uri("project/tests/test_a.py");
    assert_eq!(changed, json!({ "uri": uri.as_str() }));
    assert!(collections(&server).is_empty());
    Ok(())
}
