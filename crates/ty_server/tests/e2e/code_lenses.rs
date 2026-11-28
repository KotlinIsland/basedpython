//! the lens above a pytest test that names its autouse fixtures, over the wire
//!
//! which fixtures those are is `ty_ide`'s and its unit tests cover it. what these cover is what a
//! client reads: one lens per test, titled with the names, whose command goes to the fixtures, and
//! a refresh asked for when a file the lenses read changes on disk

use anyhow::Result;
use lsp_types::{
    CodeLensParams, CodeLensRefreshRequest, CodeLensRequest, FileChangeType, FileEvent,
    PartialResultParams, TextDocumentIdentifier, WorkDoneProgressParams,
};
use ruff_db::system::SystemPath;
use ty_server::ClientOptions;

use crate::{TestServer, TestServerBuilder};

const CONFTEST: &str = "\
import pytest

@pytest.fixture(autouse=True)
def reset_cache(): ...

@pytest.fixture(autouse=True)
def freeze_time(): ...
";

const TEST: &str = "\
import pytest

@pytest.fixture
def plain(): ...

def test_plain(): ...

@pytest.mark.usefixtures(\"plain\")
def test_marked(): ...
";

/// a project whose environment holds a pytest, with autouse fixtures in its `conftest.py`, and the
/// test module open
fn server(code_lens_refresh: bool) -> Result<TestServer> {
    let site_packages = SystemPath::new(if cfg!(windows) {
        "project/env/Lib/site-packages"
    } else {
        "project/env/lib/python3.13/site-packages"
    });
    let test = SystemPath::new("project/test_query.py");
    let mut builder = TestServerBuilder::new()?
        .with_initialization_options(&ClientOptions::default())
        .with_workspace(SystemPath::new("project"), None)?
        .with_file(
            SystemPath::new("project/pyproject.toml"),
            "[tool.ty.environment]\npython = \"env\"\n",
        )?
        .with_file(SystemPath::new("project/env/pyvenv.cfg"), "home = bin\n")?
        .with_file(site_packages.join("_pytest/__init__.py"), "")?
        .with_file(
            site_packages.join("_pytest/config/__init__.py"),
            "default_plugins = ()\nbuiltin_plugins = {*default_plugins}\n",
        )?
        .with_file(site_packages.join("_pytest/mark/__init__.pyi"), "")?
        .with_file(
            site_packages.join("_pytest/mark/structures.pyi"),
            "class MarkDecorator:\n    def __call__(self, *args: object, **kwargs: object) -> object: ...\n\n\
             class MarkGenerator:\n    usefixtures: MarkDecorator\n",
        )?
        .with_file(
            site_packages.join("_pytest/fixtures.pyi"),
            "from typing import Any\n\ndef fixture(function: Any = ..., *, autouse: bool = ..., name: str | None = ...) -> Any: ...\n",
        )?
        .with_file(
            site_packages.join("pytest/__init__.pyi"),
            "from _pytest.fixtures import fixture as fixture\nfrom _pytest.mark.structures import MarkGenerator\n\nmark: MarkGenerator\n",
        )?
        .with_file(SystemPath::new("project/conftest.py"), CONFTEST)?
        .with_file(test, TEST)?;
    if code_lens_refresh {
        builder = builder.enable_code_lens_refresh(true);
    }
    let mut server = builder.build().wait_until_workspaces_are_initialized();
    server.open_text_document(test, TEST, 1);
    Ok(server)
}

/// each lens of the test module as `line title -> file:line, ...`, the places its command offers
fn lenses(server: &mut TestServer) -> Vec<String> {
    let uri = server.file_uri("project/test_query.py");
    let lenses = server
        .send_request_await::<CodeLensRequest>(CodeLensParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        })
        .unwrap_or_default();
    lenses
        .iter()
        .map(|lens| {
            let command = lens.command.as_ref().expect("a lens to carry its command");
            assert_eq!(command.command, "editor.action.showReferences");
            let arguments = command.arguments.clone().unwrap_or_default();
            assert_eq!(arguments[0], serde_json::to_value(&uri).unwrap());
            assert_eq!(
                arguments[1],
                serde_json::to_value(lens.range.start).unwrap()
            );
            let locations: Vec<lsp_types::Location> =
                serde_json::from_value(arguments[2].clone()).expect("the locations offered");
            let places: Vec<String> = locations
                .iter()
                .map(|location| {
                    let path = location.uri.path().to_string();
                    let file = path.rsplit('/').next().unwrap_or_default();
                    format!("{file}:{}", location.range.start.line)
                })
                .collect();
            format!(
                "{} {} -> {}",
                lens.range.start.line,
                command.title,
                places.join(", ")
            )
        })
        .collect()
}

/// a test's lens sits on its first line, its decorators included, and goes to each fixture
#[test]
fn a_test_has_a_lens_naming_its_autouse_fixtures() -> Result<()> {
    let mut server = server(false)?;

    assert_eq!(
        lenses(&mut server),
        [
            "5 autouse: freeze_time, reset_cache -> conftest.py:6, conftest.py:3",
            "7 autouse: freeze_time, reset_cache -> conftest.py:6, conftest.py:3",
        ]
    );

    Ok(())
}

/// the fixtures are declared in another file, so the server asks the client for the lenses again
/// when a file changes on disk, and they then name what the file now holds
#[test]
fn a_changed_conftest_refreshes_the_lenses() -> Result<()> {
    let mut server = server(true)?;
    assert_eq!(lenses(&mut server).len(), 2);

    let conftest = SystemPath::new("project/conftest.py");
    server.write_file(
        conftest,
        "import pytest\n\n@pytest.fixture(autouse=True)\ndef reset_cache(): ...\n",
    )?;
    server.did_change_watched_files(vec![FileEvent {
        uri: server.file_uri(conftest),
        kind: FileChangeType::Changed,
    }]);
    let (refresh, ()) = server.await_request::<CodeLensRefreshRequest>();
    server.acknowledge_request(refresh);

    assert_eq!(
        lenses(&mut server),
        [
            "5 autouse: reset_cache -> conftest.py:3",
            "7 autouse: reset_cache -> conftest.py:3",
        ]
    );

    Ok(())
}
