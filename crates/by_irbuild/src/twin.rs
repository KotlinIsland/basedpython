//! the python a module's interpreted definitions come from
//!
//! a compiled module holds its own program as python too, which runs when the module is imported:
//! module-level code, and every definition no native one stands in for. it is the python the
//! interpreted build runs, which the transpiler decides by what the rest of the project says as
//! well as by the module's own text: `Box[int](1)` is written by what `Box` is where it is
//! declared. so it is transpiled out of the database the module is lowered from, and the same
//! transpile answers what the lowering asks of the interpreted build

use std::cell::{Cell, OnceCell};
use std::panic::AssertUnwindSafe;

use by_ir::function::Untranspiled;
use by_stage::project::Rebuilder;
use by_transforms::columns::Columns;
use ruff_db::files::{File, system_path_to_file};
use ruff_db::panic::PanicActivity;
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{ModModule, PythonVersion, Stmt};
use ruff_python_parser::Parsed;
use ty_project::{Db as _, ProjectDatabase, TestDb, catch_panic};
use ty_python_semantic::SemanticModel;

/// the database a module is lowered from, and how its project is read a second time
///
/// the transpiler reads the types of a module it has rewritten, such as one that declares an
/// `enum class`, out of a second database of the project that holds the rewritten text — see
/// [`by_transforms::RebuildProject`]
#[derive(Clone, Copy)]
pub struct Database<'a> {
    pub(crate) db: &'a dyn ty_python_semantic::Db,
    project: Project<'a>,
}

#[derive(Clone, Copy)]
enum Project<'a> {
    /// the project of a database that can be built again from what it holds
    Held(&'a ProjectDatabase),
    /// a project only the caller can build again
    Rebuilt(by_transforms::RebuildProject<'a>),
    /// no project around the module, or none that can be built again
    Unknown,
}

impl<'a> Database<'a> {
    /// `db`, whose project `rebuild` builds again
    pub fn rebuilt_by(
        db: &'a dyn ty_python_semantic::Db,
        rebuild: by_transforms::RebuildProject<'a>,
    ) -> Self {
        Self {
            db,
            project: Project::Rebuilt(rebuild),
        }
    }

    fn rebuild(self) -> Option<Box<dyn ty_python_semantic::Db>> {
        match self.project {
            Project::Held(db) => {
                let project = db.project();
                let rebuilder = Rebuilder::new(
                    project.metadata(db).clone(),
                    project.root(db).to_path_buf(),
                    Vec::new(),
                );
                Some(rebuilder.rebuild())
            }
            Project::Rebuilt(rebuild) => rebuild(),
            Project::Unknown => None,
        }
    }

    /// the version the module `model` reads is transpiled for: the one its project is analysed
    /// at, which a caller building for an interpreter sets to that interpreter's
    ///
    /// a script can be analysed at a version of its own, which is not the one that imports it
    pub(crate) fn target_version(self, model: &SemanticModel<'_>) -> PythonVersion {
        match self.project {
            Project::Held(db) => db.project().program(db).python_version(db),
            Project::Rebuilt(_) | Project::Unknown => model.program_file().python_version(self.db),
        }
    }
}

impl<'a> From<&'a ProjectDatabase> for Database<'a> {
    fn from(db: &'a ProjectDatabase) -> Self {
        Self {
            db,
            project: Project::Held(db),
        }
    }
}

impl<'a> From<&'a TestDb> for Database<'a> {
    fn from(db: &'a TestDb) -> Self {
        Self::from(db as &dyn ty_python_semantic::Db)
    }
}

impl<'a> From<&'a dyn ty_python_semantic::Db> for Database<'a> {
    fn from(db: &'a dyn ty_python_semantic::Db) -> Self {
        Self {
            db,
            project: Project::Unknown,
        }
    }
}

/// the python of a module
pub(crate) struct Twin {
    pub(crate) python: String,
    /// where each line and column of it comes from, unless the module is a stub
    pub(crate) origins: Option<(Vec<Option<u32>>, Columns)>,
    parsed: OnceCell<Option<Parsed<ModModule>>>,
}

impl Twin {
    /// the syntax tree of the python, where it parses
    pub(crate) fn parsed(&self) -> Option<&Parsed<ModModule>> {
        self.parsed
            .get_or_init(|| ruff_python_parser::parse_module(&self.python).ok())
            .as_ref()
    }

    /// `python`, as though it were what a module is written as
    #[cfg(test)]
    pub(crate) fn holding(python: &str) -> Self {
        Self {
            python: python.to_owned(),
            origins: None,
            parsed: OnceCell::new(),
        }
    }

    /// the python of the module `model` reads, whose statements are `suite`, transpiled for
    /// `target` as `config` says
    pub(crate) fn of(
        database: Database<'_>,
        model: &SemanticModel<'_>,
        suite: &[Stmt],
        config: &by_transforms::Config,
        target: PythonVersion,
    ) -> Result<Self, Untranspiled> {
        let Database { db, .. } = database;
        let file = model.file();
        let config = by_transforms::Config {
            min_version: target,
            // a compiled function reads the module's globals by name, and a deferred `from`
            // import is in them only once something has read it
            defer_from_imports: false,
            // the interpreted build puts what every module of the program reads as a type in the
            // files holding the helpers that ask. a module lowered by itself says what it reads,
            // and the table they all ask is one per process
            told_in_module: true,
            ..config.clone()
        };
        // the interpreted build writes a stub for the checkers that read it and never runs it,
        // so there is no program of its to be the same as
        if file.is_stub(db) {
            let source = ruff_db::source::source_text(db, file);
            return match by_transforms::transpile_analysed_at(source.as_str(), &config, target) {
                Ok(python) => Ok(Self {
                    python,
                    origins: None,
                    parsed: OnceCell::new(),
                }),
                Err(message) => Err(Untranspiled {
                    message,
                    range: None,
                }),
            };
        }
        // the transpile asks for the project again only where it rewrites the module before it
        // reads the types in it, and reads the module on its own where it is given none
        let alone = Cell::new(false);
        let rebuild = || {
            let rebuilt = database
                .rebuild()
                .filter(|rebuilt| holds(&**rebuilt, db, file));
            alone.set(rebuilt.is_none());
            rebuilt
        };
        let transpile =
            || by_transforms::transpile_typed_with_report(db, file, &config, Some(&rebuild));
        let transpiled = match database.project {
            Project::Held(project) => catch_panic(
                project,
                file,
                PanicActivity::Transpiling,
                AssertUnwindSafe(transpile),
            )
            .map_err(|panic| Untranspiled {
                message: panic.concise_message().to_string(),
                range: None,
            })?,
            Project::Rebuilt(_) | Project::Unknown => transpile(),
        };
        let report = transpiled.map_err(|error| Untranspiled {
            message: error.message,
            range: error
                .by_range
                .map(|range| (range.start().to_u32(), range.end().to_u32())),
        })?;
        let (python, lines, columns) = (report.python, report.line_map, report.columns);
        if alone.get() && imports_beyond_the_standard_library(model, suite) {
            return Err(Untranspiled {
                message: "the module is rewritten before its types are read, and the project it \
                          imports from could not be read again for the text it is rewritten to"
                    .to_owned(),
                range: None,
            });
        }
        Ok(Self {
            python,
            origins: Some((lines, columns)),
            parsed: OnceCell::new(),
        })
    }
}

/// whether `rebuilt`, a second database of the project of `db`, holds `file`
fn holds(
    rebuilt: &dyn ty_python_semantic::Db,
    db: &dyn ty_python_semantic::Db,
    file: File,
) -> bool {
    file.path(db)
        .as_system_path()
        .is_some_and(|path| system_path_to_file(rebuilt, path).is_ok())
}

/// whether the module imports one a module standing alone does not see
fn imports_beyond_the_standard_library(model: &SemanticModel<'_>, suite: &[Stmt]) -> bool {
    struct Imports<'a, 'db> {
        model: &'a SemanticModel<'db>,
        found: bool,
    }
    impl Imports<'_, '_> {
        fn import(&mut self, module: Option<&str>, level: u32) {
            let db = self.model.db();
            self.found |= self
                .model
                .resolve_module(module, level)
                .is_some_and(|module| {
                    module
                        .file(db)
                        .is_none_or(|file| !file.path(db).is_vendored_path())
                });
        }
    }
    impl<'a> Visitor<'a> for Imports<'_, '_> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::Import(node) => {
                    for alias in &node.names {
                        self.import(Some(alias.name.as_str()), 0);
                    }
                }
                Stmt::ImportFrom(node) => {
                    self.import(node.module.as_deref(), node.level);
                }
                _ => walk_stmt(self, stmt),
            }
        }
    }
    let mut imports = Imports {
        model,
        found: false,
    };
    imports.visit_body(suite);
    imports.found
}
