use ruff_db::files::{File, system_path_to_file};
use ruff_db::system::SystemPath;
use ty_module_resolver::{DistributionName, requirement_index};
use ty_project::{Db, pyproject_dependency_manifest};
use ty_python_core::ProgramFile;
use ty_python_semantic::{
    CollectedTest, collected_pytest_tests, collected_unittest_tests, nearest_pytest_configuration,
};

use crate::django_template::{
    enclosing_django_manage_script, is_django_test_module, sets_django_up,
};

/// the distribution that sets a django project up for pytest to run its tests
const PYTEST_DJANGO: &str = "pytest-django";

const PYTEST: &str = "pytest";

/// what runs the tests of a file
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestRunner {
    Pytest,
    /// django's own, `manage.py test`
    Django,
}

impl TestRunner {
    pub fn as_str(self) -> &'static str {
        match self {
            TestRunner::Pytest => "pytest",
            TestRunner::Django => "django",
        }
    }
}

/// what runs the tests of `file`
///
/// pytest, but for a file of a django project that nothing sets up for pytest. a
/// django project's tests need django set up before they are imported, which
/// `manage.py test` does, and which something else has to do for pytest. what says it is
/// done is one of
///
/// - pytest-django, installed in the environment the file is checked against, or declared
///   by a `pyproject.toml` of the project's, in any group, whether or not it is installed
/// - the settings module in pytest's own configuration, which is an option of pytest-django's
/// - a `conftest` pytest loads for the file that calls `django.setup`
///
/// and a file below a directory of the django project that is pytest's own is none of the
/// project's tests: one pytest is configured in, or a project's that declares pytest
pub fn test_runner(db: &dyn Db, file: File) -> TestRunner {
    let Some(project_directory) = enclosing_django_manage_script(db, file)
        .and_then(|manage| manage.path(db).as_system_path()?.parent())
    else {
        return TestRunner::Pytest;
    };
    let Some(directory) = file.path(db).as_system_path().and_then(SystemPath::parent) else {
        return TestRunner::Pytest;
    };

    let pytest_django = DistributionName::new(PYTEST_DJANGO);
    if requirement_index(db, db.program_file(file).resolver_environment(db))
        .is_installed(&pytest_django)
        || db
            .dependency_manifest(file)
            .is_some_and(|manifest| manifest.declares(&pytest_django))
    {
        return TestRunner::Pytest;
    }

    let is_inside =
        |inner: &SystemPath| inner != project_directory && inner.starts_with(project_directory);
    if nearest_pytest_configuration(db, directory).is_some_and(|configuration| {
        configuration.names_django_settings || is_inside(&configuration.directory)
    }) {
        return TestRunner::Pytest;
    }

    let root = db.project().root(db);
    let pytest = DistributionName::new(PYTEST);
    for ancestor in directory
        .ancestors()
        .take_while(|ancestor| ancestor.starts_with(root))
    {
        let manifest = system_path_to_file(db, ancestor.join("pyproject.toml"))
            .ok()
            .and_then(|pyproject| pyproject_dependency_manifest(db, pyproject).as_ref());
        if manifest.is_some_and(|manifest| {
            manifest.declares(&pytest_django) || (is_inside(ancestor) && manifest.declares(&pytest))
        }) {
            return TestRunner::Pytest;
        }
        let sets_up = ["py", "by"].into_iter().any(|extension| {
            system_path_to_file(db, ancestor.join(format!("conftest.{extension}")))
                .is_ok_and(|conftest| sets_django_up(db, conftest))
        });
        if sets_up {
            return TestRunner::Pytest;
        }
    }

    TestRunner::Django
}

/// the tests [`test_runner`] collects from `file` when no argument of the run names it, in
/// source order
pub fn collected_tests<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Vec<CollectedTest<'db>> {
    match test_runner(db, file.file(db)) {
        TestRunner::Pytest => collected_pytest_tests(db, file),
        TestRunner::Django if is_django_test_module(db, file.file(db)) => {
            collected_unittest_tests(db, file)
        }
        TestRunner::Django => Vec::new(),
    }
}
