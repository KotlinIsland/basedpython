//! `buff/formatSample` over the wire: a sample formatted as `buff` would format the document named,
//! in its dialect and with the settings the configuration that governs it resolves to

use anyhow::Result;
use lsp_types::{
    DidOpenNotebookDocumentNotification, DidOpenNotebookDocumentParams, LanguageKind,
    LspRequestMethod, MessageDirection, NotebookCell, NotebookCellKind, NotebookDocument, Request,
    TextDocumentItem, Uri,
};

use crate::TestServerBuilder;

/// the request as a client sends it, in json throughout
enum FormatSample {}

impl Request for FormatSample {
    type Params = serde_json::Value;
    type Result = Option<String>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("buff/formatSample");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

#[test]
fn a_sample_is_formatted_with_the_configuration_that_governs_the_document() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(".")?
        .with_file(
            "pyproject.toml",
            "[tool.ruff]\nline-length = 30\nindent-width = 2\n\n[tool.ruff.format]\nquote-style = \"single\"\n",
        )?
        .build();
    server.open_text_document_with_language_id("test.by", "basedpython", "x = 1\n", 1);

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

/// a call that fits in 100 columns and not in 30
const SAMPLE: &str = "def f(a):\n    return call(\"first\", \"second\")\n";
const SAMPLE_IN_30_COLUMNS: &str =
    "def f(a):\n    return call(\n        \"first\", \"second\"\n    )\n";

/// the editor's settings are laid over the configuration file, as they are for the document
#[test]
fn a_sample_is_formatted_with_the_editors_overrides() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(".")?
        .with_file("pyproject.toml", "[tool.ruff]\nline-length = 100\n")?
        .with_initialization_options(serde_json::json!({ "settings": { "lineLength": 30 } }))
        .build();
    server.open_text_document_with_language_id("test.by", "basedpython", "x = 1\n", 1);

    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": server.file_uri("test.by") },
        "text": SAMPLE,
    }));

    assert_eq!(
        server.await_response::<FormatSample>(&id).as_deref(),
        Some(SAMPLE_IN_30_COLUMNS)
    );
    Ok(())
}

/// the configuration nearest the document governs it, not the workspace's
#[test]
fn a_sample_is_formatted_with_the_configuration_nearest_the_document() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(".")?
        .with_file("pyproject.toml", "[tool.ruff]\nline-length = 100\n")?
        .with_file("nested/pyproject.toml", "[tool.ruff]\nline-length = 30\n")?
        .build();
    server.open_text_document_with_language_id("nested/test.by", "basedpython", "x = 1\n", 1);

    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": server.file_uri("nested/test.by") },
        "text": SAMPLE,
    }));

    assert_eq!(
        server.await_response::<FormatSample>(&id).as_deref(),
        Some(SAMPLE_IN_30_COLUMNS)
    );
    Ok(())
}

/// the settings in a python script's own metadata, which preview reads, govern it, and a sample
/// formatted as it
#[test]
fn a_sample_is_formatted_with_the_documents_script_metadata() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(".")?
        .with_file("pyproject.toml", "[tool.ruff]\npreview = true\n")?
        .build();
    server.open_text_document_with_language_id(
        "script.py",
        "python",
        "# /// script\n# [tool.ruff]\n# line-length = 30\n# ///\nx = 1\n",
        1,
    );
    server.open_text_document_with_language_id(
        "invalid.py",
        "python",
        "# /// script\n# [tool.ruff]\n# line-length = \"wide\"\n# ///\nx = 1\n",
        1,
    );

    let script_id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": server.file_uri("script.py") },
        "text": SAMPLE,
    }));
    assert_eq!(
        server.await_response::<FormatSample>(&script_id).as_deref(),
        Some(SAMPLE_IN_30_COLUMNS)
    );

    let invalid_id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": server.file_uri("invalid.py") },
        "text": SAMPLE,
    }));
    assert_eq!(server.await_response::<FormatSample>(&invalid_id), None);
    Ok(())
}

#[test]
fn a_sample_takes_the_line_ending_the_configuration_names() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(".")?
        .with_file(
            "pyproject.toml",
            "[tool.ruff.format]\nline-ending = \"cr-lf\"\n",
        )?
        .build();
    server.open_text_document_with_language_id("test.by", "basedpython", "x = 1\n", 1);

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
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    let cell_uri = Uri::parse(&format!(
        "notebook-cell://{}?cell=0",
        server.file_path("test.ipynb").display()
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
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document_with_language_id("test.by", "basedpython", "x  =  1\n", 1);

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
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document_with_language_id("test.by", "basedpython", "x = 1\n", 1);
    server.open_text_document_with_language_id("test.py", "python", "x = 1\n", 1);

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
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document_with_language_id("test.by", "basedpython", "x = 1\n", 1);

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
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();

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
        .with_workspace(".")?
        .with_file(
            "pyproject.toml",
            "[tool.ruff.format]\nexclude = [\"generated.by\"]\n",
        )?
        .build();
    server.open_text_document_with_language_id("generated.by", "basedpython", "x = 1\n", 1);

    let uri = server.file_uri("generated.by");
    let id = server.send_request::<FormatSample>(serde_json::json!({
        "textDocument": { "uri": uri },
        "text": "x  =  1\n",
    }));

    assert_eq!(server.await_response::<FormatSample>(&id), None);
    Ok(())
}

/// a field the request does not name, such as the `workDoneToken` LSP lets any request carry, is
/// left alone, so a client that sends more than this server reads is still answered
#[test]
fn a_request_with_a_field_it_does_not_name_is_answered() -> Result<()> {
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document_with_language_id("test.by", "basedpython", "x = 1\n", 1);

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
