//! the url configurations a middleware may give a request
//!
//! django reverses a name under `ROOT_URLCONF` unless something gave the
//! request a url configuration of its own: `request.urlconf = …`, which the
//! handler takes up once the middleware have run, or `set_urlconf(…)`. the
//! project's own files are read for that with every other override. a
//! middleware is the code of another package django runs around every request,
//! so the code of each one `MIDDLEWARE` names is read the same way: the module
//! it is named in, the modules of the classes it inherits from, and every
//! module those import, on through their imports
//!
//! three kinds of module are not read. one of the project is read already, with
//! the rest of the project. one of the standard library knows nothing of
//! django. and django's own are what is modelled here rather than read: its
//! handler is what takes `request.urlconf` up, and nothing else in it gives a
//! request a url configuration

use compact_str::CompactString;
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::Stmt;
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use rustc_hash::FxHashSet;
use ty_module_resolver::{
    ImportingFile, ModuleName, SearchPath, file_to_module, resolve_module, resolve_real_module,
};
use ty_project::{Db, Project};
use ty_python_semantic::SemanticModel;
use ty_python_semantic::types::ide_support::class_lineage;

use super::settings::{MIDDLEWARE_SETTING, Overrides, SET_URLCONF, Settings, overrides_in_file};

/// the modules a middleware of the project gives a request for its url
/// configuration, or `None` where one of them may give it one that isn't named
///
/// `settings` are the modules django may be run under. a `MIDDLEWARE` that
/// isn't written out, a middleware that can't be found and a module one of them
/// imports that can't be found are each code that was not read
pub(super) fn urlconfs(
    db: &dyn Db,
    project: Project,
    settings: &[File],
    overrides: &Overrides,
) -> Option<Vec<CompactString>> {
    // a test that runs under middleware of its own runs under ones not read here
    if overrides.middleware {
        return None;
    }

    let mut code = Code {
        db,
        project,
        read: FxHashSet::default(),
        unread: Vec::new(),
        urlconfs: Vec::new(),
    };
    let mut reader = Settings::new(db);

    for module in settings.iter().chain(&overrides.settings_modules).copied() {
        let (_, entries) = reader.named_list(module, MIDDLEWARE_SETTING)?;
        for (file, entry) in entries {
            for middleware in reader.strings(file, &entry)? {
                if code.middleware(module, &middleware).is_none() {
                    tracing::debug!(
                        "no route is checked: the code of the middleware `{middleware}` can't be found"
                    );
                    return None;
                }
            }
        }
    }
    code.read_all()?;
    tracing::debug!(
        "read {} modules for the url configurations the middleware may give a request",
        code.read.len()
    );

    Some(code.urlconfs)
}

/// the modules the middleware run, read as they are found
struct Code<'db> {
    db: &'db dyn Db,
    project: Project,
    read: FxHashSet<File>,
    unread: Vec<File>,
    urlconfs: Vec<CompactString>,
}

/// where a module's code is
enum Runs {
    /// in a file that is read
    File(File),
    /// nowhere that gives a request a url configuration: django's own, the
    /// standard library's, or a package without a file of its own
    Apart,
}

impl Code<'_> {
    /// take in the middleware `MIDDLEWARE` names as `path`: `package.module.Class`
    fn middleware(&mut self, settings: File, path: &str) -> Option<()> {
        let (module, name) = path.rsplit_once('.')?;
        let module = ModuleName::new(module)?;

        let Runs::File(file) = self.runs(settings, &module)? else {
            return Some(());
        };
        self.unread.push(file);

        // a class runs what it inherits, and a module of the project is not read
        // for what it imports, so a base one of them hands on is found here
        let model = SemanticModel::new(self.db, self.db.program_file(settings));
        let middleware = model
            .module_completions(&module)
            .into_iter()
            .find(|member| member.name == name)?
            .ty?;
        let Some(lineage) = class_lineage(self.db, middleware) else {
            return Some(());
        };
        if !lineage.complete {
            return None;
        }
        for class in lineage.classes {
            let defined = file_to_module(self.db, class.file)?;
            if let Runs::File(file) = self.runs(settings, defined.name(self.db))? {
                self.unread.push(file);
            }
        }

        Some(())
    }

    /// where the code of `module`, as `importing` names it, is, or `None` where
    /// it can't be found
    fn runs(&self, importing: File, module: &ModuleName) -> Option<Runs> {
        // the package `set_urlconf()` is defined in
        if SET_URLCONF.0.split('.').next() == module.components().next() {
            return Some(Runs::Apart);
        }

        let importing = ImportingFile::File(
            importing,
            self.db
                .program_file(importing)
                .resolver_environment(self.db),
        );
        if resolve_module(self.db, importing, module)
            .and_then(|module| module.search_path(self.db))
            .is_some_and(SearchPath::is_standard_library)
        {
            return Some(Runs::Apart);
        }

        Some(
            resolve_real_module(self.db, importing, module)?
                .file(self.db)
                .map_or(Runs::Apart, Runs::File),
        )
    }

    /// read every module found so far, and every module they import
    fn read_all(&mut self) -> Option<()> {
        while let Some(file) = self.unread.pop() {
            if !self.read.insert(file) {
                continue;
            }
            let own = self.project.source_files(self.db).contains(file);
            if !own {
                let found = overrides_in_file(self.db, file);
                if found.urlconf_unknown {
                    tracing::debug!(
                        "no route is checked: `{}`, which a middleware runs, may give a request a url configuration",
                        file.path(self.db)
                    );
                    return None;
                }
                self.urlconfs.extend(found.urlconfs.iter().cloned());
            }

            let imports = imports(self.db, file);
            if imports.unnamed {
                tracing::debug!(
                    "no route is checked: `{}`, which a middleware runs, imports a module that can't be named",
                    file.path(self.db)
                );
                return None;
            }
            for import in &imports.modules {
                let next = match self.runs(file, &import.module) {
                    Some(Runs::File(next)) => next,
                    Some(Runs::Apart) => continue,
                    // `from package import name` names a module only where there is one
                    None if import.optional => continue,
                    None => {
                        tracing::debug!(
                            "no route is checked: `{}`, which a middleware runs, imports `{}`, which can't be found",
                            file.path(self.db),
                            import.module
                        );
                        return None;
                    }
                };
                // the project's own modules are read with the project, and what
                // they import is not a middleware's code
                if !self.project.source_files(self.db).contains(next) {
                    self.unread.push(next);
                }
            }
        }

        Some(())
    }
}

/// a module an import statement names
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct Import {
    module: ModuleName,
    /// whether it is the `name` of a `from module import name`, which is a
    /// module or an attribute of one
    optional: bool,
}

/// what a module imports
#[derive(Debug, Clone, Default, PartialEq, Eq, get_size2::GetSize)]
struct Imports {
    modules: Box<[Import]>,
    /// whether a relative import names a module that can't be worked out
    unnamed: bool,
}

/// every module an import statement anywhere in `file` names, the packages
/// each is in among them
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn imports(db: &dyn Db, file: File) -> Imports {
    struct Collector<'db> {
        db: &'db dyn Db,
        importing: ImportingFile<'db>,
        found: Vec<Import>,
        unnamed: bool,
    }

    impl Collector<'_> {
        fn add(&mut self, module: ModuleName, optional: bool) {
            let import = Import { module, optional };
            if !self.found.contains(&import) {
                self.found.push(import);
            }
        }

        /// `module`, and every package it is in, each of which python runs
        fn all(&mut self, module: &ModuleName) {
            for package in module.ancestors() {
                self.add(package, false);
            }
        }
    }

    impl<'ast> Visitor<'ast> for Collector<'_> {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            match stmt {
                Stmt::Import(import) => {
                    for alias in &import.names {
                        if let Some(module) = ModuleName::new(&alias.name) {
                            self.all(&module);
                        }
                    }
                }
                Stmt::ImportFrom(import) => {
                    match ModuleName::from_import_statement(self.db, self.importing, import) {
                        Ok(module) => {
                            self.all(&module);
                            for alias in &import.names {
                                if let Some(name) = ModuleName::new(&alias.name) {
                                    let mut submodule = module.clone();
                                    submodule.extend(&name);
                                    self.add(submodule, true);
                                }
                            }
                        }
                        Err(_) => self.unnamed = true,
                    }
                }
                _ => {}
            }
            walk_stmt(self, stmt);
        }
    }

    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let mut collector = Collector {
        db,
        importing: ImportingFile::File(file, program_file.resolver_environment(db)),
        found: Vec::new(),
        unnamed: false,
    };
    collector.visit_body(parsed.suite());

    Imports {
        modules: collector.found.into_boxed_slice(),
        unnamed: collector.unnamed,
    }
}
