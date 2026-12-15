use crate::{TestServer, TestServerBuilder};
use anyhow::Result;
use lsp_types::{CodeActionRequest, DocumentDiagnosticReport, Position, Range};
use ruff_db::system::SystemPath;

fn code_actions_at(
    server: &TestServer,
    diagnostics: DocumentDiagnosticReport,
    file: &SystemPath,
    range: Range,
) -> lsp_types::CodeActionParams {
    lsp_types::CodeActionParams {
        text_document: lsp_types::TextDocumentIdentifier {
            uri: server.file_uri(file),
        },
        range,
        context: lsp_types::CodeActionContext {
            diagnostics: match diagnostics {
                DocumentDiagnosticReport::RelatedFullDocumentDiagnosticReport(report) => {
                    report.full_document_diagnostic_report.items
                }
                DocumentDiagnosticReport::RelatedUnchangedDocumentDiagnosticReport(_) => {
                    panic!("Expected full diagnostic report")
                }
            },
            // these are the fixes for diagnostics; the refactorings a range is also
            // offered are tested in `refactors`
            only: Some(vec![lsp_types::CodeActionKind::QuickFix]),
            trigger_kind: None,
        },
        work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        partial_result_params: lsp_types::PartialResultParams::default(),
    }
}

#[expect(clippy::cast_possible_truncation)]
fn full_range(input: &str) -> Range {
    let (num_lines, last_line) = input
        .lines()
        .enumerate()
        .last()
        .expect("non-empty document");
    let last_char = last_line.len() as u32;
    Range::new(
        Position::new(0, 0),
        Position::new(num_lines as u32, last_char),
    )
}

#[test]
fn code_action() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
x = 20 / 2  # ty: ignore[division-by-zero]
";

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "\
[rules]
unused-ignore-comment = \"warn\"
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    // Wait for diagnostics to be computed.
    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    // Get code actions for the line with the unused ignore comment.
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

#[test]
fn code_action_unsafe_fix() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    // Removing the suppression is unsafe because it would activate `fmt: off`.
    let foo_content = "\
# ty: ignore[division-by-zero] # fmt: off
x = 20 / 2
";

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "\
[rules]
unused-ignore-comment = \"warn\"
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    let diagnostics = server.document_diagnostic_request(foo, None);
    let code_action_params = code_actions_at(&server, diagnostics, foo, full_range(foo_content));
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

#[test]
fn code_action_undefined_reveal() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "reveal_type(1)\n";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(
            SystemPath::new("src/ty.toml"),
            "[environment]\npython-version = '3.11'\n",
        )?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    let diagnostics = server.document_diagnostic_request(foo, None);
    let params = code_actions_at(&server, diagnostics, foo, full_range(foo_content));
    let request_id = server.send_request::<CodeActionRequest>(params);
    let code_actions = server.await_response::<CodeActionRequest>(&request_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

#[test]
fn no_code_action_for_non_overlapping_range_on_same_line() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
x = 20 / 2  # ty: ignore[division-by-zero]
";

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "\
[rules]
unused-ignore-comment = \"warn\"
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    // Wait for diagnostics to be computed.
    let diagnostics = server.document_diagnostic_request(foo, None);

    // Get code actions for a range that doesn't overlap with the diagnostic.
    // The diagnostic is at characters 12-42, so we request actions for characters 0-10.
    let range = Range::new(Position::new(0, 0), Position::new(0, 10));
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    // Should return None because the range doesn't overlap with the diagnostic.
    assert_eq!(code_actions, None);

    Ok(())
}

// `Literal` is available from two places so we should suggest two possible imports
#[test]
fn code_action_undefined_reference_multi() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
x: Literal[1] = 1
";

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    // Wait for diagnostics to be computed.
    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    // Get code actions
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

#[test]
fn code_action_with_full_diagnostic_output_link() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
x: Literal[1] = 1
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(SystemPath::new("ty.toml"), "")?
        .with_file(foo, foo_content)?
        .with_full_diagnostic_output()
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    let diagnostics = server.document_diagnostic_request(foo, None);
    let mut code_action_params =
        code_actions_at(&server, diagnostics, foo, full_range(foo_content));

    // The ty VS Code extension replaces the diagnostic code with a link label.
    // The original diagnostic ID in `data` must still drive lazy code actions.
    for diagnostic in &mut code_action_params.context.diagnostics {
        diagnostic.code = Some(lsp_types::Code::String(
            "Click for full diagnostic".to_string(),
        ));
    }

    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

// Using an unimported decorator `@deprecated`
#[test]
fn code_action_undefined_decorator() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = r#"\
@deprecated("do not use!!!")
def my_func(): ...
"#;

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    // Wait for diagnostics to be computed.
    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    // Get code actions
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

// Using an unimported decorator `@deprecated`
#[test]
fn code_action_existing_import_undefined_decorator() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = r#"\
import warnings

@deprecated("do not use!!!")
def my_func(): ...
"#;

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    // Wait for diagnostics to be computed.
    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    // Get code actions
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

// Accessing `typing.Literal` without `typing` imported (ideally we suggest importing `typing`)
#[test]
fn code_action_attribute_access_on_unimported() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
x: typing.Literal[1] = 1
";

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    // Wait for diagnostics to be computed.
    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    // Get code actions
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

// Accessing `html.parser` when we've imported `html` but not `html.parser`
#[test]
fn code_action_possible_missing_submodule_attribute() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
import html
html.parser
";

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    // Wait for diagnostics to be computed.
    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    // Get code actions
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

/// Regression test for a panic when a code-fix diagnostic points at a string annotation
#[test]
fn code_action_invalid_string_annotations() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = r#"
ab: "foobar"
"#;

    let ty_toml = SystemPath::new("ty.toml");
    let ty_toml_content = "";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(ty_toml, ty_toml_content)?
        .with_file(foo, foo_content)?
        .enable_pull_diagnostics(true)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    // Wait for diagnostics to be computed.
    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    // Get code actions for the line with the unused ignore comment.
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

/// An import of something the project neither declares nor has installed, in a
/// project uv manages.
///
/// The action for it runs a command rather than editing `pyproject.toml`, because
/// declaring `numpy` without installing it would leave the import as unresolved as
/// it was.
#[test]
fn an_unresolved_import_in_a_uv_project_is_offered_the_command_that_installs() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "import numpy\n";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(
            SystemPath::new("src/pyproject.toml"),
            "[project]\nname = \"mine\"\ndependencies = []\n",
        )?
        .with_file(SystemPath::new("src/uv.lock"), "version = 1\n")?
        .with_file(foo, foo_content)?
        // there is no `PATH` to find uv on in a test, so it is named outright
        .with_env_var("UV", "/uv")
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

/// A basedpython attribute read that only `None` lacks is fixed by reading it with `?.`.
#[test]
fn attribute_missing_only_on_none_is_fixed_with_optional_chaining() -> Result<()> {
    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.by");
    let foo_content = "\
class User:
    name: str

def f(user: User | None):
    return (user).name
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(workspace_root, None)?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);

    let diagnostics = server.document_diagnostic_request(foo, None);
    let range = full_range(foo_content);
    let code_action_params = code_actions_at(&server, diagnostics, foo, range);

    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    insta::assert_json_snapshot!(code_actions);

    Ok(())
}

/// the text of `content` with the edits of the code action titled `title` applied
fn applied(actions: &[lsp_types::CodeActionResponse], title: &str, content: &str) -> String {
    let action = actions
        .iter()
        .find_map(|action| match action {
            lsp_types::CodeActionResponse::CodeAction(action) if action.title == title => {
                Some(action)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no code action `{title}`"));
    let mut edits: Vec<_> = action
        .edit
        .iter()
        .flat_map(|edit| edit.changes.iter().flatten())
        .flat_map(|(_, edits)| edits.iter().cloned())
        .collect();
    edits
        .sort_by_key(|edit| std::cmp::Reverse((edit.range.start.line, edit.range.start.character)));
    let mut lines: Vec<String> = content.split('\n').map(str::to_string).collect();
    for edit in edits {
        let start = edit.range.start;
        let end = edit.range.end;
        let head = lines[start.line as usize][..start.character as usize].to_string();
        let tail = lines[end.line as usize][end.character as usize..].to_string();
        let replaced = format!("{head}{}{tail}", edit.new_text);
        lines.splice(
            start.line as usize..=end.line as usize,
            replaced.split('\n').map(str::to_string),
        );
    }
    lines.join("\n")
}

/// an import a quick fix adds goes where buff's isort configuration sorts it: here, with
/// `force-sort-within-sections`, among the standard library's imports by module whatever their
/// kind, and after the project's other import of its own package, which buff finds is
/// first-party because the package is in the project
#[test]
fn an_import_is_added_where_the_project_s_isort_configuration_sorts_it() -> Result<()> {
    let main = SystemPath::new("main.py");
    let main_content = "\
from collections import OrderedDict
import json
import sys

from shop import other

Path, helper, OrderedDict, json, sys, other
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new(""), None)?
        .with_file(
            "pyproject.toml",
            "\
[project]
name = \"shop\"
version = \"0\"

[tool.ruff.lint.isort]
force-sort-within-sections = true
",
        )?
        .with_file("shop/__init__.py", "other = 1\n")?
        .with_file("shop/util.py", "def helper() -> None: ...\n")?
        .with_file(main, main_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(main, main_content, 1);
    let diagnostics = server.document_diagnostic_request(main, None);
    let code_action_params = code_actions_at(&server, diagnostics, main, full_range(main_content));
    let code_actions = server
        .send_request_await::<CodeActionRequest>(code_action_params)
        .unwrap_or_default();

    insta::assert_snapshot!(applied(&code_actions, "import pathlib.Path", main_content), @"
    from collections import OrderedDict
    import json
    from pathlib import Path
    import sys

    from shop import other

    Path, helper, OrderedDict, json, sys, other
    ");
    insta::assert_snapshot!(applied(&code_actions, "import shop.util.helper", main_content), @"
    from collections import OrderedDict
    import json
    import sys

    from shop import other
    from shop.util import helper

    Path, helper, OrderedDict, json, sys, other
    ");

    Ok(())
}

/// `content` with the quick fix of its `undefined-reveal` diagnostic applied, in a project whose
/// isort configuration is `isort`
fn reveal_type_fix_applied(isort: &str, content: &str) -> Result<String> {
    let main = SystemPath::new("main.py");
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new(""), None)?
        .with_file(
            "pyproject.toml",
            format!(
                "\
[project]
name = \"shop\"
version = \"0\"
requires-python = \">=3.11\"

[tool.ruff.lint.isort]
{isort}
"
            ),
        )?
        .with_file(main, content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(main, content, 1);
    let diagnostics = server.document_diagnostic_request(main, None);
    let code_action_params = code_actions_at(&server, diagnostics, main, full_range(content));
    let code_actions = server
        .send_request_await::<CodeActionRequest>(code_action_params)
        .unwrap_or_default();
    Ok(applied(
        &code_actions,
        "Import `reveal_type` from `typing`",
        content,
    ))
}

/// the import of a quick fix the type checker builds with a diagnostic goes where buff's isort
/// configuration sorts it, as the import of the editor's other quick fixes does
#[test]
fn a_diagnostic_fix_adds_its_import_statement_where_isort_sorts_it() -> Result<()> {
    insta::assert_snapshot!(reveal_type_fix_applied("", "\
import json
import sys

reveal_type(json, sys)
")?, @"
    import json
    import sys
    from typing import reveal_type

    reveal_type(json, sys)
    ");
    Ok(())
}

#[test]
fn a_diagnostic_fix_adds_its_member_where_isort_sorts_it() -> Result<()> {
    insta::assert_snapshot!(reveal_type_fix_applied("", "\
from typing import overload, runtime_checkable

reveal_type(overload, runtime_checkable)
")?, @"
    from typing import overload, reveal_type, runtime_checkable

    reveal_type(overload, runtime_checkable)
    ");
    Ok(())
}

/// under `force-single-line`, the member a fix adds to a module the file already imports from
/// is a `from` import of its own
#[test]
fn a_diagnostic_fix_adds_a_member_isort_writes_alone_as_a_statement() -> Result<()> {
    insta::assert_snapshot!(reveal_type_fix_applied("force-single-line = true", "\
from typing import overload
from typing import runtime_checkable

reveal_type(overload, runtime_checkable)
")?, @"
    from typing import overload
    from typing import reveal_type
    from typing import runtime_checkable

    reveal_type(overload, runtime_checkable)
    ");
    Ok(())
}

/// the quick fix for a discarded result marks the declaration it is reported against, in the file
/// that declares it rather than the file of the call, and a declaration of the standard library
/// in the project's configuration
#[test]
fn a_discarded_result_is_fixed_where_its_declaration_is() -> Result<()> {
    let main = SystemPath::new("main.py");
    let main_content = "\
import subprocess

from jobs import queue

queue(\"a\")
subprocess.check_output([\"ls\"])
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new(""), None)?
        .with_file(
            "pyproject.toml",
            "[project]\nname = \"app\"\n\n[tool.ty.rules]\nunused-return-value = \"warn\"\n",
        )?
        .with_file("jobs.by", "def queue(name: str) -> int:\n    return 1\n")?
        .with_file(main, main_content)?
        .enable_pull_diagnostics(true)
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(main, main_content, 1);
    let diagnostics = server.document_diagnostic_request(main, None);
    let code_action_params = code_actions_at(&server, diagnostics, main, full_range(main_content));
    let code_action_id = server.send_request::<CodeActionRequest>(code_action_params);
    let code_actions = server.await_response::<CodeActionRequest>(&code_action_id);

    let edited = |title: &str| {
        let action = code_actions
            .iter()
            .flatten()
            .find_map(|action| match action {
                lsp_types::CodeActionResponse::CodeAction(action) if action.title == title => {
                    Some(action)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no code action `{title}`"));
        let changes = action
            .edit
            .as_ref()
            .and_then(|edit| edit.changes.as_ref())
            .expect("the action to carry its edits");
        changes
            .iter()
            .map(|(uri, edits)| {
                let file = uri
                    .path()
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let texts: Vec<_> = edits.iter().map(|edit| edit.new_text.clone()).collect();
                (file, texts)
            })
            .collect::<Vec<_>>()
    };

    insta::assert_debug_snapshot!(edited("Mark `queue` with `@ignorable_return_value`"), @r#"
    [
        (
            "jobs.by",
            [
                "@ignorable_return_value\n",
            ],
        ),
    ]
    "#);
    insta::assert_debug_snapshot!(
        edited("List `subprocess.check_output` in `ignorable-return-value` in `pyproject.toml`"),
        @r#"
    [
        (
            "pyproject.toml",
            [
                "\n[tool.ty.analysis]\nignorable-return-value = [\"subprocess.check_output\"]\n",
            ],
        ),
    ]
    "#
    );

    Ok(())
}
