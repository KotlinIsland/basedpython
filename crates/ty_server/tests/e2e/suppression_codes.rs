//! the lints a `# ty: ignore[...]` or `# type: ignore[...]` names: completed as they are written,
//! and documented on hover

use anyhow::Result;
use lsp_types::{CompletionItem, Contents, Documentation, MarkupKind, Position};
use ruff_db::system::SystemPath;
use ty_python_semantic::default_lint_registry;

use crate::{TestServer, TestServerBuilder};

fn server_with(content: &str) -> Result<TestServer> {
    server_with_config(content, "[project]\nname = \"p\"\n")
}

fn server_with_config(content: &str, pyproject: &str) -> Result<TestServer> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(SystemPath::new("src/pyproject.toml"), pyproject)?
        .with_file(SystemPath::new("src/foo.py"), content)?
        .with_completion_documentation_format(vec![MarkupKind::Markdown])
        .with_hover_content_format(vec![MarkupKind::Markdown])
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(SystemPath::new("src/foo.py"), content, 1);
    Ok(server)
}

fn completions(server: &mut TestServer, line: u32, character: u32) -> Vec<CompletionItem> {
    let uri = server.file_uri(SystemPath::new("src/foo.py"));
    server.completion_request(&uri, Position::new(line, character))
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|item| item.label.as_str()).collect()
}

/// each lint whose name starts with what is written, with its default level and its documentation
#[test]
fn an_ignore_completes_the_lints_starting_with_what_is_written() -> Result<()> {
    let mut server = server_with("x = y  # ty: ignore[unresolved-ref\n")?;

    let items = completions(&mut server, 0, 34);
    assert_eq!(labels(&items), ["unresolved-reference"]);
    let item = &items[0];
    assert_eq!(item.detail.as_deref(), Some("error"));
    let Some(Documentation::MarkupContent(documentation)) = &item.documentation else {
        anyhow::bail!("expected markdown documentation");
    };
    let lint = default_lint_registry().get("unresolved-reference")?;
    assert_eq!(documentation.value, lint.documentation_markdown());
    assert_eq!(
        serde_json::to_value(&item.text_edit)?,
        serde_json::json!({
            "range": {
                "start": { "line": 0, "character": 20 },
                "end": { "line": 0, "character": 34 },
            },
            "newText": "unresolved-reference",
        })
    );
    Ok(())
}

/// right after the `[` or a `,` every lint but a removed one is offered
#[test]
fn every_lint_is_offered_before_one_is_written() -> Result<()> {
    let mut server = server_with("x = y  # ty: ignore[invalid-assignment, \n")?;

    let items = completions(&mut server, 0, 40);
    let mut offered: Vec<&str> = labels(&items);
    offered.sort_unstable();
    let mut lints: Vec<&str> = default_lint_registry()
        .lints()
        .iter()
        .map(|lint| lint.name().as_str())
        .collect();
    lints.sort_unstable();
    assert_eq!(offered, lints);
    for name in [
        "invalid-assignment",
        "unresolved-reference",
        "unused-ignore-comment",
    ] {
        assert!(offered.contains(&name), "{name} is offered");
    }
    Ok(())
}

/// a `type: ignore` is read for the codes prefixed `ty:`, so each lint is offered with the prefix,
/// matched against its name while the prefix is yet to be written
#[test]
fn a_type_ignore_completes_the_lints_prefixed() -> Result<()> {
    let mut server = server_with(
        "x = y  # type: ignore[unresolved-ref\ny = z  # type: ignore[ty:unresolved-ref\n\
         z = 1  # type: ignore[\n",
    )?;

    let items = completions(&mut server, 0, 36);
    assert_eq!(labels(&items), ["ty:unresolved-reference"]);
    assert_eq!(
        items[0].filter_text.as_deref(),
        Some("unresolved-reference")
    );
    assert_eq!(
        serde_json::to_value(&items[0].text_edit)?,
        serde_json::json!({
            "range": {
                "start": { "line": 0, "character": 22 },
                "end": { "line": 0, "character": 36 },
            },
            "newText": "ty:unresolved-reference",
        })
    );

    let items = completions(&mut server, 1, 39);
    assert_eq!(labels(&items), ["ty:unresolved-reference"]);
    assert_eq!(items[0].filter_text, None);

    let items = completions(&mut server, 2, 22);
    assert_eq!(items.len(), default_lint_registry().lints().len());
    assert!(items.iter().all(|item| item.label.starts_with("ty:")));
    Ok(())
}

/// a comment that is no suppression, a finished `[...]` and an ignore without codes complete
/// nothing
#[test]
fn nothing_completes_elsewhere_in_a_comment() -> Result<()> {
    let mut server = server_with(
        "x = 1  # unres\ny = 2  # ty: ignore[unresolved-reference] \nz = 3  # ty: ignore\n",
    )?;

    for (line, character) in [(0, 14), (1, 41), (2, 19)] {
        assert_eq!(
            labels(&completions(&mut server, line, character)),
            Vec::<&str>::new(),
            "at {line}:{character}"
        );
    }
    Ok(())
}

/// a lint named in an ignore shows its documentation, over the name
#[test]
fn a_lint_named_in_an_ignore_is_documented_on_hover() -> Result<()> {
    let mut server = server_with("x = y  # ty: ignore[unresolved-reference]\n")?;

    let hover = server
        .hover_request(SystemPath::new("src/foo.py"), Position::new(0, 25))
        .expect("a hover for the lint");
    let Contents::MarkupContent(contents) = hover.contents else {
        anyhow::bail!("expected markdown");
    };
    let lint = default_lint_registry().get("unresolved-reference")?;
    assert_eq!(contents.value, lint.documentation_markdown());
    assert_eq!(
        serde_json::to_value(hover.range)?,
        serde_json::json!({
            "start": { "line": 0, "character": 20 },
            "end": { "line": 0, "character": 40 },
        })
    );

    // in a `type: ignore`, the lint a `ty:` code names, over the code, and nothing for a code
    // without the prefix, which is another checker's
    let mut server =
        server_with("x = y  # type: ignore[ty:unresolved-reference, unresolved-reference]\n")?;
    let hover = server
        .hover_request(SystemPath::new("src/foo.py"), Position::new(0, 30))
        .expect("a hover for the lint");
    assert_eq!(
        serde_json::to_value(hover.range)?,
        serde_json::json!({
            "start": { "line": 0, "character": 22 },
            "end": { "line": 0, "character": 45 },
        })
    );
    assert!(
        server
            .hover_request(SystemPath::new("src/foo.py"), Position::new(0, 55))
            .is_none()
    );

    // a name no lint has shows nothing
    let mut server = server_with("x = y  # ty: ignore[not-a-lint]\n")?;
    assert!(
        server
            .hover_request(SystemPath::new("src/foo.py"), Position::new(0, 24))
            .is_none()
    );
    Ok(())
}

/// a project that does not respect `type: ignore` comments reads none of their codes, so none
/// completes and none is documented, while a `ty: ignore` still is
#[test]
fn a_type_ignore_a_project_does_not_respect_names_nothing() -> Result<()> {
    let mut server = server_with_config(
        "x = y  # type: ignore[ty:unres\nw = q  # type: ignore[ty:unresolved-reference]\n\
         v = q  # ty: ignore[unresolved-reference]\n",
        "[project]\nname = \"p\"\n[tool.ty.analysis]\nrespect-type-ignore-comments = false\n",
    )?;

    assert_eq!(labels(&completions(&mut server, 0, 30)), Vec::<&str>::new());
    assert!(
        server
            .hover_request(SystemPath::new("src/foo.py"), Position::new(1, 30))
            .is_none()
    );
    assert!(
        server
            .hover_request(SystemPath::new("src/foo.py"), Position::new(2, 25))
            .is_some()
    );
    Ok(())
}
