//! `by/playwrightLocator` over the wire
//!
//! which selector a locator stands for is `ty_ide`'s and its unit tests cover it. what these cover
//! is the contract a client reads: a position in, and out the locator's range in the document and
//! its selector, or `null` where there is none

use anyhow::Result;
use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_db::system::SystemPath;
use ty_server::ClientOptions;

use crate::{TestServer, TestServerBuilder};

/// the request as a client sends it, in json throughout
enum PlaywrightLocator {}

impl Request for PlaywrightLocator {
    type Params = serde_json::Value;
    type Result = Option<serde_json::Value>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/playwrightLocator");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

const STUB: &str = "\
class Locator:
    def click(self) -> None: ...

class Page:
    def get_by_test_id(self, test_id: str) -> Locator: ...
";

const MAIN: &str = "\
from playwright.sync_api import Page

def test_save(page: Page):
    page.get_by_test_id(\"save\").click()
";

fn server() -> Result<TestServer> {
    let mut server = TestServerBuilder::new()?
        .with_initialization_options(&ClientOptions::default())
        .with_workspace(SystemPath::new("src"), None)?
        .with_file(SystemPath::new("src/playwright/__init__.pyi"), "")?
        .with_file(SystemPath::new("src/playwright/sync_api.pyi"), STUB)?
        .with_file(SystemPath::new("src/main.by"), MAIN)?
        .build()
        .wait_until_workspaces_are_initialized();
    server.open_text_document(SystemPath::new("src/main.by"), MAIN, 1);
    Ok(server)
}

#[test]
fn a_locator_answers_its_range_and_selector() -> Result<()> {
    let mut server = server()?;
    let uri = server.file_uri(SystemPath::new("src/main.by"));
    let mut ask = |line: u32, character: u32, test_id_attribute: Option<&str>| {
        let mut params = serde_json::json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
        });
        if let Some(attribute) = test_id_attribute {
            params["testIdAttribute"] = attribute.into();
        }
        server.send_request_await::<PlaywrightLocator>(params)
    };
    let answer = |selector: &str| {
        Some(serde_json::json!({
            "range": {
                "start": { "line": 3, "character": 4 },
                "end": { "line": 3, "character": 31 },
            },
            "selector": selector,
        }))
    };

    // on `click`
    assert_eq!(
        ask(3, 34, None),
        answer("internal:testid=[data-testid=\"save\"s]")
    );
    assert_eq!(
        ask(3, 10, Some("data-pw")),
        answer("internal:testid=[data-pw=\"save\"s]")
    );
    // on `def`
    assert_eq!(ask(2, 1, None), None);
    Ok(())
}
