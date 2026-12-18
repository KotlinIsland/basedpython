//! basedpython: what the editor answers inside a dotted path of the django settings module that
//! django imports, `"proj.middleware.Timing"` in `MIDDLEWARE`
//!
//! a string is such a path where the settings module holds it once it has run, in a setting
//! django imports paths of ([`setting_paths`]), and where it is written as a single literal whose
//! text is its value, so that a position in the text is a position in the path

use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::find_node::covering_node;
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_module_resolver::{ImportingFile, ModuleName, resolve_module};
use ty_python_core::ProgramFile;

use crate::django_registry::setting_paths::{
    Import, Resolution, SettingPath, resolve, setting_paths,
};
use crate::django_registry::{APP_CONFIG, is_class_of, qualified_name};
use crate::place::definitions::definitions_for_module_global;
use crate::types::Type;
use crate::types::definition_resolution::{
    ImportAliasResolution, ResolvedDefinition, resolve_definition,
};
use crate::{Completion, SemanticModel};

/// a dotted path django imports, at a position in it
pub struct DjangoSettingPathAt<'db> {
    /// the dotted segment the position is in
    pub range: TextRange,
    /// what the path up to and with the segment names: the module of a segment before the last,
    /// and what django imports for the last
    pub targets: Vec<ResolvedDefinition<'db>>,
}

/// what a dotted path django imports may be completed to at a position in it
pub struct DjangoSettingPathCompletions<'db> {
    /// the dotted segment the position is in, which a completion replaces
    pub range: TextRange,
    /// the modules, and where django imports an attribute the members, that may follow the
    /// segments before the position's
    pub candidates: Vec<Completion<'db>>,
}

/// the path of the settings module at `offset` of `model`'s file, with the range of its text
fn path_at(model: &SemanticModel<'_>, offset: TextSize) -> Option<(SettingPath, TextRange)> {
    let db = model.db();
    let settings = db.django_settings_file()?;
    let file = model.file();
    let path = setting_paths(db, settings)
        .iter()
        .find(|path| path.origin.file == file && path.origin.range.contains_inclusive(offset))?
        .clone();
    let parsed = parsed_module(db, model.python_file()).load(db);
    let covering = covering_node(parsed.syntax().into(), path.origin.range);
    let literal = covering.ancestors().find_map(|node| match node {
        AnyNodeRef::ExprStringLiteral(literal) if literal.range() == path.origin.range => {
            Some(literal)
        }
        _ => None,
    })?;
    let [part] = literal.value.as_slice() else {
        return None;
    };
    let text = part.content_range();
    // a literal with an escape in it spells its value other than as written
    if source_text(db, file).get(text.to_std_range())? != path.path.as_str() {
        return None;
    }
    text.contains_inclusive(offset).then_some((path, text))
}

/// the environment the settings module's paths are imported in
fn importing<'db>(model: &SemanticModel<'db>) -> Option<ImportingFile<'db>> {
    let db = model.db();
    let settings = db.django_settings_file()?;
    Some(ImportingFile::File(
        settings,
        db.program_file(settings).resolver_environment(db),
    ))
}

/// the range of each dotted segment of the text at `text`
fn segments(path: &str, text: TextRange) -> Vec<TextRange> {
    let mut start = text.start();
    path.split('.')
        .map(|segment| {
            let range = TextRange::at(start, TextSize::of(segment));
            start = range.end() + TextSize::of('.');
            range
        })
        .collect()
}

/// what the dotted path at `offset` names, from the segment there
pub fn django_setting_path_at<'db>(
    model: &SemanticModel<'db>,
    offset: TextSize,
) -> Option<DjangoSettingPathAt<'db>> {
    let db = model.db();
    let (path, text) = path_at(model, offset)?;
    let importing = importing(model)?;
    let segments = segments(&path.path, text);
    let index = segments
        .iter()
        .position(|segment| segment.contains_inclusive(offset))?;
    let range = segments[index];
    let named = &path.path[..(range.end() - text.start()).to_usize()];
    let program_file = |file| ProgramFile::new(db, file, model.program_file().program(db));
    let module = |name: &str| {
        let module = resolve_module(db, importing, &ModuleName::new(name)?)?;
        Some(ResolvedDefinition::Module(program_file(module.file(db)?)))
    };
    let targets = if index + 1 < segments.len() {
        module(named).into_iter().collect()
    } else {
        match resolve(db, importing, named, path.import) {
            Resolution::Module(module) => module
                .file(db)
                .map(|file| ResolvedDefinition::Module(program_file(file)))
                .into_iter()
                .collect(),
            Resolution::Member { file, name, .. } => {
                let env = model.program_environment();
                definitions_for_module_global(db, program_file(file), &name)
                    .into_iter()
                    .flat_map(|resolution| resolution.definitions().to_vec())
                    .flat_map(|definition| {
                        resolve_definition(
                            db,
                            &env,
                            definition,
                            Some(&name),
                            ImportAliasResolution::ResolveAliases,
                        )
                    })
                    .collect()
            }
            Resolution::Nothing(_) | Resolution::Unknown => Vec::new(),
        }
    };
    (!targets.is_empty()).then_some(DjangoSettingPathAt { range, targets })
}

/// what the dotted path at `offset` may be completed to there
pub fn django_setting_path_completions_at<'db>(
    model: &SemanticModel<'db>,
    offset: TextSize,
) -> Option<DjangoSettingPathCompletions<'db>> {
    let db = model.db();
    let (path, text) = path_at(model, offset)?;
    let range = segments(&path.path, text)
        .into_iter()
        .find(|segment| segment.contains_inclusive(offset))?;
    let parent = path.path[..(range.start() - text.start()).to_usize()].strip_suffix('.');
    let Some(parent) = parent else {
        return Some(DjangoSettingPathCompletions {
            range,
            candidates: model.import_completions(),
        });
    };
    let parent = ModuleName::new(parent)?;
    let candidates = match path.import {
        Import::Module => model.import_submodule_completions_for_name(&parent),
        Import::Attribute => model.module_completions(&parent),
        // an entry names an app's package, or a config class of one, which django's own
        // `AppConfig`, naming no app, is not
        Import::App => {
            let mut candidates = model.import_submodule_completions_for_name(&parent);
            candidates.extend(
                model
                    .module_completions(&parent)
                    .into_iter()
                    .filter(|member| {
                        let Some(Type::ClassLiteral(class)) = member.ty else {
                            return false;
                        };
                        class.as_static().is_some_and(|class| {
                            let definition = class.definition(db);
                            is_class_of(db, definition, APP_CONFIG)
                                && qualified_name(db, definition).as_deref() != Some(APP_CONFIG)
                        })
                    }),
            );
            candidates
        }
    };
    Some(DjangoSettingPathCompletions { range, candidates })
}
