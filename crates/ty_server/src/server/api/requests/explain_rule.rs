//! `by/explainRule` — the documentation for one rule, the type checker's or the linter's.
//!
//! A custom request rather than a subprocess on the client's side. An editor showing what a rule
//! means is asking the same tool the same question its diagnostics came from, and the running
//! server is the copy of that tool which already resolved this project's configuration. Spawning
//! `by explain rule <name>` to answer it pays a process for a table lookup.
//!
//! A name neither has is an ordinary miss rather than an error.

use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_linter::registry::Rule;
use ruff_linter::rule_documentation;
use ty_python_semantic::default_lint_registry;

use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::SessionSnapshot;
use crate::session::client::Client;

pub(crate) enum ExplainRuleRequest {}

impl Request for ExplainRuleRequest {
    type Params = ExplainRuleParams;
    type Result = Option<RuleExplanation>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/explainRule");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// The rule to look up, as the user wrote it.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExplainRuleParams {
    /// What a diagnostic reports under: the name of a rule of the type checker,
    /// `redundant-return-annotation`, or the code or the name of one of the linter, `F401` or
    /// `unused-import`.
    name: String,
}

/// What the rule is, ready to show.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuleExplanation {
    /// The rule's own name.
    name: String,
    /// The code of a rule of the linter: `F401`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    /// A one-line summary.
    summary: String,
    /// The full explanation, in markdown.
    documentation: String,
}

pub(crate) struct ExplainRuleHandler;

impl RequestHandler for ExplainRuleHandler {
    type RequestType = ExplainRuleRequest;
}

impl BackgroundRequestHandler for ExplainRuleHandler {
    fn run(
        _snapshot: &SessionSnapshot,
        _client: &Client,
        params: ExplainRuleParams,
    ) -> crate::server::Result<Option<RuleExplanation>> {
        Ok(explanation_of(&params.name))
    }
}

/// The explanation for [`name`], if there is a rule it names. A name both tools have is the type
/// checker's rule, and the linter's is found by its code.
fn explanation_of(name: &str) -> Option<RuleExplanation> {
    let name = name.trim();
    let Ok(lint) = default_lint_registry().get(name) else {
        let rule = Rule::from_code(name)
            .ok()
            .or_else(|| Rule::from_name(name).ok())?;
        return Some(RuleExplanation {
            name: rule.name().as_str().to_string(),
            code: rule.noqa_code().map(|code| code.to_string()),
            summary: rule.summary().to_string(),
            documentation: rule_documentation(rule),
        });
    };
    Some(RuleExplanation {
        code: None,
        name: lint.name().as_str().to_string(),
        summary: lint.summary().to_string(),
        documentation: lint.documentation_markdown(),
    })
}

impl RetriableRequestHandler for ExplainRuleHandler {}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire form, exactly as a client sends it — the whole contract with a plugin written in
    /// another language, and nothing else here exercises it.
    #[test]
    fn the_params_a_client_sends_parse() {
        let parsed: ExplainRuleParams =
            serde_json::from_str(r#"{"name":"import-not-found"}"#).expect("a client sends a name");
        assert_eq!(parsed.name, "import-not-found");
    }

    #[test]
    fn a_name_resolves_to_its_lint() {
        let explanation = explanation_of("import-not-found").expect("this server owns it");
        assert_eq!(explanation.name, "import-not-found");
        assert!(explanation.documentation.starts_with("# import-not-found"));
        assert!(explanation.documentation.contains("Default level:"));
    }

    /// Whitespace around a name pasted out of a diagnostic is not a different name.
    #[test]
    fn surrounding_whitespace_is_not_part_of_the_name() {
        assert!(explanation_of("  import-not-found ").is_some());
    }

    /// A reader who has the name of a rule of the linter rather than its code asks the same.
    #[test]
    fn a_rule_of_the_linter_is_found_by_its_code_and_its_name() {
        for name in ["F821", "undefined-name"] {
            let explanation = explanation_of(name).expect("a rule of the linter");
            assert_eq!(explanation.name, "undefined-name");
            assert_eq!(explanation.code.as_deref(), Some("F821"));
            assert!(
                explanation
                    .documentation
                    .starts_with("# undefined-name (F821)")
            );
        }
    }

    /// The linter's diagnostics carry the code, so its rule is still found under that.
    #[test]
    fn a_name_both_tools_have_is_the_type_checkers_rule() {
        let checker = explanation_of("unused-import").expect("a rule of the type checker");
        assert_eq!(checker.code, None);
        let linter = explanation_of("F401").expect("a rule of the linter");
        assert_eq!(linter.code.as_deref(), Some("F401"));
        assert_eq!(linter.name, "unused-import");
    }

    #[test]
    fn a_name_that_is_no_rule_is_a_miss_rather_than_an_error() {
        assert!(explanation_of("not-a-rule-at-all").is_none());
    }
}
