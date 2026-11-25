use crate::{Db, platform::PythonPlatform};

use std::fmt;

use ruff_db::files::File;
use ruff_db::system::SystemPath;
use ruff_db::vendored::VendoredFileSystem;
use ruff_python_ast::PythonVersion;
use ty_module_resolver::{ResolverEnvironment, SearchPaths};
use ty_site_packages::{PythonEnvironment, PythonVersionWithSource};

use crate::ProgramFile;
use crate::assumptions::Assumptions;

// Re-export the misconfiguration strategy types from ty_module_resolver.
pub use ty_module_resolver::{FallibleStrategy, MisconfigurationStrategy, UseDefaultStrategy};

#[salsa::interned(debug, heap_size=ruff_memory_usage::heap_size)]
pub struct Program<'db> {
    #[returns(ref)]
    pub python_platform: PythonPlatform,

    #[returns(copy)]
    pub resolver_environment: ResolverEnvironment<'db>,

    /// what a debugger observed about the running program, when this is a seeded program
    ///
    /// `None` for every program that is not one, which is every program a checker, a formatter or
    /// an editor's ordinary diagnostics run under. being part of the interned key is the point: a
    /// seeded reading of a file and an unseeded one are separate semantic identities, so neither
    /// can leak into the other and salsa caches both. see [`crate::assumptions`]
    #[returns(copy)]
    pub assumptions: Option<Assumptions<'db>>,

    /// which of the readings django's class-creation-time values are read in this is, when it is
    /// one of them
    ///
    /// `None` for every other program. django decides what it adds to a model from values it
    /// evaluates while each class statement runs, and such a value sees only what the classes
    /// created before it contributed: a creation reading is the program as one of those values
    /// sees it. a separate identity for the same reason as [`Self::assumptions`]: what a reading
    /// infers never leaks into another. see [`CreationReading`]
    #[returns(copy)]
    pub creation: Option<CreationReading>,
}

/// a reading of the program in which what django adds to a model is known only for the classes
/// whose creation has certainly completed
///
/// the files of every creation reading are those of [`CreationReading::Lazy`]: a
/// [`crate::ProgramFile`] made for an [`CreationReading::At`] program belongs to the `Lazy` one, so
/// the readings share their semantic indexes and their classes, and differ only in the answers that
/// are keyed by the program a type operation runs under
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, get_size2::GetSize)]
pub enum CreationReading {
    /// what may run at any time, such as a function body: no class is known to be created
    Lazy,
    /// what the module `file` runs while executing its statement that starts at `offset`: the
    /// classes known to be created are those python has certainly run the statements of by then
    At { file: File, offset: u32 },
}

impl get_size2::GetSize for Program<'_> {}

thread_local! {
    /// how many computations of the creation readings are under way on this thread
    static CREATION_COMPUTATIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// a computation under way in the reading of a program, for as long as it lives
///
/// a computation of a creation reading must never reach the ordinary reading: that reading answers
/// what django adds to a model from the creation readings, so a query of it can wait on the very
/// computation that reached it. each inference enters its reading through one of these, as does
/// each query that works out what django adds from the creation readings, and in a build with
/// debug assertions two things fail while a computation of a creation reading is under way on the
/// thread: entering a computation of the ordinary reading, and making a [`ProgramFile`] of a
/// program that is not a creation reading, which is how any query of the ordinary reading is
/// reached
///
/// what this sees is what runs on this thread: a query whose answer salsa already holds, or that
/// another thread computes while this one waits on it, runs nothing here, so a route of that kind
/// fails only in a run that happens to compute it below a creation reading
pub struct ReadingGuard {
    creation: bool,
}

impl ReadingGuard {
    /// enters a computation in the reading of `program`
    pub fn enter(db: &dyn Db, program: Program<'_>) -> Self {
        let creation = program.creation(db).is_some();
        if creation {
            CREATION_COMPUTATIONS.with(|depth| depth.set(depth.get() + 1));
        } else {
            assert_outside_creation_reading();
        }
        Self { creation }
    }
}

impl Drop for ReadingGuard {
    fn drop(&mut self) {
        if self.creation {
            CREATION_COMPUTATIONS.with(|depth| depth.set(depth.get() - 1));
        }
    }
}

/// names the program the database chooses for a file, from inside a creation reading
///
/// the database answers which program a file is read in only with a [`ProgramFile`] of the
/// ordinary reading. a creation reading reads the file in the same program, in its own reading,
/// so it asks the database through this, which reads nothing of the program file it is given but
/// its program
pub fn chosen_program<'db>(
    db: &'db dyn Db,
    choose: impl FnOnce() -> ProgramFile<'db>,
) -> Program<'db> {
    let _suspended = SuspendedCreationComputations::new();
    choose().program(db)
}

/// the creation computations under way on this thread, set aside for as long as this lives
///
/// the count comes back when this is dropped, also when what runs meanwhile unwinds, as salsa's
/// cancellation does through every query under way: the [`ReadingGuard`]s dropped by that unwind
/// count down from the depth they counted up from
struct SuspendedCreationComputations {
    depth: u32,
}

impl SuspendedCreationComputations {
    fn new() -> Self {
        Self {
            depth: CREATION_COMPUTATIONS.with(|depth| depth.replace(0)),
        }
    }
}

impl Drop for SuspendedCreationComputations {
    fn drop(&mut self) {
        CREATION_COMPUTATIONS.with(|depth| depth.set(self.depth));
    }
}

/// fails, in a build with debug assertions, where the ordinary reading is reached below a
/// computation of a creation reading (see [`ReadingGuard`])
pub fn assert_outside_creation_reading() {
    debug_assert_eq!(
        CREATION_COMPUTATIONS.with(std::cell::Cell::get),
        0,
        "the ordinary reading was reached from inside a creation reading"
    );
}

impl<'db> Program<'db> {
    /// Creates a program from settings whose search roots have already been registered.
    pub fn from_settings(db: &'db dyn Db, settings: &ProgramSettings) -> Self {
        let ProgramSettings {
            python_version,
            python_platform,
            search_paths,
            python_environment: _,
        } = settings;

        let resolver_environment =
            ResolverEnvironment::new(db, python_version.version, search_paths);
        Program::new(db, python_platform, resolver_environment, None, None)
    }

    /// the same program, reading the source as a debugger found it at one line
    ///
    /// everything else about it is unchanged, so the seeded analysis resolves the same modules
    /// against the same search paths on the same python version — the one difference is what the
    /// names are known to hold
    #[must_use]
    pub fn seeded(self, db: &'db dyn Db, assumptions: Assumptions<'db>) -> Self {
        Program::new(
            db,
            self.python_platform(db).clone(),
            self.resolver_environment(db),
            Some(assumptions),
            self.creation(db),
        )
    }

    /// the same program on python `version`: what the same files mean to an interpreter of that
    /// version, resolving the same modules against the same search paths
    #[must_use]
    pub fn at_python_version(self, db: &'db dyn Db, version: PythonVersion) -> Self {
        let resolver_environment = ResolverEnvironment::new(db, version, self.search_paths(db));
        Program::new(
            db,
            self.python_platform(db).clone(),
            resolver_environment,
            self.assumptions(db),
            self.creation(db),
        )
    }

    /// the same program read as django's class-creation-time values see it, or the ordinary
    /// reading with `None`
    #[must_use]
    pub fn with_creation(self, db: &'db dyn Db, creation: Option<CreationReading>) -> Self {
        if self.creation(db) == creation {
            return self;
        }
        Program::new(
            db,
            self.python_platform(db).clone(),
            self.resolver_environment(db),
            self.assumptions(db),
            creation,
        )
    }

    /// the program whose files this one reads: every creation reading reads those of the `Lazy`
    /// one
    #[must_use]
    pub fn file_program(self, db: &'db dyn Db) -> Self {
        match self.creation(db) {
            Some(CreationReading::At { .. }) => self.with_creation(db, Some(CreationReading::Lazy)),
            None | Some(CreationReading::Lazy) => self,
        }
    }

    pub fn python_version(self, db: &'db dyn Db) -> PythonVersion {
        self.resolver_environment(db).python_version(db)
    }

    pub fn search_paths(self, db: &'db dyn Db) -> &'db SearchPaths {
        self.resolver_environment(db).search_paths(db)
    }

    pub fn program_file(self, db: &'db dyn Db, file: File) -> ProgramFile<'db> {
        ProgramFile::new(db, file, self)
    }

    pub fn custom_stdlib_search_path(self, db: &'db dyn Db) -> Option<&'db SystemPath> {
        self.search_paths(db).custom_stdlib()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize)]
pub struct ProgramSettings {
    pub python_version: PythonVersionWithSource,
    pub python_platform: PythonPlatform,
    pub search_paths: SearchPaths,
    /// The resolved Python environment. Queries must use this instead of resolving the environment
    /// again, so that changes invalidate their cached results.
    pub python_environment: Result<Option<PythonEnvironment>, PythonEnvironmentError>,
}

impl ProgramSettings {
    pub fn empty(vendored: &VendoredFileSystem) -> Self {
        Self {
            python_version: PythonVersionWithSource::default(),
            python_platform: PythonPlatform::default(),
            search_paths: SearchPaths::empty(vendored),
            python_environment: Ok(None),
        }
    }

    /// The selected environment, or the last usable one if resolution failed.
    pub fn last_usable_python_environment(&self) -> Option<&PythonEnvironment> {
        match &self.python_environment {
            Ok(environment) => environment.as_ref(),
            Err(error) => error.last_usable.as_ref(),
        }
    }

    /// The root of the resolved virtual environment, for watching `pyvenv.cfg` and directory changes.
    /// System installations are unlikely to be recreated, and watching a prefix such as `/usr`
    /// recursively would be expensive.
    pub fn virtual_environment(&self) -> Option<&SystemPath> {
        self.last_usable_python_environment()
            .filter(|environment| environment.is_virtual())
            .map(|environment| &**environment.sys_prefix())
    }
}

/// A failed environment selection that retains the previous environment for watching and recovery.
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize)]
pub struct PythonEnvironmentError {
    pub message: Box<str>,
    pub last_usable: Option<PythonEnvironment>,
}

impl fmt::Display for PythonEnvironmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for PythonEnvironmentError {}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;
    use crate::db::TestProgramDb;
    use crate::db::tests::TestDbBuilder;

    #[test]
    fn creation_computations_survive_an_unwind_while_a_program_is_chosen() {
        let db = TestDbBuilder::new().build().unwrap();
        let reading = db.program().with_creation(&db, Some(CreationReading::Lazy));
        let computation = ReadingGuard::enter(&db, reading);

        let unwound = catch_unwind(AssertUnwindSafe(|| {
            chosen_program(&db, || panic!("cancelled while choosing a program"))
        }));
        assert!(unwound.is_err());

        // the creation computation is still under way, so the ordinary reading is out of reach
        let reached = catch_unwind(assert_outside_creation_reading);
        assert_eq!(reached.is_err(), cfg!(debug_assertions));

        drop(computation);
        assert_outside_creation_reading();
    }
}
