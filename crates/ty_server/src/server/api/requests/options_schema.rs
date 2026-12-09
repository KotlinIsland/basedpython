//! `by/optionsSchema` — the json schema of `by`'s options, for an editor to edit them as a form
//!
//! the schema is generated from the options types themselves, as `ty.schema.json` is, so it is
//! the schema of the `by` this server is part of, never a copy that falls behind it. with it go
//! the `pyproject.toml` tables the options are read from, in precedence order

use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ty_project::metadata::options::Options;
use ty_project::metadata::pyproject::OptionsTable;

use crate::server::api::traits::{
    BackgroundRequestHandler, RequestHandler, RetriableRequestHandler,
};
use crate::session::SessionSnapshot;
use crate::session::client::Client;

pub(crate) enum OptionsSchemaRequest {}

impl Request for OptionsSchemaRequest {
    type Params = Option<OptionsSchemaParams>;
    type Result = OptionsSchema;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/optionsSchema");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// nothing, an empty object or no `params` at all: the options are the server's, whatever the
/// project. a field this server does not know is ignored, so a client written for a later `by`
/// that sends one still gets this `by`'s schema rather than an error
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "the brackets make it the empty object a client sends, which a unit struct is not"
)]
pub(crate) struct OptionsSchemaParams {}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OptionsSchema {
    /// a draft-07 json schema of what the options may hold, `ty.schema.json`'s: its
    /// `properties` are the top-level options, most of them groups of options, and the types
    /// they share are `definitions` its `$ref`s point to
    schema: serde_json::Value,
    /// the `pyproject.toml` tables the options are read from, in the precedence order of
    /// [`OptionsTable::PRECEDENCE`]: `tool.basedpython`, then `tool.ty`
    tables: Vec<String>,
}

pub(crate) struct OptionsSchemaHandler;

impl RequestHandler for OptionsSchemaHandler {
    type RequestType = OptionsSchemaRequest;
}

impl BackgroundRequestHandler for OptionsSchemaHandler {
    fn run(
        _snapshot: &SessionSnapshot,
        _client: &Client,
        _params: Option<OptionsSchemaParams>,
    ) -> crate::server::Result<OptionsSchema> {
        Ok(options_schema())
    }
}

fn options_schema() -> OptionsSchema {
    OptionsSchema {
        schema: Options::root_schema().into(),
        tables: Vec::from(OptionsTable::PRECEDENCE.map(|table| table.name().to_owned())),
    }
}

impl RetriableRequestHandler for OptionsSchemaHandler {}

#[cfg(test)]
mod tests {
    use super::*;

    /// the wire form, as a client sends it: no parameters at all, an empty object, or one with a
    /// field a later `by` may know
    #[test]
    fn the_params_a_client_sends_parse() {
        let empty: Option<OptionsSchemaParams> =
            serde_json::from_str("{}").expect("an empty object");
        assert!(empty.is_some());
        let absent: Option<OptionsSchemaParams> =
            serde_json::from_value(serde_json::Value::Null).expect("no params");
        assert!(absent.is_none());
        let unknown: Option<OptionsSchemaParams> =
            serde_json::from_str(r#"{"later": true}"#).expect("an unknown field");
        assert!(unknown.is_some());
    }

    #[test]
    fn the_schema_describes_every_rule() {
        let schema = options_schema().schema;
        let rules = &schema["properties"]["rules"];
        let reference = rules["anyOf"][0]["$ref"]
            .as_str()
            .expect("the rules are a definition of their own");
        let definition = reference
            .strip_prefix("#/definitions/")
            .expect("a reference into the schema's definitions");
        let properties = &schema["definitions"][definition]["properties"];
        for lint in ty_python_semantic::default_lint_registry().lints() {
            let rule = &properties[lint.name().as_str()];
            assert!(
                rule["description"]
                    .as_str()
                    .is_some_and(|description| !description.is_empty()),
                "{}: {rule}",
                lint.name()
            );
        }
        assert_eq!(properties["unresolved-reference"]["default"], "error");
    }
}
