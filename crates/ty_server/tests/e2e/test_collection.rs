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
    LspNotificationMethod, LspRequestMethod, MessageDirection, Notification, Request,
    TextDocumentContentChangeEvent, TextDocumentContentChangeWholeDocument, Uri,
};
use ruff_db::system::SystemPath;
use serde_json::{Value, json};

use crate::program_model::TestItems;
use crate::test_cases::with_pytest_environment;
use crate::{Arrival, AwaitResponseError, TestServer, TestServerBuilder};

enum TestItemsChanged {}

enum TestCollectionOutput {}

impl Request for TestCollectionOutput {
    type Params = Value;
    type Result = Option<Value>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/testCollectionOutput");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// `by/testCollectionOutput`
fn collection_output(server: &mut TestServer) -> Value {
    server
        .send_request_await::<TestCollectionOutput>(Value::Null)
        .unwrap_or(Value::Null)
}

/// `by/testCollectionOutput` of the project of `uri`
fn collection_output_of(server: &mut TestServer, uri: &Uri) -> Value {
    server
        .send_request_await::<TestCollectionOutput>(json!({ "uri": uri }))
        .unwrap_or(Value::Null)
}

impl Notification for TestItemsChanged {
    type Params = Value;
    const METHOD: LspNotificationMethod<'static> =
        LspNotificationMethod::Custom("by/testItemsChanged");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ServerToClient;
}

/// a stand-in for `by`: each `by collect-tests` is a line of `collections` beside it, and writes
/// `answer.<n>.json` for the `n`th, or `answer.json`. with a `spawn` beside it, it first starts a
/// process that outlives it, whose pid it writes to `spawned.<n>`, with a `generate` beside it,
/// it writes the same `gen_cases.py` into the project each time, while there is a `hold`
/// beside it, it waits, and with a `speak` beside it, it runs it as it ends
const COLLECT_STUB: &str = r#"#!/bin/sh
here="$(dirname "$0")"
out=""
while [ $# -gt 0 ]; do
    case "$1" in
        --out) out="$2"; shift 2 ;;
        --python) shift 2 ;;
        *) shift ;;
    esac
done
echo "collect" >> "$here/collections"
n=$(wc -l < "$here/collections" | tr -d ' ')
if [ -f "$here/generate" ]; then
    echo "CASES = [1]" > "$here/../project/gen_cases.py"
fi
if [ -f "$here/spawn" ]; then
    sleep 300 &
    echo $! > "$here/spawned.$n"
fi
while [ -f "$here/hold" ]; do
    sleep 0.05
done
if [ -f "$here/answer.$n.json" ]; then
    cp "$here/answer.$n.json" "$out"
else
    cp "$here/answer.json" "$out"
fi
if [ -f "$here/speak" ]; then
    . "$here/speak"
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
    stand_in(
        TestServerBuilder::new()?.with_workspace(SystemPath::new("project"), None)?,
        answer,
        options,
    )
}

/// `builder` with the project of [`builder`] in its directory `project`, whichever workspace it
/// opens
fn stand_in(
    builder: TestServerBuilder,
    answer: &Value,
    options: Option<Value>,
) -> Result<TestServerBuilder> {
    use std::os::unix::fs::PermissionsExt;

    let mut builder = with_pytest_environment(builder, "(9, 2, 0)")?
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

/// the answer to `params` once no collection is coming: asked again each time the client is told
/// the tests may have changed, while the answer says one is coming
fn settled(server: &mut TestServer, params: &Value) -> Value {
    for _ in 0..10 {
        let answer = server
            .send_request_await::<TestItems>(params.clone())
            .expect("an answer");
        if answer["collecting"] != json!(true) {
            return answer;
        }
        server.await_notification::<TestItemsChanged>();
    }
    panic!("no answer said the collections had come");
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

/// waits for the client to be told to ask about the whole project again, after any news of one
/// file alone: a file written and not collected yet is `unsaved`, which the client is told of
/// before the collection comes
fn whole_project_news(server: &mut TestServer) {
    let started = std::time::Instant::now();
    loop {
        let left = Duration::from_secs(10).saturating_sub(started.elapsed());
        let told = server
            .try_await_notification::<TestItemsChanged>(Some(left))
            .expect("the client is told to ask about the whole project");
        if told == json!({}) {
            return;
        }
        assert!(told["uri"].is_string(), "{told:#}");
    }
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
    assert_eq!(experimental["collectTests"], json!(true));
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

/// the tests are taken from where the latest request asked, or from where the setting says when it
/// did not say: once a request has had the project collected, a request for the tests read from
/// the text leaves nothing collected, and the client is told of an edit that changes them
#[test]
fn the_latest_request_says_where_the_tests_are_from() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let collected = settled(&mut server, &json!({ "testCollection": "pytest" }));
    assert_eq!(collected["files"][0]["source"], "pytest", "{collected:#}");
    let read = server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");

    server.open_text_document("project/tests/test_a.py", TEST_A, 1);
    let edited = format!("{TEST_A}\n\ndef test_added():\n    pass\n");
    server.change_text_document(
        "project/tests/test_a.py",
        vec![
            TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: edited.clone(),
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

    server.write_file("project/tests/test_a.py", &edited)?;
    server.save_text_document("project/tests/test_a.py");
    std::thread::sleep(test_collection_debounce());
    let read = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    assert_eq!(read["collecting"], json!(false), "{read:#}");
    assert_eq!(collections(&server), ["collect"]);
    Ok(())
}

/// a file no project holds is in no file of the answer, which says, as every answer does, whether
/// a collection is coming
#[test]
fn a_file_no_project_holds_is_in_no_file() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(
        SystemPath::new("elsewhere/test_x.py"),
        "def test_x():\n    pass\n",
    )?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));

    let uri = server.file_uri("elsewhere/test_x.py");
    for params in [
        json!({ "uri": uri }),
        json!({ "uri": uri, "testCollection": "static" }),
    ] {
        let alone = server
            .send_request_await::<TestItems>(params)
            .expect("an answer");
        assert_eq!(
            alone,
            json!({"files": [], "collecting": false, "errors": []}),
            "{alone:#}"
        );
    }
    Ok(())
}

/// a collector that failed is an error item of the file it failed in, at the line it failed at,
/// and an error of a directory or of the whole run is one of the answer's own, each with the
/// summary the collection gives of it, where it gives one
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
                {"path": file, "name": "test_a.py", "message": "E   NameError: name 'x' is not defined", "summary": "NameError: name 'x' is not defined", "line": 3},
                {"path": directory, "name": "tests", "message": "a directory failed", "summary": null, "line": null},
                {"path": null, "name": null, "message": "INTERNALERROR> RuntimeError: a hook failed", "summary": "RuntimeError: a hook failed", "line": null},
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
            "summary": "NameError: name 'x' is not defined",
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
            {"message": "INTERNALERROR> RuntimeError: a hook failed", "summary": "RuntimeError: a hook failed"},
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

/// saving a test file collects the project again, and the client is told the tests of the file,
/// the one file whose tests changed, changed. until then, a text that differs from what was
/// collected is `unsaved`, and still answered from the collection
#[test]
fn a_save_collects_the_project_again_and_tells_the_client() -> Result<()> {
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
                {"path": file, "id": "test_one", "name": "test_one", "parents": [], "line": 5, "unittest": false},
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
    // the news of the first collection and of the edit, which may still be coming
    drain_news(&mut server);

    server.write_file("project/tests/test_a.py", &edited)?;
    server.save_text_document("project/tests/test_a.py");
    let coming = server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told a collection is coming");
    assert_eq!(coming, json!({}));
    let changed = server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the file's tests changed");
    let uri = server.file_uri("project/tests/test_a.py");
    assert_eq!(changed, json!({ "uri": uri.as_str() }));
    assert_eq!(collections(&server), ["collect", "collect"]);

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

/// an edit left unsaved changes what pytest collected from the file, which is `unsaved` and at the
/// declarations the text has, and the client is told, for that file, though nothing is collected
#[test]
fn an_unsaved_edit_of_a_collected_file_tells_the_client() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));

    server.open_text_document("project/tests/test_a.py", TEST_A, 1);
    server.change_text_document(
        "project/tests/test_a.py",
        vec![
            TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: format!("\n\n{TEST_A}"),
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

    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(alone["files"][0]["unsaved"], json!(true), "{alone:#}");
    assert_eq!(
        outline(&alone["files"][0]["tests"])[..2],
        ["function test_one @ 5", "function check_two @ -"],
        "{alone:#}"
    );
    assert_eq!(collections(&server), ["collect"]);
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
    // what the collection's output says is why there is none
    let output = collection_output(&mut server);
    assert_eq!(
        output,
        json!({
            "command": null,
            "cwd": server.file_path("project").as_str(),
            "exitCode": null,
            "durationMs": null,
            "startedAt": null,
            "output": format!("{}\n", read["collectionUnavailable"].as_str().unwrap_or_default()),
            "cut": false,
        })
    );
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

/// the tests read from the text of a module pytest fails to collect, as the checker proves it
/// does, are an error in place of the module's tests, and those of a class pytest fails to
/// collect an error in place of the class, after the rest, as pytest's collection has them. the
/// summary of each is its message, which is a line
#[test]
fn a_static_answer_gives_what_pytest_fails_to_collect_as_an_error() -> Result<()> {
    let mut server = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(
            SystemPath::new("project/tests/test_ids.py"),
            "import pytest\n\n\n@pytest.mark.parametrize(\"x\", [1, 2], ids=[\"a\"])\ndef test_ids(x):\n    pass\n\n\ndef test_plain():\n    pass\n",
        )?
        .with_file(
            SystemPath::new("project/tests/test_marked.py"),
            "import pytest\n\n\n@pytest.mark.usefixtures(\"tmp_path\")\n@pytest.fixture\ndef marked():\n    return 1\n\n\ndef test_plain():\n    pass\n",
        )?
        .with_file(
            SystemPath::new("project/tests/test_class.py"),
            "import pytest\n\n\n@pytest.mark.parametrize(\"x\", [1])\nclass TestUnused:\n    def test_ignores(self):\n        pass\n\n\nclass TestFine:\n    def test_fine(self):\n        pass\n\n\ndef test_plain():\n    pass\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    let all = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    let file = |name: &str| {
        all["files"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|file| file["uri"].as_str().is_some_and(|uri| uri.ends_with(name)))
            .cloned()
            .unwrap_or_default()
    };
    let ids_file = file("tests/test_ids.py");
    assert_eq!(
        ids_file["tests"],
        json!([{
            "kind": "error",
            "name": "test_ids.py",
            "message": "`ids` gives 1 id for 2 value sets",
            "summary": "`ids` gives 1 id for 2 value sets",
            "range": {"start": {"line": 3, "character": 42}, "end": {"line": 3, "character": 47}},
            "selectionRange": {"start": {"line": 3, "character": 42}, "end": {"line": 3, "character": 47}},
            "unittest": false,
            "children": [],
        }]),
        "{all:#}"
    );
    assert_eq!(
        outline(&file("tests/test_marked.py")["tests"]),
        ["error test_marked.py @ 3"],
        "{all:#}"
    );
    let class_file = file("tests/test_class.py");
    assert_eq!(
        outline(&class_file["tests"]),
        [
            "class TestFine @ 9",
            "  function TestFine::test_fine @ 10",
            "function test_plain @ 14",
            "error TestUnused @ 3",
        ],
        "{all:#}"
    );
    assert_eq!(
        class_file["tests"][2]["message"],
        "`test_ignores` uses no argument `x` to parametrize"
    );
    assert_eq!(
        class_file["tests"][2]["summary"],
        class_file["tests"][2]["message"]
    );

    let uri = server.file_uri("project/tests/test_ids.py");
    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(alone["files"][0]["tests"], ids_file["tests"], "{alone:#}");
    Ok(())
}

/// the tests read from the text of a module whose import pytest fails for a mark no marker is
/// registered for, under strict markers, are an error at the mark's name in place of the module's
/// tests
#[test]
fn a_static_answer_gives_a_module_an_unregistered_mark_fails_as_an_error() -> Result<()> {
    let mut server = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(
            SystemPath::new("project/pytest.ini"),
            "[pytest]\nstrict_markers = true\nmarkers =\n    slow: tests that take long\n",
        )?
        .with_file(
            SystemPath::new("project/tests/test_marks.py"),
            "import pytest\n\n\n@pytest.mark.slow\ndef test_slow():\n    pass\n\n\n@pytest.mark.slo\ndef test_typo():\n    pass\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    let uri = server.file_uri("project/tests/test_marks.py");
    let answer = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    let message = "`slo` is not a registered marker, which `strict_markers` refuses";
    assert_eq!(
        answer["files"][0]["tests"],
        json!([{
            "kind": "error",
            "name": "test_marks.py",
            "message": message,
            "summary": message,
            "range": {"start": {"line": 8, "character": 13}, "end": {"line": 8, "character": 16}},
            "selectionRange": {"start": {"line": 8, "character": 13}, "end": {"line": 8, "character": 16}},
            "unittest": false,
            "children": [],
        }]),
        "{answer:#}"
    );
    Ok(())
}

/// a whole-project answer read from the text leaves out a test module a run of pytest given no
/// path does not collect, outside `testpaths` or below a directory `norecursedirs` names, which a
/// request for the module alone still answers
#[test]
fn a_static_answer_leaves_out_what_a_run_does_not_collect() -> Result<()> {
    let mut server = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(
            SystemPath::new("project/pyproject.toml"),
            "[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\nnorecursedirs = [\"skipped\"]\n\n[tool.ty.environment]\npython = \"env\"\n",
        )?
        .with_file(
            SystemPath::new("project/other/test_other.py"),
            "def test_other():\n    pass\n",
        )?
        .with_file(
            SystemPath::new("project/tests/skipped/test_skipped.py"),
            "def test_skipped():\n    pass\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    let all = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    let uris: Vec<&str> = all["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["uri"].as_str())
        .collect();
    assert_eq!(uris.len(), 1, "{all:#}");
    assert!(uris[0].ends_with("tests/test_a.py"), "{all:#}");

    for path in [
        "project/other/test_other.py",
        "project/tests/skipped/test_skipped.py",
    ] {
        let uri = server.file_uri(path);
        let alone = server
            .send_request_await::<TestItems>(json!({ "uri": uri }))
            .expect("an answer");
        assert_eq!(
            alone["files"][0]["tests"].as_array().map(Vec::len),
            Some(1),
            "{alone:#}"
        );
    }
    Ok(())
}

/// the uris of the files of a whole-project answer read from the text
fn static_uris(server: &mut TestServer) -> Vec<String> {
    let all = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    all["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["uri"].as_str().map(str::to_owned))
        .collect()
}

/// a class pytest fails to collect inside a class it collects is an error named by the class, in
/// the class around it after the tests that class keeps
#[test]
fn a_static_answer_gives_a_nested_class_pytest_fails_to_collect_as_an_error() -> Result<()> {
    let mut server = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(
            SystemPath::new("project/tests/test_nested.py"),
            "import pytest\n\n\nclass TestOuter:\n    def test_outer(self):\n        pass\n\n    class TestInner:\n        @pytest.mark.parametrize(\"x\", [1, 2], ids=[\"a\"])\n        def test_inner(self, x):\n            pass\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    let uri = server.file_uri("project/tests/test_nested.py");
    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(
        outline(&alone["files"][0]["tests"]),
        [
            "class TestOuter @ 3",
            "  function TestOuter::test_outer @ 4",
            "  error TestInner @ 8",
        ],
        "{alone:#}"
    );
    Ok(())
}

/// the run whose tests a whole-project answer read from the text lists is made from the project's
/// root, as the collection is, so a configuration above it has its `testpaths` unused
#[test]
fn a_static_answer_runs_from_the_project_s_root() -> Result<()> {
    let mut server = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(
            SystemPath::new("project/pyproject.toml"),
            "[tool.ty.environment]\npython = \"env\"\n",
        )?
        .with_file(
            SystemPath::new("pytest.ini"),
            "[pytest]\ntestpaths = elsewhere\n",
        )?
        .with_file(
            SystemPath::new("elsewhere/test_elsewhere.py"),
            "def test_elsewhere():\n    pass\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    let uris = static_uris(&mut server);
    assert!(
        uris.iter()
            .any(|uri| uri.ends_with("project/tests/test_a.py")),
        "{uris:#?}"
    );
    Ok(())
}

/// a test module a run reaches through a symbolic link below `testpaths` is listed
#[test]
fn a_static_answer_follows_a_symbolic_link() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(
            SystemPath::new("project/pyproject.toml"),
            "[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\n\n[tool.ty.environment]\npython = \"env\"\n",
        )?
        .with_file(
            SystemPath::new("project/shared/test_shared.py"),
            "def test_shared():\n    pass\n",
        )?;
    std::os::unix::fs::symlink(
        "../shared",
        builder
            .file_path(SystemPath::new("project/tests/linked"))
            .as_std_path(),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let uris = static_uris(&mut server);
    assert!(
        uris.iter().any(|uri| uri.ends_with("test_shared.py")),
        "{uris:#?}"
    );
    Ok(())
}

/// a whole-project answer read from the text leaves out a test module a `conftest.py`'s
/// `collect_ignore` lists, which a request for the module alone still answers, but for one below a
/// `conftest.py` nearer it that binds `collect_ignore` again, which pytest reads in its place
#[test]
fn a_static_answer_leaves_out_what_collect_ignore_lists() -> Result<()> {
    let mut server = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(
            SystemPath::new("project/tests/conftest.py"),
            "collect_ignore = [\"test_ignored.py\", \"sub/test_kept.py\"]\n",
        )?
        .with_file(
            SystemPath::new("project/tests/test_ignored.py"),
            "def test_ignored():\n    pass\n",
        )?
        .with_file(
            SystemPath::new("project/tests/sub/conftest.py"),
            "collect_ignore = []\n",
        )?
        .with_file(
            SystemPath::new("project/tests/sub/test_kept.py"),
            "def test_kept():\n    pass\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    let uris = static_uris(&mut server);
    assert!(
        !uris.iter().any(|uri| uri.ends_with("test_ignored.py")),
        "{uris:#?}"
    );
    assert!(
        uris.iter().any(|uri| uri.ends_with("sub/test_kept.py")),
        "{uris:#?}"
    );
    let uri = server.file_uri("project/tests/test_ignored.py");
    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(
        outline(&alone["files"][0]["tests"]),
        ["function test_ignored @ 0"],
        "{alone:#}"
    );
    Ok(())
}

/// writes `content` to `path`, below the test's directory
fn write(builder: &TestServerBuilder, path: &str, content: &Value) -> Result<()> {
    std::fs::write(
        builder.file_path(SystemPath::new(path)).as_std_path(),
        content.to_string(),
    )?;
    Ok(())
}

/// waits for the file at `path` to exist, and reads it
fn wait_for(server: &TestServer, path: &str) -> String {
    let path = server.file_path(path);
    let started = std::time::Instant::now();
    loop {
        if let Ok(text) = std::fs::read_to_string(path.as_std_path())
            && !text.is_empty()
        {
            return text.trim().to_owned();
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{path} never came"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// whether the process `pid` is running, waiting a while for it to end
fn still_running(pid: &str) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        let running = std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !running {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// every collection is of the whole project: a save of a file whose tests another file imports
/// changes the tests of both, and the client is told to ask about the whole project again
#[test]
fn a_save_collects_the_files_that_import_the_file_saved() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(
        SystemPath::new("project/tests/test_b.py"),
        "from test_a import TestGroup\n",
    )?;
    let a = path(&builder, "project/tests/test_a.py");
    let b = path(&builder, "project/tests/test_b.py");
    // pytest has `test_b.py`'s class, which it imports, at no line of `test_b.py`
    let group = |file: &str, method: &str| {
        let (class, test) = if file == a {
            (json!(20), json!(21))
        } else {
            (Value::Null, Value::Null)
        };
        json!({"path": file, "id": format!("TestGroup::{method}"), "name": method, "parents": [{"id": "TestGroup", "name": "TestGroup", "line": class}], "line": test, "unittest": false})
    };
    write(
        &builder,
        "by/answer.json",
        &json!({"items": [group(&a, "test_method"), group(&b, "test_method")], "errors": []}),
    )?;
    write(
        &builder,
        "by/answer.2.json",
        &json!({"items": [group(&a, "test_renamed"), group(&b, "test_renamed")], "errors": []}),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));

    let renamed = TEST_A.replace("test_method", "test_renamed");
    server.write_file("project/tests/test_a.py", &renamed)?;
    server.open_text_document("project/tests/test_a.py", &renamed, 1);
    server.save_text_document("project/tests/test_a.py");
    // the collection coming, and then come
    whole_project_news(&mut server);
    whole_project_news(&mut server);

    let all = settled(&mut server, &json!({}));
    let tests: Vec<Vec<String>> = all["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|file| ids(&file["tests"]))
        .collect();
    assert_eq!(
        tests,
        [
            ["class TestGroup", "  function TestGroup::test_renamed"],
            ["class TestGroup", "  function TestGroup::test_renamed"],
        ],
        "{all:#}"
    );
    // the news of the file open in the client, `unsaved` until the collection came, which is
    // looked at a debounce after the last change
    drain_news(&mut server);
    Ok(())
}

/// before the first collection has finished, every file is read from the text, and the answer
/// says one is coming. the client is told once it has come
#[test]
fn before_the_first_collection_the_tests_are_read_from_the_text() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(SystemPath::new("by/hold"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let read = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(read["collecting"], json!(true), "{read:#}");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    assert_eq!(
        ids(&read["files"][0]["tests"])[1],
        "function test_deselected",
        "{read:#}"
    );
    let uri = server.file_uri("project/tests/test_a.py");
    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(alone["collecting"], json!(true), "{alone:#}");
    assert_eq!(alone["files"][0]["source"], "static", "{alone:#}");

    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    server.await_notification::<TestItemsChanged>();
    let collected = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(collected["collecting"], json!(false), "{collected:#}");
    assert_eq!(collected["files"][0]["source"], "pytest", "{collected:#}");
    Ok(())
}

/// a module of the project changed on disk, one pytest collected nothing from among them,
/// collects the project again: a fix that makes a module pass `by check` lets pytest collect
#[test]
fn a_module_changed_on_disk_collects_the_project_again() -> Result<()> {
    let builder = builder(
        &json!({"unavailable": "a `.by` module of the project does not pass `by check`"}),
        None,
    )?
    .with_file(
        SystemPath::new("project/src/helpers.by"),
        "let x: int = ''\n",
    )?;
    let answer = collected(&builder);
    write(&builder, "by/answer.2.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let unavailable = settled(&mut server, &json!({}));
    assert!(
        unavailable["collectionUnavailable"].is_string(),
        "{unavailable:#}"
    );

    server.write_file("project/src/helpers.by", "let x: int = 1\n")?;
    server.did_change_watched_file("project/src/helpers.by", lsp_types::FileChangeType::Changed);
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the tests changed");
    let all = settled(&mut server, &json!({}));
    assert_eq!(all.get("collectionUnavailable"), None, "{all:#}");
    assert_eq!(all["files"][0]["source"], "pytest", "{all:#}");
    assert_eq!(collections(&server), ["collect", "collect"]);
    Ok(())
}

const DECLARED_TWICE: &str = "\
import os

import pytest

try:
    import json

    def test_dumps():
        pass
except ImportError:
    def test_dumps():
        pytest.skip(\"no json\")


class TestK:
    def test_m(self):
        pass


def _other(self):
    pass


TestK.test_m = _other

if not os.environ.get(\"NEVER_SET\"):
    @pytest.mark.parametrize(\"x\", [10, 20])
    def test_q(x):
        pass
else:
    @pytest.mark.parametrize(\"x\", [30, 10])
    def test_q(x):
        pass
";

/// a class or a test is at the declaration that starts on the line pytest has it at, whatever
/// else the text declares under its name, and the cases of a test at the parameter sets the text
/// has for that declaration, which here it has none of
#[test]
fn an_item_is_at_the_declaration_pytest_has_it_at() -> Result<()> {
    let builder = builder(&json!({}), None)?
        .with_file(SystemPath::new("project/tests/test_a.py"), DECLARED_TWICE)?;
    let file = path(&builder, "project/tests/test_a.py");
    let case = |id: &str| json!({"path": file, "id": id, "name": id, "parents": [], "line": 26, "unittest": false, "function": "test_q", "functionId": "test_q"});
    write(
        &builder,
        "by/answer.json",
        &json!({
            "items": [
                {"path": file, "id": "test_dumps", "name": "test_dumps", "parents": [], "line": 7, "unittest": false},
                {"path": file, "id": "TestK::test_m", "name": "test_m", "parents": [{"id": "TestK", "name": "TestK", "line": 14}], "line": 19, "unittest": false},
                case("test_q[10]"),
                case("test_q[20]"),
            ],
            "errors": [],
        }),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let all = settled(&mut server, &json!({}));
    assert_eq!(
        outline(&all["files"][0]["tests"]),
        [
            "function test_dumps @ 7",
            "class TestK @ 14",
            "  function TestK::test_m @ 19",
            "function test_q @ 26",
            "  case test_q[10] @ -",
            "  case test_q[20] @ -",
        ],
        "{all:#}"
    );
    Ok(())
}

/// a case is at the parameter set the collection says it came from, the element of the argument
/// of the call it names, though a `pytest_generate_tests` hook leaves the text with no cases of its
/// own to read. a case it says no such thing of, one whose call is not in the text, and one whose
/// call the text gives other arguments than the mark was made with, is at none
#[test]
fn a_case_is_at_the_parameter_set_pytest_says_it_came_from() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(
        SystemPath::new("project/conftest.py"),
        "def pytest_generate_tests(metafunc):\n    \
             if \"n\" in metafunc.fixturenames:\n        \
                 metafunc.parametrize(\"n\", [1, 2])\n",
    )?;
    let file = path(&builder, "project/tests/test_a.py");
    let case = |id: &str, parameter_set: Value| json!({"path": file, "id": id, "name": id, "parents": [], "line": 15, "unittest": false, "function": "test_cases", "functionId": "test_cases", "parameterSet": parameter_set});
    // `pytest.mark.parametrize("x", [1, 2])`, on the 16th line from its second column
    let written = |index: usize, call: [u32; 4]| json!({"index": index, "call": call, "positional": 2, "keywords": [], "argument": 1});
    write(
        &builder,
        "by/answer.json",
        &json!({
            "items": [
                case("test_cases[2]", written(1, [16, 1, 16, 37])),
                case("test_cases[1]", written(0, [16, 1, 16, 37])),
                case("test_cases[hooked]", Value::Null),
                case("test_cases[elsewhere]", written(0, [16, 2, 16, 37])),
                case("test_cases[by name]", json!({"index": 0, "call": [16, 1, 16, 37], "positional": 2, "keywords": [], "argument": "argvalues"})),
                case("test_cases[shifted]", json!({"index": 0, "call": [16, 1, 16, 37], "positional": 3, "keywords": [], "argument": 1})),
                case("test_cases[named]", json!({"index": 0, "call": [16, 1, 16, 37], "positional": 2, "keywords": ["ids"], "argument": 1})),
            ],
            "errors": [],
        }),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let uri = server.file_uri("project/tests/test_a.py");
    let read = server
        .send_request_await::<TestItems>(json!({ "uri": uri, "testCollection": "static" }))
        .expect("an answer");
    let test_cases = read["files"][0]["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|test| test["id"] == "test_cases")
        .expect("the test read from the text");
    assert_eq!(test_cases["children"], json!([]), "{read:#}");

    let all = settled(&mut server, &json!({}));
    let cases = &all["files"][0]["tests"][0];
    assert_eq!(
        outline(&json!([cases])),
        [
            "function test_cases @ 15",
            "  case test_cases[2] @ 15",
            "  case test_cases[1] @ 15",
            "  case test_cases[hooked] @ -",
            "  case test_cases[elsewhere] @ -",
            "  case test_cases[by name] @ -",
            "  case test_cases[shifted] @ -",
            "  case test_cases[named] @ -",
        ],
        "{all:#}"
    );
    let range = |case: usize| {
        let range = &cases["children"][case]["range"];
        (
            range["start"]["character"].clone(),
            range["end"]["character"].clone(),
        )
    };
    assert_eq!(range(0), (json!(34), json!(35)), "{all:#}");
    assert_eq!(range(1), (json!(31), json!(32)), "{all:#}");
    Ok(())
}

/// an error pytest raised as it applied a `parametrize` mark is at the call the collection says
/// made the mark, where the text has that call there, given the arguments the mark was made with,
/// and otherwise at the line it was raised at, where there is one. once the text differs from what
/// pytest collected from, it is at none
#[test]
fn an_error_of_a_parametrize_mark_is_at_the_mark() -> Result<()> {
    const MARKED: &str =
        "import pytest\n\n\n@pytest.mark.parametrize(\"x\", [1])\ndef test_c():\n    pass\n";
    let builder = builder(&json!({}), None)?
        .with_file(SystemPath::new("project/tests/test_mark.py"), MARKED)?
        .with_file(SystemPath::new("project/tests/test_moved.py"), MARKED)?
        .with_file(SystemPath::new("project/tests/test_shifted.py"), MARKED)?;
    // `pytest.mark.parametrize("x", [1])`, on the 4th line from its second column
    let error = |file: &str, line: Value, mark: Value| {
        json!({
            "path": path(&builder, file),
            "name": file.rsplit('/').next(),
            "message": "In test_c: function uses no argument 'x'",
            "summary": "Failed: In test_c: function uses no argument 'x'",
            "line": line,
            "mark": mark,
        })
    };
    write(
        &builder,
        "by/answer.json",
        &json!({
            "items": [],
            "errors": [
                error(
                    "project/tests/test_mark.py",
                    Value::Null,
                    json!({"call": [4, 1, 4, 34], "positional": 2, "keywords": []}),
                ),
                error(
                    "project/tests/test_moved.py",
                    json!(1),
                    json!({"call": [4, 2, 4, 34], "positional": 2, "keywords": []}),
                ),
                error(
                    "project/tests/test_shifted.py",
                    Value::Null,
                    json!({"call": [4, 1, 4, 34], "positional": 2, "keywords": ["ids"]}),
                ),
            ],
        }),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let all = settled(&mut server, &json!({}));
    let error = |answer: &Value, name: &str| {
        answer["files"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|file| file["uri"].as_str().is_some_and(|uri| uri.ends_with(name)))
            .map(|file| file["tests"][0].clone())
            .unwrap_or_default()
    };
    let range = |line: u32, start: u32, end_line: u32, end: u32| json!({"start": {"line": line, "character": start}, "end": {"line": end_line, "character": end}});
    for (name, at) in [
        ("tests/test_mark.py", Some(range(3, 1, 3, 34))),
        ("tests/test_moved.py", Some(range(1, 0, 2, 0))),
        ("tests/test_shifted.py", None),
    ] {
        let error = error(&all, name);
        assert_eq!(error["kind"], "error", "{name}: {all:#}");
        assert_eq!(error.get("range"), at.as_ref(), "{name}: {all:#}");
        assert_eq!(error.get("selectionRange"), at.as_ref(), "{name}: {all:#}");
    }

    server.open_text_document("project/tests/test_mark.py", format!("\n{MARKED}"), 1);
    let uri = server.file_uri("project/tests/test_mark.py");
    let edited = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(edited["files"][0]["unsaved"], json!(true), "{edited:#}");
    assert_eq!(
        edited["files"][0]["tests"][0]["kind"], "error",
        "{edited:#}"
    );
    assert_eq!(
        edited["files"][0]["tests"][0].get("range"),
        None,
        "{edited:#}"
    );
    // the news of the edit, which is looked at a debounce after it
    drain_news(&mut server);
    Ok(())
}

/// a workspace opened through a symbolic link: pytest reports the paths with the link resolved,
/// and each file is the workspace's own, which a request for it finds
#[test]
fn a_workspace_opened_through_a_link_finds_its_tests() -> Result<()> {
    let context = TestServerBuilder::new()?;
    let project = context.file_path(SystemPath::new("project"));
    std::fs::create_dir_all(project.as_std_path())?;
    std::os::unix::fs::symlink(
        project.as_std_path(),
        context.file_path(SystemPath::new("link")).as_std_path(),
    )?;
    let builder = stand_in(
        context.with_workspace(SystemPath::new("link"), None)?,
        &json!({}),
        None,
    )?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let uri = server.file_uri("link/tests/test_a.py");
    let all = settled(&mut server, &json!({}));
    let uris: Vec<&str> = all["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|file| file["source"] == "pytest")
        .filter_map(|file| file["uri"].as_str())
        .collect();
    assert!(uris.contains(&uri.as_str()), "{all:#}");
    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(alone["files"][0]["source"], "pytest", "{alone:#}");
    assert_eq!(
        ids(&alone["files"][0]["tests"])[0],
        "function test_one",
        "{alone:#}"
    );
    Ok(())
}

/// a collection a later one replaces ends at once, with every process it started, and so does
/// the one running when the server ends
#[test]
fn a_collection_ends_with_every_process_it_started() -> Result<()> {
    let builder = builder(&json!({}), None)?
        .with_file(SystemPath::new("by/hold"), "")?
        .with_file(SystemPath::new("by/spawn"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    let first = wait_for(&server, "by/spawned.1");

    server.save_text_document("project/tests/test_a.py");
    let second = wait_for(&server, "by/spawned.2");
    assert!(!still_running(&first), "the replaced collection's process");

    drop(server);
    assert!(!still_running(&second), "the process of the one running");
    Ok(())
}

/// a process a collection started that outlives it neither holds up what it collected nor goes
/// on running
#[test]
fn a_process_a_collection_leaves_running_ends_with_it() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(SystemPath::new("by/spawn"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();

    let all = settled(&mut server, &json!({}));
    assert_eq!(all["files"][0]["source"], "pytest", "{all:#}");
    let left = wait_for(&server, "by/spawned.1");
    assert!(!still_running(&left));
    Ok(())
}

/// waits until the stand-in has run `count` collections and no collection is coming
fn until_collected(server: &mut TestServer, count: usize) {
    let started = std::time::Instant::now();
    loop {
        let answer = server
            .send_request_await::<TestItems>(json!({}))
            .expect("an answer");
        if collections(server).len() >= count && answer["collecting"] == json!(false) {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{count} collections never came: {:?}",
            collections(server)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// a collection that writes a module of the project, as a `conftest` generating it does each
/// time it is imported, asks for one more collection, and the one after it, writing the same
/// text, asks for none
#[test]
fn a_collection_that_writes_the_same_module_again_settles() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(SystemPath::new("by/generate"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));

    // each collection's write, as the client's watcher reports it
    for count in [2, 2, 2] {
        server.did_change_watched_file("project/gen_cases.py", lsp_types::FileChangeType::Changed);
        std::thread::sleep(test_collection_debounce());
        until_collected(&mut server, count);
    }
    assert_eq!(collections(&server), ["collect", "collect"]);
    drain_news(&mut server);
    Ok(())
}

/// a directory added asks for a collection only if it still holds a module of the project once
/// the collection is due: one a `conftest` makes and removes as it is imported asks for none
#[test]
fn a_directory_added_and_removed_asks_for_no_collection() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));

    let scratch = server.file_path("project/scratch");
    std::fs::create_dir(scratch.as_std_path())?;
    server.did_change_watched_file("project/scratch", lsp_types::FileChangeType::Created);
    // answered after the server took the change, while the directory was there
    server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    std::fs::remove_dir(scratch.as_std_path())?;
    std::thread::sleep(test_collection_debounce());
    until_collected(&mut server, 1);
    assert_eq!(collections(&server), ["collect"]);

    let tests = server.file_path("project/more");
    std::fs::create_dir(tests.as_std_path())?;
    std::fs::write(
        tests.join("test_more.py").as_std_path(),
        "def test_more():\n    pass\n",
    )?;
    server.did_change_watched_file("project/more", lsp_types::FileChangeType::Created);
    std::thread::sleep(test_collection_debounce());
    until_collected(&mut server, 2);
    assert_eq!(collections(&server), ["collect", "collect"]);
    drain_news(&mut server);
    Ok(())
}

/// a request that answered a collection was coming is told once it has come, of the whole
/// project, though the collection changed the tests of another file than the one it asked about
#[test]
fn the_news_a_request_waited_for_is_of_the_whole_project() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(
        SystemPath::new("project/tests/test_b.py"),
        "def test_b():\n    pass\n",
    )?;
    let a = path(&builder, "project/tests/test_a.py");
    let b = path(&builder, "project/tests/test_b.py");
    let item = |file: &str, test: &str, line: u32| json!({"path": file, "id": test, "name": test, "parents": [], "line": line, "unittest": false});
    write(
        &builder,
        "by/answer.json",
        &json!({"items": [item(&a, "test_one", 3), item(&b, "test_b", 0)], "errors": []}),
    )?;
    write(
        &builder,
        "by/answer.2.json",
        &json!({"items": [item(&a, "test_one", 3), item(&b, "test_b", 0), item(&b, "test_b2", 4)], "errors": []}),
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));

    std::fs::write(server.file_path("by/hold").as_std_path(), "")?;
    server.write_file(
        "project/tests/test_b.py",
        "def test_b():\n    pass\n\n\ndef test_b2():\n    pass\n",
    )?;
    server.did_change_watched_file(
        "project/tests/test_b.py",
        lsp_types::FileChangeType::Changed,
    );
    let coming = server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told a collection is coming");
    assert_eq!(coming, json!({}));
    let uri = server.file_uri("project/tests/test_a.py");
    let started = std::time::Instant::now();
    loop {
        let alone = server
            .send_request_await::<TestItems>(json!({ "uri": uri }))
            .expect("an answer");
        if alone["collecting"] == json!(true) && collections(&server).len() == 2 {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "{alone:#}");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    whole_project_news(&mut server);
    Ok(())
}

/// a request for one file answers it from where it asks and moves nothing: one for the text
/// leaves every collection as it is. one for pytest's collection in a session that reads the
/// text has the project collected, as a whole-project request would, and the session collects
/// from then on
#[test]
fn a_request_for_one_file_moves_the_session_only_to_a_collection() -> Result<()> {
    let mut server = builder_pytest_setting_static_request()?;
    settled(&mut server, &json!({}));
    let uri = server.file_uri("project/tests/test_a.py");
    let read = server
        .send_request_await::<TestItems>(json!({ "uri": uri, "testCollection": "static" }))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    let all = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(all["collecting"], json!(false), "{all:#}");
    assert_eq!(all["files"][0]["source"], "pytest", "{all:#}");
    assert_eq!(collections(&server), ["collect"]);
    drop(server);

    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let uri = server.file_uri("project/tests/test_a.py");
    let alone = settled(
        &mut server,
        &json!({ "uri": uri, "testCollection": "pytest" }),
    );
    assert_eq!(alone["files"][0]["source"], "pytest", "{alone:#}");
    let alone = server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    assert_eq!(alone["files"][0]["source"], "pytest", "{alone:#}");
    assert_eq!(collections(&server), ["collect"]);
    Ok(())
}

/// a collection a request asks for, as one taking the tests to pytest's collection does, is told
/// of by the answer, which says it is coming. the client is told of it only for a project the
/// answer is not of, after the answer, as a request for one file takes every project to pytest's
/// collection
#[test]
fn a_collection_a_request_asks_for_is_told_of_by_its_answer() -> Result<()> {
    let builder = builder(
        &json!({"items": [], "errors": []}),
        Some(json!({"testCollection": "static"})),
    )?
    .with_workspace(SystemPath::new("other"), None)?
    .with_file(
        SystemPath::new("other/pyproject.toml"),
        "[tool.pytest.ini_options]\n\n[tool.ty.environment]\npython = \"../project/env\"\n",
    )?
    .with_file(
        SystemPath::new("other/tests/test_b.py"),
        "def test_b():\n    pass\n",
    )?
    .with_file(SystemPath::new("by/hold"), "")?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");

    let every = server
        .send_request_await::<TestItems>(json!({ "testCollection": "pytest" }))
        .expect("an answer");
    assert_eq!(every["collecting"], json!(true), "{every:#}");
    no_news(&mut server);
    server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("an answer");
    drain_news(&mut server);

    let uri = server.file_uri("project/tests/test_a.py");
    let before = server.arrivals().len();
    let id = server.send_request::<TestItems>(json!({ "uri": uri, "testCollection": "pytest" }));
    let alone = server.await_response::<TestItems>(&id).expect("an answer");
    assert_eq!(alone["collecting"], json!(true), "{alone:#}");
    let told = server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the other project is collecting");
    assert_eq!(told, json!({}));
    no_news(&mut server);
    let news = Arrival::Notification(TestItemsChanged::METHOD.as_str().to_owned());
    let arrivals: Vec<&Arrival> = server.arrivals()[before..]
        .iter()
        .filter(|arrival| **arrival == news || **arrival == Arrival::Response(id.clone()))
        .collect();
    assert_eq!(
        arrivals,
        [&Arrival::Response(id.clone()), &news],
        "{arrivals:?}"
    );

    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    settled(&mut server, &json!({}));
    drain_news(&mut server);
    Ok(())
}

/// the client is told a collection a request ends will not come after the response to that
/// request
#[test]
fn the_news_follows_the_response_to_the_request_that_caused_it() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(SystemPath::new("by/hold"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let coming = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(coming["collecting"], json!(true), "{coming:#}");

    let id = server.send_request::<TestItems>(json!({ "testCollection": "static" }));
    server.await_response::<TestItems>(&id).expect("an answer");
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the collection will not come");
    let told = Arrival::Notification(TestItemsChanged::METHOD.as_str().to_owned());
    let arrivals = server.arrivals();
    let answered = arrivals
        .iter()
        .position(|arrival| *arrival == Arrival::Response(id.clone()));
    let first_told = arrivals.iter().position(|arrival| *arrival == told);
    assert!(
        answered.is_some_and(|answered| first_told.is_some_and(|told| told > answered)),
        "{arrivals:?}"
    );
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    Ok(())
}

/// changes the whole text of `path`, open in `server`, to `text`, as the client's edit `version`
fn edit(server: &mut TestServer, path: &str, text: &str, version: i32) {
    server.change_text_document(
        path,
        vec![
            TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: text.to_owned(),
                },
            ),
        ],
        version,
    );
}

/// takes every `by/testItemsChanged` the server sends until it has sent none for a while
fn drain_news(server: &mut TestServer) {
    while server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_millis(700)))
        .is_ok()
    {}
}

/// asks about `uri` alone until the stand-in has run `count` collections and no collection is
/// coming
fn until_collected_asking_about(server: &mut TestServer, uri: &Uri, count: usize) {
    let started = std::time::Instant::now();
    loop {
        let answer = server
            .send_request_await::<TestItems>(json!({ "uri": uri }))
            .expect("an answer");
        if collections(server).len() >= count && answer["collecting"] == json!(false) {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{count} collections never came"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// an edit of a file pytest collected is told of whichever collection finished before it: one the
/// client asked about one file of only, and one that finished between the edit and the look at
/// it, though neither changed what was collected
#[test]
fn an_edit_is_told_of_after_any_collection() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));
    let uri = server.file_uri("project/tests/test_a.py");
    server.open_text_document("project/tests/test_a.py", TEST_A, 1);

    server.save_text_document("project/tests/test_a.py");
    until_collected_asking_about(&mut server, &uri, 2);
    drain_news(&mut server);
    edit(
        &mut server,
        "project/tests/test_a.py",
        &format!("\n{TEST_A}"),
        2,
    );
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told of the edit after a collection it asked about one file of");

    std::fs::write(server.file_path("by/hold").as_std_path(), "")?;
    server.save_text_document("project/tests/test_a.py");
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told a collection is coming");
    let started = std::time::Instant::now();
    while collections(&server).len() < 3 {
        assert!(started.elapsed() < Duration::from_secs(30), "no collection");
        std::thread::sleep(Duration::from_millis(20));
    }
    edit(
        &mut server,
        "project/tests/test_a.py",
        &format!("\n\n{TEST_A}"),
        3,
    );
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told of the edit a collection finished after");
    drain_news(&mut server);
    Ok(())
}

/// an edit right after the client's first answer, of one file, is told of
#[test]
fn an_edit_right_after_a_first_answer_of_one_file_is_told_of() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server.open_text_document("project/tests/test_a.py", TEST_A, 1);
    let uri = server.file_uri("project/tests/test_a.py");
    server
        .send_request_await::<TestItems>(json!({ "uri": uri }))
        .expect("an answer");
    edit(
        &mut server,
        "project/tests/test_a.py",
        &format!("{TEST_A}\n\ndef test_added():\n    pass\n"),
        2,
    );
    let changed = server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told of the edit");
    assert_eq!(changed, json!({ "uri": uri.as_str() }));
    Ok(())
}

/// longer than the server waits after a change before it collects
fn test_collection_debounce() -> Duration {
    Duration::from_millis(600)
}

/// `by/testCollectionOutput` is what the last collection wrote on its standard output and error,
/// in the order it wrote it, with the command the server ran, where, how it ended, how long it
/// took and when it started
#[test]
fn the_collection_output_is_what_it_wrote_in_order() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(
        SystemPath::new("by/speak"),
        "echo one\necho two >&2\necho three\necho four >&2\n",
    )?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));

    let output = collection_output(&mut server);
    assert_eq!(output["output"], "one\ntwo\nthree\nfour\n", "{output:#}");
    assert_eq!(output["cut"], false);
    assert_eq!(output["exitCode"], 0);
    assert_eq!(output["cwd"], server.file_path("project").as_str());
    assert!(output["durationMs"].is_u64(), "{output:#}");
    let started = output["startedAt"].as_str().unwrap_or_default();
    assert!(
        started.parse::<jiff::Timestamp>().is_ok(),
        "not rfc 3339: {output:#}"
    );
    let command: Vec<&str> = output["command"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(command.first(), Some(&server.file_path("by/by").as_str()));
    assert_eq!(command.get(1..3), Some(&["collect-tests", "--out"][..]));
    assert_eq!(command.get(4), Some(&"--until-stdin-closes"));
    Ok(())
}

/// the collection is told the source roots the editor named for the project, as `--source-root`,
/// so that pytest imports from them what the server resolves from them, and each once, from a
/// client that answers `workspace/configuration` and from one that sends its options only as it
/// initializes
#[test]
fn the_collection_is_given_the_source_roots() -> Result<()> {
    for workspace_configuration in [true, false] {
        let builder = builder(&json!({}), Some(json!({ "sourceRoots": ["lib"] })))?
            .enable_workspace_configuration(workspace_configuration)
            .with_file(SystemPath::new("project/lib/helper.py"), "")?;
        let answer = collected(&builder);
        write(&builder, "by/answer.json", &answer)?;
        let mut server = builder.build();
        // a client without `workspace/configuration` is never asked for it
        if workspace_configuration {
            server = server.wait_until_workspaces_are_initialized();
        }
        settled(&mut server, &json!({}));

        let output = collection_output(&mut server);
        let command: Vec<&str> = output["command"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let lib = server.file_path("project/lib");
        assert_eq!(
            command
                .windows(2)
                .filter(|pair| *pair == ["--source-root", lib.as_str()])
                .count(),
            1,
            "{workspace_configuration}: {output:#}"
        );
    }
    Ok(())
}

/// before any collection has finished, `by/testCollectionOutput` answers `null`, and after a
/// collection that found nothing to collect it answers what that one wrote
#[test]
fn the_collection_output_is_null_before_any_collection() -> Result<()> {
    let builder = builder(
        &json!({ "unavailable": "pytest stopped before it collected anything: unrecognized arguments: --nope" }),
        None,
    )?
    .with_file(SystemPath::new("by/hold"), "")?
    .with_file(
        SystemPath::new("by/speak"),
        "echo 'ERROR: usage: pytest [options] [file_or_dir] [file_or_dir] [...]' >&2\n\
         echo 'pytest: error: unrecognized arguments: --nope' >&2\n",
    )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let coming = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(coming["collecting"], json!(true), "{coming:#}");
    assert_eq!(collection_output(&mut server), Value::Null);

    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    server.await_notification::<TestItemsChanged>();
    let all = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert!(all["collectionUnavailable"].is_string(), "{all:#}");
    let output = collection_output(&mut server);
    assert_eq!(
        output["output"],
        "ERROR: usage: pytest [options] [file_or_dir] [file_or_dir] [...]\n\
         pytest: error: unrecognized arguments: --nope\n",
        "{output:#}"
    );
    Ok(())
}

/// each project's collection wrote what it wrote: the client names the project by a file or a
/// directory of it, the first project is the one without, and a file of no project has none
#[test]
fn the_collection_output_is_of_the_project_named() -> Result<()> {
    let builder = builder(&json!({"items": [], "errors": []}), None)?
        .with_workspace(SystemPath::new("other"), None)?
        .with_file(
            SystemPath::new("other/pyproject.toml"),
            "[tool.pytest.ini_options]\n\n[tool.ty.environment]\npython = \"../project/env\"\n",
        )?
        .with_file(
            SystemPath::new("other/tests/test_b.py"),
            "def test_b():\n    pass\n",
        )?
        .with_file(SystemPath::new("by/hold"), "")?
        .with_file(
            SystemPath::new("by/speak"),
            "echo \"collected $(basename \"$PWD\")\"\n",
        )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let project = server.file_uri("project/tests/test_a.py");
    let other = server.file_uri("other");
    let outside = server.file_uri("by/by");
    let coming = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(coming["collecting"], json!(true), "{coming:#}");
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;

    let mut outputs = (Value::Null, Value::Null);
    for _ in 0..200 {
        outputs = (
            collection_output_of(&mut server, &project),
            collection_output_of(&mut server, &other),
        );
        if !outputs.0.is_null() && !outputs.1.is_null() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(outputs.0["output"], "collected project\n", "{outputs:#?}");
    assert_eq!(outputs.1["output"], "collected other\n", "{outputs:#?}");
    // the roots sort as `other` before `project`
    assert_eq!(collection_output(&mut server), outputs.1);
    assert_eq!(collection_output_of(&mut server, &outside), Value::Null);
    while server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_millis(500)))
        .is_ok()
    {}
    Ok(())
}

/// of more than the server keeps of a collection's output, the first 16 KiB and the last 240 KiB
/// are kept, with a line between them saying how many bytes were cut
#[test]
fn the_collection_output_keeps_its_start_and_its_end() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(
        SystemPath::new("by/speak"),
        "echo first\nhead -c 400000 /dev/zero | tr '\\0' 'x'\necho\necho last\n",
    )?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));

    let output = collection_output(&mut server);
    assert_eq!(output["cut"], true, "{output:#}");
    let text = output["output"].as_str().unwrap_or_default();
    let written = "first\n".len() + 400_000 + "\nlast\n".len();
    let cut = written - 16 * 1024 - 240 * 1024;
    let head = format!("first\n{}", "x".repeat(16 * 1024 - "first\n".len()));
    let tail = format!("{}\nlast\n", "x".repeat(240 * 1024 - "\nlast\n".len()));
    assert_eq!(text, format!("{head}\n… {cut} bytes cut …\n{tail}"));
    Ok(())
}

/// a collection that changes nothing still tells the client it has ended, so that a client that
/// was told one was coming, by any answer, sees it end
#[test]
fn a_collection_that_changes_nothing_tells_the_client_it_ended() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));
    drain_news(&mut server);

    server.save_text_document("project/tests/test_a.py");
    for told in ["is coming", "ended"] {
        let told = server
            .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
            .unwrap_or_else(|error| panic!("the client is told the collection {told}: {error:?}"));
        assert_eq!(told, json!({}));
    }
    assert_eq!(collections(&server), ["collect", "collect"]);
    Ok(())
}

/// waits for the client to be told the tests may have changed, and asks about every file again,
/// as a client that asks each time it is told does: says whether the answer has `collecting`
fn answer_news(server: &mut TestServer) -> bool {
    let told = server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the tests may have changed");
    assert_eq!(told, json!({}), "news of the whole project");
    let answer = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    answer["collecting"] == json!(true)
}

/// the client is told nothing more for a while
fn no_news(server: &mut TestServer) {
    let told = server.try_await_notification::<TestItemsChanged>(Some(Duration::from_millis(700)));
    assert!(told.is_err(), "no news: {told:?}");
}

/// a save tells the client a collection is coming as it asks for one, before the collection has
/// ended, and again once it has ended: a client that asks again each time it is told sees
/// `collecting` turn true and back, and is told nothing more, as asking asks for no collection
#[test]
fn a_save_tells_the_client_a_collection_is_coming() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));
    drain_news(&mut server);

    std::fs::write(server.file_path("by/hold").as_std_path(), "")?;
    server.save_text_document("project/tests/test_a.py");
    assert!(answer_news(&mut server), "the collection is coming");
    no_news(&mut server);

    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    assert!(!answer_news(&mut server), "the collection has ended");
    no_news(&mut server);
    assert_eq!(collections(&server), ["collect", "collect"]);
    Ok(())
}

/// a client that has not been answered about the tests is told nothing of a collection coming:
/// its first answer says so
#[test]
fn a_collection_coming_before_the_first_answer_tells_the_client_nothing() -> Result<()> {
    let builder = builder(&json!({}), None)?.with_file(SystemPath::new("by/hold"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server.save_text_document("project/tests/test_a.py");
    no_news(&mut server);

    let coming = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(coming["collecting"], json!(true), "{coming:#}");
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    assert!(!answer_news(&mut server), "the collection has ended");
    drain_news(&mut server);
    Ok(())
}

/// a collection asked for again while one is coming, as a burst of saves does as it waits, or one
/// that takes the place of the one running, tells the client nothing as it is asked for:
/// `collecting` stays true until the last of them has ended
#[test]
fn a_collection_asked_for_again_while_one_is_coming_tells_the_client_once() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));
    drain_news(&mut server);

    std::fs::write(server.file_path("by/hold").as_std_path(), "")?;
    server.save_text_document("project/tests/test_a.py");
    server.save_text_document("project/tests/test_a.py");
    assert!(answer_news(&mut server), "the collection is coming");
    let started = std::time::Instant::now();
    while collections(&server).len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30), "no collection");
        std::thread::sleep(Duration::from_millis(20));
    }

    server.save_text_document("project/tests/test_a.py");
    while collections(&server).len() < 3 {
        assert!(started.elapsed() < Duration::from_secs(30), "no collection");
        std::thread::sleep(Duration::from_millis(20));
    }
    no_news(&mut server);

    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    assert!(!answer_news(&mut server), "the collections have ended");
    no_news(&mut server);
    assert_eq!(collections(&server), ["collect", "collect", "collect"]);
    Ok(())
}

/// `by/collectTests` from no collection coming tells the client one is coming as it asks for it,
/// and that it has ended, both before its answer
#[test]
fn a_request_tells_the_client_a_collection_is_coming_before_its_answer() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));
    drain_news(&mut server);

    std::fs::write(server.file_path("by/hold").as_std_path(), "")?;
    let before = server.arrivals().len();
    let id = server.send_request::<CollectTests>(json!({}));
    assert!(answer_news(&mut server), "the collection is coming");
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    let collected = collect_tests_answer(&mut server, &id);
    assert_eq!(collected["collecting"], json!(false), "{collected:#}");

    let told = Arrival::Notification(TestItemsChanged::METHOD.as_str().to_owned());
    let arrivals: Vec<&Arrival> = server.arrivals()[before..]
        .iter()
        .filter(|arrival| **arrival == told || **arrival == Arrival::Response(id.clone()))
        .collect();
    assert_eq!(
        arrivals,
        [&told, &told, &Arrival::Response(id.clone())],
        "{arrivals:?}"
    );
    assert!(!answer_news(&mut server), "the collection has ended");
    no_news(&mut server);
    Ok(())
}

/// after a collection that could not collect, the tests are read from the text, and an answer
/// still says when another collection is coming, and the client is told once it has come
#[test]
fn an_answer_after_an_unavailable_collection_says_one_is_coming() -> Result<()> {
    let builder = builder(&json!({"unavailable": "pytest cannot be imported"}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.2.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let unavailable = settled(&mut server, &json!({}));
    assert!(
        unavailable["collectionUnavailable"].is_string(),
        "{unavailable:#}"
    );

    std::fs::write(server.file_path("by/hold").as_std_path(), "")?;
    server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("an answer");
    let coming = server
        .send_request_await::<TestItems>(json!({ "testCollection": "pytest" }))
        .expect("an answer");
    assert_eq!(coming["collecting"], json!(true), "{coming:#}");
    assert!(coming["collectionUnavailable"].is_string(), "{coming:#}");
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the collection has come");
    let collected = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(collected["collecting"], json!(false), "{collected:#}");
    assert_eq!(
        collected.get("collectionUnavailable"),
        None,
        "{collected:#}"
    );
    assert_eq!(collected["files"][0]["source"], "pytest", "{collected:#}");
    Ok(())
}

enum CollectTests {}

impl Request for CollectTests {
    type Params = Value;
    type Result = Option<Value>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/collectTests");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// the answer to the `by/collectTests` request `id`, once the collection it started has finished
fn collect_tests_answer(server: &mut TestServer, id: &lsp_server::RequestId) -> Value {
    server
        .try_await_response::<CollectTests>(id, Some(Duration::from_secs(30)))
        .unwrap_or_else(|error| panic!("an answer: {error:?}"))
        .unwrap_or(Value::Null)
}

/// `by/collectTests` with `params`, answered once the collection it started has finished
fn collect_tests(server: &mut TestServer, params: &Value) -> Value {
    let id = server.send_request::<CollectTests>(params.clone());
    collect_tests_answer(server, &id)
}

/// `by/collectTests` collects the project again though the last collection is current, and
/// answers with the tests as that collection has them, once it has finished. the client is told
/// it has ended, as of any collection, before the answer
#[test]
fn a_request_collects_the_project_again() -> Result<()> {
    let builder = builder(&json!({}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let all = settled(&mut server, &json!({}));
    let first = collection_output(&mut server)["startedAt"].clone();

    let before = server.arrivals().len();
    let id = server.send_request::<CollectTests>(json!({}));
    let again = collect_tests_answer(&mut server, &id);
    let arrivals = &server.arrivals()[before..];
    let told = Arrival::Notification(TestItemsChanged::METHOD.as_str().to_owned());
    let first_told = arrivals.iter().position(|arrival| *arrival == told);
    let answered = arrivals
        .iter()
        .position(|arrival| *arrival == Arrival::Response(id.clone()));
    assert!(
        first_told.is_some_and(|told| answered.is_some_and(|answered| told < answered)),
        "the news the collection ended comes before the answer: {arrivals:?}"
    );
    assert_eq!(collections(&server), ["collect", "collect"]);
    assert_eq!(again["files"], all["files"], "{again:#}");
    assert_eq!(again["collecting"], json!(false), "{again:#}");
    assert_eq!(again["errors"], json!([]), "{again:#}");
    let second = collection_output(&mut server)["startedAt"].clone();
    assert!(second.is_string() && second != first, "{first} {second}");
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the collection ended");

    let uri = server.file_uri("project/tests/test_a.py");
    let again = collect_tests(&mut server, &json!({ "uri": uri }));
    assert_eq!(again["files"], all["files"], "{again:#}");
    assert_eq!(collections(&server), ["collect", "collect", "collect"]);
    drain_news(&mut server);
    Ok(())
}

/// a request while a collection runs ends it and starts another, which it answers from, so the
/// answer is of the project as it was when the client asked
#[test]
fn a_request_while_a_collection_runs_starts_another() -> Result<()> {
    let builder = builder(&json!({"items": [], "errors": []}), None)?
        .with_file(SystemPath::new("by/hold"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.2.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    wait_for(&server, "by/collections");

    let id = server.send_request::<CollectTests>(json!({}));
    let started = std::time::Instant::now();
    while collections(&server).len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30), "no collection");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    let again = collect_tests_answer(&mut server, &id);
    assert_eq!(again["files"][0]["source"], "pytest", "{again:#}");
    assert_eq!(
        ids(&again["files"][0]["tests"])[1],
        "function check_two",
        "the answer is from the second collection: {again:#}"
    );
    assert_eq!(collections(&server), ["collect", "collect"]);
    drain_news(&mut server);
    Ok(())
}

/// while the tests are read from the text, `by/collectTests` has pytest collect the project once,
/// and answers with what it collected, but `by/testItems` goes on reading the text, and nothing
/// else is collected
#[test]
fn a_request_collects_once_while_the_tests_are_read_from_the_text() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let read = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");

    // no answer of `by/testItems` says the collection is coming, so the client is told only that
    // it ended
    let before = server.arrivals().len();
    let id = server.send_request::<CollectTests>(json!({}));
    let collected = collect_tests_answer(&mut server, &id);
    let told = Arrival::Notification(TestItemsChanged::METHOD.as_str().to_owned());
    let arrivals: Vec<&Arrival> = server.arrivals()[before..]
        .iter()
        .filter(|arrival| **arrival == told || **arrival == Arrival::Response(id.clone()))
        .collect();
    assert_eq!(
        arrivals,
        [&told, &Arrival::Response(id.clone())],
        "{arrivals:?}"
    );
    assert_eq!(collected["files"][0]["source"], "pytest", "{collected:#}");
    assert_eq!(
        ids(&collected["files"][0]["tests"])[1],
        "function check_two",
        "{collected:#}"
    );
    assert_eq!(collections(&server), ["collect"]);
    assert_eq!(collection_output(&mut server)["exitCode"], 0);

    let read = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    assert_eq!(read["collecting"], json!(false), "{read:#}");
    drain_news(&mut server);

    // an edit after the save is looked at a debounce after it, and so after any collection the
    // save asked for would have started, which the time between them gives a head start
    server.open_text_document("project/tests/test_a.py", TEST_A, 1);
    server.save_text_document("project/tests/test_a.py");
    std::thread::sleep(Duration::from_millis(200));
    edit(
        &mut server,
        "project/tests/test_a.py",
        &format!("{TEST_A}\n\ndef test_added():\n    pass\n"),
        2,
    );
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told of the edit");
    let read = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    assert_eq!(collections(&server), ["collect"]);
    Ok(())
}

/// `by/collectTests` for a `uri` no project holds collects nothing, and answers `null`
#[test]
fn a_request_for_no_project_collects_nothing() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let outside = server.file_uri("by/by");
    assert_eq!(
        collect_tests(&mut server, &json!({ "uri": outside })),
        Value::Null
    );
    assert!(collections(&server).is_empty());
    Ok(())
}

/// in a workspace the client does not trust, `by/collectTests` collects nothing, and answers with
/// the tests read from the text and why
#[test]
fn a_request_in_an_untrusted_workspace_collects_nothing() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"untrustedWorkspace": true})))?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let read = collect_tests(&mut server, &json!({}));
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    assert!(read["collectionUnavailable"].is_string(), "{read:#}");
    assert!(collections(&server).is_empty());
    Ok(())
}

/// a request waiting for its collection as the server shuts down is answered that the collection
/// was ended, with every process it started
#[test]
fn a_request_waiting_as_the_server_shuts_down_is_answered() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(SystemPath::new("by/hold"), "")?
        .with_file(SystemPath::new("by/spawn"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let id = server.send_request::<CollectTests>(json!({}));
    let spawned = wait_for(&server, "by/spawned.1");

    let shutdown = server.send_request::<lsp_types::ShutdownRequest>(());
    match server.try_await_response::<CollectTests>(&id, Some(Duration::from_secs(10))) {
        Err(AwaitResponseError::RequestFailed(error)) => {
            assert_eq!(error.code, ErrorCode::ServerCancelled as i32, "{error:?}");
        }
        other => panic!("the request is answered that it was ended: {other:?}"),
    }
    server.await_response::<lsp_types::ShutdownRequest>(&shutdown);
    server.send_notification::<lsp_types::ExitNotification>(());
    assert!(!still_running(&spawned), "the collection's process");
    Ok(())
}

/// a request the client cancels is answered `RequestCanceled`. while the tests are taken from
/// pytest's collection, the collection it started goes on, and `by/testItems` answers from it once
/// it has finished
#[test]
fn a_request_cancelled_leaves_its_collection_to_finish() -> Result<()> {
    let builder = builder(&json!({"items": [], "errors": []}), None)?;
    let answer = collected(&builder);
    write(&builder, "by/answer.2.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    settled(&mut server, &json!({}));
    drain_news(&mut server);

    std::fs::write(server.file_path("by/hold").as_std_path(), "")?;
    let id = server.send_request::<CollectTests>(json!({}));
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the collection is coming");
    let started = std::time::Instant::now();
    while collections(&server).len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30), "no collection");
        std::thread::sleep(Duration::from_millis(20));
    }
    server.cancel(&id);
    match server.try_await_response::<CollectTests>(&id, Some(Duration::from_secs(10))) {
        Err(AwaitResponseError::RequestFailed(error)) => {
            assert_eq!(error.code, ErrorCode::RequestCanceled as i32, "{error:?}");
        }
        other => panic!("the request is answered that it was cancelled: {other:?}"),
    }
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    server
        .try_await_notification::<TestItemsChanged>(Some(Duration::from_secs(10)))
        .expect("the client is told the collection ended");
    let collected = server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    assert_eq!(collected["collecting"], json!(false), "{collected:#}");
    assert_eq!(
        ids(&collected["files"][0]["tests"])[1],
        "function check_two",
        "{collected:#}"
    );
    assert_eq!(collections(&server), ["collect", "collect"]);
    Ok(())
}

/// while the tests are read from the text, a request the client cancels ends the collection it
/// started, which nothing waits for any more, and leaves nothing to keep a later collection
/// running once the tests are taken to the text again
#[test]
fn a_request_cancelled_while_the_tests_are_read_from_the_text_ends_its_collection() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?
        .with_file(SystemPath::new("by/hold"), "")?
        .with_file(SystemPath::new("by/spawn"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");

    let id = server.send_request::<CollectTests>(json!({}));
    let requested = wait_for(&server, "by/spawned.1");
    server.cancel(&id);
    match server.try_await_response::<CollectTests>(&id, Some(Duration::from_secs(10))) {
        Err(AwaitResponseError::RequestFailed(error)) => {
            assert_eq!(error.code, ErrorCode::RequestCanceled as i32, "{error:?}");
        }
        other => panic!("the request is answered that it was cancelled: {other:?}"),
    }
    assert!(
        !still_running(&requested),
        "the cancelled request's collection"
    );

    let coming = server
        .send_request_await::<TestItems>(json!({ "testCollection": "pytest" }))
        .expect("an answer");
    assert_eq!(coming["collecting"], json!(true), "{coming:#}");
    let moved = wait_for(&server, "by/spawned.2");
    server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("an answer");
    assert!(!still_running(&moved), "the collection the move asked for");
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;
    drain_news(&mut server);
    Ok(())
}

/// a request goes on waiting as the tests are taken to pytest's collection and back to the text:
/// the collection the move asks for takes the place of the one it asked for, keeps running as
/// the tests go back to the text, and the request is answered from it
#[test]
fn a_request_waits_across_a_move_to_pytest_s_collection_and_back() -> Result<()> {
    let builder = builder(
        &json!({"items": [], "errors": []}),
        Some(json!({"testCollection": "static"})),
    )?
    .with_file(SystemPath::new("by/hold"), "")?;
    let answer = collected(&builder);
    write(&builder, "by/answer.2.json", &answer)?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");

    let id = server.send_request::<CollectTests>(json!({}));
    wait_for(&server, "by/collections");
    server
        .send_request_await::<TestItems>(json!({ "testCollection": "pytest" }))
        .expect("an answer");
    let started = std::time::Instant::now();
    while collections(&server).len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30), "no collection");
        std::thread::sleep(Duration::from_millis(20));
    }
    let read = server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("an answer");
    assert_eq!(read["files"][0]["source"], "static", "{read:#}");
    std::fs::remove_file(server.file_path("by/hold").as_std_path())?;

    let collected = collect_tests_answer(&mut server, &id);
    assert_eq!(
        ids(&collected["files"][0]["tests"])[1],
        "function check_two",
        "the answer is from the collection the move asked for: {collected:#}"
    );
    assert_eq!(collections(&server), ["collect", "collect"]);
    drain_news(&mut server);
    Ok(())
}

/// a `uri` names the one project to collect, the one whose root is the closest above it, and
/// without one every project is collected
#[test]
fn a_request_collects_the_project_named_or_every_project() -> Result<()> {
    let builder = builder(&json!({"items": [], "errors": []}), None)?
        .with_workspace(SystemPath::new("other"), None)?
        .with_file(
            SystemPath::new("other/pyproject.toml"),
            "[tool.pytest.ini_options]\n\n[tool.ty.environment]\npython = \"../project/env\"\n",
        )?
        .with_file(
            SystemPath::new("other/tests/test_b.py"),
            "def test_b():\n    pass\n",
        )?
        .with_file(
            SystemPath::new("by/speak"),
            "basename \"$PWD\" >> \"$here/projects\"\n",
        )?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let projects = |server: &TestServer| -> Vec<String> {
        let mut projects: Vec<String> =
            std::fs::read_to_string(server.file_path("by/projects").as_std_path())
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect();
        projects.sort();
        projects
    };
    server
        .send_request_await::<TestItems>(json!({}))
        .expect("an answer");
    let started = std::time::Instant::now();
    while projects(&server).len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30), "no collection");
        std::thread::sleep(Duration::from_millis(20));
    }
    drain_news(&mut server);

    let other = server.file_uri("other/tests/test_b.py");
    let answer = collect_tests(&mut server, &json!({ "uri": other }));
    assert!(answer["files"].is_array(), "{answer:#}");
    assert_eq!(projects(&server), ["other", "other", "project"]);

    let answer = collect_tests(&mut server, &json!({}));
    assert!(answer["files"].is_array(), "{answer:#}");
    assert_eq!(
        projects(&server),
        ["other", "other", "other", "project", "project"]
    );
    drain_news(&mut server);
    Ok(())
}

/// parameters that are not an object are refused, as an object with a field it does not take is
#[test]
fn a_request_with_parameters_that_are_not_an_object_is_refused() -> Result<()> {
    let builder = builder(&json!({}), Some(json!({"testCollection": "static"})))?;
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    for params in [json!([]), json!({ "foo": 1 })] {
        let id = server.send_request::<CollectTests>(params.clone());
        match server.try_await_response::<CollectTests>(&id, Some(Duration::from_secs(10))) {
            Err(AwaitResponseError::RequestFailed(error)) => {
                assert_eq!(
                    error.code,
                    ErrorCode::InvalidParams as i32,
                    "{params} {error:?}"
                );
            }
            other => panic!("{params} is refused: {other:?}"),
        }
    }
    assert!(collections(&server).is_empty());
    Ok(())
}
