//! `by/lintRules` — every rule the linter reports under, for an editor to list them
//!
//! an editor that gives each rule an entry of its own, an inspection with a severity its user can
//! change, needs the rules before any diagnostic arrives: each diagnostic names the rule it is
//! reported under as its `code`, and this is the list those codes come from. the linters the
//! rules come from are `by/linters`', and the type checker's rules are `by/rules`'

use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_linter::FixAvailability;
use ruff_linter::codes::RuleStatus as LinterRuleStatus;
use ruff_linter::registry::Rule as LinterRule;
use ruff_linter::rule_documentation;
use ruff_linter::settings::default_rules;
use strum::IntoEnumIterator;

use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::SessionSnapshot;
use crate::session::client::Client;

pub(crate) enum LintRulesRequest {}

impl Request for LintRulesRequest {
    type Params = Option<LintRulesParams>;
    type Result = Vec<Rule>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/lintRules");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// nothing, an empty object or no `params` at all: the rules are the server's, whatever the
/// project. a field this server does not know is ignored, so a client written for a later `by`
/// that sends one is still answered
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "the brackets make it the empty object a client sends, which a unit struct is not"
)]
pub(crate) struct LintRulesParams {}

/// a rule, as a diagnostic reported under it names it
#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Rule {
    /// the noqa code a diagnostic reported under the rule carries as its `code`: `F401`. absent
    /// for a rule that has only its name, which its diagnostics carry instead
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    /// the rule's name, `unused-import`, which a diagnostic carries as its `code` instead of the
    /// noqa code under preview's human-readable names, unless `output-prefer-rule-codes` is set
    name: String,
    /// the `prefix` `by/linters` gives the linter the rule belongs to: `F`, `PL` for pylint's
    /// `PLE0101` and the empty prefix for pycodestyle's `E501`. absent when `code` is
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linter: Option<String>,
    /// a one-line summary, in markdown, as `by explain rule` gives it: the first format the rule's
    /// messages are written with, so with placeholders such as `{name}` left in
    summary: String,
    /// whether a fix is offered for what the rule reports
    fix: RuleFix,
    /// whether the rule is stable, in preview or deprecated
    status: RuleStatus,
    /// whether the rule is selected when no configuration selects any and preview is off.
    /// preview's default selection is a different one
    default_selected: bool,
    /// the rule's documentation, in markdown, as `by/explainRule` and `by explain rule` give it
    documentation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RuleFix {
    /// every diagnostic of the rule comes with a fix
    Always,
    /// some of its diagnostics come with a fix
    Sometimes,
    /// none of them does
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RuleStatus {
    Stable,
    /// reported only with preview on
    Preview,
    /// no longer recommended; its documentation says what to use instead
    Deprecated,
}

pub(crate) struct LintRulesHandler;

impl RequestHandler for LintRulesHandler {
    type RequestType = LintRulesRequest;
}

impl BackgroundRequestHandler for LintRulesHandler {
    fn run(
        _snapshot: &SessionSnapshot,
        _client: &Client,
        _params: Option<LintRulesParams>,
    ) -> crate::server::Result<Vec<Rule>> {
        Ok(rules())
    }
}

/// every rule a diagnostic can be reported under, in the order `by explain rule` lists them. a
/// removed rule reports nothing, and is left out
fn rules() -> Vec<Rule> {
    let default_rules = default_rules();
    LinterRule::iter()
        .filter_map(|rule| {
            let status = match rule.status() {
                LinterRuleStatus::Stable { .. } => RuleStatus::Stable,
                LinterRuleStatus::Preview { .. } => RuleStatus::Preview,
                LinterRuleStatus::Deprecated { .. } => RuleStatus::Deprecated,
                LinterRuleStatus::Removed { .. } => return None,
            };
            let code = rule.noqa_code();
            Some(Rule {
                code: code.map(|code| code.to_string()),
                name: rule.name().as_str().to_string(),
                linter: code.map(|code| code.prefix().to_string()),
                summary: rule.summary().to_string(),
                fix: match rule.fixable() {
                    FixAvailability::Always => RuleFix::Always,
                    FixAvailability::Sometimes => RuleFix::Sometimes,
                    FixAvailability::None => RuleFix::None,
                },
                status,
                default_selected: default_rules.contains(rule),
                documentation: rule_documentation(rule),
            })
        })
        .collect()
}

impl RetriableRequestHandler for LintRulesHandler {}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ruff_linter::linter_info::linters;
    use ruff_workspace::configuration::Configuration;

    use super::*;

    /// the wire form, exactly as a client sends it: no parameters at all, an empty object, or one
    /// with a field a later `by` may know
    #[test]
    fn the_params_a_client_sends_parse() {
        let empty: Option<LintRulesParams> = serde_json::from_str("{}").expect("an empty object");
        assert!(empty.is_some());
        let later: Option<LintRulesParams> =
            serde_json::from_str(r#"{"later":true}"#).expect("a field a later by may know");
        assert!(later.is_some());
        let absent: Option<LintRulesParams> =
            serde_json::from_value(serde_json::Value::Null).expect("no params");
        assert!(absent.is_none());
    }

    #[test]
    fn a_rule_carries_its_code_its_linter_and_its_documentation() {
        let rules = rules();
        let unused_import = rules
            .iter()
            .find(|rule| rule.code.as_deref() == Some("F401"))
            .expect("a rule of the linter");
        assert_eq!(unused_import.name, "unused-import");
        assert_eq!(unused_import.linter.as_deref(), Some("F"));
        assert_eq!(unused_import.fix, RuleFix::Sometimes);
        assert_eq!(unused_import.status, RuleStatus::Stable);
        assert!(unused_import.default_selected);
        assert_eq!(
            unused_import.documentation,
            rule_documentation(LinterRule::UnusedImport)
        );
        assert!(unused_import.summary.contains("imported but unused"));
    }

    /// the default selection is the stable one: `E501` is pycodestyle's and not in it
    #[test]
    fn a_rule_outside_the_default_selection_says_so() {
        let rules = rules();
        let line_too_long = rules
            .iter()
            .find(|rule| rule.code.as_deref() == Some("E501"))
            .expect("a rule of pycodestyle");
        assert!(!line_too_long.default_selected);
        assert_eq!(line_too_long.linter.as_deref(), Some(""));
        let pylint = rules
            .iter()
            .find(|rule| rule.code.as_deref() == Some("PLE0101"))
            .expect("a rule of pylint");
        assert_eq!(pylint.linter.as_deref(), Some("PL"));
    }

    /// every rule's linter is one `by/linters` lists, so a client can group the rules by it
    #[test]
    fn every_linter_a_rule_names_is_listed() {
        let prefixes: Vec<String> = linters().into_iter().map(|linter| linter.prefix).collect();
        for rule in rules() {
            assert_eq!(
                rule.code.is_some(),
                rule.linter.is_some(),
                "{} has a linter exactly when it has a code",
                rule.name
            );
            if let Some(linter) = &rule.linter {
                assert!(prefixes.contains(linter), "{} names {linter}", rule.name);
            }
        }
    }

    /// `defaultSelected` is what a project without configuration is checked with, as its
    /// settings resolve, rule for rule
    #[test]
    fn the_default_selection_is_what_a_project_without_configuration_reports() {
        let settings = Configuration::default()
            .into_settings(Path::new("/project"))
            .expect("the default configuration resolves");
        let enabled: Vec<&str> = settings
            .linter
            .rules
            .iter_enabled()
            .map(|rule| rule.name().as_str())
            .collect();
        let rules = rules();
        for rule in &rules {
            assert_eq!(
                rule.default_selected,
                enabled.contains(&rule.name.as_str()),
                "{}",
                rule.name
            );
        }
        assert!(
            enabled
                .iter()
                .all(|name| rules.iter().any(|rule| rule.name == *name)),
            "every rule the default selection enables is listed"
        );
    }

    #[test]
    fn a_removed_rule_is_left_out() {
        let rules = rules();
        for rule in LinterRule::iter().filter(LinterRule::is_removed) {
            assert!(
                rules
                    .iter()
                    .all(|listed| listed.name != rule.name().as_str())
            );
        }
    }

    #[test]
    fn a_rule_serializes_as_a_client_reads_it() {
        let rule = rules()
            .into_iter()
            .find(|rule| rule.code.as_deref() == Some("F401"))
            .expect("a rule");
        let json = serde_json::to_value(&rule).expect("json");
        assert_eq!(json["code"], "F401");
        assert_eq!(json["linter"], "F");
        assert_eq!(json["fix"], "sometimes");
        assert_eq!(json["status"], "stable");
        assert_eq!(json["defaultSelected"], true);
    }
}
