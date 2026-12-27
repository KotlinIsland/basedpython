//! what `by lint` reports, and its fixes, beside the type checker's

use anyhow::Result;
use lsp_types::{
    CodeAction, CodeActionContext, CodeActionKind, CodeActionParams, CodeActionRequest,
    CodeActionResolveRequest, CodeActionResponse, Diagnostic, DidCloseNotebookDocumentNotification,
    DidCloseNotebookDocumentParams, DidCloseTextDocumentNotification, DidCloseTextDocumentParams,
    DidOpenTextDocumentNotification, DidOpenTextDocumentParams, DocumentDiagnosticReport,
    FileChangeType, LanguageKind, NotebookDocumentIdentifier, PartialResultParams, Position, Range,
    TextDocumentIdentifier, TextDocumentItem, Uri, WorkDoneProgressParams, WorkspaceEdit,
};
use ruff_db::system::SystemPath;
use serde_json::{Map, json};
use ty_project::build_output::BUILD_MANIFEST;
use ty_server::{ClientOptions, DiagnosticMode, WorkspaceOptions};

use crate::diagnostic_snapshots::condensed_workspace_diagnostic_snapshot;
use crate::notebook::NotebookBuilder;
use crate::{PATIENCE, TestServer, TestServerBuilder};

fn server_with(files: &[(&str, &str)]) -> Result<TestServer> {
    let mut builder = TestServerBuilder::new()?
        .with_lint()
        .with_workspace(SystemPath::new("."), None)?;
    for (path, content) in files {
        builder = builder.with_file(path, content)?;
    }
    Ok(builder.build().wait_until_workspaces_are_initialized())
}

fn diagnostics(server: &mut TestServer, path: &str) -> Vec<Diagnostic> {
    let uri = server.file_uri(path);
    diagnostics_at(server, uri)
}

fn diagnostics_at(server: &mut TestServer, uri: Uri) -> Vec<Diagnostic> {
    match server.document_diagnostic_request_at(uri, None) {
        DocumentDiagnosticReport::RelatedFullDocumentDiagnosticReport(report) => {
            report.full_document_diagnostic_report.items
        }
        DocumentDiagnosticReport::RelatedUnchangedDocumentDiagnosticReport(_) => {
            panic!("expected a full report")
        }
    }
}

/// each diagnostic's source and code
fn codes(diagnostics: &[Diagnostic]) -> Vec<String> {
    let mut codes: Vec<_> = diagnostics
        .iter()
        .map(|diagnostic| {
            let code = serde_json::to_value(&diagnostic.code).expect("json");
            format!(
                "{}: {}",
                diagnostic.source.as_deref().unwrap_or_default(),
                code.as_str().unwrap_or_default()
            )
        })
        .collect();
    codes.sort();
    codes
}

fn actions(server: &mut TestServer, path: &str, kind: &'static str) -> Vec<CodeAction> {
    let diagnostics = diagnostics(server, path);
    let uri = server.file_uri(path);
    server
        .send_request_await::<CodeActionRequest>(CodeActionParams {
            text_document: TextDocumentIdentifier { uri },
            range: Range::new(Position::new(0, 0), Position::new(9, 0)),
            context: CodeActionContext {
                diagnostics,
                only: Some(vec![CodeActionKind::new(kind)]),
                trigger_kind: None,
            },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
        .unwrap_or_default()
        .into_iter()
        .filter_map(|action| match action {
            CodeActionResponse::CodeAction(action) => Some(action),
            CodeActionResponse::Command(_) => None,
        })
        .collect()
}

/// `text` with the edits of `edit` made to it
fn edited(text: &str, edit: &WorkspaceEdit) -> String {
    let edit = serde_json::to_value(edit).expect("json");
    let mut edits: Vec<lsp_types::TextEdit> = edit
        .get("changes")
        .and_then(|changes| changes.as_object())
        .and_then(|changes| changes.values().next())
        .cloned()
        .map(|edits| serde_json::from_value(edits).expect("edits"))
        .unwrap_or_default();
    edits.sort_by_key(|edit| (edit.range.start.line, edit.range.start.character));
    let offset = |position: Position| {
        text.split_inclusive('\n')
            .take(position.line as usize)
            .map(str::len)
            .sum::<usize>()
            + position.character as usize
    };
    let mut text_after = text.to_string();
    for edit in edits.iter().rev() {
        text_after.replace_range(
            offset(edit.range.start)..offset(edit.range.end),
            &edit.new_text,
        );
    }
    text_after
}

/// a client that says nothing of linting has it
#[test]
fn a_document_is_linted_unless_the_client_turns_it_off() -> Result<()> {
    for (enabled, expected) in [
        (None, vec!["by lint: E711", "ty: import-not-found"]),
        (Some(false), vec!["ty: import-not-found"]),
    ] {
        let mut builder = TestServerBuilder::new()?
            .with_lint()
            .with_workspace(SystemPath::new("."), None)?
            .with_file(
                "pyproject.toml",
                "[tool.basedpython.lint]\nselect = [\"E711\"]\n",
            )?;
        if let Some(enabled) = enabled {
            builder =
                builder.with_raw_initialization_options(json!({ "lint": { "enable": enabled } }));
        }
        let mut server = builder.build().wait_until_workspaces_are_initialized();
        server.open_text_document("test.py", "import missing\nmissing.x == None\n", 1);
        assert_eq!(codes(&diagnostics(&mut server, "test.py")), expected);
    }
    Ok(())
}

/// an editor that lays a file out sorts its imports as it does
#[test]
fn imports_are_sorted_with_linting_off_and_nothing_is_fixed() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_raw_initialization_options(json!({ "lint": { "enable": false } }))
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    let text = "import sys\nimport os\nprint(os,  sys)\n";
    server.open_text_document("test.py", text, 1);
    for (kind, expected) in [
        (
            "source.organizeImports.by",
            "import os\nimport sys\n\nprint(os,  sys)\n",
        ),
        (
            "source.formatAndOrganizeImports.by",
            "import os\nimport sys\n\nprint(os, sys)\n",
        ),
    ] {
        let actions = actions(&mut server, "test.py", kind);
        let edit = actions[0].edit.as_ref().expect("the action has an edit");
        assert_eq!(edited(text, edit), expected, "{kind}");
    }
    assert!(actions(&mut server, "test.py", "source.fixAll.by").is_empty());
    Ok(())
}

/// `by ty server` stands in for ty's own, beside which an editor runs ruff's
#[test]
fn a_server_that_runs_as_ty_neither_lints_nor_formats() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .running_as_ty()
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    let capabilities = &server
        .initialization_result()
        .expect("the server is initialized")
        .capabilities;
    assert_eq!(capabilities.document_formatting_provider, None);
    assert_eq!(capabilities.document_range_formatting_provider, None);
    assert!(!serde_json::to_string(capabilities)?.contains("source.fixAll"));

    server.open_text_document("test.py", "import os\nos.x == None\n", 1);
    assert_eq!(
        codes(&diagnostics(&mut server, "test.py")),
        ["ty: missing-attribute"]
    );
    Ok(())
}

/// a client can open any file with the server, and only python is linted
#[test]
fn a_file_that_is_not_python_is_not_linted() -> Result<()> {
    let mut server = server_with(&[])?;
    server.open_text_document_as(
        "notes.txt",
        "import os\n",
        1,
        LanguageKind::new("plaintext"),
    );
    let diagnostics = diagnostics(&mut server, "notes.txt");
    assert!(
        !codes(&diagnostics)
            .iter()
            .any(|code| code.starts_with("by lint")),
        "{diagnostics:#?}"
    );
    Ok(())
}

/// where a project has `[tool.basedpython]`, `[tool.ruff]` is not read
#[test]
fn an_override_is_for_its_files_alone() -> Result<()> {
    let mut server = server_with(&[(
        "pyproject.toml",
        r#"[tool.basedpython.lint]
select = ["E711"]

[[tool.basedpython.overrides]]
include = ["quiet.py"]
lint = { ignore = ["E711"] }

[tool.ruff.lint]
select = ["ERA001"]
"#,
    )])?;
    server.open_text_document("loud.py", "import os\nx = os == None\n# y = 1\n", 1);
    server.open_text_document("quiet.py", "import os\nx = os == None\n# y = 1\n", 1);
    assert_eq!(
        codes(&diagnostics(&mut server, "loud.py")),
        ["by lint: E711"]
    );
    assert!(codes(&diagnostics(&mut server, "quiet.py")).is_empty());
    Ok(())
}

/// a closed file has no diagnostics for a client that wants those of open files, the linter's no
/// more than the type checker's
#[test]
fn a_closed_file_is_not_linted_for_a_client_that_wants_open_ones() -> Result<()> {
    let mut server = server_with(&[("test.py", "import os\nx = os == None\n")])?;
    assert!(diagnostics(&mut server, "test.py").is_empty());
    Ok(())
}

#[test]
fn every_file_of_the_workspace_is_linted() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_initialization_options(
            &ClientOptions::default().with_diagnostic_mode(DiagnosticMode::Workspace),
        )
        .with_workspace(SystemPath::new("."), None)?
        .with_file(
            "pyproject.toml",
            "[tool.basedpython.lint]\nselect = [\"E711\"]\n",
        )?
        .with_file("closed.py", "import os\nx = os == None\n")?
        .build()
        .wait_until_workspaces_are_initialized();
    let report = server.workspace_diagnostic_request(None, None);
    let report = condensed_workspace_diagnostic_snapshot(report);
    assert!(report.contains("closed.py"), "{report}");
    assert!(report.contains("Comparison to `None`"), "{report}");
    Ok(())
}

/// no type information depends on `ruff.toml`, and what is linted does
#[test]
fn a_change_to_ruffs_configuration_is_followed() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .enable_workspace_diagnostic_refresh(true)
        .with_workspace(SystemPath::new("."), None)?
        .with_file("ruff.toml", "lint.select = [\"E711\"]\n")?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document("test.py", "import os\nx = os == None\n", 1);
    assert_eq!(
        codes(&diagnostics(&mut server, "test.py")),
        ["by lint: E711"]
    );

    server.write_file("ruff.toml", "lint.select = [\"E712\"]\n")?;
    server.did_change_watched_file("ruff.toml", FileChangeType::Changed);
    assert!(server.try_await_diagnostic_refresh(PATIENCE));
    assert!(diagnostics(&mut server, "test.py").is_empty());
    Ok(())
}

/// ruff's configuration can extend a file of any name
#[test]
fn a_change_to_an_extended_configuration_is_followed() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .enable_workspace_diagnostic_refresh(true)
        .with_workspace(SystemPath::new("."), None)?
        .with_file("ruff.toml", "extend = \"base.toml\"\n")?
        .with_file("base.toml", "lint.select = [\"E711\"]\n")?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document("test.py", "import os\nx = os == None\n", 1);
    assert_eq!(
        codes(&diagnostics(&mut server, "test.py")),
        ["by lint: E711"]
    );

    server.write_file("base.toml", "lint.select = [\"E712\"]\n")?;
    server.did_change_watched_file("base.toml", FileChangeType::Changed);
    assert!(server.try_await_diagnostic_refresh(PATIENCE));
    assert!(diagnostics(&mut server, "test.py").is_empty());
    Ok(())
}

/// the cells of a notebook have new addresses when it is opened again
#[test]
fn a_reopened_notebook_is_linted_by_its_new_cells() -> Result<()> {
    let mut server = server_with(&[(
        "pyproject.toml",
        "[tool.basedpython.lint]\nselect = [\"E711\"]\n",
    )])?;
    for first in [0, 5] {
        let mut notebook = NotebookBuilder::virtual_file("test.ipynb").with_cells_from(first);
        let cell = notebook.add_python_cell("x = 1\ny = x == None\n");
        let uri = notebook.open(&mut server);
        let mut published = server.collect_publish_diagnostic_notifications(1);
        let found = published.remove(&cell).expect("the cell");
        assert_eq!(codes(&found), ["by lint: E711"]);
        server.send_notification::<DidCloseNotebookDocumentNotification>(
            DidCloseNotebookDocumentParams {
                notebook_document: NotebookDocumentIdentifier { uri },
                cell_text_documents: vec![TextDocumentIdentifier { uri: cell }],
            },
        );
    }
    Ok(())
}

/// an unsaved document can be given another language, which it is opened again for
#[test]
fn a_reopened_document_is_linted_in_its_new_language() -> Result<()> {
    let mut server = server_with(&[])?;
    let uri = Uri::parse("untitled:Untitled-1")?;
    for (language, is_linted) in [("python", true), ("basedpython", false), ("python", true)] {
        server.send_notification::<DidOpenTextDocumentNotification>(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.clone(),
                language_id: LanguageKind::new(language),
                version: 1,
                text: "import os\n".to_string(),
            },
        });
        let found = diagnostics_at(&mut server, uri.clone());
        assert_eq!(
            codes(&found).contains(&"by lint: F401".to_string()),
            is_linted,
            "{language}"
        );
        server.send_notification::<DidCloseTextDocumentNotification>(DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
        });
    }
    Ok(())
}

/// an editor's settings configure the linter where no file does
#[test]
fn an_editor_configures_the_linter() -> Result<()> {
    let options = ClientOptions {
        workspace: WorkspaceOptions {
            configuration: Some(
                Map::from_iter([("lint".to_string(), json!({ "select": ["E711"] }))]).into(),
            ),
            ..WorkspaceOptions::default()
        },
        ..ClientOptions::default()
    };
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_workspace(SystemPath::new("."), Some(options))?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document("test.py", "import os\nx = os == None\n", 1);
    assert_eq!(
        codes(&diagnostics(&mut server, "test.py")),
        ["by lint: E711"]
    );
    Ok(())
}

/// an editor's settings are set over ruff's configuration, which still applies
#[test]
fn an_editor_configures_the_linter_over_ruffs_configuration() -> Result<()> {
    let options = ClientOptions {
        workspace: WorkspaceOptions {
            configuration: Some(
                Map::from_iter([(
                    "lint".to_string(),
                    json!({ "extend-select": ["E711"], "ignore": ["F401"] }),
                )])
                .into(),
            ),
            ..WorkspaceOptions::default()
        },
        ..ClientOptions::default()
    };
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_workspace(SystemPath::new("."), Some(options))?
        .with_file(
            "pyproject.toml",
            "[tool.ruff]\nline-length = 20\n\n[tool.ruff.lint]\nselect = [\"E501\", \"F401\"]\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(
        "test.py",
        "import os\nx = 1\ny = x == None\nz = 'a line longer than twenty'\n",
        1,
    );
    assert_eq!(
        codes(&diagnostics(&mut server, "test.py")),
        ["by lint: E501", "by lint: E711"]
    );
    Ok(())
}

/// the options of an editor that gives `configuration`
fn an_editors(configuration: serde_json::Value) -> ClientOptions {
    let serde_json::Value::Object(configuration) = configuration else {
        panic!("a configuration is a table");
    };
    ClientOptions {
        workspace: WorkspaceOptions {
            configuration: Some(configuration.into()),
            ..WorkspaceOptions::default()
        },
        ..ClientOptions::default()
    }
}

/// a mistake of the editor's does not take ruff's configuration with it
#[test]
fn an_editors_invalid_options_leave_ruffs_configuration() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_workspace(
            SystemPath::new("."),
            Some(an_editors(json!({ "lint": { "select": ["NOPE"] } }))),
        )?
        .with_file("ruff.toml", "lint.select = [\"E711\"]\n")?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document("test.py", "import os\nx = 1\ny = x == None\n", 1);
    assert_eq!(
        codes(&diagnostics(&mut server, "test.py")),
        ["by lint: E711"]
    );
    Ok(())
}

/// an editor's settings reach a project inside the workspace folder, whichever tool configures it
#[test]
fn an_editor_configures_the_linter_of_a_nested_project() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_workspace(
            SystemPath::new("."),
            Some(an_editors(
                json!({ "lint": { "extend-select": ["E711"], "ignore": ["F401"] } }),
            )),
        )?
        .with_file("ruffs/ruff.toml", "lint.select = [\"E741\", \"F401\"]\n")?
        .with_file(
            "basedpythons/pyproject.toml",
            "[tool.basedpython.lint]\nselect = [\"E741\", \"F401\"]\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    for path in ["ruffs/test.py", "basedpythons/test.py"] {
        server.open_text_document(path, "import os\nl = 1\ny = l == None\n", 1);
        assert_eq!(
            codes(&diagnostics(&mut server, path)),
            ["by lint: E711", "by lint: E741"],
            "{path}"
        );
    }
    Ok(())
}

/// the python version an editor sets is the linter's too, over ruff's `target-version`
#[test]
fn an_editors_python_version_is_the_linters() -> Result<()> {
    for (version, expected) in [("3.9", &[] as &[&str]), ("3.13", &["by lint: UP045"])] {
        let mut server = TestServerBuilder::new()?
            .with_lint()
            .with_workspace(
                SystemPath::new("."),
                Some(an_editors(
                    json!({ "environment": { "python-version": version } }),
                )),
            )?
            .with_file(
                "ruff.toml",
                "target-version = \"py311\"\nlint.select = [\"UP045\"]\n",
            )?
            .build()
            .wait_until_workspaces_are_initialized();
        server.open_text_document(
            "test.py",
            "from typing import Optional\nx: Optional[int] = None\n",
            1,
        );
        assert_eq!(
            codes(&diagnostics(&mut server, "test.py")),
            expected,
            "{version}"
        );
    }
    Ok(())
}

/// a notebook's imports are sorted with linting off, and an action offered before it was turned
/// off fixes nothing
#[test]
fn a_notebooks_imports_are_sorted_with_linting_off() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_raw_initialization_options(json!({ "lint": { "enable": false } }))
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    let mut notebook = NotebookBuilder::virtual_file("test.ipynb");
    let cell = notebook.add_python_cell("import sys\nimport os\nprint(sys)\n");
    notebook.open(&mut server);
    let published = server.collect_publish_diagnostic_notifications(1);
    assert!(published.values().all(Vec::is_empty), "{published:?}");

    let mut offered = |kind: &'static str| {
        server
            .send_request_await::<CodeActionRequest>(CodeActionParams {
                text_document: TextDocumentIdentifier { uri: cell.clone() },
                range: Range::default(),
                context: CodeActionContext {
                    only: Some(vec![CodeActionKind::new(kind)]),
                    ..CodeActionContext::default()
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            })
            .unwrap_or_default()
            .len()
    };
    assert_eq!(offered("notebook.source.organizeImports.by"), 1);
    assert_eq!(offered("notebook.source.fixAll.by"), 0);

    let resolved = server.send_request_await::<CodeActionResolveRequest>(CodeAction {
        title: "Fix all".to_string(),
        kind: Some(CodeActionKind::new("notebook.source.fixAll.by")),
        data: Some(serde_json::to_value(&cell)?),
        ..CodeAction::default()
    });
    assert_eq!(resolved.edit, None);
    Ok(())
}

/// the linter leaves out the scripts and the build output `by check` does
#[test]
fn a_file_the_project_leaves_out_is_not_linted() -> Result<()> {
    let mut server = server_with(&[
        (
            "pyproject.toml",
            "[tool.basedpython.src]\nexclude-scripts = true\n\n[tool.basedpython.lint]\nselect = [\"E711\"]\n",
        ),
        ("script.py", "# /// script\n# ///\nx = 1\ny = x == None\n"),
        (&format!("out/{BUILD_MANIFEST}"), ""),
        ("out/a.py", "x = 1\ny = x == None\n"),
        ("a.py", "x = 1\ny = x == None\n"),
    ])?;
    for (path, expected) in [
        ("a.py", &["by lint: E711"][..]),
        ("script.py", &[]),
        ("out/a.py", &[]),
    ] {
        let text = std::fs::read_to_string(server.file_path(path).as_std_path())?;
        server.open_text_document(path, text, 1);
        assert_eq!(codes(&diagnostics(&mut server, path)), expected, "{path}");
    }
    assert!(actions(&mut server, "out/a.py", "source.fixAll").is_empty());
    Ok(())
}

/// a module is the project's own once the directory it is in is a source root
#[test]
fn a_new_source_root_sorts_its_modules() -> Result<()> {
    let mut server = server_with(&[(
        "pyproject.toml",
        "[tool.basedpython.lint]\nselect = [\"I001\"]\n",
    )])?;
    server.open_text_document(
        "test.py",
        "import mine\nimport requests\n\nprint(mine, requests)\n",
        1,
    );
    assert!(
        diagnostics(&mut server, "test.py")
            .iter()
            .all(|found| found.source.as_deref() != Some("by lint"))
    );
    server.write_file("src/mine.py", "")?;
    server.did_change_watched_file("src/mine.py", FileChangeType::Created);
    assert!(codes(&diagnostics(&mut server, "test.py")).contains(&"by lint: I001".to_string()));
    Ok(())
}

#[test]
fn a_notebook_is_linted_by_cell() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_workspace(SystemPath::new("."), None)?
        .with_file(
            "pyproject.toml",
            "[tool.basedpython.lint]\nselect = [\"E711\"]\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    let mut notebook = NotebookBuilder::virtual_file("test.ipynb");
    let first = notebook.add_python_cell("x = 1\n");
    let second = notebook.add_python_cell("y = x == None\n");
    notebook.open(&mut server);

    let mut published = server.collect_publish_diagnostic_notifications(2);
    assert!(
        published
            .remove(&first)
            .is_some_and(|found| found.is_empty())
    );
    let second = published.remove(&second).expect("the second cell");
    assert_eq!(codes(&second), ["by lint: E711"]);
    assert_eq!(second[0].range.start, Position::new(0, 9));
    Ok(())
}

#[test]
fn a_diagnostic_has_its_fix_and_a_suppression() -> Result<()> {
    let mut server = server_with(&[(
        "pyproject.toml",
        "[tool.basedpython.lint]\nselect = [\"I001\"]\n",
    )])?;
    let text = "import sys\nimport os\n\nprint(os, sys)\n";
    server.open_text_document("test.py", text, 1);
    let fixes = actions(&mut server, "test.py", "quickfix");
    let titles: Vec<_> = fixes.iter().map(|action| action.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "by lint (I001): Organize imports",
            "by lint (I001): Disable for this line"
        ]
    );
    assert_eq!(
        edited(text, fixes[0].edit.as_ref().expect("an edit")),
        "import os\nimport sys\n\nprint(os, sys)\n"
    );
    Ok(())
}

/// the type checker removes the unused `# ty: ignore`, and the linter then fixes what is left
#[test]
fn fix_all_makes_the_fixes_of_both() -> Result<()> {
    const TEXT: &str = "x = 1  # ty: ignore[division-by-zero]\ny = not x is None\n";
    let files = [(
        "pyproject.toml",
        "[tool.basedpython.rules]\nunused-ignore-comment = \"warn\"\n\n[tool.basedpython.lint]\nselect = [\"E714\"]\n",
    )];
    let mut server = server_with(&files)?;
    server.open_text_document("test.py", TEXT, 1);
    let fix_all = actions(&mut server, "test.py", "source.fixAll");
    assert_eq!(fix_all.len(), 1, "{fix_all:#?}");
    assert_eq!(
        fix_all[0].kind,
        Some(CodeActionKind::new("source.fixAll.by"))
    );
    let expected = "x = 1\ny = x is not None\n";
    assert_eq!(
        edited(TEXT, fix_all[0].edit.as_ref().expect("an edit")),
        expected
    );

    // a client that can is given the edit when the action is chosen
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .enable_code_action_edit_resolve()
        .with_workspace(SystemPath::new("."), None)?
        .with_file(files[0].0, files[0].1)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document("test.py", TEXT, 1);
    let mut fix_all = actions(&mut server, "test.py", "source.fixAll");
    assert_eq!(fix_all.len(), 1, "{fix_all:#?}");
    let fix_all = fix_all.remove(0);
    assert_eq!(fix_all.edit, None);
    let resolved = server.send_request_await::<CodeActionResolveRequest>(fix_all);
    assert_eq!(edited(TEXT, &resolved.edit.expect("an edit")), expected);
    Ok(())
}

/// a diagnostic of the linter's that the server can't read leaves the other actions as they are
#[test]
fn a_malformed_diagnostic_leaves_the_other_actions() -> Result<()> {
    let mut server = server_with(&[])?;
    server.open_text_document("test.py", "x = 1  # ty: ignore[division-by-zero]\n", 1);
    let uri = server.file_uri("test.py");
    let malformed = serde_json::from_value(json!({
        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } },
        "message": "",
        "source": "by lint",
        "code": "F401",
        "data": { "x": 1 },
    }))?;
    let mut found = diagnostics(&mut server, "test.py");
    found.push(malformed);
    let actions = server.send_request_await::<CodeActionRequest>(CodeActionParams {
        text_document: TextDocumentIdentifier { uri },
        range: Range::new(Position::new(0, 0), Position::new(1, 0)),
        context: CodeActionContext {
            diagnostics: found,
            only: Some(vec![CodeActionKind::QuickFix]),
            trigger_kind: None,
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    });
    assert!(actions.is_some_and(|actions| !actions.is_empty()));
    Ok(())
}

/// a document is offered one action of each kind, whichever tool makes it
#[test]
fn no_action_on_the_whole_document_is_offered_twice() -> Result<()> {
    let mut server = server_with(&[])?;
    let text = "import sys\nimport os\n\nprint(os)\n";
    server.open_text_document_as("test.by", text, 1, LanguageKind::new("basedpython"));
    server.open_text_document("test.py", text, 1);
    for path in ["test.by", "test.py"] {
        let mut kinds: Vec<_> = actions(&mut server, path, "source")
            .into_iter()
            .filter_map(|action| action.kind)
            .map(|kind| kind.as_str().to_string())
            .collect();
        kinds.sort();
        assert_eq!(
            kinds,
            [
                "source.fixAll.by",
                "source.formatAndOptimizeImports.by",
                "source.formatAndOrganizeImports.by",
                "source.optimizeImports.by",
                "source.organizeImports.by",
            ],
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn a_noqa_comment_is_explained_and_completed() -> Result<()> {
    let mut server = server_with(&[])?;
    server.open_text_document("test.py", "import os  # noqa: F401\n", 1);
    let hover = server
        .hover_request(SystemPath::new("test.py"), Position::new(0, 20))
        .expect("the rule's documentation");
    let hover = serde_json::to_string(&hover)?;
    assert!(hover.contains("unused-import (F401)"), "{hover}");

    let uri = server.file_uri("test.py");
    let completions = server.completion_request(&uri, Position::new(0, 23));
    assert!(
        completions.iter().any(|item| item.label == "F401"),
        "{completions:#?}"
    );
    Ok(())
}
