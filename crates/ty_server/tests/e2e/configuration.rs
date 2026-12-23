use anyhow::{Context, Result};
use insta::assert_json_snapshot;
use lsp_types::{Position, RegistrationRequest};
use ruff_db::system::SystemPath;
use ruff_python_trivia::textwrap::dedent;
use serde_json::{Map, json};
use ty_server::{ClientOptions, WorkspaceOptions};

use crate::TestServerBuilder;
use crate::diagnostic_snapshots::condensed_document_diagnostic_snapshot;
use crate::pull_diagnostics::filter_result_id;

#[test]
fn configuration_file() -> Result<()> {
    let _filter = filter_result_id();

    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return a
";

    let builder = TestServerBuilder::new()?;

    let settings_path = builder.file_path("ty[dev].toml");

    let mut server = builder
        .with_workspace(
            workspace_root,
            Some(ClientOptions {
                workspace: WorkspaceOptions {
                    configuration_file: Some(settings_path.to_string()),
                    ..WorkspaceOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .with_file(foo, foo_content)?
        .with_file(
            settings_path,
            r#"
[rules]
unresolved-reference="warn"
        "#,
        )?
        .with_watched_file_support(true)
        .build()
        .wait_until_workspaces_are_initialized();

    let (_, registrations) = server.await_request::<RegistrationRequest>();
    let options = registrations
        .registrations
        .first()
        .and_then(|registration| registration.register_options.as_ref())
        .context("expected file watcher registration")?;
    assert_json_snapshot!(options["watchers"], @r#"
    [
      {
        "globPattern": {
          "baseUri": "file://<temp_dir>/src",
          "pattern": "**"
        }
      },
      {
        "globPattern": {
          "baseUri": "file://<temp_dir>/",
          "pattern": "ty[[]dev[]].toml"
        }
      }
    ]
    "#);

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.document_diagnostic_request(foo, None);

    assert_json_snapshot!("configuration_file", diagnostics);

    Ok(())
}

#[test]
fn invalid_configuration_file() -> Result<()> {
    let _filter = filter_result_id();

    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return a
";

    let builder = TestServerBuilder::new()?;

    let settings_path = builder.file_path("ty2.toml");

    let mut server = builder
        .with_workspace(
            workspace_root,
            Some(ClientOptions {
                workspace: WorkspaceOptions {
                    configuration_file: Some(settings_path.to_string()),
                    configuration: Some(
                        Map::from_iter([
                            ("rules".to_string(), json!({"unresolved-reference": "warn"})),
                            (
                                "environment".to_string(),
                                json!({"python": "./missing-environment"}),
                            ),
                        ])
                        .into(),
                    ),
                    ..WorkspaceOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .with_file(foo, foo_content)?
        .with_file(
            settings_path,
            r#"
[rule]
unresolved-reference="warn"
        "#,
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let show_message = server.await_notification::<lsp_types::ShowMessageNotification>();
    let diagnostics = server.document_diagnostic_request(foo, None);

    assert_json_snapshot!(show_message, @r#"
    {
      "type": 1,
      "message": "Failed to load project for workspace file://<temp_dir>/src. Please refer to the logs for more details."
    }
    "#);
    assert_json_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn invalid_python_environment_preserves_valid_configuration() -> Result<()> {
    let main = SystemPath::new("src/main.py");
    let content = dedent(
        "
        import sys
        sys.platform
        ",
    );

    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(
            "src/ty.toml",
            dedent(
                r#"
                [environment]
                python = "./missing-environment"
                python-platform = "win32"
                "#,
            ),
        )?
        .with_file(main, &content)?
        .build()
        .wait_until_workspaces_are_initialized();

    let message = server.await_notification::<lsp_types::ShowMessageNotification>();
    assert_eq!(message.kind, lsp_types::MessageType::Error);

    server.open_text_document(main, &content, 1);
    let platform = server.hover_request(main, lsp_types::Position::new(2, 5));
    assert_json_snapshot!(platform, @r#"
    {
      "contents": {
        "kind": "plaintext",
        "value": "variable sys.platform\n---------------------------------------------\nLiteral[\"win32\"]"
      },
      "range": {
        "start": {
          "line": 2,
          "character": 4
        },
        "end": {
          "line": 2,
          "character": 12
        }
      }
    }
    "#);

    Ok(())
}

#[test]
fn invalid_include_pattern_preserves_rules_and_diagnostics() -> Result<()> {
    let main = SystemPath::new("src/main.py");
    let content = "undefined";
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(
            "src/ty.toml",
            dedent(
                r#"
                [src]
                include = ["["]

                [rules]
                unresolved-reference = "warn"
                unknown-rule = "warn"
                "#,
            ),
        )?
        .with_file(main, content)?
        .build()
        .wait_until_workspaces_are_initialized();

    let message = server.await_notification::<lsp_types::ShowMessageNotification>();
    assert_eq!(message.kind, lsp_types::MessageType::Error);

    let settings_diagnostics =
        server.await_notification::<lsp_types::PublishDiagnosticsNotification>();
    assert_json_snapshot!(settings_diagnostics, @r#"
    {
      "uri": "file://<temp_dir>/src/ty.toml",
      "diagnostics": [
        {
          "range": {
            "start": {
              "line": 6,
              "character": 0
            },
            "end": {
              "line": 6,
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

    server.open_text_document(main, content, 1);
    let diagnostics = server.document_diagnostic_request(main, None);
    insta::assert_snapshot!(condensed_document_diagnostic_snapshot(diagnostics), @"0:0..0:9[WARNING]: Name `undefined` used when not defined");

    Ok(())
}

#[test]
fn configuration_overrides() -> Result<()> {
    let _filter = filter_result_id();

    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return a
";

    let mut server = TestServerBuilder::new()?
        .with_workspace(
            workspace_root,
            Some(ClientOptions {
                workspace: WorkspaceOptions {
                    configuration: Some(
                        Map::from_iter([(
                            "rules".to_string(),
                            json!({"unresolved-reference": "warn"}),
                        )])
                        .into(),
                    ),
                    ..WorkspaceOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .with_file(foo, foo_content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.document_diagnostic_request(foo, None);

    assert_json_snapshot!(diagnostics);

    Ok(())
}

#[test]
fn conflicting_rule_alias_in_editor_settings() -> Result<()> {
    let main = SystemPath::new("src/main.py");
    let content = "import missing\nundefined";
    let mut server = TestServerBuilder::new()?
        .with_workspace(
            SystemPath::new("src"),
            Some(ClientOptions {
                workspace: WorkspaceOptions {
                    configuration: Some(
                        Map::from_iter([(
                            "rules".to_string(),
                            json!({
                                "import-not-found": "ignore",
                                "unresolved-import": "error",
                                "unresolved-reference": "warn",
                            }),
                        )])
                        .into(),
                    ),
                    ..WorkspaceOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .with_file(main, content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(main, content, 1);
    let diagnostics = server.document_diagnostic_request(main, None);
    insta::assert_snapshot!(condensed_document_diagnostic_snapshot(diagnostics), @"1:0..1:9[WARNING]: Name `undefined` used when not defined");
    Ok(())
}

/// `sourceRoots` adds the directories an editor's project model names as source roots to the
/// first-party roots a project's layout gives, rather than replacing them, so a src-layout
/// project resolves modules from `src`, from its root and from the source roots alike. a source
/// root outside the workspace counts too, though, as for a configured root outside the project,
/// the build, which lays out only the project, leaves its modules out, and one that is not there
/// is skipped
#[test]
fn source_roots_add_to_a_src_layout() -> Result<()> {
    let main = SystemPath::new("project/src/main.py");
    let content = "\
from util import util
from top import top
from helper import helper
from shared import shared
import missing
";
    let builder = TestServerBuilder::new()?;
    let options = ClientOptions {
        workspace: WorkspaceOptions {
            source_roots: Some(vec![
                builder.file_path("project/lib"),
                builder.file_path("shared"),
                builder.file_path("project/absent"),
            ]),
            ..WorkspaceOptions::default()
        },
        ..ClientOptions::default()
    };
    let mut server = builder
        .with_initialization_options(&options)
        .with_workspace(SystemPath::new("project"), None)?
        .with_file("project/pyproject.toml", "[project]\nname = \"app\"\n")?
        .with_file("project/src/util.py", "util = 1\n")?
        .with_file("project/top.py", "top = 1\n")?
        .with_file("project/lib/helper.py", "helper = 1\n")?
        .with_file("shared/shared.py", "shared = 1\n")?
        .with_file(main, content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(main, content, 1);
    let diagnostics = server.document_diagnostic_request(main, None);
    // windows separates what follows the temp directory with `\`
    let diagnostics = condensed_document_diagnostic_snapshot(diagnostics).replace('\\', "/");
    insta::assert_snapshot!(diagnostics, @"
    3:0..3:25[ERROR]: Module `shared` resolves to another module once the project is built

    info: `by check` resolves `shared` to `<temp_dir>/shared/shared.py`
    info: once `by build` or `by run` lays the project out, python finds no `shared` to import
    info: python searches the directory at the head of `sys.path`, the project root for a module run, ahead of the project's search paths, which `by run` and the build's launcher put on `PYTHONPATH` in the order `by check` reads them, and in each directory it imports a package before a module of one name and a module before a namespace package, and never reads a stub
    4:7..4:14[ERROR]: Cannot resolve imported module `missing`

    info: Searched in the following paths during module resolution:
    info:   1. <temp_dir>/project/src (first-party code)
    info:   2. <temp_dir>/project (first-party code)
    info:   3. <temp_dir>/project/lib (first-party code)
    info:   4. <temp_dir>/shared (first-party code)
    info:   5. vendored://stdlib (stdlib typeshed stubs vendored by ty)
    info: make sure your Python environment is properly configured: https://docs.astral.sh/ty/modules/#python-environment
    ");
    Ok(())
}

/// a project that names its roots with `environment.root` keeps them, and `sourceRoots` given in
/// the workspace configuration adds to them. the project's root, which only layout detection
/// would make a root, stays none, a relative source root is relative to the workspace folder, and
/// an empty one, which would name the workspace folder, is skipped
#[test]
fn source_roots_add_to_a_configured_root() -> Result<()> {
    let main = SystemPath::new("project/app/main.py");
    let content = "\
from util import util
from helper import helper
from top import top
";
    let mut server = TestServerBuilder::new()?
        .with_workspace(
            SystemPath::new("project"),
            Some(ClientOptions {
                workspace: WorkspaceOptions {
                    source_roots: Some(vec!["lib".into(), "".into()]),
                    ..WorkspaceOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .with_file(
            "project/pyproject.toml",
            "[tool.ty.environment]\nroot = [\"app\"]\n",
        )?
        .with_file("project/app/util.py", "util = 1\n")?
        .with_file("project/top.py", "top = 1\n")?
        .with_file("project/lib/helper.py", "helper = 1\n")?
        .with_file(main, content)?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(main, content, 1);
    let diagnostics = server.document_diagnostic_request(main, None);
    // windows separates what follows the temp directory with `\`
    let diagnostics = condensed_document_diagnostic_snapshot(diagnostics).replace('\\', "/");
    insta::assert_snapshot!(diagnostics, @"
    2:5..2:8[ERROR]: Cannot resolve imported module `top`

    info: Searched in the following paths during module resolution:
    info:   1. <temp_dir>/project/app (first-party code)
    info:   2. <temp_dir>/project/lib (first-party code)
    info:   3. vendored://stdlib (stdlib typeshed stubs vendored by ty)
    info: make sure your Python environment is properly configured: https://docs.astral.sh/ty/modules/#python-environment
    ");
    Ok(())
}

#[test]
fn unsupported_editor_python_version() -> Result<()> {
    let _filter = filter_result_id();

    let workspace_root = SystemPath::new("src");
    let main = SystemPath::new("src/main.py");
    let python_home = "base/bin";
    let base_python = if cfg!(target_os = "windows") {
        "base/bin/python.exe"
    } else {
        "base/bin/python"
    };
    let python = if cfg!(target_os = "windows") {
        "venv/Scripts/python.exe"
    } else {
        "venv/bin/python"
    };
    let site_packages_foo = if cfg!(target_os = "windows") {
        "venv/Lib/site-packages/foo.py"
    } else {
        "venv/lib/python3.16/site-packages/foo.py"
    };
    // The import proves we still use the editor-selected environment for module resolution even
    // when we ignore its unsupported reported Python version.
    let foo_content = "\
import foo
import sys
from typing_extensions import reveal_type

reveal_type(sys.version_info[:2])
";

    let builder = TestServerBuilder::new()?;
    let python_home = builder.file_path(python_home);
    let sys_prefix = builder.file_path("venv");

    let workspace_options: ClientOptions = serde_json::from_value(json!({
        "pythonExtension": {
            "activeEnvironment": {
                "executable": {
                    "sysPrefix": sys_prefix,
                },
                "version": {
                    "major": 3,
                    "minor": 16,
                }
            }
        }
    }))?;

    let mut server = builder
        .with_workspace(workspace_root, Some(workspace_options))?
        .with_file(main, foo_content)?
        .with_file(base_python, "")?
        .with_file(python, "")?
        .with_file(
            "venv/pyvenv.cfg",
            format!("version_info = 3.16.0\nhome = {python_home}\n"),
        )?
        .with_file(site_packages_foo, "")?
        .build()
        .wait_until_workspaces_are_initialized();

    // The unsupported version inferred from the selected environment surfaces as a
    // settings diagnostic on the environment's `pyvenv.cfg`.
    let diagnostics = server.collect_publish_diagnostic_notifications(1);
    assert_json_snapshot!(diagnostics, @r#"
    {
      "file://<temp_dir>/venv/pyvenv.cfg": [
        {
          "range": {
            "start": {
              "line": 0,
              "character": 15
            },
            "end": {
              "line": 0,
              "character": 21
            }
          },
          "severity": 2,
          "code": "unsupported-python-version",
          "source": "ty",
          "message": "Ignoring unsupported inferred Python version `3.16`; ty will use Python 3.15 instead.\n\ninfo: Expected one of `3.7`, `3.8`, `3.9`, `3.10`, `3.11`, `3.12`, `3.13`, `3.14`, `3.15`.\ninfo: Set `environment.python-version` explicitly to override the inferred version.\ninfo: The version was inferred from your virtual environment metadata."
        }
      ]
    }
    "#);

    server.open_text_document(main, foo_content, 1);
    let diagnostics = server.document_diagnostic_request(main, None);

    assert_json_snapshot!(diagnostics, @r#"
    {
      "resultId": "[RESULT_ID]",
      "items": [
        {
          "range": {
            "start": {
              "line": 4,
              "character": 12
            },
            "end": {
              "line": 4,
              "character": 32
            }
          },
          "severity": 3,
          "code": "revealed-type",
          "source": "ty",
          "message": "Revealed type: `tuple[Literal[3], Literal[15]]`"
        }
      ],
      "kind": "full"
    }
    "#);

    Ok(())
}

#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn unsupported_inferred_python_version_setting_diagnostic() -> Result<()> {
    let workspace_root = SystemPath::new("project");
    let main = SystemPath::new("project/main.py");
    let python_home = "base/bin";
    let base_python = if cfg!(target_os = "windows") {
        "base/bin/python.exe"
    } else {
        "base/bin/python"
    };
    let python = if cfg!(target_os = "windows") {
        "project/.venv/Scripts/python.exe"
    } else {
        "project/.venv/bin/python"
    };
    let site_packages = if cfg!(target_os = "windows") {
        "project/.venv/Lib/site-packages/foo.py"
    } else {
        "project/.venv/lib/python3.16/site-packages/foo.py"
    };

    let builder = TestServerBuilder::new()?;
    let python_home = builder.file_path(python_home);

    let mut server = builder
        .with_workspace(workspace_root, None)?
        .with_file(main, "x = 1\n")?
        .with_file(base_python, "")?
        .with_file(python, "")?
        .with_file(
            "project/.venv/pyvenv.cfg",
            format!("home = {python_home}\n"),
        )?
        .with_file(site_packages, "")?
        .build()
        .wait_until_workspaces_are_initialized();

    let diagnostics = server.collect_publish_diagnostic_notifications(1);

    assert_json_snapshot!(diagnostics);

    Ok(())
}

#[cfg_attr(windows, ignore = "site-packages layout inference is Unix-only")]
#[test]
fn unsupported_inferred_python_version_setting_diagnostic_for_system_interpreter() -> Result<()> {
    let workspace_root = SystemPath::new("project");
    let main = SystemPath::new("project/main.py");
    let python = "python/bin/python3.16";
    let site_packages = "python/lib/python3.16/site-packages/foo.py";

    let builder = TestServerBuilder::new()?;
    let sys_prefix = builder.file_path("python");
    let python_uri = builder.file_uri(python);

    let workspace_options: ClientOptions = serde_json::from_value(json!({
        "pythonExtension": {
            "activeEnvironment": {
                "executable": {
                    "uri": python_uri,
                    "sysPrefix": sys_prefix,
                }
            }
        }
    }))?;

    let mut server = builder
        .with_workspace(workspace_root, Some(workspace_options))?
        .with_file(main, "x = 1\n")?
        .with_file(python, "")?
        .with_file(site_packages, "")?
        .build()
        .wait_until_workspaces_are_initialized();

    let diagnostics = server.collect_publish_diagnostic_notifications(1);

    assert_json_snapshot!(diagnostics, @r#"
    {
      "file://<temp_dir>/python/bin/python3.16": [
        {
          "range": {
            "start": {
              "line": 0,
              "character": 0
            },
            "end": {
              "line": 0,
              "character": 0
            }
          },
          "severity": 2,
          "code": "unsupported-python-version",
          "source": "ty",
          "message": "Ignoring unsupported inferred Python version `3.16`; ty will use Python 3.15 instead.\n\ninfo: Expected one of `3.7`, `3.8`, `3.9`, `3.10`, `3.11`, `3.12`, `3.13`, `3.14`, `3.15`.\ninfo: Set `environment.python-version` explicitly to override the inferred version.\ninfo: The version was inferred from the `lib/python3.16/site-packages` directory layout."
        }
      ]
    }
    "#);

    Ok(())
}

#[test]
fn configuration_file_and_overrides() -> Result<()> {
    let _filter = filter_result_id();

    let workspace_root = SystemPath::new("src");
    let foo = SystemPath::new("src/foo.py");
    let foo_content = "\
def foo() -> str:
    return a
";

    let builder = TestServerBuilder::new()?;

    let settings_path = builder.file_path("ty2.toml");

    let mut server = builder
        .with_workspace(
            workspace_root,
            Some(ClientOptions {
                workspace: WorkspaceOptions {
                    configuration_file: Some(settings_path.to_string()),
                    configuration: Some(
                        Map::from_iter([(
                            "rules".to_string(),
                            json!({"unresolved-reference": "ignore"}),
                        )])
                        .into(),
                    ),
                    ..WorkspaceOptions::default()
                },
                ..ClientOptions::default()
            }),
        )?
        .with_file(foo, foo_content)?
        .with_file(
            settings_path,
            r#"
[rules]
unresolved-reference="warn"
        "#,
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    server.open_text_document(foo, foo_content, 1);
    let diagnostics = server.document_diagnostic_request(foo, None);

    assert_json_snapshot!(diagnostics);

    Ok(())
}

/// the environment a project runs in on another machine, as `by export-environment` lays it out on
/// the editor's: its `home` has a standard library and no interpreter, and it says itself what
/// `PYTHONPATH` names where the project runs. the editor selects it by its directory
#[test]
fn an_environment_without_an_interpreter_is_read_for_the_sources_it_holds() -> Result<()> {
    let main = SystemPath::new("src/main.py");
    let main_content = "\
import installed
import on_python_path
import os

installed.greet()
on_python_path.wave()
os.makedirs(\"a\")
";
    let (packages, home, standard_library) = if cfg!(windows) {
        (
            "packed/Lib/site-packages",
            "packed/python",
            "packed/python/Lib",
        )
    } else {
        (
            "packed/lib/python3.13/site-packages",
            "packed/python/bin",
            "packed/python/lib/python3.13",
        )
    };
    let installed = SystemPath::new(packages).join("installed.py");
    let on_python_path = SystemPath::new("packed/editable/0/on_python_path.py");
    let os = SystemPath::new(standard_library).join("os.py");

    let builder = TestServerBuilder::new()?;
    std::fs::create_dir_all(builder.file_path(home))?;
    let configuration = format!(
        "home = {}\ninclude-system-site-packages = false\nversion = 3.13\npython-path = {}\n",
        builder.file_path(home),
        builder.file_path("packed/editable/0"),
    );
    let options: ClientOptions = serde_json::from_value(json!({
        "configuration": { "environment": { "python": builder.file_path("packed") } }
    }))?;
    let mut server = builder
        .with_workspace(SystemPath::new("src"), Some(options))?
        .with_file(main, main_content)?
        .with_file("packed/pyvenv.cfg", configuration)?
        .with_file(&installed, "def greet() -> str:\n    return \"\"\n")?
        .with_file(on_python_path, "def wave() -> bytes:\n    return b\"\"\n")?
        .with_file(&os, "def makedirs(name):\n    pass\n")?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(main, main_content, 1);

    for (position, source) in [
        (Position::new(4, 12), installed.as_path()),
        (Position::new(5, 17), on_python_path),
        (Position::new(6, 5), os.as_path()),
    ] {
        let definition = serde_json::to_value(server.goto_definition_request(main, position))?;
        assert_eq!(
            definition.pointer("/0/uri"),
            Some(&json!(server.file_uri(source))),
            "{definition}"
        );
    }
    let hover = serde_json::to_string(&server.hover_request(main, Position::new(5, 17)))?;
    assert!(hover.contains("def wave() -> bytes"), "{hover}");
    let main_uri = server.file_uri(main);
    let offered = server.completion_request(&main_uri, Position::new(4, 10));
    assert!(
        offered.iter().any(|item| item.label == "greet"),
        "{offered:?}"
    );
    Ok(())
}
