//! `by/ruffOptions` — every option ruff's configuration has, for an editor to complete and
//! document them in a project that is configured as ruff is. `by/optionsSchema` has the options
//! of `[tool.basedpython]`
//!
//! the options are read from the same metadata `by ruff config` prints, so they are the options of
//! the `by` this server is part of, never a copy that falls behind it. each is named as `by
//! ruff config` names it, dotted from the top of `[tool.ruff]` in a `pyproject.toml`, or of a
//! `ruff.toml`

use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_options_metadata::{OptionEntry, OptionsMetadata};
use ruff_workspace::options::Options;

use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::SessionSnapshot;
use crate::session::client::Client;

pub(crate) enum RuffOptionsRequest {}

impl Request for RuffOptionsRequest {
    type Params = Option<RuffOptionsParams>;
    type Result = Vec<ConfigOption>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/ruffOptions");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// nothing, an empty object or no `params` at all: the options are the server's, whatever the
/// project. a field this server does not know is ignored, so a client written for a later `by`
/// that sends one is still answered
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "the brackets make it the empty object a client sends, which a unit struct is not"
)]
pub(crate) struct RuffOptionsParams {}

/// an option, or a section of options, as `by ruff config` names and documents it
#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConfigOption {
    /// the dotted name, `lint.select`, of a key under `[tool.ruff]`, or of a table for a section
    name: String,
    /// whether it is an option or a section holding options
    kind: ConfigOptionKind,
    /// what it does, in markdown. empty for a section without documentation of its own
    doc: String,
    /// an option's default, as `by ruff config` gives it: TOML, `88`, or prose where the default is
    /// computed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<String>,
    /// an option's type, as `by ruff config` spells it: `list[RuleSelector]`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value_type: Option<String>,
    /// TOML setting the option, written in the table of the section holding it, or in its
    /// `scope`'s table
    #[serde(default, skip_serializing_if = "Option::is_none")]
    example: Option<String>,
    /// for an option whose value is a table, the table its example is written in, under the
    /// section holding the option: `per-file-ignores`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    /// for a deprecated option, since when and what to use instead
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deprecated: Option<Deprecation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ConfigOptionKind {
    /// a key with a value
    Field,
    /// a table of options, `[tool.ruff.lint]`
    Section,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Deprecation {
    /// the version the option was deprecated in
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<String>,
    /// why, and what to use instead, in markdown
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

pub(crate) struct RuffOptionsHandler;

impl RequestHandler for RuffOptionsHandler {
    type RequestType = RuffOptionsRequest;
}

impl BackgroundRequestHandler for RuffOptionsHandler {
    fn run(
        _snapshot: &SessionSnapshot,
        _client: &Client,
        _params: Option<RuffOptionsParams>,
    ) -> crate::server::Result<Vec<ConfigOption>> {
        Ok(config_options())
    }
}

/// every option and section, depth first in the order the configuration declares them, so a
/// section comes right before the options it holds
fn config_options() -> Vec<ConfigOption> {
    Options::metadata()
        .collect_entries()
        .into_iter()
        .map(|(name, entry)| match entry {
            OptionEntry::Field(field) => ConfigOption {
                name,
                kind: ConfigOptionKind::Field,
                doc: field.doc.to_string(),
                default: Some(field.default.to_string()),
                value_type: Some(field.value_type.to_string()),
                example: Some(field.example.to_string()),
                scope: field.scope.map(str::to_string),
                deprecated: field.deprecated.map(|deprecated| Deprecation {
                    since: deprecated.since.map(str::to_string),
                    message: deprecated.message.map(str::to_string),
                }),
            },
            OptionEntry::Set(set) => ConfigOption {
                name,
                kind: ConfigOptionKind::Section,
                doc: set.documentation().unwrap_or_default().to_string(),
                default: None,
                value_type: None,
                example: None,
                scope: None,
                deprecated: None,
            },
        })
        .collect()
}

impl RetriableRequestHandler for RuffOptionsHandler {}

#[cfg(test)]
mod tests {
    use super::*;

    /// the wire form, exactly as a client sends it: no parameters at all, an empty object, or one
    /// with a field a later `by` may know
    #[test]
    fn the_params_a_client_sends_parse() {
        let empty: Option<RuffOptionsParams> = serde_json::from_str("{}").expect("an empty object");
        assert!(empty.is_some());
        let later: Option<RuffOptionsParams> =
            serde_json::from_str(r#"{"later":true}"#).expect("a field a later by may know");
        assert!(later.is_some());
        let absent: Option<RuffOptionsParams> =
            serde_json::from_value(serde_json::Value::Null).expect("no params");
        assert!(absent.is_none());
    }

    /// each entry is what `by ruff config <name>` looks up by its name, and an option the same option
    #[test]
    fn each_name_finds_what_it_lists() {
        let metadata = Options::metadata();
        for option in config_options() {
            match (metadata.find(&option.name), option.kind) {
                (Some(OptionEntry::Field(field)), ConfigOptionKind::Field) => {
                    assert_eq!(option.doc, field.doc, "{}", option.name);
                    assert_eq!(option.default.as_deref(), Some(field.default));
                    assert_eq!(option.value_type.as_deref(), Some(field.value_type));
                    assert_eq!(option.example.as_deref(), Some(field.example));
                    assert_eq!(option.scope.as_deref(), field.scope);
                    assert_eq!(option.deprecated.is_some(), field.deprecated.is_some());
                }
                (Some(OptionEntry::Set(set)), ConfigOptionKind::Section) => {
                    assert_eq!(option.doc, set.documentation().unwrap_or_default());
                }
                (found, kind) => panic!("{} is a {kind:?} and finds {found:?}", option.name),
            }
        }
        let select = metadata
            .find("lint.select")
            .and_then(OptionEntry::into_field);
        assert!(select.is_some_and(|select| select.example.contains("extend-select")));
    }

    /// the options of a section follow it, together, each named under it
    #[test]
    fn a_sections_options_follow_it_together() {
        let options = config_options();
        for (position, section) in options
            .iter()
            .enumerate()
            .filter(|(_, option)| option.kind == ConfigOptionKind::Section)
        {
            let prefix = format!("{}.", section.name);
            let held = options[position + 1..]
                .iter()
                .take_while(|option| option.name.starts_with(&prefix))
                .count();
            assert!(held > 0, "{} holds options", section.name);
            assert!(
                options[position + 1 + held..]
                    .iter()
                    .all(|option| !option.name.starts_with(&prefix)),
                "{} holds its options together",
                section.name
            );
        }
    }

    /// a section comes before what it holds, and has only its name, its kind and its doc
    #[test]
    fn a_section_precedes_its_options() {
        let options = config_options();
        let position = |name: &str| {
            options
                .iter()
                .position(|option| option.name == name)
                .unwrap_or_else(|| panic!("{name} is listed"))
        };
        assert!(position("lint") < position("lint.select"));
        assert!(position("lint.isort") < position("lint.isort.known-first-party"));
        let lint = &options[position("lint")];
        assert_eq!(lint.kind, ConfigOptionKind::Section);
        let json = serde_json::to_value(lint).expect("json");
        let mut keys: Vec<&str> = json
            .as_object()
            .map(|object| object.keys().map(String::as_str).collect())
            .unwrap_or_default();
        keys.sort_unstable();
        assert_eq!(keys, ["doc", "kind", "name"]);
    }

    #[test]
    fn an_option_serializes_as_a_client_reads_it() {
        let select = config_options()
            .into_iter()
            .find(|option| option.name == "lint.select")
            .expect("an option");
        let json = serde_json::to_value(&select).expect("json");
        assert_eq!(json["kind"], "field");
        assert_eq!(json["valueType"], "list[RuleSelector]");
        assert!(json.get("deprecated").is_none());
    }
}
