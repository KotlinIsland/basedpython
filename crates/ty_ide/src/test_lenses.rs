//! the lens above a test pytest collects, showing the autouse fixtures it sets up for the test
//!
//! a test's signature names the fixtures it asks for. what it does not show is what pytest sets
//! up for it besides, the autouse fixtures of the classes, the module, the conftests and the
//! plugins that serve it, which pytest's setup plan lists as `fixtures used`. the project's own
//! are named, and an installed plugin's are counted, by the distribution that installed it:
//!
//! ```py
//! # autouse: freeze_time, reset_cache · 1 from pytest-django
//! def test_plain(): ...
//! ```

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{file_to_module, installing_distribution_name};
use ty_project::Db;
use ty_python_core::ProgramFile;
use ty_python_core::definition::Definition;
use ty_python_semantic::autouse_fixtures_of_tests;

use crate::test_runner::{TestRunner, test_runner};

/// the autouse fixtures pytest sets up for one test
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutouseLens {
    /// the test's binding, its decorators included, which the lens sits above
    pub range: TextRange,
    /// the names of the project's own autouse fixtures, in the order pytest's setup plan lists
    /// them
    pub names: Vec<String>,
    /// how many autouse fixtures each installed plugin sets up, by the plugin's name, in the
    /// order of the plugins' names
    pub plugins: Vec<(String, usize)>,
    /// the fixtures `names` set up, then those `plugins` count, in their order
    pub fixtures: Vec<AutouseTarget>,
}

impl AutouseLens {
    /// what the lens says: the names, then the count of each plugin's
    pub fn title(&self) -> String {
        let names = self.names.join(", ");
        let plugins = self
            .plugins
            .iter()
            .map(|(plugin, count)| format!("{count} from {plugin}"))
            .collect::<Vec<_>>()
            .join(", ");
        match (names.is_empty(), plugins.is_empty()) {
            (false, false) => format!("autouse: {names} · {plugins}"),
            (false, true) => format!("autouse: {names}"),
            (true, _) => format!("autouse: {plugins}"),
        }
    }
}

/// a fixture an [`AutouseLens`] goes to
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutouseTarget {
    pub file: File,
    /// the fixture's name where it is declared
    pub range: TextRange,
}

/// a lens for each test pytest collects from `file` that has autouse fixtures to show, in source
/// order
///
/// an autouse name is the project's own when a fixture pytest sets up under it is declared outside
/// every installed distribution, wherever the project registers it from: a test module, a
/// conftest or a module `pytest_plugins` or `-p` names. any other is a plugin's, counted by the
/// plugin that declares the fixture the test finds, unless it starts with `_`, as
/// `pytest --fixtures` hides those
pub fn autouse_lenses(db: &dyn Db, file: ProgramFile<'_>) -> Vec<AutouseLens> {
    if test_runner(db, file.file(db)) != TestRunner::Pytest {
        return Vec::new();
    }
    let module = parsed_module(db, file.python_file(db)).load(db);
    let target = |fixture: &Definition| {
        let declared_in = parsed_module(db, fixture.python_file(db)).load(db);
        AutouseTarget {
            file: fixture.file(db),
            range: fixture.focus_range(db, &declared_in).range(),
        }
    };
    autouse_fixtures_of_tests(db, file)
        .into_iter()
        .filter_map(|(test, autoused)| {
            let mut names = Vec::new();
            let mut fixtures = Vec::new();
            let mut plugins: Vec<(String, usize, Vec<AutouseTarget>)> = Vec::new();
            for autouse in autoused {
                // the plugin of the fixture the test finds, or none when the project declares
                // any fixture set up under the name
                let plugin = autouse
                    .fixtures
                    .iter()
                    .map(|fixture| installing_plugin(db, *fixture))
                    .collect::<Option<Vec<_>>>()
                    .and_then(|plugins| plugins.into_iter().next());
                let Some(plugin) = plugin else {
                    names.push(autouse.name.to_string());
                    fixtures.extend(autouse.fixtures.iter().map(target));
                    continue;
                };
                if autouse.name.starts_with('_') {
                    continue;
                }
                let targets = autouse.fixtures.iter().map(target);
                match plugins.iter_mut().find(|(name, _, _)| *name == plugin) {
                    Some((_, count, counted)) => {
                        *count += 1;
                        counted.extend(targets);
                    }
                    None => plugins.push((plugin, 1, targets.collect())),
                }
            }
            if names.is_empty() && plugins.is_empty() {
                return None;
            }
            plugins.sort_by(|(left, _, _), (right, _, _)| left.cmp(right));
            let mut counts = Vec::with_capacity(plugins.len());
            for (plugin, count, targets) in plugins {
                counts.push((plugin, count));
                fixtures.extend(targets);
            }
            Some(AutouseLens {
                range: test.full_range(db, &module).range(),
                names,
                plugins: counts,
                fixtures,
            })
        })
        .collect()
}

/// the installed plugin that declares `fixture`, by the name the `METADATA` of the distribution
/// that installed it gives, or, where that is not recorded, by its module's name, which is how
/// `pytest --fixtures` names where a fixture comes from. `None` for a fixture declared outside
/// every installed distribution, which is the project's own
fn installing_plugin(db: &dyn Db, fixture: Definition<'_>) -> Option<String> {
    let resolver_file = fixture.program_file(db).resolver_file(db);
    let module = file_to_module(db, resolver_file)?;
    if !module.search_path(db)?.is_installed_distribution() {
        return None;
    }
    Some(
        installing_distribution_name(db, resolver_file.environment(db), module)
            .map_or_else(|| module.name(db).to_string(), String::from),
    )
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

    /// `builder` with an installed distribution named `name` in its `METADATA`, whose
    /// `dist_info` directory records `files`, and a `pytest11` entry point when `entry_point` is
    /// given
    fn install(
        builder: &mut SitePackagesCursorTestBuilder,
        dist_info: &str,
        name: &str,
        entry_point: Option<&str>,
        files: &[(&str, &str)],
    ) {
        let record: String = files.iter().flat_map(|(path, _)| [*path, ",,\n"]).collect();
        builder
            .site_packages(format!("{dist_info}/RECORD"), &record)
            .site_packages(
                format!("{dist_info}/METADATA"),
                format!("Metadata-Version: 2.1\nName: {name}\nVersion: 1.0\n"),
            );
        if let Some(entry_point) = entry_point {
            builder.site_packages(
                format!("{dist_info}/entry_points.txt"),
                format!("[pytest11]\n{entry_point}\n"),
            );
        }
        for (path, source) in files {
            builder.site_packages(*path, source);
        }
    }

    /// pytest-django's plugin, with an autouse fixture `pytest --fixtures` lists and one it hides
    fn install_pytest_django(builder: &mut SitePackagesCursorTestBuilder) {
        install(
            builder,
            "pytest_django-4.9.0.dist-info",
            "pytest-django",
            Some("django = pytest_django.plugin"),
            &[
                ("pytest_django/__init__.py", ""),
                (
                    "pytest_django/plugin.py",
                    "import pytest\n\n\
                     @pytest.fixture(autouse=True)\ndef django_test_environment(): ...\n\n\
                     @pytest.fixture(autouse=True)\ndef _django_db_marker(): ...\n",
                ),
            ],
        );
    }

    /// the project's own autouse fixtures are named, and an installed plugin's are counted by the
    /// distribution that installed it, as its `METADATA` spells it, after them. one whose name
    /// starts with `_`, which `pytest --fixtures` hides, is not counted, nor gone to
    #[test]
    fn a_plugins_autouse_fixtures_are_counted_by_plugin() {
        let mut builder = pytest_builder();
        install_pytest_django(&mut builder);
        install(
            &mut builder,
            "pytest_guard-2.0.dist-info",
            "pytest-guard",
            Some("guard = pytest_guard.plugin"),
            &[
                ("pytest_guard/__init__.py", ""),
                (
                    "pytest_guard/fixtures.py",
                    "import pytest\n\n\
                     @pytest.fixture(autouse=True)\ndef timeout_guard(): ...\n\n\
                     @pytest.fixture(autouse=True)\ndef socket_guard(): ...\n",
                ),
                (
                    "pytest_guard/plugin.py",
                    "from pytest_guard.fixtures import socket_guard, timeout_guard\n",
                ),
            ],
        );
        let test = builder
            .source(
                "conftest.py",
                r#"
import pytest

@pytest.fixture(autouse=True)
def freeze_time(): ...
"#,
            )
            .source(
                "test_example.py",
                r#"<CURSOR>
def test_plain(): ...

def test_guarded(timeout_guard): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"
        2 autouse: freeze_time · 1 from pytest-django, 2 from pytest-guard -> /src/conftest.py:5, /site-packages/pytest_django/plugin.py:4, /site-packages/pytest_guard/fixtures.py:7, /site-packages/pytest_guard/fixtures.py:4
        4 autouse: freeze_time · 1 from pytest-django, 1 from pytest-guard -> /src/conftest.py:5, /site-packages/pytest_django/plugin.py:4, /site-packages/pytest_guard/fixtures.py:7
        ");
    }

    /// a fixture of the project's own that a plugin's autouse name finds sets up in its place, so
    /// it is named
    #[test]
    fn a_projects_fixture_overriding_a_plugins_autouse_one_is_named() {
        let mut builder = pytest_builder();
        install_pytest_django(&mut builder);
        let test = builder
            .source(
                "conftest.py",
                r#"
import pytest

@pytest.fixture
def _django_db_marker(): ...
"#,
            )
            .source(
                "test_example.py",
                r#"<CURSOR>
def test_plain(): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"2 autouse: _django_db_marker · 1 from pytest-django -> /src/conftest.py:5, /site-packages/pytest_django/plugin.py:4");
    }

    /// a test only a plugin's `_` autouse fixtures serve has nothing left to show
    #[test]
    fn a_test_only_a_plugins_hidden_fixtures_serve_has_no_lens() {
        let mut builder = pytest_builder();
        install(
            &mut builder,
            "pytest_quiet-1.0.dist-info",
            "pytest-quiet",
            Some("quiet = pytest_quiet"),
            &[(
                "pytest_quiet/__init__.py",
                "import pytest\n\n@pytest.fixture(autouse=True)\ndef _quiet(): ...\n",
            )],
        );
        let test = builder
            .source(
                "test_example.py",
                r#"<CURSOR>
def test_plain(): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"[]");
    }

    /// a module of the project that `pytest_plugins` names is the project's own, its `_` fixtures
    /// included, while an installed module it names is counted by the distribution that installed
    /// it
    #[test]
    fn a_plugin_module_is_the_projects_own_where_the_project_holds_it() {
        let mut builder = pytest_builder();
        install(
            &mut builder,
            "anyio_tools-1.0.dist-info",
            "anyio-tools",
            None,
            &[
                ("anyio_tools/__init__.py", ""),
                (
                    "anyio_tools/plugin.py",
                    "import pytest\n\n@pytest.fixture(autouse=True)\ndef event_loop_policy(): ...\n",
                ),
            ],
        );
        let test = builder
            .source(
                "conftest.py",
                r#"
pytest_plugins = ["helpers", "anyio_tools.plugin"]
"#,
            )
            .source(
                "helpers.py",
                r#"
import pytest

@pytest.fixture(autouse=True)
def _reset(): ...

@pytest.fixture(autouse=True)
def seed(): ...
"#,
            )
            .source(
                "test_example.py",
                r#"<CURSOR>
def test_plain(): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"2 autouse: _reset, seed · 1 from anyio-tools -> /src/helpers.py:5, /src/helpers.py:8, /site-packages/anyio_tools/plugin.py:4");
    }

    /// a plugin whose distribution's installed files are not recorded is counted by the module
    /// that declares its fixtures, as `pytest --fixtures` names it
    #[test]
    fn a_plugin_without_a_record_is_counted_by_its_module() {
        let mut builder = pytest_builder();
        builder
            .site_packages(
                "pytest_bare-1.0.dist-info/entry_points.txt",
                "[pytest11]\nbare = pytest_bare.plugin\n",
            )
            .site_packages("pytest_bare/__init__.py", "")
            .site_packages(
                "pytest_bare/plugin.py",
                "import pytest\n\n@pytest.fixture(autouse=True)\ndef bare(): ...\n",
            );
        let test = builder
            .source(
                "test_example.py",
                r#"<CURSOR>
def test_plain(): ...
"#,
            )
            .build();
        assert_snapshot!(test.autouse_lenses(), @"2 autouse: 1 from pytest_bare.plugin -> /site-packages/pytest_bare/plugin.py:4");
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
