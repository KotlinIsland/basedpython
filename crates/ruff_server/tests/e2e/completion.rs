//! `textDocument/completion`: the rule codes a `noqa` comment can name, and nothing anywhere else

use anyhow::Result;
use lsp_types::{
    CompletionItem, CompletionParams, CompletionRequest, CompletionResponse, Documentation,
    Position, TextDocumentIdentifier, TextDocumentPositionParams,
};
use ruff_linter::registry::Rule;
use ruff_linter::rule_documentation;
use strum::IntoEnumIterator;

use crate::{TestServer, TestServerBuilder};

fn completions(
    server: &mut TestServer,
    path: &str,
    line: u32,
    character: u32,
) -> Vec<CompletionItem> {
    let params = CompletionParams {
        text_document_position_params: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier {
                uri: server.file_uri(path),
            },
            position: Position { line, character },
        },
        work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        partial_result_params: lsp_types::PartialResultParams::default(),
        context: None,
    };
    match server.send_request_await::<CompletionRequest>(params) {
        Some(CompletionResponse::CompletionItemList(items)) => items,
        Some(CompletionResponse::CompletionList(list)) => list.items,
        None => panic!("an answer for an open document"),
    }
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|item| item.label.as_str()).collect()
}

/// each code starting with what is written of it, with the rule's name and its documentation
#[test]
fn a_noqa_comment_completes_the_codes_starting_with_what_is_written() -> Result<()> {
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document("test.py", "import os  # noqa: F40\n", 1);

    let items = completions(&mut server, "test.py", 0, 22);
    assert_eq!(
        labels(&items),
        ["F401", "F402", "F403", "F404", "F405", "F406", "F407"]
    );
    let unused_import = &items[0];
    assert_eq!(unused_import.detail.as_deref(), Some("unused-import"));
    let Some(Documentation::MarkupContent(documentation)) = &unused_import.documentation else {
        anyhow::bail!("expected markdown documentation");
    };
    assert_eq!(documentation.value, rule_documentation(Rule::UnusedImport));
    let edit = serde_json::to_value(&unused_import.text_edit)?;
    assert_eq!(
        edit,
        serde_json::json!({
            "range": {
                "start": { "line": 0, "character": 19 },
                "end": { "line": 0, "character": 22 },
            },
            "newText": "F401",
        })
    );
    Ok(())
}

/// right after the `:` every code is offered, and a removed rule's code is not
#[test]
fn every_code_is_offered_before_one_is_written() -> Result<()> {
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document("test.py", "import os  # noqa: \n", 1);

    let items = completions(&mut server, "test.py", 0, 19);
    let codes: Vec<String> = Rule::iter()
        .filter(|rule| !rule.is_removed())
        .filter_map(|rule| Some(rule.noqa_code()?.to_string()))
        .collect();
    assert_eq!(labels(&items), codes);
    // ANN101 is removed
    for code in ["F401", "E501", "BY001", "PLR0913"] {
        assert!(labels(&items).contains(&code), "{code} is offered");
    }
    assert!(!labels(&items).contains(&"ANN101"));
    Ok(())
}

#[test]
fn a_file_level_noqa_comment_completes_codes() -> Result<()> {
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document("test.py", "# ruff: noqa: E50\nimport os\n", 1);

    let items = completions(&mut server, "test.py", 0, 17);
    assert_eq!(labels(&items), ["E501", "E502"]);
    Ok(())
}

/// a basedpython document's `noqa` comments complete as a python document's do
#[test]
fn a_basedpython_document_completes_codes() -> Result<()> {
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document_with_language_id(
        "test.by",
        "basedpython",
        "x = a ?? b  # noqa: BY00\n",
        1,
    );

    let items = completions(&mut server, "test.by", 0, 24);
    assert!(!items.is_empty());
    assert!(items.iter().all(|item| item.label.starts_with("BY00")));
    Ok(())
}

/// code, a string, a comment that is not a `noqa` one and the reason written after the codes
/// complete nothing
#[test]
fn nothing_completes_outside_the_codes_of_a_noqa_comment() -> Result<()> {
    let mut server = TestServerBuilder::new()?.with_workspace(".")?.build();
    server.open_text_document(
        "test.py",
        "import os\nx = \"# noqa: F4\"\n# a comment F4\ny = 1  # noqa: F401 because F4\n\
         z = 1  # noqa: F401 a\nimport re  # ruff: noqa: F4\nw = 1  # noqa: f40\n",
        1,
    );

    // the start of a reason, a file-level exemption after code, which is not read, and a
    // lowercase code, which is read as a reason
    for (line, character) in [(0, 9), (1, 15), (2, 14), (3, 30), (4, 21), (5, 27), (6, 18)] {
        assert_eq!(
            labels(&completions(&mut server, "test.py", line, character)),
            Vec::<&str>::new(),
            "at {line}:{character}"
        );
    }
    Ok(())
}
