//! `by/rules`: every rule the type checker reports under, each with the documentation
//! `by/explainRule` gives it

use anyhow::Result;
use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_db::system::SystemPath;
use serde_json::{Value, json};

use crate::TestServerBuilder;

enum RulesRequest {}

impl Request for RulesRequest {
    type Params = Value;
    // read as json rather than as the server's own type, so the shape a client depends on is
    // what is asserted
    type Result = Value;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/rules");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

enum ExplainRuleRequest {}

impl Request for ExplainRuleRequest {
    type Params = Value;
    type Result = Value;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/explainRule");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// each rule's documentation is the very text `by/explainRule` answers for it
#[test]
fn each_rule_is_documented_as_explain_rule_documents_it() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("project"), None)?
        .build()
        .wait_until_workspaces_are_initialized();

    let rules = server.send_request_await::<RulesRequest>(Value::Null);
    let rules = rules.as_array().expect("a list of rules");
    assert!(!rules.is_empty());

    let unresolved = rules
        .iter()
        .find(|rule| rule["name"] == "unresolved-reference")
        .expect("a rule of the type checker");
    let mut keys: Vec<&str> = unresolved
        .as_object()
        .map(|rule| rule.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["defaultLevel", "documentation", "name", "status", "summary"]
    );
    let documentation = unresolved["documentation"].as_str().expect("markdown");
    assert!(documentation.starts_with("# unresolved-reference\n\nDefault level: error | Stable"));

    for rule in rules {
        let explanation =
            server.send_request_await::<ExplainRuleRequest>(json!({ "name": rule["name"] }));
        assert_eq!(
            rule["documentation"], explanation["documentation"],
            "{} is documented as by/explainRule documents it",
            rule["name"]
        );
    }
    Ok(())
}

/// no parameters, an empty object and one with a field a later `by` may know are one question
#[test]
fn the_params_a_client_sends_are_one_question() -> Result<()> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("project"), None)?
        .build()
        .wait_until_workspaces_are_initialized();

    let absent = server.send_request_await::<RulesRequest>(Value::Null);
    let empty = server.send_request_await::<RulesRequest>(json!({}));
    let later = server.send_request_await::<RulesRequest>(json!({ "later": true }));
    assert_eq!(absent, empty);
    assert_eq!(absent, later);
    Ok(())
}
