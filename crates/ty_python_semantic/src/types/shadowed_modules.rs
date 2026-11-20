//! `shadowed-first-party-module`: a module `by check` resolves to another module than python
//! imports from the tree `by build` lays the project out in
//!
//! which names those are is decided once for the module roots, by the computation the build
//! refuses a project with ([`ty_module_resolver::shadowed_modules`]), over the tree the build
//! would lay the project's files out in ([`PredictedTree`]). each file asks only whether it is
//! one of the modules such a name is reported in

use ruff_db::files::system_path_to_file;
use ruff_db::parsed::parsed_module;
use ruff_db::system::SystemPath;
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{
    BuildInput, IMPORT_RULE, PredictedTree, ResolverEnvironment, ShadowedModule,
    left_out_by_the_build, shadowed_modules,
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
    let tree = PredictedTree::new(db, resolver_environment, project_root, &leaves_out);
    shadowed_modules(db, resolver_environment, project_root, &tree)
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
    let mut reported = shadowed
        .iter()
        .filter(|module| {
            reported_files(db, module).into_iter().any(|reported| {
                system_path_to_file(db, reported).is_ok_and(|reported| reported == source_file)
            })
        })
        .peekable();
    if reported.peek().is_none() {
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
    for module in reported {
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
        diagnostic.info(IMPORT_RULE);
    }
    diagnostics.extend(&context.finish());
}
