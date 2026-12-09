//! `by/optionsSchema`: the json schema of `by`'s options, for an editor to edit them as a form

use anyhow::Result;
use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_db::system::SystemPath;
use serde_json::{Value, json};

use crate::TestServerBuilder;

enum OptionsSchemaRequest {}

impl Request for OptionsSchemaRequest {
    type Params = Value;
    // read as json rather than as the server's own type, so the shape a client depends on is
    // what is asserted
    type Result = Value;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/optionsSchema");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

/// the answer is the schema published as `ty.schema.json`, generated from the same options, with
/// the `pyproject.toml` tables they are read from, whatever the params
#[test]
fn the_schema_is_the_published_one() -> Result<()> {
    let published: Value = serde_json::from_str(include_str!("../../../../ty.schema.json"))?;
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("project"), None)?
        .build()
        .wait_until_workspaces_are_initialized();

    for params in [Value::Null, json!({}), json!({"later": true})] {
        let answer = server.send_request_await::<OptionsSchemaRequest>(params);
        assert_eq!(answer["tables"], json!(["tool.basedpython", "tool.ty"]));
        assert_eq!(answer["schema"], published);
        assert_eq!(
            answer.as_object().map(serde_json::Map::len),
            Some(2),
            "the schema and the tables, nothing else"
        );
    }
    Ok(())
}
