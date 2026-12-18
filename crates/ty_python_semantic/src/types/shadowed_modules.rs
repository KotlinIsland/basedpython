//! `shadowed-first-party-module`: a module `by check` resolves to another module than python
//! imports from the tree `by build` lays the project out in
//!
//! which names those are is decided once for the module roots, by the computation the build
//! refuses a project with ([`ty_module_resolver::shadowed_modules`]), over the tree the build
//! would lay the project's files out in ([`PredictedTree`]). each file asks only whether it is
//! one of the modules such a name is reported in. a name a file imports is asked about at its
//! import ([`ty_module_resolver::shadowed_imports`]): the build refuses one it leaves out or lays
//! out under another name, which the built program cannot import
//!
//! `unshippable-first-party-module` asks the same of a wheel of a project packaged with
//! `basedpython.build`, over the tree a wheel installs ([`WheelTree`]): a name its packages provide
//! that python, importing the installed wheel, takes otherwise than `by check`, and a name a module
//! it ships imports that it does not ship

use ruff_db::files::system_path_to_file;
use ruff_db::parsed::parsed_module;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{
    BuildInput, DistributionName, MIRROR_IMPORT_RULE, ModuleName, PredictedTree, PythonSearch,
    ResolverEnvironment, SCRIPT_IMPORT_RULE, ShadowedModule, Started, WHEEL_IMPORT_RULE, WheelTree,
    imported_names, left_out_by_the_build, packaging_roots, program_imports, script_head,
    shadowed_imports, shadowed_modules, started_either_way,
};
use ty_python_core::{ProgramFile, global_scope};

use crate::Db;
use crate::lint::LintId;
use crate::lint::LintMetadata;
use crate::suppression::suppressions;
use crate::types::ProgramEnvironment;
use crate::types::context::InferContext;
use crate::types::diagnostic::{
    SHADOWED_FIRST_PARTY_MODULE, TypeCheckDiagnostics, UNSHIPPABLE_FIRST_PARTY_MODULE,
};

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
        PythonSearch::Mirror {
            head: project_root,
            started: Started::Module,
        },
        &leaves_out,
    );
    started_either_way(|started| {
        shadowed_modules(
            db,
            resolver_environment,
            project_root,
            PythonSearch::Mirror {
                head: project_root,
                started,
            },
            &tree,
        )
    })
}

/// every name `file` imports that `by check` resolves to another module than python would import
/// from the mirror the build lays the project out in, each with the first import of it, or of a
/// module below it, in the file
///
/// a script, a file python runs with its own directory at the head of `sys.path`
/// ([`script_head`]), is asked about with that directory at the head, for every name the program
/// it runs imports ([`program_imports`]), each at the import of the script it is imported through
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
    let script = script_of(db, file);
    let head = script.or(project_root);
    let tree = PredictedTree::new(
        db,
        resolver_environment,
        project_root,
        PythonSearch::Mirror {
            head,
            started: Started::Module,
        },
        &leaves_out,
    );
    let imports = if script.is_some() {
        program_imports(db, resolver_environment, file.file(db))
    } else {
        imported_names(db, resolver_environment, file.file(db))
    };
    let walk = |started| {
        shadowed_imports(
            db,
            resolver_environment,
            project_root,
            PythonSearch::Mirror { head, started },
            &tree,
            imports.iter().map(|(name, _)| name.clone()),
        )
    };
    let found = if script.is_some() {
        walk(Started::Script)
    } else {
        started_either_way(walk)
    };
    found
        .into_iter()
        .filter_map(|module| {
            let (_, range) = imports
                .iter()
                .find(|(name, _)| name.starts_with(module.name()))?;
            Some((module, *range))
        })
        .collect()
}

/// the directory python puts at the head of `sys.path` running the project file `file`, where it
/// runs only as a script ([`script_head`])
fn script_of<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Option<&'db SystemPath> {
    let project_root = db.project_root()?;
    let path = file.file(db).path(db).as_system_path()?;
    if !path.starts_with(project_root) {
        return None;
    }
    script_head(db, file.resolver_environment(db), path)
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
    let imported = shadowed_imports_of(db, file);
    report(
        db,
        file,
        diagnostics,
        &Report {
            lint: &SHADOWED_FIRST_PARTY_MODULE,
            shadowed,
            imported,
            once: "once the project is built",
            laid_out: "once `by build` or `by run` lays the project out",
            rule: MIRROR_IMPORT_RULE,
            import_rule: if script_of(db, file).is_some() {
                SCRIPT_IMPORT_RULE
            } else {
                MIRROR_IMPORT_RULE
            },
        },
    );
}

/// the packaging roots of a wheel of the project, `None` for a project basedpython does not package
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn wheel_roots<'db>(
    db: &'db dyn Db,
    resolver_environment: ResolverEnvironment<'db>,
) -> Option<Box<[SystemPathBuf]>> {
    let project_root = db.project_root()?;
    if !db.packaged_as_wheel() {
        return None;
    }
    // a source root's modules are the checker's, not the wheel's
    let first_party = resolver_environment
        .search_paths(db)
        .project_first_party_roots()
        .map(SystemPath::to_path_buf);
    Some(packaging_roots(first_party, project_root).into_boxed_slice())
}

/// every module name `by check` resolves to another module than python would import from the
/// installed wheel of the project, or that python would find nothing of there, in name order
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn unshippable_first_party_modules<'db>(
    db: &'db dyn Db,
    resolver_environment: ResolverEnvironment<'db>,
) -> Box<[ShadowedModule]> {
    let (Some(roots), Some(project_root)) =
        (wheel_roots(db, resolver_environment), db.project_root())
    else {
        return Box::default();
    };
    let leaves_out = |path: &SystemPath, input: BuildInput| {
        left_out_by_the_build(db, project_root, path, input) || db.leaves_out_of_build(path, input)
    };
    let distribution = db
        .project_distribution()
        .map(|name| DistributionName::new(&name));
    let tree = WheelTree::new(
        db,
        resolver_environment,
        project_root,
        roots,
        distribution.as_ref(),
        &leaves_out,
    );
    shadowed_modules(
        db,
        resolver_environment,
        Some(project_root),
        tree.search(),
        &tree,
    )
}

/// every name `file`, a module the wheel ships, imports that `by check` resolves to another module
/// than python would import from the installed wheel, or that the wheel does not ship, each with
/// the first import of it, or of a module below it, in the file. none for a file it does not ship
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn unshippable_imports_of<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> Box<[(ShadowedModule, TextRange)]> {
    let resolver_environment = file.resolver_environment(db);
    let (Some(roots), Some(project_root)) =
        (wheel_roots(db, resolver_environment), db.project_root())
    else {
        return Box::default();
    };
    let leaves_out = |path: &SystemPath, input: BuildInput| {
        left_out_by_the_build(db, project_root, path, input) || db.leaves_out_of_build(path, input)
    };
    let distribution = db
        .project_distribution()
        .map(|name| DistributionName::new(&name));
    let tree = WheelTree::new(
        db,
        resolver_environment,
        project_root,
        roots,
        distribution.as_ref(),
        &leaves_out,
    );
    let Some(path) = file.file(db).path(db).as_system_path() else {
        return Box::default();
    };
    if !tree.ships(db, path) {
        return Box::default();
    }
    let imports = imported_names(db, resolver_environment, file.file(db));
    shadowed_imports(
        db,
        resolver_environment,
        Some(project_root),
        tree.search(),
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

pub(crate) fn report_unshippable_module(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    let source_file = file.file(db);
    if db
        .rule_selection(source_file)
        .get(LintId::of(&UNSHIPPABLE_FIRST_PARTY_MODULE))
        .is_none()
    {
        return;
    }
    let shadowed = unshippable_first_party_modules(db, file.resolver_environment(db));
    let imported = unshippable_imports_of(db, file);
    report(
        db,
        file,
        diagnostics,
        &Report {
            lint: &UNSHIPPABLE_FIRST_PARTY_MODULE,
            shadowed,
            imported,
            once: "once the project is installed from its wheel",
            laid_out: "once a wheel of the project is installed",
            rule: WHEEL_IMPORT_RULE,
            import_rule: WHEEL_IMPORT_RULE,
        },
    );
}

/// what a file is told of the names of one rule
struct Report<'a> {
    lint: &'static LintMetadata,
    /// the names the project provides that python takes otherwise than `by check`
    shadowed: &'a [ShadowedModule],
    /// the names the file imports that python takes otherwise than `by check`, with where
    imported: &'a [(ShadowedModule, TextRange)],
    /// when the module resolves to another module, as a clause
    once: &'static str,
    /// when python imports it, as a clause
    laid_out: &'static str,
    /// how python searches for a name the project provides, as a clause
    rule: &'static str,
    /// how python searches for a name the file imports, as a clause
    import_rule: &'static str,
}

/// where in `file` a name is reported, of `shadowed`, the names the project provides that python
/// takes otherwise than `by check`, and `imported`, the names the file imports that it does, with
/// whether at an import, in the order they are reported
fn sites<'a>(
    db: &dyn Db,
    file: ProgramFile<'_>,
    shadowed: &'a [ShadowedModule],
    imported: &'a [(ShadowedModule, TextRange)],
) -> Vec<(&'a ShadowedModule, TextRange, bool)> {
    let source_file = file.file(db);
    let reported: Vec<&ShadowedModule> = shadowed
        .iter()
        .filter(|module| {
            reported_files(db, module).into_iter().any(|reported| {
                system_path_to_file(db, reported).is_ok_and(|reported| reported == source_file)
            })
        })
        .collect();
    if reported.is_empty() && imported.is_empty() {
        return Vec::new();
    }

    let parsed = parsed_module(db, file.python_file(db)).load(db);
    // the module has no place in itself that stands for it; the start of its first statement
    // stands for it, as it does for a member a stub declares and the module lacks
    let range = parsed
        .suite()
        .first()
        .map_or_else(TextRange::default, |first| TextRange::empty(first.start()));
    let at_module = reported.into_iter().map(|module| (module, range, false));
    // a name the project provides twice is reported in the module that shadows it, as above, and
    // at each import of it where no file checked carries it, as none does a module of an extra
    // search path outside the project
    let at_import = imported
        .iter()
        .filter(|(module, _)| {
            !shadowed.iter().any(|other| {
                other.name() == module.name()
                    && reported_files(db, other).into_iter().any(|reported| {
                        system_path_to_file(db, reported)
                            .is_ok_and(|reported| db.should_check_file(reported))
                    })
            })
        })
        .map(|(module, range)| (module, *range, true));
    at_module.chain(at_import).collect()
}

fn report(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
    report: &Report<'_>,
) {
    let sites = sites(db, file, report.shadowed, report.imported);
    if sites.is_empty() {
        return;
    }
    let source_file = file.file(db);
    let env = ProgramEnvironment::from_file(file);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let context = InferContext::new(db, &env, global_scope(db, file), source_file, file, &parsed);
    for (module, range, at_import) in sites {
        // an import ty takes for unreachable can still run, and `by build` and `by run` refuse
        // what it imports there too: they leave out only an import of `if TYPE_CHECKING:`
        let Some(builder) = context.report_lint_in_any_code(report.lint, range) else {
            continue;
        };
        let name = module.name();
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Module `{name}` {} {}",
            module.wrong(),
            report.once
        ));
        diagnostic.info(module.checked().describe(&format!("`{name}`")));
        diagnostic.info(format_args!(
            "{}, {}",
            report.laid_out,
            module.imported().describe(name)
        ));
        diagnostic.info(module.rule(if at_import {
            report.import_rule
        } else {
            report.rule
        }));
    }
    diagnostics.extend(&context.finish().diagnostics);
}

/// basedpython: each module name `by check` reports in `file` as `shadowed-first-party-module`, or
/// as `unshippable-first-party-module` where `wheel`, whatever the rule's severity, with whether a
/// suppression comment of the file suppresses the report there
///
/// `by build` and `by run` refuse a name such a rule reports whether or not the rule is enabled,
/// but not one each report of which a comment suppresses: that is the checker's verdict on it
pub fn suppressed_reports(
    db: &dyn Db,
    file: ProgramFile<'_>,
    wheel: bool,
) -> Vec<(ModuleName, bool)> {
    let resolver_environment = file.resolver_environment(db);
    let (lint, shadowed, imported) = if wheel {
        (
            &UNSHIPPABLE_FIRST_PARTY_MODULE,
            unshippable_first_party_modules(db, resolver_environment),
            unshippable_imports_of(db, file),
        )
    } else {
        (
            &SHADOWED_FIRST_PARTY_MODULE,
            shadowed_first_party_modules(db, resolver_environment),
            shadowed_imports_of(db, file),
        )
    };
    let sites = sites(db, file, shadowed, imported);
    if sites.is_empty() {
        return Vec::new();
    }
    let suppressions = suppressions(db, file.python_file(db));
    sites
        .into_iter()
        .map(|(module, range, _)| {
            let suppressed = suppressions
                .find_suppression(range, LintId::of(lint))
                .is_some();
            (module.name().clone(), suppressed)
        })
        .collect()
}
