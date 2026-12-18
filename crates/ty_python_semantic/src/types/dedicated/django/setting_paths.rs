//! `invalid-setting-value`: a dotted path of the settings module, which django imports, that
//! names nothing python can import
//!
//! ```py
//! # mysite/settings.py
//! MIDDLEWARE = ["mysite.middleware.Timnig"]
//! ```
//!
//! makes django raise `ImportError` as it builds its request handler. a path is checked where the
//! settings module certainly holds it once it has run ([`setting_paths`]), at the expression that
//! makes it, and resolved as django imports it ([`resolve`])

use ruff_db::parsed::parsed_module;
use ty_module_resolver::ImportingFile;
use ty_python_core::{ProgramFile, global_scope};

use crate::Db;
use crate::django_registry::setting_paths::{Resolution, SettingPath, resolve, setting_paths};
use crate::lint::LintId;
use crate::types::ProgramEnvironment;
use crate::types::context::InferContext;
use crate::types::diagnostic::{INVALID_SETTING_VALUE, TypeCheckDiagnostics};

/// reports each path of the project's settings module that django imports and that names nothing
/// python can import, at the expression of `file`'s that makes it
pub(in crate::types) fn report_unimportable_setting_paths(
    db: &dyn Db,
    file: ProgramFile<'_>,
    diagnostics: &mut TypeCheckDiagnostics,
) {
    let source_file = file.file(db);
    if db
        .rule_selection(source_file)
        .get(LintId::of(&INVALID_SETTING_VALUE))
        .is_none()
    {
        return;
    }
    let Some(settings) = db.django_settings_file() else {
        return;
    };
    let paths: Vec<&SettingPath> = setting_paths(db, settings)
        .iter()
        .filter(|path| path.origin.file == source_file)
        .collect();
    if paths.is_empty() {
        return;
    }
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let env = ProgramEnvironment::from_file(file);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let context = InferContext::new(db, &env, global_scope(db, file), source_file, file, &parsed);
    for path in paths {
        let Resolution::Nothing(missing) = resolve(db, importing, &path.path, path.import) else {
            continue;
        };
        let Some(builder) = context.report_lint(&INVALID_SETTING_VALUE, path.origin.range) else {
            continue;
        };
        let mut diagnostic = builder.into_diagnostic(format_args!(
            "Setting `{}` names `{}`, which can't be imported",
            path.setting, path.path
        ));
        diagnostic.set_primary_annotation_message(format_args!("{missing}"));
        diagnostic.info(path.fails);
    }
    diagnostics.extend(&context.finish().diagnostics);
}
