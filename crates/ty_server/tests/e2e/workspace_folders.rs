use std::fmt::Write as _;

use anyhow::{Context, Result};
use insta::assert_snapshot;
use lsp_types::{
    Contents, DidCloseTextDocumentNotification, DidCloseTextDocumentParams,
    DocumentDiagnosticParams, DocumentDiagnosticReport, DocumentDiagnosticRequest, HoverRequest,
    PartialResultParams, Position, PublishDiagnosticsNotification, PublishDiagnosticsParams,
    RegistrationRequest, TextDocumentContentChangeEvent, TextDocumentContentChangeWholeDocument,
    TextDocumentIdentifier, UnregistrationRequest, Uri, WorkDoneProgressParams,
    WorkspaceDiagnosticReport,
};
use ruff_db::system::{SystemPath, SystemVirtualPath};
use ruff_python_trivia::textwrap::dedent;
use serde_json::{Value, json};
use ty_server::{ClientOptions, DiagnosticMode, GlobalOptions, WorkspaceOptions};

use crate::diagnostic_snapshots::{
    condensed_document_diagnostic_snapshot, condensed_workspace_diagnostic_snapshot,
};
use crate::program_model::TestItems;
use crate::text_hash;
use crate::{
    TestServer, TestServerBuilder,
    pull_diagnostics::{
        assert_workspace_diagnostics_suspends_for_long_polling, send_workspace_diagnostic_request,
        shutdown_and_await_workspace_diagnostic,
    },
};

/// A file-valued workspace initializes successfully and discovers its parent configuration.
#[test]
fn single_file_workspace() -> Result<()> {
    let main = SystemPath::new("project/main.py");
    let mut server = TestServerBuilder::new()?
        .with_file(main, "missing")?
        .with_file("project/ty.toml", "[rules]\nunresolved-reference = 'warn'")?
        .with_workspace(main, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(main, "missing", 1);
    assert_eq!(
        condensed_document_diagnostic_snapshot(server.document_diagnostic_request(main, None)),
        "0:0..0:7[WARNING]: Name `missing` used when not defined",
    );

    Ok(())
}

/// Test that we can initialize multiple workspace folders.
#[test]
fn initialize_multiple_workspace_folders() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_file(root1.join("main.py"), "does_not_exist()")?
        .with_file(root2.join("main.py"), "does_not_exist()")?
        .with_workspace(root1, None)?
        .with_workspace(root2, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root2/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    Ok(())
}

/// Tests that we can add a workspace folder after the server
/// is initialized.
#[test]
fn add_workspace_folder_after_init() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_file(root1.join("main.py"), "does_not_exist()")?
        .with_file(root2.join("main.py"), "does_not_exist()")?
        .with_workspace(root1, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    // Take an initial snapshot of diagnostics to confirm that we
    // don't see `root2/main.py`.
    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    server.add_workspace_folder(root2, None)?;
    server.change_workspace_folders([root2], []);
    server = server.wait_until_workspaces_are_initialized();

    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root2/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    Ok(())
}

/// Adding a workspace refreshes diagnostics even when diagnostic support is re-registered.
#[test]
fn add_workspace_refreshes_diagnostics_with_dynamic_registration() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let main = root1.join("main.py");
    let mut server = TestServerBuilder::new()?
        .enable_workspace_diagnostic_refresh(true)
        .enable_diagnostic_dynamic_registration(true)
        .with_file(&main, "missing")?
        .with_file(root2.join("main.py"), "")?
        .with_workspace(root1, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    let (id, _) = server.await_request::<RegistrationRequest>();
    server.acknowledge_request(id);

    server.open_text_document(&main, "missing", 1);
    server.document_diagnostic_request(&main, None);
    server.assert_no_pending_messages();

    server.add_workspace_folder(root2, None)?;
    server.change_workspace_folders([root2], []);
    server = server.wait_until_workspaces_are_initialized();

    let (id, _) = server.await_request::<UnregistrationRequest>();
    server.acknowledge_request(id);
    let (id, _) = server.await_request::<RegistrationRequest>();
    server.acknowledge_request(id);
    server.await_diagnostic_refresh();

    Ok(())
}

/// Tests that we can add multiple workspace folders simultaneously.
#[test]
fn add_multiple_workspace_folders() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let root3 = SystemPath::new("root3");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_file(root1.join("main.py"), "does_not_exist()")?
        .with_file(root2.join("main.py"), "does_not_exist()")?
        .with_file(root3.join("main.py"), "does_not_exist()")?
        .with_workspace(root1, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    // Take an initial snapshot of diagnostics to confirm that we
    // don't see `root2/main.py` or `root3/main.py`.
    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    server.add_workspace_folder(root2, None)?;
    server.add_workspace_folder(root3, None)?;
    server.change_workspace_folders([root2, root3], []);
    server = server.wait_until_workspaces_are_initialized();

    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root2/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root3/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    Ok(())
}

/// Tests that we can remove a workspace folder after the server
/// is initialized.
#[test]
fn remove_workspace_folder_after_init() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_file(root1.join("main.py"), "does_not_exist()")?
        .with_file(root2.join("main.py"), "does_not_exist()")?
        .with_workspace(root1, None)?
        .with_workspace(root2, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    // Assert that we get diagnostics across both workspaces
    // initially.
    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root2/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    // Now remove one of the workspaces and assert that the
    // diagnostics are now limited only to `root1`.
    server.change_workspace_folders([], [root2]);
    // We don't need to wait for workspace initialization
    // since we are only removing a workspace. That is, the
    // server is not expected to send a `workspace/configuration`
    // request.

    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    Ok(())
}

/// Tests that we can remove multiple workspace folders simultaneously.
#[test]
fn remove_multiple_workspace_folders() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let root3 = SystemPath::new("root3");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_file(root1.join("main.py"), "does_not_exist()")?
        .with_file(root2.join("main.py"), "does_not_exist()")?
        .with_file(root3.join("main.py"), "does_not_exist()")?
        .with_workspace(root1, None)?
        .with_workspace(root2, None)?
        .with_workspace(root3, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    // Assert that we get diagnostics across all workspaces
    // initially.
    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root2/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root3/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    // Now remove two of the workspaces and assert that the
    // diagnostics are now limited only to `root1`.
    server.change_workspace_folders([], [root2, root3]);
    // We don't need to wait for workspace initialization
    // since we are only removing a workspace. That is, the
    // server is not expected to send a `workspace/configuration`
    // request.

    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    Ok(())
}

/// Tests that we can remove a workspace folder even while there
/// is an open document from that folder.
#[test]
fn remove_workspace_folder_with_open_document() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let main1 = root1.join("main.py");
    let main2 = root2.join("main.py");
    let main1_content = "does_not_exist1()";
    let main2_content = "does_not_exist2()";

    let mut server = TestServerBuilder::new()?
        .with_initialization_options(&ClientOptions::default())
        .with_file(&main1, main1_content)?
        .with_file(&main2, main1_content)?
        .with_workspace(root1, None)?
        .with_workspace(root2, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(&main1, main1_content, 1);
    let document_diagnostics = server.document_diagnostic_request(&main1, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"0:0..0:15[ERROR]: Name `does_not_exist1` used when not defined",
    );

    server.open_text_document(&main2, main2_content, 1);
    let document_diagnostics = server.document_diagnostic_request(&main2, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"0:0..0:15[ERROR]: Name `does_not_exist2` used when not defined",
    );

    server.change_workspace_folders([], [root2]);

    let document_diagnostics = server.document_diagnostic_request(&main1, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"0:0..0:15[ERROR]: Name `does_not_exist1` used when not defined",
    );

    let document_diagnostics = server.document_diagnostic_request(&main2, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"",
    );

    Ok(())
}

/// Tests that we can add and remove workspace folders at the same time.
#[test]
fn add_and_remove_workspace_folders() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let root3 = SystemPath::new("root3");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_file(root1.join("main.py"), "does_not_exist()")?
        .with_file(root2.join("main.py"), "does_not_exist()")?
        .with_file(root3.join("main.py"), "does_not_exist()")?
        .with_workspace(root1, None)?
        .with_workspace(root2, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    // Take an initial snapshot of diagnostics to confirm that we
    // don't see `root3/main.py`.
    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root2/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    server.add_workspace_folder(root3, None)?;
    server.change_workspace_folders([root3], [root2]);
    // root3 needs to be initialized, so we expect the server
    // to send a `workspace/configuration` request.
    server = server.wait_until_workspaces_are_initialized();

    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    file://<temp_dir>/root3/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    Ok(())
}

/// Replacing the only workspace still refreshes diagnostics for documents that remain open.
#[test]
fn replace_only_workspace_refreshes_diagnostics() -> Result<()> {
    let root = SystemPath::new("project");
    let nested = root.join("app");
    let main = nested.join("main.py");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .enable_workspace_diagnostic_refresh(true)
        .with_file(&main, "missing")?
        .with_file(
            nested.join("ty.toml"),
            dedent(
                r#"
                [rules]
                unresolved-reference = "warn"
                "#,
            ),
        )?
        .with_workspace(root, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(&main, "missing", 1);
    assert_eq!(
        condensed_document_diagnostic_snapshot(server.document_diagnostic_request(&main, None)),
        "0:0..0:7[ERROR]: Name `missing` used when not defined",
    );
    server.assert_no_pending_messages();

    // Removing the parent temporarily leaves no projects, but this is not initial configuration.
    server.add_workspace_folder(&nested, None)?;
    server.change_workspace_folders([nested.as_path()], [root]);
    server = server.wait_until_workspaces_are_initialized();
    server.await_diagnostic_refresh();

    assert_eq!(
        condensed_document_diagnostic_snapshot(server.document_diagnostic_request(&main, None)),
        "0:0..0:7[WARNING]: Name `missing` used when not defined",
    );

    Ok(())
}

/// Tests that if we add a workspace folder that has already been
/// added, then it's a no-op and things still work.
#[test]
fn add_existing_workspace_folder_is_no_op() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_file(root1.join("main.py"), "does_not_exist()")?
        .with_workspace(root1, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.change_workspace_folders([root1], []);
    // Since `root1` is already a workspace folder, the
    // server won't attempt to re-request configuration.
    // Thus, we don't need to wait for that request here.
    // Arguably, this is debatable. Re-adding a workspace
    // folder that already exists is perhaps a signal that
    // we *should* re-request configuration. But this test
    // is merely asserting current behavior and that we are
    // thoughtful about changing it.

    let workspace_diagnostics = server.workspace_diagnostic_request(None, None);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @"
    file://<temp_dir>/root1/main.py
    	0:0..0:14[ERROR]: Name `does_not_exist` used when not defined
    "
    );

    Ok(())
}

/// Tests that removing the only workspace folder leaves the server's
/// working directory, here an empty one, as its workspace.
#[test]
fn remove_only_workspace() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_current_directory(SystemPath::new("editor"))?
        .with_file(root1.join("main.py"), "does_not_exist()")?
        .with_workspace(root1, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.change_workspace_folders([], [root1]);
    server = server.wait_until_workspaces_are_initialized();

    let workspace_diagnostics = get_expected_empty_workspace_diagnostics_and_shutdown(server);
    assert_snapshot!(
        condensed_workspace_diagnostic_snapshot(workspace_diagnostics), @""
    );

    Ok(())
}

/// Test that we can have different settings for each workspace folder.
#[test]
fn different_settings() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let main1 = root1.join("main.py");
    let main2 = root2.join("main.py");
    let main_content = "ZQZQZQ = None\nZQZQ";

    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_file(&main1, main_content)?
        .with_file(&main2, main_content)?
        .with_workspace(root1, None)?
        // We disable language services in the second workspace
        // folder. Below, we assert that completions work in `root1`
        // but not `root2`.
        .with_workspace(
            root2,
            Some(ClientOptions {
                workspace: WorkspaceOptions {
                    disable_language_services: Some(true),
                    ..WorkspaceOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(&main1, main_content, 1);
    let completions = server.completion_request(&server.file_uri(&main1), Position::new(1, 4));
    insta::assert_json_snapshot!(completions, @r#"
    [
      {
        "label": "ZQZQZQ",
        "kind": 22,
        "detail": "None",
        "documentation": {
          "kind": "plaintext",
          "value": "The type of the None singleton.\n"
        },
        "sortText": "0",
        "textEdit": {
          "range": {
            "start": {
              "line": 1,
              "character": 0
            },
            "end": {
              "line": 1,
              "character": 4
            }
          },
          "newText": "ZQZQZQ"
        }
      }
    ]
    "#);

    server.open_text_document(&main2, main_content, 1);
    let completions = server.completion_request(&server.file_uri(&main2), Position::new(1, 4));
    insta::assert_json_snapshot!(completions, @"[]");

    Ok(())
}

/// Test that a file uses the settings from its containing workspace folder, not from a
/// lexicographically later sibling workspace that merely sorts before the file path.
///
/// This exercises the setting lookup through language services: hover stays enabled for
/// `systemtests`, while `external` keeps its own `disable_language_services = true`.
#[test]
fn nested_sibling_workspace_uses_correct_settings() -> Result<()> {
    let systemtests_file = SystemPath::new("systemtests/foo.py");
    let external_file = SystemPath::new("external/Y/foo.py");
    let file_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .with_file(systemtests_file, file_content)?
        .with_workspace(
            SystemPath::new("external/Y"),
            Some(ClientOptions::default().with_disable_language_services(true)),
        )?
        .with_file(external_file, file_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(systemtests_file, file_content, 1);
    let systemtests_hover = server.hover_request(systemtests_file, Position::new(0, 5));
    assert!(
        systemtests_hover.is_some(),
        "expected hover information for {systemtests_file}, got: {systemtests_hover:?}",
    );

    server.open_text_document(external_file, file_content, 1);
    let external_hover = server.hover_request(external_file, Position::new(0, 5));
    assert!(
        external_hover.is_none(),
        "expected no hover information for {external_file}, got: {external_hover:?}",
    );

    Ok(())
}

/// Test that a document resolves to the correct project in a multi-root workspace, rather than
/// to a lexicographically later sibling workspace that merely sorts before the file path.
#[test]
fn nested_sibling_workspace_uses_correct_project() -> Result<()> {
    let systemtests_file = SystemPath::new("systemtests/included.py");
    let external_file = SystemPath::new("external/Y/only_external.py");
    let file_content = "\
def foo() -> str:
    return a
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .with_file(
            SystemPath::new("pyproject.toml"),
            r#"
[tool.ty.src]
include = ["systemtests/included.py"]
"#,
        )?
        .with_file(systemtests_file, file_content)?
        .with_workspace(SystemPath::new("external/Y"), None)?
        .with_file(
            SystemPath::new("external/Y/pyproject.toml"),
            r#"
[tool.ty.src]
include = ["only_external.py"]
"#,
        )?
        .with_file(external_file, file_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(systemtests_file, file_content, 1);
    let systemtests_diagnostics = server.document_diagnostic_request(systemtests_file, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(systemtests_diagnostics),
        @"1:11..1:12[ERROR]: Name `a` used when not defined",
    );

    server.open_text_document(external_file, file_content, 1);
    let external_diagnostics = server.document_diagnostic_request(external_file, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(external_diagnostics),
        @"1:11..1:12[ERROR]: Name `a` used when not defined",
    );

    Ok(())
}

#[test]
fn external_file_uses_project_with_matching_search_paths_for_requests_and_changes() -> Result<()> {
    let path = SystemPath::new("shared/library.py");
    let importer = SystemPath::new("web/src/main.py");
    let importer_source = "from library import value";
    let source = "\
from project_value import value
value
";
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("api"), None)?
        .with_workspace(SystemPath::new("web/src"), None)?
        .with_files([
            ("api/ty.toml", ""),
            (
                "web/ty.toml",
                r#"[environment]
extra-paths = ["../shared"]
"#,
            ),
            ("api/project_value.py", "value = 'api'"),
            ("web/src/project_value.py", "value = 'web'"),
            (path.as_str(), source),
            (importer.as_str(), importer_source),
        ])?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(path, source, 1);
    assert_hover(
        &mut server,
        path,
        Position::new(1, 0),
        "variable project_value.value\n---------------------------------------------\nLiteral[\"web\"]",
    );

    // Adding api's search path moves the shared file from web's database to api's.
    let config = SystemPath::new("api/ty.toml");
    server.write_file(config, r#"environment.extra-paths = ["../shared"]"#)?;
    server.did_change_watched_files(vec![lsp_types::FileEvent {
        uri: server.file_uri(config),
        kind: lsp_types::FileChangeType::Changed,
    }]);
    assert_hover(
        &mut server,
        path,
        Position::new(1, 0),
        "variable project_value.value\n---------------------------------------------\nLiteral[\"api\"]",
    );

    server.change_text_document(
        path,
        vec![
            TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                lsp_types::TextDocumentContentChangeWholeDocument {
                    text: "\
value = 'edited'
value
"
                    .into(),
                },
            ),
        ],
        2,
    );
    assert_hover(
        &mut server,
        path,
        Position::new(1, 0),
        "variable library.value\n---------------------------------------------\nLiteral[\"edited\"]",
    );

    // The old database must also see the edit when importing the shared file.
    server.open_text_document(importer, importer_source, 1);
    assert_hover(
        &mut server,
        importer,
        Position::new(0, 20),
        "variable library.value\n---------------------------------------------\nLiteral[\"edited\"]",
    );

    Ok(())
}

#[test]
fn external_file_respects_matching_project_editor_settings() -> Result<()> {
    let path = SystemPath::new("shared/library.py");
    let source = "value = 42";
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("api"), None)?
        .with_workspace(
            SystemPath::new("web/src"),
            Some(ClientOptions::default().with_disable_language_services(true)),
        )?
        .with_files([
            (
                "web/ty.toml",
                r#"[environment]
extra-paths = ["../shared"]
"#,
            ),
            (path.as_str(), source),
        ])?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(path, source, 1);
    assert!(server.hover_request(path, Position::new(0, 0)).is_none());

    Ok(())
}

#[test]
fn containing_project_takes_precedence_over_import_search_paths() -> Result<()> {
    let path = SystemPath::new("library/module.py");
    let source = "\
from project_value import value
value
";
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("app"), None)?
        .with_workspace(SystemPath::new("library"), None)?
        .with_files([
            (
                "app/ty.toml",
                r#"[environment]
extra-paths = ["../library", "imports"]
"#,
            ),
            (
                "library/ty.toml",
                r#"[environment]
extra-paths = ["imports"]
"#,
            ),
            ("app/imports/project_value.py", "value = 'app'"),
            ("library/imports/project_value.py", "value = 'library'"),
            (path.as_str(), source),
        ])?
        .build()
        .wait_until_workspaces_are_initialized();

    // The file is in library's workspace folder and on app's import search path.
    server.open_text_document(path, source, 1);
    assert_hover(
        &mut server,
        path,
        Position::new(1, 0),
        "variable project_value.value\n---------------------------------------------\nLiteral[\"library\"]",
    );

    Ok(())
}

#[test]
fn shared_search_paths_select_project_by_root_order() -> Result<()> {
    let path = SystemPath::new("shared/library.py");
    let source = "\
from project_value import value
value
";
    // api sorts first but cannot import the file. Of the matching projects, web is registered
    // first, but tools sorts first and should be selected.
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("web"), None)?
        .with_workspace(SystemPath::new("tools"), None)?
        .with_workspace(SystemPath::new("api"), None)?
        .with_files([
            (
                "web/ty.toml",
                r#"[environment]
extra-paths = ["../shared"]
"#,
            ),
            (
                "tools/ty.toml",
                r#"[environment]
extra-paths = ["../shared"]
"#,
            ),
            ("api/project_value.py", "value = 'api'"),
            ("tools/project_value.py", "value = 'tools'"),
            ("web/project_value.py", "value = 'web'"),
            (path.as_str(), source),
        ])?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(path, source, 1);
    assert_hover(
        &mut server,
        path,
        Position::new(1, 0),
        "variable project_value.value\n---------------------------------------------\nLiteral[\"tools\"]",
    );

    Ok(())
}

/// Test that workspace folders cannot realistically have different
/// global settings.
///
/// Note that this scenario isn't currently possible in VS Code as of
/// 2026-01-30 because the global settings are marked as scoped to the
/// "window," which will prevent VS Code from sending different values
/// to each workspace folder. But, other non-VS Code clients might
/// do something different, including allowing workspace folders to
/// purportedly have different global setting values. (Where "global"
/// here is referring the ty server's idea of what ought to be global
/// and not necessarily according to the LSP protocol or the LSP
/// clients.)
#[test]
fn global_settings_precedence() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let main1 = root1.join("main.py");
    let main2 = root2.join("main.py");
    let main_content = "(";

    // This puts the setting change (no syntax errors) on root2,
    // which causes it to take precedence and apply even to root1.

    let mut server = TestServerBuilder::new()?
        .with_initialization_options(&ClientOptions::default())
        .with_file(&main1, main_content)?
        .with_file(&main2, main_content)?
        .with_workspace(root1, None)?
        .with_workspace(
            root2,
            Some(ClientOptions {
                global: GlobalOptions {
                    show_syntax_errors: Some(false),
                    ..GlobalOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(&main1, main_content, 1);
    let document_diagnostics = server.document_diagnostic_request(&main1, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"",
    );

    server.open_text_document(&main2, main_content, 1);
    let document_diagnostics = server.document_diagnostic_request(&main2, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"",
    );

    // Now we do it again, but apply the settings to root1 which
    // comes before root2. The default settings on root2 end up
    // winning out, and we get syntax error diagnostics.

    let mut server = TestServerBuilder::new()?
        .with_initialization_options(&ClientOptions::default())
        .with_file(&main1, main_content)?
        .with_file(&main2, main_content)?
        .with_workspace(
            root1,
            Some(ClientOptions {
                global: GlobalOptions {
                    show_syntax_errors: Some(false),
                    ..GlobalOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .with_workspace(root2, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(&main1, main_content, 1);
    let document_diagnostics = server.document_diagnostic_request(&main1, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"0:1..0:1[ERROR]: unexpected EOF while parsing",
    );

    server.open_text_document(&main2, main_content, 1);
    let document_diagnostics = server.document_diagnostic_request(&main2, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"0:1..0:1[ERROR]: unexpected EOF while parsing",
    );

    Ok(())
}

/// Test that workspace folders can be a vehicle for a change
/// to global settings. And that when global settings are
/// changed, it applies to all workspace folders.
#[test]
fn global_settings_change() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let main1 = root1.join("main.py");
    let main2 = root2.join("main.py");
    let main_content = "(";

    // We initialize with default settings, which means
    // we get syntax error diagnostics.

    let mut server = TestServerBuilder::new()?
        .with_initialization_options(&ClientOptions::default())
        .with_file(&main1, main_content)?
        .with_file(&main2, main_content)?
        .with_workspace(root1, None)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(&main1, main_content, 1);
    let document_diagnostics = server.document_diagnostic_request(&main1, None);
    let DocumentDiagnosticReport::RelatedFullDocumentDiagnosticReport(report) =
        &document_diagnostics
    else {
        anyhow::bail!("Expected a full report for the initial diagnostics");
    };
    let result_id = report
        .full_document_diagnostic_report
        .result_id
        .clone()
        .context("Expected a result ID for the syntax error")?;
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"0:1..0:1[ERROR]: unexpected EOF while parsing",
    );

    // Now we'll add a new workspace folder with syntax error
    // diagnostics disabled. This will apply not just to the
    // new folder, but to the existing folders.
    server.add_workspace_folder(
        root2,
        Some(ClientOptions {
            global: GlobalOptions {
                show_syntax_errors: Some(false),
                ..GlobalOptions::default()
            },
            ..ClientOptions::default()
        }),
    )?;
    server.change_workspace_folders([root2], []);
    server = server.wait_until_workspaces_are_initialized();

    let document_diagnostics = server.document_diagnostic_request(&main1, Some(result_id));
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"",
    );

    server.open_text_document(&main2, main_content, 1);
    let document_diagnostics = server.document_diagnostic_request(&main2, None);
    assert_snapshot!(
        condensed_document_diagnostic_snapshot(document_diagnostics),
        @"",
    );

    Ok(())
}

/// a server the editor started before it had a folder to give, in `editor/`: the working directory
/// is its workspace until the client names one
fn start_without_workspace_folders(files: &[(&str, &str)]) -> Result<TestServer> {
    let mut builder = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_current_directory(SystemPath::new("editor"))?;
    for (path, content) in files {
        builder = builder.with_file(path, content)?;
    }
    Ok(builder.build().wait_until_workspaces_are_initialized())
}

/// the files the editor's directory and two projects hold: a test in each, an undefined name in
/// the editor's directory and the first project, and in the first project a configuration that
/// makes an undefined name a warning
const EDITOR_AND_PROJECTS: &[(&str, &str)] = &[
    (
        "editor/test_editor.py",
        "def test_editor():\n    pass\n\nmissing\n",
    ),
    (
        "project/test_project.py",
        "def test_project():\n    pass\n\nmissing\n",
    ),
    (
        "project/ty.toml",
        "[rules]\nunresolved-reference = 'warn'\n",
    ),
    ("other/test_other.py", "def test_other():\n    pass\n"),
];

/// what the server answers about the whole workspace, and about files that are no project's own:
/// the tests every project holds, the tests of one file, every project's diagnostics, and the
/// diagnostics of an unsaved document, which belongs to no project's directory and is checked in
/// the server's first project
fn workspace_answers(server: &mut TestServer) -> Result<String> {
    let root = server
        .file_uri("")
        .as_str()
        .trim_end_matches('/')
        .to_owned();
    let relative = |uri: &str| uri.replace(&root, "<root>");

    let all = server
        .send_request_await::<TestItems>(json!({ "testCollection": "static" }))
        .expect("an answer for every project");
    let mut out = String::from("tests:\n");
    for file in all["files"].as_array().into_iter().flatten() {
        let ids: Vec<&str> = file["tests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|test| test["id"].as_str())
            .collect();
        let uri = relative(file["uri"].as_str().unwrap_or_default());
        writeln!(out, "\t{uri} {ids:?}")?;
    }

    let one = server.send_request_await::<TestItems>(
        json!({ "uri": server.file_uri("project/test_project.py"), "testCollection": "static" }),
    );
    let one = one.map_or(Value::Null, |one| one["files"][0]["tests"][0]["id"].clone());
    writeln!(out, "tests of test_project.py: {one}")?;

    let diagnostics =
        condensed_workspace_diagnostic_snapshot(server.workspace_diagnostic_request(None, None));
    writeln!(out, "diagnostics:\n{}", relative(&diagnostics))?;

    let untitled = Uri::parse("untitled:Untitled-1")?;
    server.open_virtual_text_document(SystemVirtualPath::new(untitled.as_str()), "missing\n", 1)?;
    write!(out, "untitled: {}", untitled_diagnostics(server, &untitled))?;
    server.send_notification::<DidCloseTextDocumentNotification>(DidCloseTextDocumentParams {
        text_document: TextDocumentIdentifier { uri: untitled },
    });
    Ok(out)
}

/// the diagnostics of the unsaved document `uri`
fn untitled_diagnostics(server: &mut TestServer, uri: &Uri) -> String {
    condensed_document_diagnostic_snapshot(server.send_request_await::<DocumentDiagnosticRequest>(
        DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            identifier: Some("ty".to_string()),
            previous_result_id: None,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        },
    ))
}

/// a folder the client adds after starting the server without one is a project exactly as a
/// folder given at initialization is, and the working directory the server stood in with stops
/// being one: its tests and diagnostics are not the workspace's, and an unsaved document is
/// checked in the folder's project rather than in it
#[test]
fn folder_added_after_starting_without_workspace_folders() -> Result<()> {
    let project = SystemPath::new("project");
    let mut server = start_without_workspace_folders(EDITOR_AND_PROJECTS)?;

    server.add_workspace_folder(project, None)?;
    server.change_workspace_folders([project], []);
    server = server.wait_until_workspaces_are_initialized();
    let late = workspace_answers(&mut server)?;

    assert_snapshot!(late, @r#"
    tests:
    	<root>/project/test_project.py ["test_project"]
    tests of test_project.py: "test_project"
    diagnostics:
    <root>/project/test_project.py
    	3:0..3:7[WARNING]: Name `missing` used when not defined
    untitled: 0:0..0:7[WARNING]: Name `missing` used when not defined
    "#);

    let mut fresh = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_current_directory(SystemPath::new("editor"))?
        .with_files(EDITOR_AND_PROJECTS.iter().copied())?
        .with_workspace(project, None)?
        .build()
        .wait_until_workspaces_are_initialized();
    assert_eq!(late, workspace_answers(&mut fresh)?);

    Ok(())
}

/// a working directory that holds the folder the client adds is not a second project over the
/// same files: each test and each diagnostic is reported once
#[test]
fn folder_added_inside_the_working_directory() -> Result<()> {
    let project = SystemPath::new("project");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_files(EDITOR_AND_PROJECTS.iter().copied())?
        .build()
        .wait_until_workspaces_are_initialized();

    server.add_workspace_folder(project, None)?;
    server.change_workspace_folders([project], []);
    server = server.wait_until_workspaces_are_initialized();

    assert_snapshot!(workspace_answers(&mut server)?, @r#"
    tests:
    	<root>/project/test_project.py ["test_project"]
    tests of test_project.py: "test_project"
    diagnostics:
    <root>/project/test_project.py
    	3:0..3:7[WARNING]: Name `missing` used when not defined
    untitled: 0:0..0:7[WARNING]: Name `missing` used when not defined
    "#);

    Ok(())
}

/// two folders added at once are two projects, and the working directory is neither
#[test]
fn two_folders_added_after_starting_without_workspace_folders() -> Result<()> {
    let project = SystemPath::new("project");
    let other = SystemPath::new("other");
    let mut server = start_without_workspace_folders(EDITOR_AND_PROJECTS)?;

    server.add_workspace_folder(project, None)?;
    server.add_workspace_folder(other, None)?;
    server.change_workspace_folders([project, other], []);
    server = server.wait_until_workspaces_are_initialized();

    assert_snapshot!(workspace_answers(&mut server)?, @r#"
    tests:
    	<root>/other/test_other.py ["test_other"]
    	<root>/project/test_project.py ["test_project"]
    tests of test_project.py: "test_project"
    diagnostics:
    <root>/project/test_project.py
    	3:0..3:7[WARNING]: Name `missing` used when not defined
    untitled: 0:0..0:7[ERROR]: Name `missing` used when not defined
    "#);

    Ok(())
}

/// once the client has removed every folder it named, it names none, as when it started the
/// server without any: the working directory is the workspace again
#[test]
fn removing_the_last_folder_returns_to_the_working_directory() -> Result<()> {
    let project = SystemPath::new("project");
    let mut server = start_without_workspace_folders(EDITOR_AND_PROJECTS)?;

    server.add_workspace_folder(project, None)?;
    server.change_workspace_folders([project], []);
    server = server.wait_until_workspaces_are_initialized();

    server.change_workspace_folders([], [project]);
    server = server.wait_until_workspaces_are_initialized();

    assert_snapshot!(workspace_answers(&mut server)?, @r#"
    tests:
    	<root>/editor/test_editor.py ["test_editor"]
    tests of test_project.py: null
    diagnostics:
    <root>/editor/test_editor.py
    	3:0..3:7[ERROR]: Name `missing` used when not defined
    untitled: 0:0..0:7[ERROR]: Name `missing` used when not defined
    "#);

    Ok(())
}

/// the project of the last folder the client removes is kept until the working directory that
/// replaces it is configured: a request held for a text the client has not sent yet is taken up
/// again when the folder is removed, and is answered rather than finding no project at all
#[test]
fn removing_the_last_folder_with_a_request_held() -> Result<()> {
    let project = SystemPath::new("project");
    let main = SystemPath::new("project/main.py");
    let mut server = TestServerBuilder::new()?
        .with_current_directory(SystemPath::new("editor"))?
        .with_file(main, "x = 1\n")?
        .with_workspace(project, None)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(main, "x = 1\n", 1);

    let edited = "x = 2\n";
    let hover = server.send_request_named(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": server.file_uri(main) },
            "position": { "line": 0, "character": 0 },
            "textHash": text_hash(edited),
        }),
    );
    server.change_workspace_folders([], [project]);
    server = server.wait_until_workspaces_are_initialized();
    server.change_text_document(
        main,
        vec![
            TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: edited.to_owned(),
                },
            ),
        ],
        2,
    );

    let hover = server.await_response::<HoverRequest>(&hover);
    assert!(hover.is_some(), "the held hover was answered with nothing");

    Ok(())
}

/// a folder the client adds that is the working directory the server already stands in is the
/// same project, taken over by the client rather than made again
#[test]
fn folder_added_that_is_the_working_directory() -> Result<()> {
    let project = SystemPath::new("project");
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_current_directory(project)?
        .with_files(EDITOR_AND_PROJECTS.iter().copied())?
        .build()
        .wait_until_workspaces_are_initialized();

    server.add_workspace_folder(project, None)?;
    server.change_workspace_folders([project], []);

    assert_snapshot!(workspace_answers(&mut server)?, @r#"
    tests:
    	<root>/project/test_project.py ["test_project"]
    tests of test_project.py: "test_project"
    diagnostics:
    <root>/project/test_project.py
    	3:0..3:7[WARNING]: Name `missing` used when not defined
    untitled: 0:0..0:7[WARNING]: Name `missing` used when not defined
    "#);

    // the client named it, so removing it leaves the client naming none: the working directory
    // is asked about again, as a workspace of the server's own
    server.change_workspace_folders([], [project]);
    server = server.wait_until_workspaces_are_initialized();
    assert_snapshot!(workspace_answers(&mut server)?, @r#"
    tests:
    	<root>/project/test_project.py ["test_project"]
    tests of test_project.py: "test_project"
    diagnostics:
    <root>/project/test_project.py
    	3:0..3:7[WARNING]: Name `missing` used when not defined
    untitled: 0:0..0:7[WARNING]: Name `missing` used when not defined
    "#);

    Ok(())
}

/// the diagnostics of an open file of the project, which a server checking open files only
/// checks while the project has it open, and of an unsaved document
fn open_document_answers(server: &mut TestServer, untitled: &Uri) -> String {
    let main = condensed_document_diagnostic_snapshot(
        server.document_diagnostic_request("project/main.py", None),
    );
    let untitled = untitled_diagnostics(server, untitled);
    format!("main.py: {main}\nuntitled: {untitled}")
}

/// a document the client opened before it added the folder that holds it is open in the folder's
/// project, as one opened after is: a server checking open files only checks it, and an unsaved
/// document, which the server checks in its first project, is known to that project
#[test]
fn documents_opened_before_the_folder_is_added() -> Result<()> {
    let project = SystemPath::new("project");
    let main = SystemPath::new("project/main.py");
    let untitled = Uri::parse("untitled:Untitled-1")?;

    let mut server = TestServerBuilder::new()?
        .with_current_directory(SystemPath::new("editor"))?
        .with_file(main, "missing\n")?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(main, "missing\n", 1);
    server.open_virtual_text_document(SystemVirtualPath::new(untitled.as_str()), "missing\n", 1)?;
    server.add_workspace_folder(project, None)?;
    server.change_workspace_folders([project], []);
    server = server.wait_until_workspaces_are_initialized();
    let late = open_document_answers(&mut server, &untitled);

    assert_snapshot!(late, @"
    main.py: 0:0..0:7[ERROR]: Name `missing` used when not defined
    untitled: 0:0..0:7[ERROR]: Name `missing` used when not defined
    ");

    let mut fresh = TestServerBuilder::new()?
        .with_current_directory(SystemPath::new("editor"))?
        .with_file(main, "missing\n")?
        .with_workspace(project, None)?
        .build()
        .wait_until_workspaces_are_initialized();
    fresh.open_text_document(main, "missing\n", 1);
    fresh.open_virtual_text_document(SystemVirtualPath::new(untitled.as_str()), "missing\n", 1)?;
    assert_eq!(late, open_document_answers(&mut fresh, &untitled));

    Ok(())
}

/// a client that does not pull diagnostics is sent those of a document it opened before it added
/// the folder that holds it, as the folder's project checks it: here inside the working directory
/// the server started in, whose project checked it with other settings
#[test]
fn documents_opened_before_the_folder_is_added_without_pull_diagnostics() -> Result<()> {
    let project = SystemPath::new("project");
    let main = SystemPath::new("project/main.py");
    let mut server = TestServerBuilder::new()?
        .enable_pull_diagnostics(false)
        .with_file(main, "missing\n")?
        .with_file(
            "project/ty.toml",
            "[rules]\nunresolved-reference = 'warn'\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(main, "missing\n", 1);
    let opened = server.await_notification::<PublishDiagnosticsNotification>();

    server.add_workspace_folder(project, None)?;
    server.change_workspace_folders([project], []);
    server = server.wait_until_workspaces_are_initialized();
    let added = server.await_notification::<PublishDiagnosticsNotification>();

    let messages = |params: &PublishDiagnosticsParams| -> Vec<String> {
        params
            .diagnostics
            .iter()
            .map(|diagnostic| format!("{:?}: {:?}", diagnostic.severity, diagnostic.message))
            .collect()
    };
    assert_eq!(
        messages(&opened),
        [r#"Some(Error): String("Name `missing` used when not defined")"#]
    );
    assert_eq!(added.uri, server.file_uri(main));
    assert_eq!(
        messages(&added),
        [r#"Some(Warning): String("Name `missing` used when not defined")"#]
    );

    Ok(())
}

/// a document the client opened before it added the folder that holds it, and that is not on
/// disk, is a file of the folder's project as it is of one that existed when it was opened
#[test]
fn document_not_on_disk_opened_before_the_folder_is_added() -> Result<()> {
    let project = SystemPath::new("project");
    let unsaved = SystemPath::new("project/unsaved.py");
    let workspace = |server: &mut TestServer| {
        let root = server
            .file_uri("")
            .as_str()
            .trim_end_matches('/')
            .to_owned();
        condensed_workspace_diagnostic_snapshot(server.workspace_diagnostic_request(None, None))
            .replace(&root, "<root>")
    };

    let mut server = start_without_workspace_folders(&[("project/main.py", "")])?;
    server.open_text_document(unsaved, "missing\n", 1);
    server.add_workspace_folder(project, None)?;
    server.change_workspace_folders([project], []);
    server = server.wait_until_workspaces_are_initialized();
    let late = workspace(&mut server);

    assert_snapshot!(late, @"
    <root>/project/unsaved.py
    	0:0..0:7[ERROR]: Name `missing` used when not defined
    ");

    let mut fresh = TestServerBuilder::new()?
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_current_directory(SystemPath::new("editor"))?
        .with_file("project/main.py", "")?
        .with_workspace(project, None)?
        .build()
        .wait_until_workspaces_are_initialized();
    fresh.open_text_document(unsaved, "missing\n", 1);
    assert_eq!(late, workspace(&mut fresh));

    Ok(())
}

/// an unsaved document is checked in the server's first project, and when the client removes
/// that project's folder it is checked in the project that is first from then on
#[test]
fn unsaved_document_when_its_project_is_removed() -> Result<()> {
    let root1 = SystemPath::new("root1");
    let root2 = SystemPath::new("root2");
    let untitled = Uri::parse("untitled:Untitled-1")?;
    let mut server = TestServerBuilder::new()?
        .with_file(root1.join("main.py"), "")?
        .with_file(
            root2.join("ty.toml"),
            "[rules]\nunresolved-reference = 'warn'\n",
        )?
        .with_workspace(root1, None)?
        .with_workspace(root2, None)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_virtual_text_document(SystemVirtualPath::new(untitled.as_str()), "missing\n", 1)?;

    server.change_workspace_folders([], [root1]);

    assert_snapshot!(
        untitled_diagnostics(&mut server, &untitled),
        @"0:0..0:7[WARNING]: Name `missing` used when not defined"
    );

    Ok(())
}

/// Asks for workspace diagnostics in a way that anticipates "long polling."
///
/// This specifically occurs when there aren't any workspace diagnostics
/// to report. We use this technique in some (weird) tests where there aren't
/// any workspaces remaining, and thus expect to not receive any diagnostics.
///
/// This also initiates a shutdown of the server, which ultimately cancels
/// the long polling and returns (an expected empty) workspace diagnostic
/// response.
///
/// NOTE: Using this sparingly, since the way this asserts that long polling
/// is occurring is by sending a request with a 2-second timeout that we
/// expect to never have a response for.
fn get_expected_empty_workspace_diagnostics_and_shutdown(
    mut server: TestServer,
) -> WorkspaceDiagnosticReport {
    let request_id = send_workspace_diagnostic_request(&mut server);
    assert_workspace_diagnostics_suspends_for_long_polling(&mut server, &request_id);
    shutdown_and_await_workspace_diagnostic(server, &request_id)
}

#[track_caller]
fn assert_hover(server: &mut TestServer, path: &SystemPath, position: Position, expected: &str) {
    let hover = server
        .hover_request(path, position)
        .expect("hover response");
    let Contents::MarkupContent(markup) = hover.contents else {
        panic!("expected markup");
    };
    assert_eq!(markup.value, expected);
}
