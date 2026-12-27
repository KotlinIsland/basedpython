//! `by/lintRules`, `by/linters` and `by/ruffOptions` over the wire: the linter's rules, the
//! linters they come from and the options of its configuration, for an editor to list them before
//! any diagnostic arrives

use anyhow::Result;
use lsp_types::{DocumentDiagnosticReport, LspRequestMethod, MessageDirection, Request};
use serde_json::{Value, json};

use ruff_db::system::SystemPath;

use crate::TestServerBuilder;

/// a request as a client sends it, in json throughout
macro_rules! json_request {
    ($name:ident, $method:literal) => {
        enum $name {}

        impl Request for $name {
            type Params = Value;
            type Result = Value;
            const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom($method);
            const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
        }
    };
}

json_request!(Rules, "by/lintRules");
json_request!(Linters, "by/linters");
json_request!(RuffOptions, "by/ruffOptions");
json_request!(ExplainRule, "by/explainRule");

/// the code a diagnostic carries is a rule's `code`, of a linter `by/linters` lists, and a rule
/// the default selection reports is `defaultSelected`
#[test]
fn a_diagnostics_code_is_a_listed_rule() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_lint()
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document("test.py", "import os\n", 1);

    let DocumentDiagnosticReport::RelatedFullDocumentDiagnosticReport(report) =
        server.document_diagnostic_request(SystemPath::new("test.py"), None)
    else {
        anyhow::bail!("expected a full diagnostic report");
    };
    let codes: Vec<Value> = report
        .full_document_diagnostic_report
        .items
        .into_iter()
        .filter_map(|diagnostic| diagnostic.code)
        .map(|code| serde_json::to_value(code).expect("json"))
        .collect();
    assert_eq!(codes, vec![json!("F401")]);

    let rules = server.send_request_await::<Rules>(Value::Null);
    let unused_import = rules
        .as_array()
        .and_then(|rules| rules.iter().find(|rule| rule["code"] == "F401"))
        .expect("the rule the diagnostic is reported under");
    assert_eq!(unused_import["name"], "unused-import");
    assert_eq!(unused_import["linter"], "F");
    assert_eq!(unused_import["fix"], "sometimes");
    assert_eq!(unused_import["status"], "stable");
    assert_eq!(unused_import["defaultSelected"], true);
    let mut keys: Vec<&str> = unused_import
        .as_object()
        .map(|rule| rule.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "code",
            "defaultSelected",
            "documentation",
            "fix",
            "linter",
            "name",
            "status",
            "summary",
        ]
    );

    let linters = server.send_request_await::<Linters>(Value::Null);
    let pyflakes = linters
        .as_array()
        .and_then(|linters| linters.iter().find(|linter| linter["prefix"] == "F"))
        .expect("the linter the rule comes from");
    assert_eq!(pyflakes["name"], "Pyflakes");
    Ok(())
}

/// a rule that has only a name is listed without a code or a linter, and its diagnostics carry
/// the name
#[test]
fn a_rule_without_a_code_is_reported_by_its_name() -> Result<()> {
    let mut server = TestServerBuilder::new()?.with_lint()
        .with_workspace(SystemPath::new("."), None)?
        .with_file(
            "pyproject.toml",
            "[tool.ruff]\npreview = true\n\n[tool.ruff.lint]\nselect = [\"pytest-fixture-autouse\"]\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(
        "test.py",
        "import pytest\n\n@pytest.fixture(autouse=True)\ndef f():\n    pass\n",
        1,
    );

    let DocumentDiagnosticReport::RelatedFullDocumentDiagnosticReport(report) =
        server.document_diagnostic_request(SystemPath::new("test.py"), None)
    else {
        anyhow::bail!("expected a full diagnostic report");
    };
    let codes: Vec<Value> = report
        .full_document_diagnostic_report
        .items
        .into_iter()
        .filter_map(|diagnostic| diagnostic.code)
        .map(|code| serde_json::to_value(code).expect("json"))
        .collect();
    assert!(
        codes.contains(&json!("pytest-fixture-autouse")),
        "{codes:?}"
    );

    let rules = server.send_request_await::<Rules>(Value::Null);
    let autouse = rules
        .as_array()
        .and_then(|rules| {
            rules
                .iter()
                .find(|rule| rule["name"] == "pytest-fixture-autouse")
        })
        .expect("the rule the diagnostic is reported under");
    assert!(autouse.get("code").is_none());
    assert!(autouse.get("linter").is_none());
    assert_eq!(autouse["status"], "preview");
    Ok(())
}

/// each rule's documentation is the very text `by/explainRule` answers for it
#[test]
fn each_rule_is_documented_as_explain_rule_documents_it() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();

    let rules = server.send_request_await::<Rules>(json!({}));
    let rules = rules.as_array().expect("a list of rules");
    assert!(!rules.is_empty());
    for rule in rules {
        let explanation = server.send_request_await::<ExplainRule>(
            json!({ "name": rule["code"].as_str().or(rule["name"].as_str()) }),
        );
        assert_eq!(
            rule["documentation"], explanation["documentation"],
            "{} is documented as by/explainRule documents it",
            rule["name"]
        );
        assert!(
            rule["documentation"]
                .as_str()
                .is_some_and(|documentation| documentation.starts_with("# ")),
            "{} leads with its title",
            rule["name"]
        );
    }
    Ok(())
}

/// pycodestyle's codes start with one of two prefixes, so its own is empty and each prefix is one
/// of its categories, as `by ruff linter --output-format json` lists it
#[test]
fn a_linter_with_categories_lists_them() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();

    let linters = server.send_request_await::<Linters>(Value::Null);
    let pycodestyle = linters
        .as_array()
        .and_then(|linters| {
            linters
                .iter()
                .find(|linter| linter["name"] == "pycodestyle")
        })
        .expect("a linter");
    assert_eq!(
        pycodestyle,
        &json!({
            "prefix": "",
            "name": "pycodestyle",
            "url": "https://pypi.org/project/pycodestyle/",
            "categories": [
                { "prefix": "E", "name": "Error" },
                { "prefix": "W", "name": "Warning" },
            ],
        })
    );

    let rules = server.send_request_await::<Rules>(Value::Null);
    let line_too_long = rules
        .as_array()
        .and_then(|rules| rules.iter().find(|rule| rule["code"] == "E501"))
        .expect("a rule of pycodestyle");
    assert_eq!(line_too_long["linter"], "");
    assert_eq!(line_too_long["defaultSelected"], false);
    Ok(())
}

/// an option and the section holding it, each by its name dotted from `[tool.ruff]`, the section
/// first
#[test]
fn an_option_is_listed_after_its_section() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("."), None)?
        .build()
        .wait_until_workspaces_are_initialized();

    for params in [Value::Null, json!({}), json!({ "later": true })] {
        let options = server.send_request_await::<RuffOptions>(params);
        let options = options.as_array().expect("a list of options");
        let position = |name: &str| {
            options
                .iter()
                .position(|option| option["name"] == name)
                .unwrap_or_else(|| panic!("{name} is listed"))
        };

        let lint = &options[position("lint")];
        assert_eq!(lint["kind"], "section");
        assert_eq!(
            lint.as_object().map(serde_json::Map::len),
            Some(3),
            "a section has only its name, its kind and its doc"
        );

        let select = &options[position("lint.select")];
        assert!(position("lint") < position("lint.select"));
        assert_eq!(select["kind"], "field");
        assert_eq!(select["valueType"], "list[RuleSelector]");
        assert!(select["doc"].as_str().is_some_and(|doc| !doc.is_empty()));
        assert!(select["default"].is_string());
        assert!(select["example"].is_string());
    }
    Ok(())
}
