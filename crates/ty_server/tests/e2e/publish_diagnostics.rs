use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result};
use lsp_types::{
    DidOpenTextDocumentNotification, DidOpenTextDocumentParams, FileChangeType, FileEvent,
    LanguageKind, Message, Position, PublishDiagnosticsNotification, Range,
    TextDocumentContentChangePartial, TextDocumentContentChangeWholeDocument, TextDocumentItem,
    Uri,
};
use ruff_db::system::{SystemPath, SystemVirtualPath};
use ruff_python_trivia::textwrap::dedent;
use ty_server::ClientOptions;

use crate::notebook::NotebookBuilder;
use crate::{TestServer, TestServerBuilder};

#[test]
fn on_did_open() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn full_diagnostic_output() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, foo_content)?
        .with_full_diagnostic_output()
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

/// a client that is pushed diagnostics is told of a refused transpile the same way, and told
/// again once an edit takes the refusal away
#[test]
fn a_refused_transpile_is_published_and_cleared() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let clash = SystemPath::new("src/clash.by");
    let clash_content = "from typing import Optional\n\nx = Some(3)\nprint(x!)\n";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(clash, clash_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    let refusals = |diagnostics: &[lsp_types::Diagnostic]| {
        diagnostics
            .iter()
            .filter(|diagnostic| {
                diagnostic.code == Some(lsp_types::Code::String("transpile-refused".to_string()))
            })
            .map(|diagnostic| diagnostic.range)
            .collect::<Vec<_>>()
    };

    server.open_text_document(clash, clash_content, 1);
    let published = server.await_notification::<PublishDiagnosticsNotification>();
    assert_eq!(
        refusals(&published.diagnostics),
        vec![Range::new(Position::new(0, 19), Position::new(0, 27))]
    );

    let renamed = "from typing import Optional as Opt\n\nx = Some(3)\nprint(x!)\n";
    server.change_text_document(
        clash,
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: renamed.to_string(),
                },
            ),
        ],
        2,
    );
    let published = server.await_notification::<PublishDiagnosticsNotification>();
    assert_eq!(published.version, Some(2));
    assert_eq!(refusals(&published.diagnostics), vec![]);

    Ok(())
}

/// Tests that we get diagnostics for a file that is NOT saved to
/// disk when using `OpenFilesOnly` diagnostic mode.
#[test]
fn on_did_open_non_existing_file_open_files_only() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(
            workspace_root,
            Some(
                ClientOptions::default()
                    .with_diagnostic_mode(ty_server::DiagnosticMode::OpenFilesOnly),
            ),
        )?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

/// Tests that we get diagnostics for a file that is NOT saved to disk when
/// using `Workspace` diagnostic mode.
///
/// Basically, ty currently doesn't know whether a `file://...` path refers
/// to a file that doesn't exist or not. To work around that, we always check
/// the open file set for whether we should "check" a file or not.
#[test]
fn on_did_open_non_existing_file_workspace_with_file_uri() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(
            workspace_root,
            Some(
                ClientOptions::default().with_diagnostic_mode(ty_server::DiagnosticMode::Workspace),
            ),
        )?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

/// Like `on_did_open_non_existing_file_workspace_with_file_uri`, but uses
/// a `untitled://...` URI instead of `file://...`.
///
/// Notably, this makes diagnostics for opened files that aren't saved to
/// disk yet work without needing to check the open file set explicitly. It's
/// because ty follows the LSP protocol convention that URIs to files that
/// _don't_ use the `file` scheme refer to documents that aren't saved to disk
/// yet. So ty correctly detects this as a virtual file and returns diagnostics
/// for it.
///
/// Ref: <https://github.com/astral-sh/ruff/issues/15392>
/// Ref: <https://github.com/neovim/neovim/issues/21276>
/// Ref: <https://github.com/microsoft/language-server-protocol/issues/1030>
#[test]
fn on_did_open_non_existing_file_workspace_with_untitled_uri() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemVirtualPath::new("untitled:foo.py");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(
            workspace_root,
            Some(
                ClientOptions::default().with_diagnostic_mode(ty_server::DiagnosticMode::Workspace),
            ),
        )?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_virtual_text_document(foo, foo_content, 1)?;
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

/// a document is basedpython by the extension of its path whatever the uri's scheme, and by the
/// language the client opened it in when the path has no extension that says: an editor's
/// console, `untitled:console-1.by`, and its `untitled:Untitled-1`, which it calls `basedpython`,
/// both accept a `let`. a document the client calls python is python
#[test]
fn a_document_s_dialect_is_its_extension_or_its_language() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    let source = "let rate = 0.2\nprint(rate)\n";
    let mut by_document = BTreeMap::new();
    for (uri, language) in [
        ("untitled:console-1.by", "basedpython"),
        ("untitled:console-2.by", "python"),
        ("vscode-vfs://github/app/main.by", "python"),
        ("untitled:Untitled-3", "basedpython"),
        ("inmemory://model/4", "by"),
        ("untitled:Untitled-5", "python"),
        ("untitled:script-6.py", "basedpython"),
    ] {
        server.send_notification::<DidOpenTextDocumentNotification>(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: Uri::parse(uri)?,
                language_id: LanguageKind::from(language.to_string()),
                version: 1,
                text: source.to_string(),
            },
        });
        let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
        let messages: Vec<String> = diagnostics
            .diagnostics
            .iter()
            .map(|diagnostic| match &diagnostic.message {
                Message::String(message) => message.clone(),
                Message::MarkupContent(content) => content.value.clone(),
            })
            .collect();
        by_document.insert(format!("{uri} ({language})"), messages);
    }

    insta::assert_debug_snapshot!(by_document, @r#"
    {
        "inmemory://model/4 (by)": [],
        "untitled:Untitled-3 (basedpython)": [],
        "untitled:Untitled-5 (python)": [
            "`let` declarations are not valid in .py files",
        ],
        "untitled:console-1.by (basedpython)": [],
        "untitled:console-2.by (python)": [],
        "untitled:script-6.py (basedpython)": [
            "`let` declarations are not valid in .py files",
        ],
        "vscode-vfs://github/app/main.by (python)": [],
    }
    "#);

    Ok(())
}

#[test]
fn workspace_publishes_settings_diagnostics_without_pull_support() -> Result<()> {
    let manifest = SystemPath::new("src/pyproject.toml");
    let pyproject = dedent(
        r#"
        [tool.ty.rules]
        unknown-rule = "warn"
        "#,
    );
    let mut server = TestServerBuilder::new()?
        .with_workspace(
            SystemPath::new("src"),
            Some(
                ClientOptions::default().with_diagnostic_mode(ty_server::DiagnosticMode::Workspace),
            ),
        )?
        .with_file(manifest, pyproject)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    let initial = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_json_snapshot!(initial, @r#"
    {
      "uri": "file://<temp_dir>/src/pyproject.toml",
      "diagnostics": [
        {
          "range": {
            "start": {
              "line": 2,
              "character": 0
            },
            "end": {
              "line": 2,
              "character": 12
            }
          },
          "severity": 2,
          "code": "unknown-rule",
          "source": "ty",
          "message": "Unknown rule `unknown-rule`. Did you mean `unknown-mark`?"
        }
      ]
    }
    "#);

    // We used to push the unknown-rule warning at startup, then skip the notification
    // that clears it once workspace mode took effect.
    server.write_file(manifest, "[tool.ty.rules]")?;
    server.did_change_watched_file(manifest, FileChangeType::Changed);
    let cleared = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_json_snapshot!(cleared, @r#"
    {
      "uri": "file://<temp_dir>/src/pyproject.toml",
      "diagnostics": []
    }
    "#);

    Ok(())
}

#[test]
fn no_settings_diagnostics_at_startup_when_diagnostics_are_off() -> Result<()> {
    let pyproject = dedent(
        r#"
        [tool.ty.rules]
        unknown-rule = "warn"
        "#,
    );
    let server = TestServerBuilder::new()?
        .with_workspace(
            SystemPath::new("src"),
            Some(ClientOptions::default().with_diagnostic_mode(ty_server::DiagnosticMode::Off)),
        )?
        .with_file("src/pyproject.toml", pyproject)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    // We used to push the unknown-rule warning for pyproject.toml before applying
    // the diagnostic mode. Dropping the server checks for unexpected notifications.
    drop(server);

    Ok(())
}

#[test]
fn on_did_open_diagnostics_off() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(
            workspace_root,
            Some(ClientOptions::default().with_diagnostic_mode(ty_server::DiagnosticMode::Off)),
        )?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server
        .try_await_notification::<PublishDiagnosticsNotification>(Some(Duration::from_millis(100)));

    assert!(
        diagnostics.is_err(),
        "Server should not send a publish diagnostics notification when diagnostics are off"
    );

    Ok(())
}

#[test]
fn on_did_change() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let _ = server.await_notification::<PublishDiagnosticsNotification>();

    let changes = vec![
        lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
            TextDocumentContentChangeWholeDocument {
                text: "def foo() -> int: return 42".to_string(),
            },
        ),
    ];

    server.change_text_document(foo, changes, 2);

    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    assert_eq!(diagnostics.version, Some(2));

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn on_did_open_invalid_script_reports_only_configuration_diagnostics() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let script = SystemPath::new("src/script.py");
    let content = r#"# /// script
# requires-python =
# ///

def function():
    unused = 1
    return missing
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(script, content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(script, content, 1);

    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn on_did_change_invalid_script_metadata_restores_semantic_diagnostics() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let script = SystemPath::new("src/script.py");
    let invalid = r#"# /// script
# requires-python =
# ///

missing
"#;
    let valid = r#"# /// script
# requires-python = ">=3.12"
# ///

missing
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(script, invalid)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(script, invalid, 1);
    let initial = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(initial);

    server.change_text_document(
        script,
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: valid.to_string(),
                },
            ),
        ],
        2,
    );

    let updated = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(updated);

    Ok(())
}

#[test]
fn on_did_change_script_python_requirement() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let script = SystemPath::new("src/script.py");
    let initial = r#"# /// script
# requires-python = ">=3.12"
# ///

PythonFinalizationError
"#;
    let updated = r#"# /// script
# requires-python = ">=3.13"
# ///

PythonFinalizationError
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(script, initial)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(script, initial, 1);
    let initial_diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(initial_diagnostics);

    server.change_text_document(
        script,
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: updated.to_string(),
                },
            ),
        ],
        2,
    );

    let updated_diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(updated_diagnostics, @r#"
    PublishDiagnosticsParams {
        uri: Url {
            scheme: "file",
            cannot_be_a_base: false,
            username: "",
            password: None,
            host: None,
            port: None,
            path: "<temp_dir>/src/script.py",
            query: None,
            fragment: None,
        },
        version: Some(
            2,
        ),
        diagnostics: [],
    }
    "#);

    Ok(())
}

#[test]
fn on_did_open_virtual_script_reports_invalid_metadata() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let script = SystemVirtualPath::new("untitled:script.py");
    let content = r#"# /// script
# requires-python =
# ///

missing
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_virtual_text_document(script, content, 1)?;

    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn on_did_open_virtual_script_uses_its_python_requirement() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let script = SystemVirtualPath::new("untitled:script.py");
    let content = r#"# /// script
# requires-python = ">=3.13"
# ///

PythonFinalizationError
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_virtual_text_document(script, content, 1)?;

    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(diagnostics, @r#"
    PublishDiagnosticsParams {
        uri: Url {
            scheme: "untitled",
            cannot_be_a_base: true,
            username: "",
            password: None,
            host: None,
            port: None,
            path: "script.py",
            query: None,
            fragment: None,
        },
        version: Some(
            1,
        ),
        diagnostics: [],
    }
    "#);

    Ok(())
}

#[test]
fn on_did_open_virtual_script_reports_inline_configuration_diagnostics() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let script = SystemVirtualPath::new("untitled:script.py");
    let content = r#"# /// script
# [tool.ty.rules]
# unknown-rule = "warn"
# ///
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_virtual_text_document(script, content, 1)?;

    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn on_did_save_publishes_open_file_documents() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let lib = SystemPath::new("src/lib.py");
    let main = SystemPath::new("src/main.py");

    let lib_content = "x: str = ''\n";
    let main_content = "\
from typing import assert_type
from lib import x

assert_type(x, str)
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(lib, lib_content)?
        .with_file(main, main_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(lib, lib_content, 1);
    server.await_notification::<PublishDiagnosticsNotification>();

    server.open_text_document(main, main_content, 1);
    server.await_notification::<PublishDiagnosticsNotification>();

    let mut notebook = NotebookBuilder::virtual_file("src/notebook.ipynb");
    let notebook_import = notebook.add_python_cell("from lib import x\n");
    let notebook_main_content = "\
from typing import assert_type

assert_type(x, str)
";
    let notebook_main = notebook.add_python_cell_with_version(notebook_main_content, 1);
    notebook.open(&mut server);
    // Opening the notebook publishes diagnostics for both notebook cells:
    // `src/notebook.ipynb#0` and `src/notebook.ipynb#1`.
    server.collect_publish_diagnostic_notifications(2);

    server.change_text_document(
        lib,
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: "x: int = 1\n".to_string(),
                },
            ),
        ],
        2,
    );
    // Drain the diagnostics for `src/lib.py` triggered by `textDocument/didChange`
    // before asserting on the diagnostics triggered by `textDocument/didSave`.
    server.await_notification::<PublishDiagnosticsNotification>();

    server.save_text_document(lib);

    // Saving `src/lib.py` publishes four diagnostic notifications:
    // - one for `src/lib.py`,
    // - one for `src/main.py`, and
    // - two for `src/notebook.ipynb`, one per notebook cell (`#0` and `#1`).
    let diagnostics = collect_publish_diagnostic_notifications_with_versions(&mut server, 4);
    assert_eq!(diagnostics[&notebook_import].version, Some(0));
    assert_eq!(diagnostics[&notebook_main].version, Some(1));
    let diagnostics = diagnostics
        .into_iter()
        .map(|(uri, diagnostics)| (uri, diagnostics.diagnostics))
        .collect::<BTreeMap<_, _>>();
    insta::assert_json_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn on_did_change_invalid_tuple_assignment_target_does_not_panic() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
something, somethingelse = (1, 2)
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let _ = server.await_notification::<PublishDiagnosticsNotification>();

    server.change_text_document(
        foo,
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangePartial(
                TextDocumentContentChangePartial {
                    range: Range::new(Position::new(0, 11), Position::new(0, 24)),
                    text: "not".to_string(),
                    ..Default::default()
                },
            ),
        ],
        2,
    );

    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    assert_eq!(diagnostics.version, Some(2));

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn on_did_change_nested_invalid_tuple_assignment_target_does_not_panic() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
something, somethingelse = (1, 2)
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let _ = server.await_notification::<PublishDiagnosticsNotification>();

    server.change_text_document(
        foo,
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangePartial(
                TextDocumentContentChangePartial {
                    range: Range::new(Position::new(0, 11), Position::new(0, 24)),
                    text: "not x".to_string(),
                    ..Default::default()
                },
            ),
        ],
        2,
    );

    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    assert_eq!(diagnostics.version, Some(2));

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn on_did_change_diagnostics_off() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(
            workspace_root,
            Some(ClientOptions::default().with_diagnostic_mode(ty_server::DiagnosticMode::Off)),
        )?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    let changes = vec![
        lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
            TextDocumentContentChangeWholeDocument {
                text: "def foo() -> int: return 42".to_string(),
            },
        ),
    ];

    server.change_text_document(foo, changes, 2);

    let diagnostics = server
        .try_await_notification::<PublishDiagnosticsNotification>(Some(Duration::from_millis(100)));

    assert!(
        diagnostics.is_err(),
        "Server should not send a publish diagnostics notification when diagnostics are off"
    );

    Ok(())
}

#[test]
fn message_without_related_information_support() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = r#"
from typing import assert_type

assert_type("test", list[str])
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn message_with_related_information_support() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = r#"
from typing import assert_type

assert_type("test", list[str])
"#;

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, foo_content)?
        .enable_diagnostic_related_information(true)
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn on_did_change_watched_files() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let bar = SystemPath::new("src/bar.py");
    let foo_content = "\
def foo() -> str:
    print(a)
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, "")?
        .with_file(bar, "")?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    let foo = server.file_path(foo);
    let foo_uri = server.file_uri(&foo);
    let bar = server.file_path(bar);

    server.open_text_document(&foo, "import bar\n", 1);

    let _open_diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    let mut notebook = NotebookBuilder::virtual_file("src/notebook.ipynb");
    let first_cell = notebook.add_python_cell("x = 1\n");
    let second_cell = notebook.add_python_cell("x\n");
    notebook.open(&mut server);
    server.collect_publish_diagnostic_notifications(2);

    std::fs::write(&foo, foo_content)?;
    // a module the open document imports, which the editor does not hold
    std::fs::write(&bar, "x = 1\n")?;

    server.did_change_watched_files(vec![
        FileEvent {
            uri: foo_uri.clone(),
            kind: FileChangeType::Changed,
        },
        FileEvent {
            uri: server.file_uri(&bar),
            kind: FileChangeType::Changed,
        },
    ]);

    let mut diagnostics = collect_publish_diagnostic_notifications_with_versions(&mut server, 3);
    assert_eq!(diagnostics[&first_cell].version, Some(0));
    assert_eq!(diagnostics[&second_cell].version, Some(0));

    let extra_diagnostics = server
        .try_await_notification::<PublishDiagnosticsNotification>(Some(Duration::from_millis(100)));
    assert!(
        extra_diagnostics.is_err(),
        "Server should publish diagnostics once per open document"
    );

    let diagnostics = diagnostics
        .remove(&foo_uri)
        .with_context(|| format!("Expected diagnostics for {foo_uri}"))?;

    // Note how ty reports no diagnostics here. This is because
    // the contents received by didOpen/didChange take precedence over the file
    // content on disk. Or, more specifically, because the revision
    // of the file is not bumped, because it still uses the version
    // from the `didOpen` notification but we don't have any notification
    // that we can use here.
    insta::assert_json_snapshot!(diagnostics);

    Ok(())
}

/// A change on disk to a document the editor holds changes nothing the server answers from: the
/// editor's text is what it checks. Publishing every open document's diagnostics again would
/// tell the client nothing it did not already have.
#[test]
fn on_did_change_watched_files_for_an_open_document_publishes_nothing() -> Result<()> {
    let foo = SystemPath::new("src/foo.py");

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(foo, "")?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, "", 1);
    let _open_diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    server.write_file(foo, "def foo() -> str:\n    print(a)\n")?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(foo),
        kind: FileChangeType::Changed,
    }]);

    let diagnostics = server
        .try_await_notification::<PublishDiagnosticsNotification>(Some(Duration::from_millis(500)));
    assert!(
        diagnostics.is_err(),
        "a change to the disk copy of an open document is not a change: {diagnostics:?}"
    );

    Ok(())
}

#[test]
fn on_did_change_watched_files_pull_diagnostics() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    print(a)
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, "")?
        .enable_pull_diagnostics(true)
        .build()
        .wait_until_workspaces_are_initialized();

    let foo = server.file_path(foo);

    server.open_text_document(&foo, "", 1);

    std::fs::write(&foo, foo_content)?;

    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(foo),
        kind: FileChangeType::Changed,
    }]);

    let diagnostics = server
        .try_await_notification::<PublishDiagnosticsNotification>(Some(Duration::from_millis(100)));

    assert!(
        diagnostics.is_err(),
        "Server should not send a publish diagnostic notification if the client supports pull diagnostics"
    );

    Ok(())
}

#[test]
fn on_did_open_file_without_extension_but_python_language() -> Result<()> {
    let foo = SystemPath::new("src/foo");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

/// `JupyterLab` presents notebook virtual documents to language servers as simple text files:
/// <https://github.com/jupyterlab/jupyterlab/blob/f51404192bf6d0ff79187c884f21e1f91b928146/packages/lsp/src/virtual/document.ts#L308-L314>
#[test]
fn on_did_open_ipynb_file_with_python_language() -> Result<()> {
    let foo = SystemPath::new("src/foo.ipynb");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    let [diagnostic] = diagnostics.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {diagnostics:#?}");
    };
    let Message::String(message) = &diagnostic.message else {
        panic!(
            "expected string-type diagnostic message, got {:#?}",
            diagnostic.message
        );
    };

    insta::assert_snapshot!(
        message,
        @"Return type does not match returned value: expected `str`, found `Literal[42]`"
    );

    Ok(())
}

#[test]
fn changing_language_of_file_without_extension() -> Result<()> {
    let foo = SystemPath::new("src/foo");
    let foo_content = "\
def foo() -> str:
    return 42
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    insta::assert_debug_snapshot!(diagnostics);

    server.close_text_document(foo);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
    insta::assert_debug_snapshot!(diagnostics);

    let params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: server.file_uri(foo),
            language_id: LanguageKind::new("text"),
            version: 1,
            text: foo_content.to_string(),
        },
    };
    server.send_notification::<DidOpenTextDocumentNotification>(params);
    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn invalid_syntax_with_syntax_errors_disabled() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo(
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(
            workspace_root,
            Some(ClientOptions::default().with_show_syntax_errors(false)),
        )?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();

    insta::assert_debug_snapshot!(diagnostics);

    Ok(())
}

/// a module that takes the checker a while: long enough that the server reads the messages sent
/// after opening it before its check is done
fn slow_to_check() -> String {
    let definition = "def fN(a: int, b: str = \"N\") -> list[int | str]:\n    return [a + N, b * a]\n\nyN = fN(len(str(fN(1))))\n\n";
    (0..1500)
        .map(|i| definition.replace('N', &i.to_string()))
        .collect()
}

enum CommandLineRequest {}

impl lsp_types::Request for CommandLineRequest {
    type Params = serde_json::Value;
    type Result = serde_json::Value;
    const METHOD: lsp_types::LspRequestMethod<'static> =
        lsp_types::LspRequestMethod::Custom("by/commandLine");
    const MESSAGE_DIRECTION: lsp_types::MessageDirection =
        lsp_types::MessageDirection::ClientToServer;
}

/// the check of an opened document runs beside the main loop, so a request the main loop answers
/// itself is answered while the check runs, rather than after it
#[test]
fn a_document_s_check_does_not_hold_up_other_messages() -> Result<()> {
    let slow = SystemPath::new("src/slow.py");
    let text = slow_to_check();
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(slow, &text)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(slow, &text, 1);
    server.send_request_await::<CommandLineRequest>(serde_json::Value::Null);
    assert!(
        !server
            .notifications
            .iter()
            .any(|notification| notification.method
                == <PublishDiagnosticsNotification as lsp_types::Notification>::METHOD.as_str()),
        "the diagnostics were published before the server answered the next request"
    );

    let diagnostics = server
        .try_await_notification::<PublishDiagnosticsNotification>(Some(Duration::from_secs(300)))?;
    assert_eq!(diagnostics.uri, server.file_uri(slow));
    assert_eq!(diagnostics.version, Some(1));
    Ok(())
}

/// an edit that lands while the check of the version before it runs cancels that check: the
/// diagnostics published are the edited version's alone
#[test]
fn an_edit_cancels_the_check_of_the_version_before_it() -> Result<()> {
    let slow = SystemPath::new("src/slow.py");
    let text = slow_to_check();
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(slow, &text)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(slow, &text, 1);
    server.change_text_document(
        slow,
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: "x: int = \"one\"\n".to_string(),
                },
            ),
        ],
        2,
    );

    let diagnostics = server
        .try_await_notification::<PublishDiagnosticsNotification>(Some(Duration::from_secs(300)))?;
    assert_eq!(diagnostics.version, Some(2));
    assert_eq!(diagnostics.diagnostics.len(), 1);
    Ok(())
}

/// opening another document while the check of the first runs cancels that check, which is then
/// worked out again: both documents' diagnostics are published
#[test]
fn opening_another_document_does_not_lose_the_diagnostics_of_the_first() -> Result<()> {
    let slow = SystemPath::new("src/slow.py");
    let other = SystemPath::new("src/other.py");
    let text = slow_to_check();
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(slow, &text)?
        .with_file(other, "x: int = \"one\"\n")?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(slow, &text, 1);
    server.open_text_document(other, "x: int = \"one\"\n", 1);

    let mut published = BTreeMap::new();
    for _ in 0..2 {
        let diagnostics = server.try_await_notification::<PublishDiagnosticsNotification>(Some(
            Duration::from_secs(60),
        ))?;
        published.insert(
            diagnostics.uri,
            (diagnostics.version, diagnostics.diagnostics.len()),
        );
    }
    assert_eq!(published.get(&server.file_uri(slow)), Some(&(Some(1), 0)));
    assert_eq!(published.get(&server.file_uri(other)), Some(&(Some(1), 1)));
    Ok(())
}

fn collect_publish_diagnostic_notifications_with_versions(
    server: &mut TestServer,
    count: usize,
) -> BTreeMap<Uri, lsp_types::PublishDiagnosticsParams> {
    let mut results = BTreeMap::new();

    for _ in 0..count {
        let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
        let uri = diagnostics.uri.clone();

        assert!(
            results.insert(uri.clone(), diagnostics).is_none(),
            "Received multiple publish diagnostic notifications for {uri}"
        );
    }

    results
}

mod uv_metadata {
    #[cfg(feature = "test-uv")]
    use std::process::Command;

    use anyhow::Result;
    #[cfg(feature = "test-uv")]
    use lsp_types::Message;
    use lsp_types::{Code, PublishDiagnosticsNotification};
    use ruff_db::diagnostic::DiagnosticId;
    use ruff_db::system::SystemPath;
    use ruff_python_trivia::textwrap::dedent;
    use serde_json::json;
    use ty_project::UseUv;
    #[cfg(feature = "test-uv")]
    use ty_project::uv_test_env_vars;
    #[cfg(feature = "test-uv")]
    use ty_server::{ClientOptions, DiagnosticMode};

    use crate::TestServerBuilder;

    #[cfg(feature = "test-uv")]
    #[test]
    fn uv_error_includes_summary_and_details() -> Result<()> {
        let script = SystemPath::new("src/script.py");
        let source = dedent(
            "
            # /// script
            # dependencies = ['not a valid requirement ???']
            #
            # [tool.ty]
            # project-manager.script = 'uv'
            # ///

            value = 1
        ",
        );
        let mut server = TestServerBuilder::new()?
            .with_workspace(
                SystemPath::new("src"),
                Some(ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace)),
            )?
            .with_file(script, &source)?
            .with_real_uv()?
            .enable_work_done_progress(true)
            .enable_diagnostic_related_information(true)
            .enable_pull_diagnostics(false)
            .build()
            .wait_until_workspaces_are_initialized();

        server.assert_work_done_progress("Synchronizing scripts")?;
        server.open_text_document(script, source, 1);
        let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
        let [diagnostic] = diagnostics.diagnostics.as_slice() else {
            anyhow::bail!("expected the uv diagnostic: {diagnostics:?}");
        };
        let Message::String(message) = &diagnostic.message else {
            anyhow::bail!("expected a plain-text diagnostic: {diagnostic:?}");
        };
        insta::assert_snapshot!(message, @"
        Setting up the Python environment with uv failed

        error: TOML parse error at line 1, column 17
                 |
               1 | dependencies = ['not a valid requirement ???']
                 |                 ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
               Expected one of `@`, `(`, `<`, `=`, `>`, `~`, `!`, `;`, found `a`
               not a valid requirement ???
                   ^
        error: `uv workspace metadata` exited with status 2
        ");
        Ok(())
    }

    #[cfg(feature = "test-uv")]
    #[test]
    fn project_refresh_reports_progress_and_clears_errors() -> Result<()> {
        let manifest = r#"
[project]
name = "example"
version = "0.1.0"
requires-python = ">=3.8"
"#;
        let mut server = TestServerBuilder::new()?
            .with_workspace(SystemPath::new("src"), None)?
            .with_file(
                "src/pyproject.toml",
                format!(
                    r#"{manifest}
[tool.uv]
package = "invalid"
"#
                ),
            )?
            .with_real_uv()?
            .with_env_var("TY_UV", "1")
            .enable_work_done_progress(true)
            .build()
            .wait_until_workspaces_are_initialized();
        let event = lsp_types::FileEvent {
            uri: server.file_uri("src/pyproject.toml"),
            kind: lsp_types::FileChangeType::Changed,
        };
        let diagnostics = server.collect_publish_diagnostic_notifications(1);
        assert_eq!(diagnostics[&event.uri].len(), 1);
        assert_eq!(
            diagnostics[&event.uri][0].code,
            Some(Code::String(DiagnosticId::ProjectManager.as_str().into()))
        );

        server.write_file("src/pyproject.toml", manifest)?;
        let output = Command::new("uv")
            .env_clear()
            .envs(uv_test_env_vars())
            .current_dir(server.file_path("src"))
            .args(["sync", "--offline"])
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "uv sync failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        server.did_change_watched_files(vec![event.clone()]);

        server.assert_work_done_progress("Refreshing example metadata")?;

        // The existing warning is republished while the refresh is pending, then cleared.
        assert_eq!(
            server.collect_publish_diagnostic_notifications(1),
            diagnostics
        );
        assert!(server.collect_publish_diagnostic_notifications(1)[&event.uri].is_empty());
        Ok(())
    }

    /// the body of a `type def` is code of the workspace, so an untrusted workspace's is not run:
    /// not in the interpreter on `PATH`, and not in one the workspace holds
    #[test]
    fn untrusted_workspace_runs_no_type_function() -> Result<()> {
        let script = SystemPath::new("src/main.by");
        let builder = TestServerBuilder::new()?;
        let ran = builder.file_path("ran");
        let source = format!(
            "type def F[X]:\n    open({:?}, \"w\").close()\n    return int\n\n\ndef f(a: F[str]): ...\n",
            ran.as_str()
        );

        let mut server = builder
            .with_workspace(SystemPath::new("src"), None)?
            .with_file(script, &source)?
            .with_raw_initialization_options(json!({"untrustedWorkspace": true}))
            .enable_pull_diagnostics(false)
            .build()
            .wait_until_workspaces_are_initialized();

        server.open_text_document(script, &source, 1);

        let diagnostics = server
            .await_notification::<PublishDiagnosticsNotification>()
            .diagnostics;
        assert!(
            format!("{diagnostics:?}")
                .contains("type functions are not run in an untrusted workspace"),
            "{diagnostics:?}"
        );
        assert!(
            !ran.as_std_path().exists(),
            "the body of the `type def` ran"
        );
        Ok(())
    }

    /// the environment of an untrusted workspace is the workspace's own too. a `type def` is evaluated
    /// again once an interpreter comes to an environment that had none, which runs it only where the
    /// workspace is trusted
    #[cfg(unix)]
    #[test]
    fn untrusted_workspace_runs_no_interpreter_that_comes_to_its_environment() -> Result<()> {
        let script = SystemPath::new("src/main.by");
        let source = "type def F[X]:\n    return int\n\n\ndef f(a: F[str]): ...\n";
        let interpreter = SystemPath::new("src/.venv/bin/python");

        for is_untrusted in [true, false] {
            let builder = TestServerBuilder::new()?;
            let binaries = builder.file_path("src/.venv/bin");
            std::fs::create_dir_all(binaries.as_std_path())?;
            let mut server = builder
                .with_workspace(SystemPath::new("src"), None)?
                .with_file(script, source)?
                .with_file(
                    "src/.venv/pyvenv.cfg",
                    format!("home = {binaries}\nversion = 3.13\n"),
                )?
                .with_file("src/.venv/lib/python3.13/site-packages/a.py", "")?
                // it writes down that it ran, in a file beside the path it is run by
                .with_script("python", "uv_failing.sh")?
                .with_raw_initialization_options(json!({"untrustedWorkspace": is_untrusted}))
                .build()
                .wait_until_workspaces_are_initialized();
            server.open_text_document(script, source, 1);
            let ran = server.file_path("src/.venv/bin/uv-ran");
            let refused = "type functions are not run in an untrusted workspace";

            let without = format!("{:?}", server.document_diagnostic_request(script, None));
            assert_eq!(without.contains(refused), is_untrusted, "{without}");
            assert!(without.contains("`F` could not be evaluated"), "{without}");
            assert!(!ran.as_std_path().exists());

            std::os::unix::fs::symlink(
                server.file_path("python").as_std_path(),
                server.file_path(interpreter).as_std_path(),
            )?;
            server.did_change_watched_file(interpreter, lsp_types::FileChangeType::Created);
            let with = format!("{:?}", server.document_diagnostic_request(script, None));
            assert_eq!(with.contains(refused), is_untrusted, "{with}");
            assert_eq!(ran.as_std_path().exists(), !is_untrusted, "{with}");
        }
        Ok(())
    }

    #[test]
    fn untrusted_workspace_keeps_semantic_diagnostics() -> Result<()> {
        let workspace_root = SystemPath::new("src");
        let script = SystemPath::new("src/script.py");
        let source = dedent(
            "
            # /// script
            # dependencies = []
            # ///
            missing
            ",
        );

        let mut server = TestServerBuilder::new()?
            .with_workspace(workspace_root, None)?
            .with_file(script, &source)?
            .with_raw_initialization_options(json!({"untrustedWorkspace": true}))
            .with_use_uv(UseUv::On)
            .with_env_var("TY_UV", "true")
            .with_env_var("UV", "missing-ty-script-uv-executable")
            .enable_pull_diagnostics(false)
            .build()
            .wait_until_workspaces_are_initialized();

        server.open_text_document(script, source, 1);

        // An attempted synchronization would replace this with a `project-manager` error.
        let diagnostics = server.await_notification::<PublishDiagnosticsNotification>();
        assert_eq!(diagnostics.uri, server.file_uri(script));
        assert_eq!(
            diagnostics
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.code.as_ref())
                .collect::<Vec<_>>(),
            [Some(&Code::String("unresolved-reference".to_string()))],
        );

        Ok(())
    }

    /// the environment is held pending until the test lets uv run: the diagnostics of the opened
    /// script are worked out beside the main loop, and an environment that arrived before they
    /// were would cancel them
    #[test]
    fn pushes_empty_diagnostics_while_the_initial_environment_is_pending() -> Result<()> {
        let workspace_root = SystemPath::new("src");
        let script = SystemPath::new("src/script.py");
        let source = dedent(
            "
            # /// script
            # dependencies = []
            #
            # [tool.ty]
            # project-manager.script = 'uv'
            # ///

            missing
            ",
        );

        let (builder, uv_release) = TestServerBuilder::new()?.hold_commands();
        let mut server = builder
            .with_workspace(workspace_root, None)?
            .with_file(script, &source)?
            // Exclude the script from discovery so `didOpen` starts its first sync.
            .with_file(
                "src/ty.toml",
                r"
                [src]
                exclude-scripts = true
                ",
            )?
            .with_env_var("UV", "missing-ty-script-uv-executable")
            .enable_pull_diagnostics(false)
            .build()
            .wait_until_workspaces_are_initialized();

        server.open_text_document(script, source, 1);

        let pending = server.await_notification::<PublishDiagnosticsNotification>();
        assert_eq!(pending.uri, server.file_uri(script));
        assert!(pending.diagnostics.is_empty());
        drop(uv_release);

        let synchronized = server.await_notification::<PublishDiagnosticsNotification>();
        assert!(synchronized.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == Some(Code::String(DiagnosticId::ProjectManager.as_str().into()))
        }));
        assert!(!synchronized.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == Some(Code::String("unresolved-reference".to_string()))
        }));

        Ok(())
    }
}

/// what is published last is the last edit's, however many came while a transpile was running
#[test]
fn the_last_of_a_burst_of_edits_is_what_is_published() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let clash = SystemPath::new("src/clash.by");
    let clean = "from typing import Optional as Opt\n\nx = Some(3)\nprint(x!)\n";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(clash, clean)?
        .enable_pull_diagnostics(false)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(clash, clean, 1);
    let published = server.await_notification::<PublishDiagnosticsNotification>();
    assert_eq!(published.version, Some(1));

    let refused = "from typing import Optional\n\nx = Some(3)\nprint(x!)\n";
    let last = 10;
    for version in 2..=last {
        server.change_text_document(
            clash,
            vec![
                lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                    TextDocumentContentChangeWholeDocument {
                        text: if version % 2 == 0 { refused } else { clean }.to_string(),
                    },
                ),
            ],
            version,
        );
    }
    // the last is refused
    server.change_text_document(
        clash,
        vec![
            lsp_types::TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: refused.to_string(),
                },
            ),
        ],
        last + 1,
    );

    let mut seen = 1;
    loop {
        let published = server.await_notification::<PublishDiagnosticsNotification>();
        let version = published.version.expect("a document has a version");
        assert!(version >= seen, "version {version} came after {seen}");
        seen = version;
        if version == last + 1 {
            assert!(
                published
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.code
                        == Some(lsp_types::Code::String("transpile-refused".to_string()))),
                "{:#?}",
                published.diagnostics
            );
            break;
        }
    }

    Ok(())
}
