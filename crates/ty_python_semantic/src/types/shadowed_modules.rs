//! `shadowed-first-party-module`: a module `by check` resolves to another module than python
//! imports from the tree `by build` lays the project out in
//!
//! which names those are is decided once for the module roots, by the computation the build
//! refuses a project with ([`ty_module_resolver::shadowed_modules`]), over the tree the build
//! would lay the project's files out in ([`PredictedTree`]). each file asks only whether it is
//! one of the modules such a name is reported in. a name a file imports is asked about at its
//! import ([`ty_module_resolver::shadowed_imports`]): the build refuses one it leaves out or lays
//! out under another name, which the built program cannot import

use ruff_db::files::system_path_to_file;
use ruff_db::parsed::parsed_module;
use ruff_db::system::SystemPath;
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{
    BuildInput, MIRROR_IMPORT_RULE, PredictedTree, PythonSearch, ResolverEnvironment,
    ShadowedModule, imported_names, left_out_by_the_build, shadowed_imports, shadowed_modules,
};
use ty_python_core::{ProgramFile, global_scope};

use crate::Db;
use crate::lint::LintId;
use crate::types::ProgramEnvironment;
use crate::types::context::InferContext;
use crate::types::diagnostic::{SHADOWED_FIRST_PARTY_MODULE, TypeCheckDiagnostics};

/// every module name `by check` resolves to another module than python would import from the
/// tree the build lays the project out in, in name order
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn shadowed_first_party_modules<'db>(
    db: &'db dyn Db,
    resolver_environment: ResolverEnvironment<'db>,
) -> Box<[ShadowedModule]> {
    let project_root = db.project_root();
    let leaves_out = |path: &SystemPath, input: BuildInput| {
        project_root.is_some_and(|root| left_out_by_the_build(db, root, path, input))
            || db.leaves_out_of_build(path, input)
    };
    let tree = PredictedTree::new(
        db,
        resolver_environment,
        project_root,
        PythonSearch::Mirror { head: project_root },
        &leaves_out,
    );
    shadowed_modules(
        db,
        resolver_environment,
        project_root,
        PythonSearch::Mirror { head: project_root },
        &tree,
    )
}

/// every name `file` imports that `by check` resolves to another module than python would import
/// from the mirror the build lays the project out in, each with the first import of it, or of a
/// module below it, in the file
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn shadowed_imports_of<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Box<[(ShadowedModule, TextRange)]> {
    let resolver_environment = file.resolver_environment(db);
    let project_root = db.project_root();
    let leaves_out = |path: &SystemPath, input: BuildInput| {
        project_root.is_some_and(|root| left_out_by_the_build(db, root, path, input))
            || db.leaves_out_of_build(path, input)
    };
    let tree = PredictedTree::new(
        db,
        resolver_environment,
        project_root,
        PythonSearch::Mirror { head: project_root },
        &leaves_out,
    );
    let imports = imported_names(db, resolver_environment, file.file(db));
    shadowed_imports(
        db,
        resolver_environment,
        project_root,
        PythonSearch::Mirror { head: project_root },
        &tree,
        imports.iter().map(|(name, _)| name.clone()),
    )
    .into_iter()
    .filter_map(|module| {
        let (_, range) = imports
            .iter()
            .find(|(name, _)| name.starts_with(module.name()))?;
        Some((module, *range))
    })
    .collect()
}

/// the files `module` is reported in: each file python imports in place of what `by check`
/// resolves that is a source of the project, or else the module file `by check` resolves it to
fn reported_files<'a>(db: &dyn Db, module: &'a ShadowedModule) -> Vec<&'a SystemPath> {
    let imported: Vec<&SystemPath> = module
        .imported_files()
        .into_iter()
        .filter(|file| system_path_to_file(db, file).is_ok_and(|file| db.is_project_source(file)))
        .collect();
    if imported.is_empty() {
        module.checked_file().into_iter().collect()
    } else {
        imported
    }
}

pub(crate) fn report_shadowed_module(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    let source_file = file.file(db);
    if db
        .rule_selection(source_file)
        .get(LintId::of(&SHADOWED_FIRST_PARTY_MODULE))
        .is_none()
    {
        return;
    }
    let shadowed = shadowed_first_party_modules(db, file.resolver_environment(db));
    let reported: Vec<&ShadowedModule> = shadowed
        .iter()
        .filter(|module| {
            reported_files(db, module).into_iter().any(|reported| {
                system_path_to_file(db, reported).is_ok_and(|reported| reported == source_file)
            })
        })
        .collect();
    let imported = shadowed_imports_of(db, file);
    if reported.is_empty() && imported.is_empty() {
        return;
    }

    let env = ProgramEnvironment::from_file(file);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    // the module has no place in itself that stands for it; the start of its first statement
    // stands for it, as it does for a member a stub declares and the module lacks
    let range = parsed
        .suite()
        .first()
        .map_or_else(TextRange::default, |first| TextRange::empty(first.start()));
    let context = InferContext::new(db, &env, global_scope(db, file), source_file, file, &parsed);
    let at_module = reported.into_iter().map(|module| (module, range));
    // a name the project provides twice is reported in the module that shadows it, as above
    let at_import = imported
        .iter()
        .filter(|(module, _)| !shadowed.iter().any(|other| other.name() == module.name()))
        .map(|(module, range)| (module, *range));
    for (module, range) in at_module.chain(at_import) {
        let Some(builder) = context.report_lint(&SHADOWED_FIRST_PARTY_MODULE, range) else {
            continue;
        };
        let name = module.name();
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Module `{name}` resolves to another module once the project is built"
        ));
        diagnostic.info(module.checked().describe(&format!("`{name}`")));
        diagnostic.info(format_args!(
            "once `by build` or `by run` lays the project out, {}",
            module.imported().describe(name)
        ));
        diagnostic.info(MIRROR_IMPORT_RULE);
    }
    diagnostics.extend(&context.finish());
}
