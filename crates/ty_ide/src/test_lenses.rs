//! the lens above a test pytest collects, naming the autouse fixtures it sets up for the test
//!
//! a test's signature names the fixtures it asks for. what it does not show is what pytest sets
//! up for it besides, the autouse fixtures of the classes, the module, the conftests and the
//! plugins that serve it, which pytest's setup plan lists as `fixtures used`:
//!
//! ```py
//! # autouse: freeze_time, reset_cache
//! def test_plain(): ...
//! ```

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_text_size::{Ranged, TextRange};
use ty_project::Db;
use ty_python_core::ProgramFile;
use ty_python_semantic::autouse_fixtures_of_tests;

use crate::test_runner::{TestRunner, test_runner};

/// the autouse fixtures pytest sets up for one test
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutouseLens {
    /// the test's binding, its decorators included, which the lens sits above
    pub range: TextRange,
    /// the names pytest autouses, in the order its setup plan lists them
    pub names: Vec<String>,
    /// the fixtures those names set up, in the order of `names`
    pub fixtures: Vec<AutouseTarget>,
}

impl AutouseLens {
    /// what the lens says, as pytest's setup plan would list the names
    pub fn title(&self) -> String {
        format!("autouse: {}", self.names.join(", "))
    }
}

/// a fixture an [`AutouseLens`] goes to
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutouseTarget {
    pub file: File,
    /// the fixture's name where it is declared
    pub range: TextRange,
}

/// a lens for each test pytest collects from `file` that has autouse fixtures, in source order
pub fn autouse_lenses(db: &dyn Db, file: ProgramFile<'_>) -> Vec<AutouseLens> {
    if test_runner(db, file.file(db)) != TestRunner::Pytest {
        return Vec::new();
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    autouse_fixtures_of_tests(db, file)
        .into_iter()
        .map(|(test, autoused)| AutouseLens {
            range: test.full_range(db, &module).range(),
            names: autoused
                .iter()
                .map(|autouse| autouse.name.to_string())
                .collect(),
            fixtures: autoused
                .iter()
                .flat_map(|autouse| &autouse.fixtures)
                .map(|fixture| {
                    let declared_in = parsed_module(db, fixture.python_file(db)).load(db);
                    AutouseTarget {
                        file: fixture.file(db),
                        range: fixture.focus_range(db, &declared_in).range(),
                    }
                })
                .collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::tests::{CursorTest, SitePackagesCursorTestBuilder};
    use insta::assert_snapshot;
    use ruff_db::source::source_text;
    use ruff_source_file::LineIndex;

    use super::autouse_lenses;

    impl CursorTest {
        /// one line per lens of the cursor's file: the line it sits on, its title, then each
        /// fixture it goes to as `file:line`
        fn autouse_lenses(&self) -> String {
            let file = self.cursor.file;
            let source = source_text(&self.db, file);
            let index = LineIndex::from_source_text(&source);
            let lenses = autouse_lenses(&self.db, self.program_file(file));
            if lenses.is_empty() {
                return "[]".to_string();
            }
            lenses
                .iter()
                .map(|lens| {
                    let targets: Vec<String> = lens
                        .fixtures
                        .iter()
                        .map(|target| {
                            let target_source = source_text(&self.db, target.file);
                            format!(
                                "{}:{}",
                                target.file.path(&self.db).as_str(),
                                LineIndex::from_source_text(&target_source)
                                    .line_index(target.range.start())
                            )
                        })
                        .collect();
                    format!(
                        "{} {} -> {}",
                        index.line_index(lens.range.start()),
                        lens.title(),
                        targets.join(", ")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    /// pytest, installed with what the checker reads of its fixtures and marks
    fn pytest_builder() -> SitePackagesCursorTestBuilder {
        let mut builder = CursorTest::builder().with_site_packages();
        builder
            .site_packages("_pytest/__init__.pyi", "")
            .site_packages(
                "_pytest/config/__init__.py",
                "default_plugins = ()\nbuiltin_plugins = {*default_plugins}\n",
            )
            .site_packages("_pytest/mark/__init__.pyi", "")
            .site_packages(
                "_pytest/mark/structures.pyi",
                "class MarkDecorator:\n    \
                 def __call__(self, *args: object, **kwargs: object) -> object: ...\n\n\
                 class MarkGenerator:\n    usefixtures: MarkDecorator\n    \
                 parametrize: MarkDecorator\n",
            )
            .site_packages(
                "_pytest/fixtures.pyi",
                "from typing import Any, Callable\n\n\
                 def fixture(\n    function: Callable[..., Any] | None = ...,\n    *,\n    \
                 autouse: bool = ...,\n    name: str | None = ...,\n) -> Any: ...\n",
            )
            .site_packages(
                "pytest/__init__.pyi",
                "from _pytest.fixtures import fixture as fixture\n\
                 from _pytest.mark.structures import MarkGenerator\n\n\
                 mark: MarkGenerator\n",
            );
        builder
    }

    /// the autouse fixtures of the conftest, the module and the class serve a test, each by its
    /// name in alphabetical order; a test's own parameter is in its signature already
    #[test]
    fn a_test_lists_the_autouse_fixtures_that_serve_it() {
        let test = pytest_builder()
            .source(
                "conftest.py",
                r#"
import pytest

@pytest.fixture(autouse=True)
def reset_cache(): ...

@pytest.fixture(autouse=True)
def freeze_time(): ...
"#,
            )
            .source(
                "test_example.py",
                r#"<CURSOR>
import pytest

@pytest.fixture(autouse=True)
def database(): ...

@pytest.fixture
def plain(): ...

def test_plain(): ...

@pytest.mark.usefixtures("plain")
def test_named(freeze_time): ...

class TestGroup:
    @pytest.fixture(autouse=True)
    def in_class(self): ...

    def test_method(self): ...

def helper(): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"
        10 autouse: database, freeze_time, reset_cache -> /src/test_example.py:5, /src/conftest.py:8, /src/conftest.py:5
        12 autouse: database, reset_cache -> /src/test_example.py:5, /src/conftest.py:5
        19 autouse: database, freeze_time, in_class, reset_cache -> /src/test_example.py:5, /src/conftest.py:8, /src/test_example.py:17, /src/conftest.py:5
        ");
    }

    /// pytest autouses a name: a fixture of that name nearer the test sets up in its place, autouse
    /// or not, and one that asks for its own name sets up the fixture it overrides too
    #[test]
    fn a_fixture_overriding_an_autouse_one_sets_up_in_its_place() {
        let test = pytest_builder()
            .source(
                "conftest.py",
                r#"
import pytest

@pytest.fixture(autouse=True)
def reset_cache(): ...

@pytest.fixture(autouse=True)
def database(): ...
"#,
            )
            .source(
                "test_example.py",
                r#"<CURSOR>
import pytest

@pytest.fixture
def reset_cache(): ...

@pytest.fixture
def database(database): ...

def test_plain(): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"10 autouse: database, reset_cache -> /src/test_example.py:8, /src/conftest.py:8, /src/test_example.py:5");
    }

    /// a parameter with a default asks for no fixture, so pytest autouses the name it spells all
    /// the same, while a name a `parametrize` mark passes directly sets up no fixture
    #[test]
    fn a_parameter_not_asking_for_an_autouse_name_leaves_it_listed() {
        let test = pytest_builder()
            .source(
                "test_example.py",
                r#"<CURSOR>
import pytest

@pytest.fixture(autouse=True)
def database(): ...

def test_default(database=1): ...

@pytest.mark.parametrize("database", [1])
def test_parametrized(database): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"7 autouse: database -> /src/test_example.py:5");
    }

    /// a module no autouse fixture serves has no lens
    #[test]
    fn a_test_with_no_autouse_fixtures_has_no_lens() {
        let test = pytest_builder()
            .source(
                "test_example.py",
                r#"<CURSOR>
import pytest

@pytest.fixture
def plain(): ...

def test_plain(plain): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"[]");
    }
}
