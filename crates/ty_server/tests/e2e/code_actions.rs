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

/// an import a quick fix adds goes where the isort configuration sorts it: here, with
/// `force-sort-within-sections`, among the standard library's imports by module whatever their
/// kind, and after the project's other import of its own package, which `by lint` finds is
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

/// the import of a quick fix the type checker builds with a diagnostic goes where the isort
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

/// the actions `file` is offered when a client asks for `only`
fn source_actions(
    files: &[(&str, &str)],
    file: &str,
    only: Option<&'static str>,
) -> Result<Vec<lsp_types::CodeActionResponse>> {
    let mut builder = TestServerBuilder::new()?.with_workspace(SystemPath::new(""), None)?;
    for (path, content) in files {
        builder = builder.with_file(path, content)?;
    }
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    let content = files
        .iter()
        .find_map(|(path, content)| (*path == file).then_some(*content))
        .expect("the file to be one of the project's");
    server.open_text_document(file, content, 1);

    let params = lsp_types::CodeActionParams {
        text_document: lsp_types::TextDocumentIdentifier {
            uri: server.file_uri(file),
        },
        range: Range::default(),
        context: lsp_types::CodeActionContext {
            diagnostics: Vec::new(),
            only: only.map(|kind| vec![lsp_types::CodeActionKind::new(kind)]),
            trigger_kind: None,
        },
        work_done_progress_params: lsp_types::WorkDoneProgressParams::default(),
        partial_result_params: lsp_types::PartialResultParams::default(),
    };
    Ok(server
        .send_request_await::<CodeActionRequest>(params)
        .unwrap_or_default())
}

/// `content` as `main.by`, with its imports optimized, in a project of `others`
fn optimized(others: &[(&str, &str)], content: &str) -> Result<String> {
    let mut files = others.to_vec();
    files.push(("main.by", content));
    let actions = source_actions(&files, "main.by", Some("source.optimizeImports.by"))?;
    Ok(applied(&actions, "Optimize imports", content))
}

/// an import only an extension's member is read through is used, so it stays
#[test]
fn optimize_imports_sorts_and_removes_the_unused() -> Result<()> {
    let colours = "\
from enum import Enum

extension Enum:
    let lower_name: str
        get() = self.name.lower()
";
    insta::assert_snapshot!(optimized(&[("colours.by", colours)], "\
import sys
import os
from enum import Enum, auto
import colours
import abc

class Colour(Enum):
    RED = 1

def describe(colour: Colour) -> str:
    return colour.lower_name + sys.argv[0] + abc.__name__
")?, @"
    import abc
    import sys
    from enum import Enum

    import colours


    class Colour(Enum):
        RED = 1

    def describe(colour: Colour) -> str:
        return colour.lower_name + sys.argv[0] + abc.__name__
    ");
    Ok(())
}

/// what stays: an import whose report is suppressed, one that tests whether its module is
/// installed, and the order of imports `by lint` is told not to sort
#[test]
fn optimize_imports_keeps_what_a_comment_or_a_probe_keeps() -> Result<()> {
    insta::assert_snapshot!(optimized(&[], "\
import sys  # isort: skip
import json  # ty: ignore[unused-import]
import os
try:
    import zlib
except ImportError:
    pass

def f():
    import re

sys
")?, @"
    import sys  # isort: skip
    import json  # ty: ignore[unused-import]

    try:
        import zlib
    except ImportError:
        pass

    def f():
        pass

    sys
    ");
    Ok(())
}

/// the rule being off is about what is reported, and the linter's configuration about how it sorts
#[test]
fn optimize_imports_reads_the_project_s_configuration() -> Result<()> {
    let pyproject = "\
[project]
name = \"shop\"
version = \"0\"

[tool.ty.rules]
unused-import = \"ignore\"

[tool.ruff.lint.isort]
force-sort-within-sections = true
";
    insta::assert_snapshot!(optimized(&[("pyproject.toml", pyproject)], "\
import sys
import json
import os
from io import StringIO

sys, StringIO, json
")?, @"
    from io import StringIO
    import json
    import sys

    sys, StringIO, json
    ");

    let excluded = "\
[project]
name = \"shop\"
version = \"0\"

[tool.ruff]
extend-exclude = [\"main.by\"]
";
    insta::assert_snapshot!(optimized(&[("pyproject.toml", excluded)], "\
import sys
import json
import os

sys, json
")?, @"
    import sys
    import json

    sys, json
    ");
    Ok(())
}

/// asked for by name alone: a python file's are the linter's to optimize, a request for everything is
/// the menu of a place in the file, and there is no action where there is nothing to do
#[test]
fn optimize_imports_is_offered_only_where_it_applies() -> Result<()> {
    let unused = "import os\n";
    let kind = Some("source.optimizeImports.by");
    let offered = |file, content, only| -> Result<bool> {
        let actions = source_actions(&[(file, content)], file, only)?;
        Ok(actions.iter().any(|action| {
            matches!(
                action,
                lsp_types::CodeActionResponse::CodeAction(action)
                    if action.title == "Optimize imports"
            )
        }))
    };
    assert!(offered("main.by", unused, kind)?);
    assert!(offered("main.by", unused, Some("source"))?);
    assert!(!offered("main.by", unused, None)?);
    assert!(!offered("main.by", unused, Some("source.fixAll"))?);
    assert!(!offered("main.py", unused, kind)?);
    assert!(!offered("main.by", "import os\n\nos\n", kind)?);
    assert!(!offered("main.by", "import os\nimport (\n", kind)?);
    Ok(())
}

/// an import another rebinds goes with it when both are unused, so asking again changes nothing
#[test]
fn optimize_imports_leaves_nothing_for_a_second_request() -> Result<()> {
    let source = "\
import os
import os.path
import json as os

def f():
    import sys, sys.monitoring
";
    let once = optimized(&[], source)?;
    insta::assert_snapshot!(once, @"

    def f():
        pass
    ");
    assert!(
        source_actions(
            &[("main.by", &once)],
            "main.by",
            Some("source.optimizeImports.by")
        )?
        .is_empty()
    );

    // the last is read, and does not redefine the one before it
    let read = "import os\nimport os.path\n\nos.path\n";
    assert!(
        source_actions(
            &[("main.by", read)],
            "main.by",
            Some("source.optimizeImports.by")
        )?
        .is_empty()
    );
    Ok(())
}

#[test]
fn optimize_imports_keeps_what_the_configuration_requires() -> Result<()> {
    let pyproject = "\
[tool.ruff.lint.isort]
required-imports = [\"import os\", \"from io import StringIO as Text\"]
";
    insta::assert_snapshot!(optimized(&[("pyproject.toml", pyproject)], "\
import sys
import os  # keep me
from io import StringIO as Text, BytesIO
")?, @"
    import os  # keep me
    from io import StringIO as Text
    ");
    Ok(())
}

#[test]
fn optimize_imports_keeps_the_comments_of_what_it_keeps() -> Result<()> {
    insta::assert_snapshot!(optimized(&[], "\
from io import (
    StringIO,  # why it is here
    BytesIO)
from json import (
    dumps,  # and this one
    loads  # gone
    ,)
from abc import (
    ABC,
    abstractmethod
    , ABCMeta)

StringIO, dumps, ABC, ABCMeta
")?, @"
    from abc import ABC, ABCMeta
    from io import (
        StringIO,  # why it is here
    )
    from json import (
        dumps,  # and this one
    )

    StringIO, dumps, ABC, ABCMeta
    ");
    Ok(())
}

/// the positions of an edit are in the client's encoding, and a line keeps its ending
#[test]
fn optimize_imports_of_a_file_with_carriage_returns_and_wide_characters() -> Result<()> {
    let source = "\"\"\"\u{1f3a8}\"\"\"\r\nx = '\u{1f3a8}'; import os\r\nimport sys\r\n";
    assert_eq!(
        optimized(&[], source)?,
        "\"\"\"\u{1f3a8}\"\"\"\r\nx = '\u{1f3a8}'; \r\n"
    );
    Ok(())
}

/// the statements of a line continued after a semicolon are deleted as one
#[test]
fn optimize_imports_of_statements_joined_by_semicolons() -> Result<()> {
    for (source, expected) in [
        ("import abc; \\\n  import re\nx = 1\n", "x = 1\n"),
        (
            "import abc; \\\r\n  import re; \\\r\n  import os\r\nx = 1\r\n",
            "x = 1\r\n",
        ),
        ("import abc; \\\n  import re; x = 1\n", "x = 1\n"),
        ("x = 1; \\\n  import abc; \\\n  import re", "x = 1; "),
        (
            "from json import dumps, loads; \\\n  import abc; \\\n  import re\ndumps\n",
            "from json import dumps; \ndumps\n",
        ),
        (
            "def f():\n    import abc; \\\n    import re\n    return 1\n",
            "def f():\n    return 1\n",
        ),
        (
            "def f():\n    import abc; \\\n    import re\n    import os; import sys\n",
            "def f():\n    pass\n",
        ),
        (
            "import abc;\nimport re  # \\\nimport os\nx = 1\n",
            "\nx = 1\n",
        ),
    ] {
        assert_eq!(optimized(&[], source)?, expected, "of {source:?}");
    }
    Ok(())
}

/// each of a run of deleted statements is deleted once
#[test]
fn optimize_imports_of_a_long_run_of_unused_imports() -> Result<()> {
    let mut source = (0..1500)
        .map(|n| format!("import m{n}\n"))
        .collect::<Vec<_>>()
        .concat();
    source.push_str("x = 1\n");
    assert_eq!(optimized(&[], &source)?, "x = 1\n");
    Ok(())
}
