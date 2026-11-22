use ruff_db::files::File;
use ty_module_resolver::{DistributionName, requirement_index};
use ty_project::Db;

use crate::django_template::in_django_project;

/// the distribution that sets a django project up for pytest to run its tests
const PYTEST_DJANGO: &str = "pytest-django";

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
/// `manage.py test` does, and pytest only with pytest-django: installed in the
/// environment the file is checked against, or one the project declares a dependency
/// on in any group, whether or not that is installed
pub fn test_runner(db: &dyn Db, file: File) -> TestRunner {
    if !in_django_project(db, file) {
        return TestRunner::Pytest;
    }

    let pytest_django = DistributionName::new(PYTEST_DJANGO);
    let installed = requirement_index(db, db.program_file(file).resolver_environment(db))
        .is_installed(&pytest_django);
    let declared = db
        .dependency_manifest(file)
        .is_some_and(|manifest| manifest.declares(&pytest_django));

    if installed || declared {
        TestRunner::Pytest
    } else {
        TestRunner::Django
    }
}
