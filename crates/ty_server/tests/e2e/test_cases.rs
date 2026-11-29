//! the cases of a parametrized test in `by/testItems`, over the wire
//!
//! each case is a child of its test, with the id pytest gives it and the parameter set it comes
//! from, and a test whose cases are not known has none

use anyhow::Result;
use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_db::system::SystemPath;
use serde_json::{Value, json};

use crate::{TestServer, TestServerBuilder};

enum TestItems {}

impl Request for TestItems {
    type Params = Value;
    type Result = Option<Value>;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/testItems");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

const STRUCTURES: &str = r#"
import enum
from typing import Any

class _HiddenParam(enum.Enum):
    token = 0

HIDDEN_PARAM = _HiddenParam.token

class MarkDecorator:
    def __call__(self, *args: object, **kwargs: object) -> Any: ...

class _ParametrizeMarkDecorator(MarkDecorator): ...

class MarkGenerator:
    asyncio: MarkDecorator
    parametrize: _ParametrizeMarkDecorator
    skip: MarkDecorator
    usefixtures: MarkDecorator

def param(*values: object, marks: Any = ..., id: str | _HiddenParam | None = ...) -> Any: ...
"#;

const PYTEST: &str = "\
from _pytest.fixtures import fixture as fixture
from _pytest.mark.structures import HIDDEN_PARAM as HIDDEN_PARAM
from _pytest.mark.structures import MarkGenerator
from _pytest.mark.structures import param as param

mark: MarkGenerator
";

const TEST: &str = r#"import pytest

@pytest.fixture(params=[1, 2], ids=["one", "two"])
def number(request):
    return request.param

@pytest.mark.parametrize("x", [1, "é", None, 2.5, [3]])
def test_values(x): ...

@pytest.mark.parametrize("x", [pytest.param(1, id="first"), 2], ids=["A", "B"])
def test_ids(x): ...

@pytest.mark.parametrize("x", [1, 2])
@pytest.mark.parametrize("y", ["a", "a"])
def test_stacked(x, y): ...

@pytest.mark.parametrize("x", [1, 1, "a1", "a1", "b", "b"])
def test_duplicates(x): ...

@pytest.mark.parametrize("x", [1, 2], ids=[pytest.HIDDEN_PARAM, "b"])
def test_hidden(x): ...

def test_fixture(number): ...

@pytest.mark.parametrize("x", ["a"])
def test_fixture_and_mark(number, x): ...

@pytest.mark.parametrize("x", [1, 2])
class TestClass:
    @pytest.mark.parametrize("y", [3])
    def test_method(self, x, y): ...

class TestBody:
    pytestmark = [pytest.mark.parametrize("z", [9])]

    def test_body(self, number, z): ...

@pytest.mark.parametrize("x", [1, 2], ids=str)
def test_callable_ids(x): ...

@pytest.mark.parametrize("x", [1, 2], scope="module")
def test_module_scope(x): ...

@pytest.mark.skip
def test_plain(): ...
"#;

/// a project whose environment holds a pytest 9.2, with `test_cases.py` and the given other files
fn server(files: &[(&str, &str)]) -> Result<TestServer> {
    server_with_pytest("(9, 2, 0)", files)
}

/// the `site-packages` directory of the environment of the project [`server_with_pytest`] makes,
/// relative to the project
fn site_packages() -> &'static SystemPath {
    SystemPath::new(if cfg!(windows) {
        "env/Lib/site-packages"
    } else {
        "env/lib/python3.13/site-packages"
    })
}

/// a project whose environment holds a pytest 9.2 and the pytest-asyncio release `version`, whose
/// plugin pytest loads through its `pytest11` entry point, with `test_async.py`, `test_cases.py`
/// and the given other files
fn server_with_asyncio(version: &str, files: &[(&str, &str)]) -> Result<TestServer> {
    let package = site_packages().join("pytest_asyncio/__init__.py");
    let plugin = site_packages().join("pytest_asyncio/plugin.py");
    let dist_info = site_packages().join(format!("pytest_asyncio-{version}.dist-info"));
    let entry_points = dist_info.join("entry_points.txt");
    let metadata = dist_info.join("METADATA");
    let metadata_text =
        format!("Metadata-Version: 2.4\nName: pytest-asyncio\nVersion: {version}\n");
    let mut all = vec![
        (package.as_str(), ""),
        (
            plugin.as_str(),
            "def pytest_generate_tests(metafunc):\n    pass\n",
        ),
        (
            entry_points.as_str(),
            "[pytest11]\nasyncio = pytest_asyncio.plugin\n",
        ),
        (metadata.as_str(), metadata_text.as_str()),
        ("test_async.py", ASYNC_TEST),
    ];
    all.extend_from_slice(files);
    server(&all)
}

const ASYNC_TEST: &str = r#"import pytest

@pytest.mark.parametrize("x", [1, 2])
def test_sync(x): ...

@pytest.mark.parametrize("x", [1, 2])
async def test_unmarked(x): ...

@pytest.mark.asyncio(loop_scope="module")
@pytest.mark.parametrize("x", [1, 2])
async def test_marked(x): ...

class TestClass:
    @pytest.mark.asyncio
    @pytest.mark.parametrize("y", [3, 4])
    async def test_method(self, y): ...
"#;

/// a project whose environment holds the pytest whose `version_tuple` is `version`, with
/// `test_cases.py` and the given other files
fn server_with_pytest(version: &str, files: &[(&str, &str)]) -> Result<TestServer> {
    let mut builder = with_pytest_environment(
        TestServerBuilder::new()?.with_workspace(SystemPath::new("project"), None)?,
        version,
    )?
    .with_file(SystemPath::new("project/test_cases.py"), TEST)?;
    for (path, text) in files {
        builder = builder.with_file(SystemPath::new("project").join(path), *text)?;
    }
    Ok(builder.build().wait_until_workspaces_are_initialized())
}

/// `builder`, with the project `project` configured for pytest and checked against an environment
/// that holds the pytest whose `version_tuple` is `version`
pub(crate) fn with_pytest_environment(
    builder: TestServerBuilder,
    version: &str,
) -> Result<TestServerBuilder> {
    let site_packages = SystemPath::new("project").join(site_packages());
    builder
        .with_file(
            SystemPath::new("project/pyproject.toml"),
            "[tool.pytest.ini_options]\n\n[tool.ty.environment]\npython = \"env\"\n",
        )?
        .with_file(SystemPath::new("project/env/pyvenv.cfg"), "home = bin\n")?
        .with_file(site_packages.join("_pytest/__init__.py"), "")?
        .with_file(
            site_packages.join("_pytest/_version.py"),
            format!("__version_tuple__ = version_tuple = {version}\n"),
        )?
        .with_file(
            site_packages.join("_pytest/config/__init__.py"),
            "default_plugins = ()\nbuiltin_plugins = {*default_plugins}\n",
        )?
        .with_file(site_packages.join("_pytest/mark/__init__.pyi"), "")?
        .with_file(site_packages.join("_pytest/mark/structures.pyi"), STRUCTURES)?
        .with_file(
            site_packages.join("_pytest/fixtures.pyi"),
            "from typing import Any\n\ndef fixture(function: Any = ..., *, scope: str = ..., params: Any = ..., ids: Any = ..., autouse: bool = ..., name: str | None = ...) -> Any: ...\n",
        )?
        .with_file(site_packages.join("pytest/__init__.pyi"), PYTEST)
}

/// each class, test and case of `test_cases.py` by its id (see [`listing_of`])
fn listing(server: &mut TestServer) -> String {
    listing_of(server, "test_cases.py")
}

/// each class, test and case of the project's file at `path` by its id, each under the item it is
/// collected under, and a case with its range as `line:column-line:column`, or `-` when it has none,
/// and each error by its name and message
fn listing_of(server: &mut TestServer, path: &str) -> String {
    fn walk(items: &Value, depth: usize, out: &mut Vec<String>) {
        for item in items.as_array().into_iter().flatten() {
            let range = match item.get("range") {
                Some(range) => format!(
                    "{}:{}-{}:{}",
                    range["start"]["line"],
                    range["start"]["character"],
                    range["end"]["line"],
                    range["end"]["character"]
                ),
                None => "-".to_owned(),
            };
            let id = item["id"].as_str().unwrap_or_default();
            if item["kind"] == "error" {
                out.push(format!(
                    "{}error {}: {} {range}",
                    "  ".repeat(depth),
                    item["name"].as_str().unwrap_or_default(),
                    item["message"].as_str().unwrap_or_default()
                ));
            } else if item["kind"] == "case" {
                assert_eq!(item["range"], item["selectionRange"], "{item:#}");
                let name = item["name"].as_str().unwrap_or_default();
                assert!(id.ends_with(name), "{item:#}");
                out.push(format!("{}{id} {range}", "  ".repeat(depth)));
            } else {
                out.push(format!("{}{id}", "  ".repeat(depth)));
            }
            walk(&item["children"], depth + 1, out);
        }
    }
    let uri = server.file_uri(SystemPath::new("project").join(path));
    let response = server
        .send_request_await::<TestItems>(json!({ "uri": uri, "testCollection": "static" }))
        .expect("the server answered nothing at all");
    let mut out = Vec::new();
    walk(&response["files"][0]["tests"], 0, &mut out);
    out.join("\n")
}

/// a case is named and identified as pytest names it, in pytest's order, and points at its
/// parameter set when it comes from one alone. a test whose cases may be given ids by a callable
/// or reordered by a wider scope has none
#[test]
fn a_parametrized_test_lists_its_cases() -> Result<()> {
    let mut server = server(&[])?;
    insta::assert_snapshot!(listing(&mut server));
    Ok(())
}

/// a case is an item of its own kind, with no children of its own
#[test]
fn a_case_is_an_item_of_its_own() -> Result<()> {
    let mut server = server(&[])?;
    let uri = server.file_uri(SystemPath::new("project/test_cases.py"));
    let response = server
        .send_request_await::<TestItems>(json!({ "uri": uri, "testCollection": "static" }))
        .expect("the server answered nothing at all");
    insta::assert_json_snapshot!(response["files"][0]["tests"][0]["children"][0]);
    Ok(())
}

/// a `pytest_generate_tests` hook may parametrize any test it serves, so none lists its cases
#[test]
fn a_generate_tests_hook_hides_every_case() -> Result<()> {
    let mut server = server(&[(
        "conftest.py",
        "def pytest_generate_tests(metafunc):\n    pass\n",
    )])?;
    insta::assert_snapshot!(listing(&mut server));
    Ok(())
}

/// the configuration decides how pytest tells ids apart and escapes them: an id is kept as written
/// with escaping off, and under `strict_parametrization_ids` duplicates fail the collection of
/// their module, which is then an error in place of its tests
#[test]
fn the_configuration_decides_the_ids() -> Result<()> {
    // `test_cases.py` without the tests whose ids are given twice
    let unique = TEST
        .replace(
            "@pytest.mark.parametrize(\"x\", [1, 2])\n@pytest.mark.parametrize(\"y\", [\"a\", \"a\"])\ndef test_stacked(x, y): ...\n\n",
            "",
        )
        .replace(
            "@pytest.mark.parametrize(\"x\", [1, 1, \"a1\", \"a1\", \"b\", \"b\"])\ndef test_duplicates(x): ...\n\n",
            "",
        );
    assert!(!unique.contains("test_stacked") && !unique.contains("test_duplicates"));
    let mut server = server(&[
        (
            "pytest.ini",
            "[pytest]\nstrict_parametrization_ids = true\ndisable_test_id_escaping_and_forfeit_all_rights_to_community_support = true\n",
        ),
        ("test_cases.py", unique.as_str()),
        (
            "test_duplicates.py",
            "import pytest\n\n@pytest.mark.parametrize(\"x\", [1, 1, \"a1\", \"a1\"])\ndef test_duplicates(x): ...\n",
        ),
    ])?;
    insta::assert_snapshot!(format!(
        "{}\n\n{}",
        listing(&mut server),
        listing_of(&mut server, "test_duplicates.py")
    ));
    Ok(())
}

/// pytest 9.0 makes ids its own way, so a test lists no cases under it
#[test]
fn an_older_pytest_lists_no_cases() -> Result<()> {
    let mut server = server_with_pytest("(9, 0, 2)", &[])?;
    insta::assert_snapshot!(listing(&mut server));
    Ok(())
}

/// an id is made only of a value written out where the test is: a literal, an operation on
/// literals, or a name the module binds once to one. a test lists no cases where what a value holds
/// when pytest runs may differ from what the checker says: under `TYPE_CHECKING` or a python
/// version condition, through a declaration or a call's return type, or from a name another module
/// binds, which a `conftest.py` may change. nor does it where the parser has lost a lone surrogate,
/// or where a sequence of as many `indirect` names as there are argnames has pytest take the scope
/// of a wider fixture
#[test]
fn an_id_is_made_only_of_a_value_written_out() -> Result<()> {
    let mut server = server(&[
        ("consts.py", "IMPORTED = \"i\"\n"),
        // a name holding a value typed `Any` may be any fixture, which leaves every test of its
        // module without cases, so it is written in a module of its own
        (
            "test_declared.py",
            r#"from typing import Any, Literal, cast

import pytest

DECLARED: Literal["a"] = cast(Any, "b")

@pytest.mark.parametrize("x", [DECLARED])
def test_declared(x): ...
"#,
        ),
        (
            "test_values.py",
            r#"import sys
from typing import TYPE_CHECKING, Any, Literal, cast

import pytest
from consts import IMPORTED

WRITTEN = "w"

def returns() -> Literal["a"]:
    return cast(Any, "b")

@pytest.fixture(scope="module")
def shared(request):
    return request.param

@pytest.mark.parametrize("x", [WRITTEN, "a" + "b", -1])
def test_written(x): ...

@pytest.mark.parametrize("x", [TYPE_CHECKING])
def test_type_checking(x): ...

@pytest.mark.parametrize("x", [sys.version_info >= (3, 13)])
def test_version(x): ...

@pytest.mark.parametrize("x", [returns()])
def test_returned(x): ...

@pytest.mark.parametrize("x", [IMPORTED])
def test_imported(x): ...

@pytest.mark.parametrize("x", ["\ud800"])
def test_surrogate(x): ...

@pytest.mark.parametrize("x", [pytest.param(1, marks=pytest.mark.skip)])
def test_skipped_set(x): ...

@pytest.mark.parametrize("shared, y", [(1, 2)], indirect=["shared", "shared"])
def test_indirect_twice(shared, y): ...
"#,
        ),
    ])?;
    insta::assert_snapshot!(format!(
        "{}\n{}",
        listing_of(&mut server, "test_values.py"),
        listing_of(&mut server, "test_declared.py")
    ));
    Ok(())
}

/// pytest calls `pytest_make_parametrize_id` through its configuration, so a `conftest.py` in a
/// directory the test is not in still gives its cases ids, and none lists its cases
#[test]
fn a_parametrize_id_hook_of_any_conftest_hides_every_case() -> Result<()> {
    let mut server = server(&[
        (
            "sibling/conftest.py",
            "def pytest_make_parametrize_id(config, val, argname):\n    return f\"sibling{val}\"\n",
        ),
        ("sibling/test_sibling.py", "def test_nothing(): ...\n"),
    ])?;
    insta::assert_snapshot!(listing(&mut server));
    Ok(())
}

/// a plugin another test module registers through its `pytest_plugins` serves every module pytest
/// collects after it, so its hooks hide the cases of every test
#[test]
fn a_plugin_another_module_registers_hides_every_case() -> Result<()> {
    let mut server = server(&[
        (
            "plug.py",
            "def pytest_make_parametrize_id(config, val, argname):\n    return f\"plug{val}\"\n",
        ),
        (
            "test_registers.py",
            "pytest_plugins = [\"plug\"]\n\ndef test_nothing(): ...\n",
        ),
    ])?;
    insta::assert_snapshot!(listing(&mut server));
    Ok(())
}

/// pytest takes a tuple `pytestmark` for a single mark and fails it, collecting nothing it marks
#[test]
fn a_tuple_pytestmark_lists_no_cases() -> Result<()> {
    let mut server = server(&[(
        "test_tuple.py",
        "import pytest\n\npytestmark = (pytest.mark.parametrize(\"x\", [1, 2]),)\n\ndef test_marked(x): ...\n",
    )])?;
    insta::assert_snapshot!(listing_of(&mut server, "test_tuple.py"));
    Ok(())
}

/// `pytest.param` fails a parameter set with a `usefixtures` mark as the module runs, so pytest
/// collects nothing from it, and the module is an error in place of its tests
#[test]
fn a_parameter_set_using_fixtures_is_an_error_of_its_module() -> Result<()> {
    let mut server = server(&[(
        "test_set_marks.py",
        r#"import pytest

@pytest.mark.parametrize("x", [pytest.param(1, marks=pytest.mark.skip)])
def test_skipped_set(x): ...

@pytest.mark.parametrize("x", [pytest.param(1, marks=pytest.mark.usefixtures("shared"))])
def test_set_using_fixtures(x): ...
"#,
    )])?;
    insta::assert_snapshot!(listing_of(&mut server, "test_set_marks.py"));
    Ok(())
}

/// whether a function is a test is decided by its decorators, which may read a name whose value is
/// not assignable to its declaration, or call a function whose body calls the test, and the test
/// is listed either way
#[test]
fn a_decorator_reading_back_into_its_module_lists_the_test() -> Result<()> {
    let mut server = server(&[
        (
            "test_mismatched.py",
            r#"from typing import Literal

import pytest

DECLARED: Literal["a"] = "b"

@pytest.mark.parametrize("x", [DECLARED])
def test_mismatched(x): ...
"#,
        ),
        (
            "test_called.py",
            r#"import pytest

def cases():
    test_called(1)
    return [1]

@pytest.mark.parametrize("x", cases())
def test_called(x): ...
"#,
        ),
    ])?;
    insta::assert_snapshot!(format!(
        "{}\n{}",
        listing_of(&mut server, "test_mismatched.py"),
        listing_of(&mut server, "test_called.py")
    ), @"
    test_mismatched
    test_called
    ");
    Ok(())
}

/// pytest-asyncio's `pytest_generate_tests` parametrizes an asynchronous test only by the loop
/// factories a `pytest_asyncio_loop_factories` hook gives, so with none implemented every test,
/// asynchronous or not, lists its cases, in either of its modes
#[test]
fn pytest_asyncio_without_loop_factories_lists_every_case() -> Result<()> {
    let mut strict = server_with_asyncio("1.5.0", &[])?;
    let mut auto = server_with_asyncio(
        "1.4.0",
        &[("pytest.ini", "[pytest]\nasyncio_mode = auto\n")],
    )?;
    insta::assert_snapshot!(format!(
        "{}\n{}",
        listing_of(&mut strict, "test_async.py"),
        listing_of(&mut auto, "test_async.py")
    ));
    Ok(())
}

/// a `pytest_asyncio_loop_factories` hook has pytest-asyncio parametrize each asynchronous test it
/// reads the `asyncio` mark of, which its strict mode does only for a test with one, so those list
/// no cases while every other test lists its own
#[test]
fn loop_factories_hide_the_cases_of_asynchronous_tests() -> Result<()> {
    let conftest = (
        "conftest.py",
        "def pytest_asyncio_loop_factories(config, item):\n    return None\n",
    );
    let mut strict = server_with_asyncio("1.5.0", &[conftest])?;
    let mut auto = server_with_asyncio(
        "1.5.0",
        &[conftest, ("pytest.ini", "[pytest]\nasyncio_mode = auto\n")],
    )?;
    insta::assert_snapshot!(format!(
        "{}\n{}",
        listing_of(&mut strict, "test_async.py"),
        listing_of(&mut auto, "test_async.py")
    ));
    Ok(())
}

/// pytest-asyncio fails the collection of a module whose asynchronous test has an `asyncio` mark
/// it refuses, such as one selecting loop factories while no hook gives any, so no test of that
/// module lists its cases, while those of other modules do
#[test]
fn an_asyncio_mark_pytest_asyncio_refuses_hides_the_cases_of_its_module() -> Result<()> {
    let mut server = server_with_asyncio(
        "1.5.0",
        &[(
            "test_refused.py",
            r#"import pytest

@pytest.mark.parametrize("x", [1, 2])
def test_sync(x): ...

@pytest.mark.asyncio(loop_factories=["uvloop"])
async def test_selecting(): ...
"#,
        )],
    )?;
    insta::assert_snapshot!(format!(
        "{}\n{}",
        listing_of(&mut server, "test_refused.py"),
        listing_of(&mut server, "test_async.py")
    ));
    Ok(())
}

/// the `pytest_generate_tests` of a pytest-asyncio older than 1.4 works otherwise, and that of a
/// release after 1.5 is not known, so either hides the cases of every test
#[test]
fn another_pytest_asyncio_hides_every_case() -> Result<()> {
    let mut older = server_with_asyncio("1.0.0", &[])?;
    let mut newer = server_with_asyncio("1.6.0", &[])?;
    insta::assert_snapshot!(format!(
        "{}\n{}",
        listing_of(&mut older, "test_async.py"),
        listing_of(&mut newer, "test_async.py")
    ));
    Ok(())
}

/// pytest-asyncio's `pytest_configure` aborts the session for a default loop scope it does not
/// take, so no test lists its cases under such a configuration: `fixture-scope` it takes for the
/// fixtures' one from 1.5 only
#[test]
fn a_loop_scope_pytest_asyncio_refuses_hides_every_case() -> Result<()> {
    let ini = |options: &str| format!("[pytest]\n{options}\n");
    let fixture_scope = ini("asyncio_default_fixture_loop_scope = fixture-scope");
    let fixture_bogus = ini("asyncio_default_fixture_loop_scope = bogus");
    let test_bogus = ini(
        "asyncio_default_fixture_loop_scope = function\nasyncio_default_test_loop_scope = bogus",
    );
    let mut taken = server_with_asyncio("1.5.0", &[("pytest.ini", &fixture_scope)])?;
    let mut fixture = server_with_asyncio("1.5.0", &[("pytest.ini", &fixture_bogus)])?;
    let mut test = server_with_asyncio("1.5.0", &[("pytest.ini", &test_bogus)])?;
    let mut older = server_with_asyncio("1.4.0", &[("pytest.ini", &fixture_scope)])?;
    insta::assert_snapshot!(format!(
        "{}\n{}\n{}\n{}",
        listing_of(&mut taken, "test_async.py"),
        listing_of(&mut fixture, "test_async.py"),
        listing_of(&mut test, "test_async.py"),
        listing_of(&mut older, "test_async.py")
    ));
    Ok(())
}

/// pytest applies the warning filters of its configuration while pytest-asyncio configures and
/// collects. one making an error of the warning of an unset default fixture loop scope aborts the
/// session, unless a later filter ignores it, and one making an error of the warning of an
/// asynchronous generator test pytest-asyncio runs fails its module, which in strict mode is one
/// with an `asyncio` mark
#[test]
fn warnings_made_errors_hide_the_cases_pytest_asyncio_may_stop() -> Result<()> {
    let generators = (
        "test_generators.py",
        r#"import pytest

@pytest.mark.parametrize("x", [1, 2])
def test_sync(x): ...

async def test_generator():
    yield
"#,
    );
    let marked = (
        "test_marked.py",
        r#"import pytest

@pytest.mark.parametrize("x", [1, 2])
def test_sync(x): ...

@pytest.mark.asyncio
async def test_generator():
    yield
"#,
    );
    let mut unset = server_with_asyncio(
        "1.5.0",
        &[("pytest.ini", "[pytest]\nfilterwarnings = error\n")],
    )?;
    let mut ignored = server_with_asyncio(
        "1.5.0",
        &[(
            "pytest.ini",
            "[pytest]\nfilterwarnings =\n    error\n    ignore::pytest.PytestDeprecationWarning\n",
        )],
    )?;
    let set = "asyncio_default_fixture_loop_scope = function\naddopts = -W error";
    let auto = format!("[pytest]\n{set}\nasyncio_mode = auto\n");
    let strict = format!("[pytest]\n{set}\n");
    let mut auto = server_with_asyncio("1.5.0", &[("pytest.ini", &auto), generators, marked])?;
    let mut strict = server_with_asyncio("1.5.0", &[("pytest.ini", &strict), generators, marked])?;
    insta::assert_snapshot!(format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}",
        listing_of(&mut unset, "test_async.py"),
        listing_of(&mut ignored, "test_async.py"),
        listing_of(&mut auto, "test_generators.py"),
        listing_of(&mut auto, "test_async.py"),
        listing_of(&mut strict, "test_generators.py"),
        listing_of(&mut strict, "test_marked.py"),
        listing_of(&mut strict, "test_async.py")
    ));
    Ok(())
}
