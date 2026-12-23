use ruff_db::files::File;
use ruff_db::system::SystemPath;
use ty_module_resolver::{BuildInput, Db as ModuleResolverDb};

#[cfg(any(test, feature = "testing"))]
use crate::program::{Program, ProgramSettings};

/// Database giving access to semantic information about a Python program.
#[salsa::db]
pub trait Db: ModuleResolverDb {
    /// Whether indexing and type inference should collect diagnostics for this file.
    /// An editor can collect diagnostics for closed files and report them when opened.
    fn should_check_file(&self, file: File) -> bool;

    /// basedpython: whether `file` is source of the project, whichever files of it a run was
    /// asked about: `[tool.ty.src] exclude` and the output of a build are not. what a project's
    /// source is decides what closes a `sealed` class, which can't depend on the paths given
    /// to `by check`, and that is why this is not [`Db::should_check_file`]
    fn is_project_source(&self, file: File) -> bool {
        self.should_check_file(file)
    }

    /// basedpython: every file a walk of the project finds, whichever files of it a run was
    /// asked about, and none for a database of no project. the module resolver lists only what
    /// `import` can name, so a reading of the whole program asks here for the rest, such as a
    /// django migration, `0001_initial.py`
    fn project_source_files(&self) -> Vec<File> {
        Vec::new()
    }

    /// basedpython: the root of the project, which `by build` lays out a file below no module
    /// root relative to, `None` for a database of no project
    fn project_root(&self) -> Option<&SystemPath> {
        None
    }

    /// basedpython: whether the project is packaged into a wheel by basedpython's build backend,
    /// `basedpython.build`, as the `build-system` of its `pyproject.toml` names it. a wheel installs
    /// the packages of every module root into one directory, which `by check` then asks python's
    /// imports of
    fn packaged_as_wheel(&self) -> bool {
        false
    }

    /// basedpython: the name of the distribution the project's `pyproject.toml` declares, whose
    /// own files of an earlier install a wheel of the project replaces rather than clashes with,
    /// `None` for a database of no project or one that declares none
    fn project_distribution(&self) -> Option<String> {
        None
    }

    /// basedpython: whether the project's configuration has `by build` leave the path `path` of
    /// the project out of the tree it lays the project out in, which says nothing of it is a
    /// module of the program. a database of no project has no configuration to say so
    ///
    /// the build's own rules, which leave out more, are
    /// [`ty_module_resolver::left_out_by_the_build`]'s
    fn leaves_out_of_build(&self, path: &SystemPath, input: BuildInput) -> bool {
        let _ = (path, input);
        false
    }

    /// basedpython: whether a `let` / `var` declaration written inside a block is
    /// visible only within that block.
    ///
    /// Where a name is visible is decided here, when the semantic index is built,
    /// but the option that turns this on sits with the rest of the analysis
    /// settings a crate above. So the answer is handed down rather than reached
    /// for — the same shape as [`Db::should_check_file`]. A database with no
    /// settings to consult gets the shipped default.
    ///
    /// The implementation is expected to be a Salsa query, so that changing the
    /// setting invalidates the indexes that read it.
    fn block_scoped_declarations(&self, file: File) -> bool {
        let _ = file;
        true
    }

    /// basedpython: whether the exceptions raised in a python file are tracked, as
    /// they always are in basedpython.
    ///
    /// A `with` statement that tracks them asks which exception each `raise` in its
    /// body raises, so the semantic index keeps those apart only where something
    /// will ask. Handed down like [`Db::block_scoped_declarations`]; a database with
    /// no settings to consult does not track them.
    fn python_exception_tracking(&self, file: File) -> bool {
        let _ = file;
        false
    }
}

#[cfg(any(test, feature = "testing"))]
#[salsa::db]
pub trait TestProgramDb: Db {
    fn program_settings(&self) -> &ProgramSettings;

    // Salsa-cached because interning a program requires hashing all search paths.
    fn program(&self) -> Program<'_>
    where
        Self: Sized,
    {
        #[salsa::tracked(returns(copy), heap_size=ruff_memory_usage::heap_size)]
        fn program_inner(db: &dyn TestProgramDb) -> Program<'_> {
            Program::from_settings(db, db.program_settings())
        }

        program_inner(self)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use anyhow::Context;

    use ruff_db::Db as SourceDb;
    use ruff_db::files::{File, Files};
    use ruff_db::system::{
        DbWithTestSystem, DbWithWritableSystem as _, System, SystemPath, SystemPathBuf, TestSystem,
    };
    use ruff_db::vendored::VendoredFileSystem;
    use ruff_python_ast::PythonVersion;
    use ty_module_resolver::{Db as ModuleResolverDb, FallibleStrategy, SearchPathSettings};
    use ty_site_packages::{PythonVersionSource, PythonVersionWithSource};

    use crate::platform::PythonPlatform;
    use crate::program::ProgramSettings;

    use super::{Db, TestProgramDb};

    type Events = Arc<Mutex<Vec<salsa::Event>>>;

    #[salsa::db]
    #[derive(Clone)]
    pub(crate) struct TestDb {
        storage: salsa::Storage<Self>,
        files: Arc<Files>,
        system: TestSystem,
        vendored: VendoredFileSystem,
        program_settings: ProgramSettings,
    }

    impl TestDb {
        fn new() -> Self {
            let events = Events::default();
            let vendored = ty_vendored::file_system().clone();
            let program_settings = ProgramSettings::empty(&vendored);
            Self {
                storage: salsa::Storage::new(Some(Box::new({
                    move |event| {
                        tracing::trace!("event: {event:?}");
                        let mut events = events.lock().unwrap();
                        events.push(event);
                    }
                }))),
                system: TestSystem::default(),
                vendored,
                files: Arc::default(),
                program_settings,
            }
        }
    }

    impl DbWithTestSystem for TestDb {
        fn test_system(&self) -> &TestSystem {
            &self.system
        }

        fn test_system_mut(&mut self) -> &mut TestSystem {
            &mut self.system
        }
    }

    #[salsa::db]
    impl SourceDb for TestDb {
        fn vendored(&self) -> &VendoredFileSystem {
            &self.vendored
        }

        fn system(&self) -> &dyn System {
            &self.system
        }

        fn files(&self) -> &Files {
            &self.files
        }
    }

    #[salsa::db]
    impl Db for TestDb {
        fn should_check_file(&self, file: File) -> bool {
            !file.path(self).is_vendored_path()
        }
    }

    #[salsa::db]
    impl ModuleResolverDb for TestDb {}

    #[salsa::db]
    impl TestProgramDb for TestDb {
        fn program_settings(&self) -> &ProgramSettings {
            &self.program_settings
        }
    }

    #[salsa::db]
    impl salsa::Database for TestDb {}

    pub(crate) struct TestDbBuilder<'a> {
        /// Target Python version
        python_version: PythonVersion,
        /// Target Python platform
        python_platform: PythonPlatform,
        /// Path and content pairs for files that should be present
        files: Vec<(&'a str, &'a str)>,
    }

    impl<'a> TestDbBuilder<'a> {
        pub(crate) fn new() -> Self {
            Self {
                python_version: PythonVersion::default(),
                python_platform: PythonPlatform::default(),
                files: vec![],
            }
        }

        pub(crate) fn with_file(
            mut self,
            path: &'a (impl AsRef<SystemPath> + ?Sized),
            content: &'a str,
        ) -> Self {
            self.files.push((path.as_ref().as_str(), content));
            self
        }

        pub(crate) fn build(self) -> anyhow::Result<TestDb> {
            let mut db = TestDb::new();

            let src_root = SystemPathBuf::from("/src");
            db.memory_file_system().create_directory_all(&src_root)?;

            db.write_files(self.files)
                .context("Failed to write test files")?;

            let program_settings = ProgramSettings {
                python_environment: Ok(None),
                python_version: PythonVersionWithSource {
                    version: self.python_version,
                    source: PythonVersionSource::default(),
                },
                python_platform: self.python_platform,
                search_paths: SearchPathSettings::new(vec![src_root])
                    .to_search_paths(db.system(), db.vendored(), &FallibleStrategy)
                    .context("Invalid search path settings")?,
            };
            program_settings.search_paths.try_register_static_roots(&db);
            db.program_settings = program_settings;

            Ok(db)
        }
    }
}
