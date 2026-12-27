//! `textDocument/formatting` and `textDocument/rangeFormatting`, and what an editor shows of a
//! document's code style, `by/formatSettings` and `by/formatSample`

use anyhow::Result;
use lsp_types::{
    DidOpenNotebookDocumentNotification, DidOpenNotebookDocumentParams, DocumentFormattingParams,
    DocumentFormattingRequest, DocumentRangeFormattingParams, DocumentRangeFormattingRequest,
    FormattingOptions, LanguageKind, LspRequestMethod, MessageDirection, NotebookCell,
    NotebookCellKind, NotebookDocument, Position, Range, Request, TextDocumentIdentifier,
    TextDocumentItem, TextEdit, Uri, WorkDoneProgressParams,
};
use ruff_db::system::SystemPath;
use serde_json::json;

use crate::{TestServer, TestServerBuilder};

const OPTIONS: FormattingOptions = FormattingOptions {
    tab_size: 8,
    insert_spaces: false,
    trim_trailing_whitespace: None,
    insert_final_newline: None,
    trim_final_newlines: None,
};

fn format(server: &mut TestServer, path: &str) -> Option<Vec<TextEdit>> {
    let uri = server.file_uri(path);
    server.send_request_await::<DocumentFormattingRequest>(DocumentFormattingParams {
        text_document: TextDocumentIdentifier { uri },
        options: OPTIONS,
        work_done_progress_params: WorkDoneProgressParams::default(),
    })
}

fn texts(edits: Option<Vec<TextEdit>>) -> Option<Vec<String>> {
    edits.map(|edits| edits.into_iter().map(|edit| edit.new_text).collect())
}

fn server_with(files: &[(&str, &str)]) -> Result<TestServer> {
    let mut builder = TestServerBuilder::new()?.with_workspace(SystemPath::new("."), None)?;
    for (path, content) in files {
        builder = builder.with_file(path, content)?;
    }
    Ok(builder.build().wait_until_workspaces_are_initialized())
}

/// the configuration decides, and not the editor's own tab size. an override is for its files
/// alone
#[test]
fn a_document_is_formatted_as_by_format_does() -> Result<()> {
    let mut server = server_with(&[(
        "pyproject.toml",
        r#"[tool.basedpython.format]
quote-style = "single"

[[tool.basedpython.overrides]]
include = ["wide.by"]
format = { quote-style = "double" }
"#,
    )])?;
    server.open_text_document_as(
        "test.by",
        "x  =  \"a\"\n",
        1,
        LanguageKind::new("basedpython"),
    );
    server.open_text_document_as(
        "wide.by",
        "x  =  'a'\n",
        1,
        LanguageKind::new("basedpython"),
    );

    assert_eq!(
        texts(format(&mut server, "test.by")),
        Some(vec!["x = 'a'\n".to_string()])
    );
    assert_eq!(
        texts(format(&mut server, "wide.by")),
        Some(vec!["x = \"a\"\n".to_string()])
    );
    Ok(())
}

#[test]
fn the_lines_of_a_range_are_formatted() -> Result<()> {
    let mut server = server_with(&[])?;
    server.open_text_document("test.py", "x  =  1\ny  =  2\n", 1);
    let uri = server.file_uri("test.py");
    let edits = server.send_request_await::<DocumentRangeFormattingRequest>(
        DocumentRangeFormattingParams {
            text_document: TextDocumentIdentifier { uri },
            range: Range::new(Position::new(1, 0), Position::new(1, 7)),
            options: OPTIONS,
            work_done_progress_params: WorkDoneProgressParams::default(),
        },
    );
    assert_eq!(
        edits
            .expect("edits")
            .iter()
            .map(|edit| edit.range.start.line)
            .collect::<Vec<_>>(),
        [1]
    );
    Ok(())
}

/// `src.exclude` leaves a file out of `by format`, and so out of the editor's formatting
#[test]
fn an_excluded_document_is_not_formatted() -> Result<()> {
    let mut server = server_with(&[(
        "pyproject.toml",
        "[tool.basedpython.src]\nexclude = [\"test.py\"]\n",
    )])?;
    server.open_text_document("test.py", "x  =  1\n", 1);
    assert_eq!(format(&mut server, "test.py"), None);
    Ok(())
}

#[test]
fn formatting_can_be_turned_off() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .with_raw_initialization_options(json!({ "format": { "enable": false } }))
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document("test.py", "x  =  1\n", 1);
    assert_eq!(format(&mut server, "test.py"), None);
    Ok(())
}

/// a document that was never saved is formatted in the language the client says it is in
#[test]
fn an_unsaved_document_is_formatted_in_its_language() -> Result<()> {
    let mut server = server_with(&[])?;
    let uri = Uri::parse("untitled:Untitled-1")?;
    server.send_notification::<lsp_types::DidOpenTextDocumentNotification>(
        lsp_types::DidOpenTextDocumentParams {
            text_document: TextDocumentItem::new(
                uri.clone(),
                LanguageKind::new("basedpython"),
                1,
                "let x  =  a!\n".to_string(),
            ),
        },
    );
    let edits = server.send_request_await::<DocumentFormattingRequest>(DocumentFormattingParams {
        text_document: TextDocumentIdentifier { uri },
        options: OPTIONS,
        work_done_progress_params: WorkDoneProgressParams::default(),
    });
    assert_eq!(texts(edits), Some(vec!["let x = a!\n".to_string()]));
    Ok(())
}

/// the request as a client sends it, in json throughout
enum FormatSettings {}

impl Request for FormatSettings {
    type Params = serde_json::Value;
    type Result = Option<serde_json::Value>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/formatSettings");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

#[test]
fn a_document_is_answered_with_the_configuration_that_governs_it() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .with_file(
            "pyproject.toml",
            "[tool.ruff]\nline-length = 100\n\n[tool.ruff.format]\nquote-style = \"single\"\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as("test.by", "x = 1\n", 1, LanguageKind::new("basedpython"));

    let uri = server.file_uri("test.by");
    let id = server.send_request::<FormatSettings>(serde_json::json!({
        "textDocument": { "uri": uri },
    }));
    let answer = server
        .await_response::<FormatSettings>(&id)
        .expect("settings for an open document");

    assert_eq!(answer["lineLength"], 100);
    assert_eq!(answer["indentWidth"], 4);
    assert_eq!(answer["indentStyle"], "space");
    assert_eq!(answer["quoteStyle"], "single");
    assert_eq!(answer["lineEnding"], "auto");
    assert_eq!(
        answer["configurationFile"],
        serde_json::json!(server.file_uri("pyproject.toml"))
    );
    Ok(())
}

/// a field the request does not name, such as the `workDoneToken` LSP lets any request carry, is
/// left alone, so a client that sends more than this server reads is still answered
#[test]
fn a_request_with_a_field_it_does_not_name_is_answered() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as("test.by", "x = 1\n", 1, LanguageKind::new("basedpython"));

    let uri = server.file_uri("test.by");
    let id = server.send_request::<FormatSettings>(serde_json::json!({
        "textDocument": { "uri": uri },
        "workDoneToken": "progress",
    }));
    let answer = server
        .await_response::<FormatSettings>(&id)
        .expect("settings for an open document");

    assert_eq!(answer["lineLength"], 88);
    Ok(())
}

/// the request as a client sends it, in json throughout
enum FormatSample {}

impl Request for FormatSample {
    type Params = serde_json::Value;
    type Result = Option<String>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/formatSample");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

#[test]
fn a_sample_is_formatted_with_the_configuration_that_governs_the_document() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .with_file(
            "pyproject.toml",
            "[tool.ruff]\nline-length = 30\nindent-width = 2\n\n[tool.ruff.format]\nquote-style = \"single\"\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as("test.by", "x = 1\n", 1, LanguageKind::new("basedpython"));

    let uri = server.file_uri("test.by");
    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": uri },
        "text": "def f(a):\n    return call(\"first\", \"second\")\n",
    }));
    let answer = server
        .await_response::<FormatSample>(&id)
        .expect("a formatted sample for an open document");

    assert_eq!(
        answer,
        "def f(a):\n  return call(\n    'first', 'second'\n  )\n"
    );
    Ok(())
}

#[test]
fn a_sample_takes_the_line_ending_the_configuration_names() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .with_file(
            "pyproject.toml",
            "[tool.ruff.format]\nline-ending = \"cr-lf\"\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as("test.by", "x = 1\n", 1, LanguageKind::new("basedpython"));

    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": server.file_uri("test.by") },
        "text": "x = 1\ny = 2\n",
    }));

    assert_eq!(
        server.await_response::<FormatSample>(&id).as_deref(),
        Some("x = 1\r\ny = 2\r\n")
    );
    Ok(())
}

/// a cell is not a module of its own, and formatting one leaves off the newline a module ends
/// with when the cell had none
#[test]
fn a_sample_for_a_notebook_cell_keeps_its_trailing_newline_or_lack_of_one() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    let cell_uri = Uri::parse(&format!(
        "notebook-cell://{}?cell=0",
        server.file_path("test.ipynb")
    ))?;
    server.send_notification::<DidOpenNotebookDocumentNotification>(
        DidOpenNotebookDocumentParams {
            notebook_document: NotebookDocument {
                uri: server.file_uri("test.ipynb"),
                notebook_type: "jupyter-notebook".to_string(),
                version: 0,
                metadata: None,
                cells: vec![NotebookCell {
                    kind: NotebookCellKind::Code,
                    document: cell_uri.clone(),
                    metadata: None,
                    execution_summary: None,
                }],
            },
            cell_text_documents: vec![TextDocumentItem::new(
                cell_uri.clone(),
                LanguageKind::Python,
                0,
                "x = 1".to_string(),
            )],
        },
    );

    server.collect_publish_diagnostic_notifications(1);

    let bare_id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": cell_uri },
        "text": "x  =  1",
    }));
    assert_eq!(
        server.await_response::<FormatSample>(&bare_id).as_deref(),
        Some("x = 1")
    );

    let ended_id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": cell_uri },
        "text": "x  =  1\n",
    }));
    assert_eq!(
        server.await_response::<FormatSample>(&ended_id).as_deref(),
        Some("x = 1\n")
    );
    Ok(())
}

/// the document's own text is not what is formatted, and is left as it was
#[test]
fn a_sample_that_is_already_formatted_is_answered_as_it_is() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as("test.by", "x  =  1\n", 1, LanguageKind::new("basedpython"));

    let uri = server.file_uri("test.by");
    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": uri },
        "text": "y = 2\n",
    }));

    assert_eq!(
        server.await_response::<FormatSample>(&id).as_deref(),
        Some("y = 2\n")
    );
    Ok(())
}

/// `a!` is basedpython's force unwrap, which python does not have: the sample is parsed as the
/// document named would be
#[test]
fn a_sample_is_parsed_in_the_dialect_of_the_document() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as("test.by", "x = 1\n", 1, LanguageKind::new("basedpython"));
    server.open_text_document_as("test.py", "x = 1\n", 1, LanguageKind::new("python"));

    let by_id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": server.file_uri("test.by") },
        "text": "x  =  a!\n",
    }));
    assert_eq!(
        server.await_response::<FormatSample>(&by_id).as_deref(),
        Some("x = a!\n")
    );

    let py_id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": server.file_uri("test.py") },
        "text": "x  =  a!\n",
    }));
    assert_eq!(server.await_response::<FormatSample>(&py_id), None);
    Ok(())
}

#[test]
fn a_sample_that_does_not_parse_is_answered_null() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as("test.by", "x = 1\n", 1, LanguageKind::new("basedpython"));

    let uri = server.file_uri("test.by");
    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": uri },
        "text": "def broken(:\n    pass\n",
    }));

    assert_eq!(server.await_response::<FormatSample>(&id), None);
    Ok(())
}

#[test]
fn a_document_that_is_not_open_is_answered_null() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();

    let uri = server.file_uri("missing.by");
    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": uri },
        "text": "x = 1\n",
    }));

    assert_eq!(server.await_response::<FormatSample>(&id), None);
    Ok(())
}

/// a document the configuration excludes from formatting is never formatted, so there is nothing
/// to show of how it would be
#[test]
fn a_document_excluded_from_formatting_is_answered_null() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .with_file(
            "pyproject.toml",
            "[tool.ruff.format]\nexclude = [\"generated.by\"]\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as(
        "generated.by",
        "x = 1\n",
        1,
        LanguageKind::new("basedpython"),
    );

    let uri = server.file_uri("generated.by");
    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": uri },
        "text": "x  =  1\n",
    }));

    assert_eq!(server.await_response::<FormatSample>(&id), None);
    let id = server.send_request::<FormatSettings>(serde_json::json!({
        "textDocument": { "uri": server.file_uri("generated.by") },
    }));
    assert_eq!(server.await_response::<FormatSettings>(&id), None);
    Ok(())
}

/// a field the request does not name, such as the `workDoneToken` LSP lets any request carry, is
/// left alone, so a client that sends more than this server reads is still answered
#[test]
fn a_sample_with_a_field_it_does_not_name_is_answered() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document_as("test.by", "x = 1\n", 1, LanguageKind::new("basedpython"));

    let uri = server.file_uri("test.by");
    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": uri },
        "text": "x  =  1\n",
        "workDoneToken": "progress",
    }));

    assert_eq!(
        server.await_response::<FormatSample>(&id).as_deref(),
        Some("x = 1\n")
    );
    Ok(())
}
