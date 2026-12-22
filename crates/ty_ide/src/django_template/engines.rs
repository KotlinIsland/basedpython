//! which template language renders a file
//!
//! a file under a `templates` directory is a template to django only where one of its engines
//! loads it, and it is one in django's language only where every engine that loads it is
//! django's own `DjangoTemplates`: zulip's templates are loaded by django's `Jinja2`, and its
//! correct `{% set %}` and `{% trans %}` are no errors to the engine that renders them. so a
//! file is answered as a django template where a django engine loads it and no engine of
//! another language may, under any settings module the project may run under, or where every
//! engine is django's and one whose directories can't all be read may load a template the
//! project's discovery finds. where one of the engines can't be told it is answered as nothing

use ruff_db::files::File;
use ruff_db::system::SystemPath;
use ty_project::Db;
use ty_python_semantic::django_registry::template_engines::{
    TemplateLanguage, binds_template_engines, template_engines,
};

use super::project;
use super::settings::{overrides, settings_files};

/// what renders a file the editor or the convention takes for a template
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rendering {
    /// django's template language: an engine of `DjangoTemplates` loads it or may, and no engine
    /// of another language may
    Django,
    /// another engine may load it, none of django's does, or which engines do can't be told
    Other,
    /// the project has no settings module, so nothing says what its engines are
    Unconfigured,
}

impl Rendering {
    /// whether the template services answer for the file as for a django template
    ///
    /// a project whose settings module can't be found configures no engine to read, so its
    /// `templates` directories are served by the convention alone: nothing in them reports,
    /// since every check reads the settings
    pub(crate) fn is_served(self) -> bool {
        matches!(self, Self::Django | Self::Unconfigured)
    }
}

/// what renders `file`
#[salsa::tracked(returns(copy))]
pub(crate) fn rendering(db: &dyn Db, file: File) -> Rendering {
    let project = db.project();
    if project::settings_file(db, project).is_none() {
        return Rendering::Unconfigured;
    }
    let Some(mut modules) = settings_files(db, project) else {
        return Rendering::Other;
    };
    // a module of the project's that binds engines of its own may be the settings module
    // django runs under, which the environment names
    for module in &overrides(db, project).settings_modules {
        if !modules.contains(module) && binds_template_engines(db, *module) {
            modules.push(*module);
        }
    }
    rendering_under(db, file, &modules)
}

/// whether the settings module the template checks read renders `file` in django's language
///
/// a check reports what django would under that module's apps and libraries, so a template that
/// only another module the project may run under renders as django's is none of the checks'
#[salsa::tracked(returns(copy))]
pub(crate) fn checked_settings_render(db: &dyn Db, file: File) -> bool {
    project::settings_file(db, db.project())
        .is_some_and(|settings| rendering_under(db, file, &[settings]) == Rendering::Django)
}

/// what renders `file` where django may run under any of `modules`
fn rendering_under(db: &dyn Db, file: File, modules: &[File]) -> Rendering {
    let project = db.project();
    let Some(path) = file.path(db).as_system_path() else {
        return Rendering::Other;
    };
    let system = db.system();
    let canonical = system.canonicalize_path(path).ok();
    let inside = |directory: &SystemPath| {
        path.starts_with(directory)
            || canonical.as_ref().is_some_and(|canonical| {
                system
                    .canonicalize_path(directory)
                    .is_ok_and(|directory| canonical.starts_with(&directory))
            })
    };

    // a settings module none of whose engines loads the file renders it in no language at all,
    // which leaves it to the others
    let mut django = false;
    // a django engine loading from somewhere nothing here can name, such as an
    // `os.environ['TEMPLATE_ROOT']`, may load any template the discovery finds. it is
    // taken to load one only where every engine renders django's language: beside an engine of
    // another language, a template no engine is seen to load is left alone
    let mut django_anywhere = false;
    let mut other_language = false;
    for settings in modules {
        let Some(engines) = template_engines(db, *settings) else {
            return Rendering::Other;
        };
        for engine in engines {
            let loads = engine.directories.iter().any(|directory| inside(directory));
            match engine.language {
                TemplateLanguage::Django => {
                    django |= loads;
                    django_anywhere |= !engine.complete;
                }
                TemplateLanguage::Jinja if loads || !engine.complete => return Rendering::Other,
                TemplateLanguage::Jinja => other_language = true,
            }
        }
    }

    if django
        || django_anywhere
            && !other_language
            && project::template_files(db, project)
                .iter()
                .any(|template| template.path.as_path() == path)
    {
        Rendering::Django
    } else {
        Rendering::Other
    }
}
