use crate::{AwaitResponseError, TestServer, TestServerBuilder};
use anyhow::Result;
use lsp_types::{
    CodeAction, CodeActionContext, CodeActionKind, CodeActionParams, CodeActionRequest,
    CodeActionResolveRequest, CodeActionResponse, CodeActionTriggerKind, Position, Range,
    TextDocumentContentChangeEvent, TextDocumentContentChangeWholeDocument, TextDocumentIdentifier,
};
use ruff_db::system::SystemPath;
use serde_json::json;

const SOURCE: &str = "\
def f():
    x = compute()
    return x

def compute() -> int:
    return 1
";

fn caret(line: u32, character: u32) -> Range {
    Range::new(
        Position::new(line, character),
        Position::new(line, character),
    )
}

fn request(
    server: &mut TestServer,
    file: &SystemPath,
    range: Range,
    only: Option<Vec<CodeActionKind>>,
    trigger_kind: Option<CodeActionTriggerKind>,
) -> Vec<CodeAction> {
    let params = CodeActionParams {
        text_document: TextDocumentIdentifier {
            uri: server.file_uri(file),
        },
        range,
        context: CodeActionContext {
            diagnostics: Vec::new(),
            only,
            trigger_kind,
        },
        work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        partial_result_params: lsp_types::PartialResultParams::default(),
    };
    server
        .send_request_await::<CodeActionRequest>(params)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|action| match action {
            CodeActionResponse::CodeAction(action) => Some(action),
            CodeActionResponse::Command(_) => None,
        })
        .collect()
}

fn server(resolve: bool) -> Result<(TestServer, &'static SystemPath)> {
    let workspace_root = SystemPath::new("src");
    let file = SystemPath::new("src/main.py");
    let mut builder = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(file, SOURCE)?
        // which offers to sort the imports of every file
        .with_raw_initialization_options(json!({ "format": { "enable": false } }));
    if resolve {
        builder = builder.enable_code_action_edit_resolve();
    }
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server.open_text_document(file, SOURCE, 1);
    Ok((server, file))
}

/// A client that resolves edits is offered the refactoring without one, and gets
/// the edit when it resolves the action.
#[test]
fn refactoring_edit_is_computed_on_resolve() -> Result<()> {
    let (mut server, file) = server(true)?;

    let actions = request(&mut server, file, caret(1, 4), None, None);
    let [action] = actions.as_slice() else {
        panic!("expected exactly the inline refactoring, got {actions:#?}");
    };
    assert_eq!(
        action.kind,
        Some(CodeActionKind::new("refactor.inline.variable"))
    );
    assert_eq!(action.edit, None);
    assert!(action.data.is_some());

    let resolved = server.send_request_await::<CodeActionResolveRequest>(action.clone());
    insta::assert_json_snapshot!(resolved);

    Ok(())
}

/// A client that cannot resolve edits gets the edit with the action.
#[test]
fn refactoring_edit_is_sent_to_a_client_that_cannot_resolve() -> Result<()> {
    let (mut server, file) = server(false)?;

    let actions = request(&mut server, file, caret(2, 11), None, None);
    let [action] = actions.as_slice() else {
        panic!("expected exactly the inline refactoring, got {actions:#?}");
    };
    assert_eq!(action.data, None);
    insta::assert_json_snapshot!(action.edit);

    Ok(())
}

/// A refactoring that cannot be applied is shown, with its reason, only to a
/// user who explicitly asked for refactorings.
#[test]
fn refused_refactoring_is_disabled_only_when_invoked() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let file = SystemPath::new("src/main.py");
    let source = "\
def f(flag):
    if flag:
        x = 1
    return x
";
    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(file, source)?
        .with_raw_initialization_options(json!({ "format": { "enable": false } }))
        .enable_code_action_edit_resolve()
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(file, source, 1);

    let automatic = request(
        &mut server,
        file,
        caret(3, 11),
        None,
        Some(CodeActionTriggerKind::Automatic),
    );
    assert_eq!(automatic, Vec::new());

    let invoked = request(
        &mut server,
        file,
        caret(3, 11),
        Some(vec![CodeActionKind::RefactorInline]),
        Some(CodeActionTriggerKind::Invoked),
    );
    insta::assert_json_snapshot!(invoked);

    Ok(())
}

/// inverting a boolean reads every module of the project, so it waits to be asked for rather than
/// answering each move of the caret
#[test]
fn invert_boolean_is_not_offered_as_the_caret_moves() -> Result<()> {
    let file = SystemPath::new("src/flags.by");
    let source = "flag = True\nprint(flag)\n";
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(file, source)?
        .enable_code_action_edit_resolve()
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(file, source, 1);
    let invert_boolean = Some(CodeActionKind::new("refactor.rewrite.invertBoolean"));
    let inverts =
        |actions: Vec<CodeAction>| actions.iter().any(|action| action.kind == invert_boolean);

    let automatic = request(
        &mut server,
        file,
        caret(0, 1),
        None,
        Some(CodeActionTriggerKind::Automatic),
    );
    assert!(!inverts(automatic));
    let invoked = request(
        &mut server,
        file,
        caret(0, 1),
        None,
        Some(CodeActionTriggerKind::Invoked),
    );
    assert!(inverts(invoked));
    // a client from before the trigger kind says nothing of the caret
    let unsaid = request(&mut server, file, caret(0, 1), None, None);
    assert!(inverts(unsaid));

    Ok(())
}

/// Asking only for another kind of action leaves the refactorings out.
#[test]
fn refactoring_is_left_out_when_another_kind_is_requested() -> Result<()> {
    let (mut server, file) = server(true)?;

    let actions = request(
        &mut server,
        file,
        caret(1, 4),
        Some(vec![CodeActionKind::QuickFix]),
        None,
    );
    assert_eq!(actions, Vec::new());

    Ok(())
}

/// An action offered against an older version of the document is not resolved
/// against the newer one.
#[test]
fn resolve_after_an_edit_is_content_modified() -> Result<()> {
    let (mut server, file) = server(true)?;

    let actions = request(&mut server, file, caret(1, 4), None, None);
    let [action] = actions.as_slice() else {
        panic!("expected exactly the inline refactoring, got {actions:#?}");
    };

    server.change_text_document(
        file,
        vec![
            TextDocumentContentChangeEvent::TextDocumentContentChangeWholeDocument(
                TextDocumentContentChangeWholeDocument {
                    text: format!("\n{SOURCE}"),
                },
            ),
        ],
        2,
    );

    let id = server.send_request::<CodeActionResolveRequest>(action.clone());
    match server.try_await_response::<CodeActionResolveRequest>(&id, None) {
        Err(AwaitResponseError::RequestFailed(error)) => {
            assert_eq!(error.code, lsp_server::ErrorCode::ContentModified as i32);
        }
        other => panic!("expected the resolve to fail as content modified, got {other:?}"),
    }

    Ok(())
}

/// asked explicitly for extractions with nothing selected, the server offers one for each
/// expression around the caret, each naming the expression and carrying its range; asked as
/// the caret moves, it offers none
#[test]
fn extraction_at_a_caret_offers_the_expressions_around_it() -> Result<()> {
    let (mut server, file) = server(true)?;
    let only = Some(vec![CodeActionKind::new("refactor.extract.variable")]);

    let moving = request(
        &mut server,
        file,
        caret(1, 10),
        only.clone(),
        Some(CodeActionTriggerKind::Automatic),
    );
    assert_eq!(moving, Vec::new());

    let actions = request(
        &mut server,
        file,
        caret(1, 10),
        only,
        Some(CodeActionTriggerKind::Invoked),
    );
    let [action] = actions.as_slice() else {
        panic!("expected the call to be offered, got {actions:#?}");
    };
    assert_eq!(
        action.title,
        "Extract variable `compute_1` from `compute()`"
    );
    let data = action.data.as_ref().expect("the action to carry its range");
    assert_eq!(
        data["range"],
        serde_json::json!({
            "start": { "line": 1, "character": 8 },
            "end": { "line": 1, "character": 17 },
        })
    );

    let resolved = server.send_request_await::<CodeActionResolveRequest>(action.clone());
    insta::assert_json_snapshot!(resolved.edit);

    Ok(())
}

/// an extraction, once resolved, says in its `data` where the name it made up is in the text its
/// edit leaves, where the rewritten code uses it, for an editor to rename it in place
#[test]
fn a_resolved_extraction_says_where_its_new_name_is() -> Result<()> {
    let (mut server, file) = server(true)?;

    let selection = Range::new(Position::new(1, 8), Position::new(1, 17));
    let actions = request(
        &mut server,
        file,
        selection,
        Some(vec![CodeActionKind::new("refactor.extract.variable")]),
        Some(CodeActionTriggerKind::Invoked),
    );
    let [action] = actions.as_slice() else {
        panic!("expected exactly the extraction, got {actions:#?}");
    };
    let resolved = server.send_request_await::<CodeActionResolveRequest>(action.clone());
    let data = resolved
        .data
        .expect("a resolved refactoring keeps its data");
    // the new binding goes above, so line 1 becomes line 2, `x = <name>`, and the name is the
    // one the title gives
    let range = &data["rename"]["range"];
    assert_eq!(
        range["start"],
        serde_json::json!({ "line": 2, "character": 8 })
    );
    assert_eq!(range["end"]["line"], 2);
    let length = range["end"]["character"].as_u64().unwrap_or_default() - 8;
    let name = resolved
        .title
        .split('`')
        .nth(1)
        .expect("the title quotes the name");
    assert_eq!(length, name.len() as u64, "{}", resolved.title);
    assert_eq!(
        data["rename"]["uri"],
        serde_json::json!(server.file_uri(file))
    );
    Ok(())
}
