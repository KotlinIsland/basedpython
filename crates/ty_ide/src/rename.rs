use crate::code_action::FileEdit;
use crate::fixture_rename::{FixtureAtOffset, fixture_at_offset};
use crate::goto::{ClassCallName, GotoTarget, find_goto_target};
use crate::goto_implementation::implementations_at_each;
use crate::module_rename::{FileMove, module_rename_edits};
use crate::refactor::names::{BASEDPYTHON_WORDS, suggest_for_expression, to_snake_case};
use crate::references::{ReferencesMode, django_field_string_declaration, references};
use crate::{Db, ReferenceTarget};
use ruff_db::files::{File, FileRange};
use ruff_db::source::source_text;
use ruff_python_ast as ast;
use ruff_python_stdlib::identifiers::is_identifier;
use ruff_python_stdlib::keyword::is_keyword;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashSet;
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::types::ide_support::naming_class;
use ty_python_semantic::{
    ImportAliasResolution, ResolvedDefinition, SemanticModel, django_settings,
};

/// Returns the range of the symbol if it can be renamed, None if not.
pub fn can_rename(db: &dyn Db, file: ProgramFile<'_>, offset: TextSize) -> Option<TextRange> {
    match prepare_rename(db, file, offset) {
        PreparedRename::Ready { range, .. } => Some(range),
        PreparedRename::Refused(_) | PreparedRename::NoSymbol => None,
    }
}

/// what a rename at an offset would be, worked out before an editor offers one
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedRename {
    /// the name the editor offers to rename
    Ready {
        /// what the rename replaces
        range: TextRange,
        /// the name as the editor offers it for editing, which is not always the
        /// text at `range`: a `.by` keyword argument named with a string, as in
        /// `f("timeout"=1)`, is offered as `timeout`, and the rename replaces the
        /// quotes along with it
        placeholder: String,
    },
    /// there is a name here, and this is why it cannot be renamed
    ///
    /// said rather than kept quiet: an editor asked to rename `print` that
    /// hears nothing back does nothing, and leaves the user to guess whether
    /// the key was pressed at all
    Refused(String),
    /// there is nothing here a rename could be about: whitespace, punctuation,
    /// a literal
    NoSymbol,
}

/// whether the symbol at `offset` can be renamed, and if it cannot, why not
pub fn prepare_rename(db: &dyn Db, file: ProgramFile<'_>, offset: TextSize) -> PreparedRename {
    let parsed = ruff_db::parsed::parsed_module(db, file.python_file(db));
    let module = parsed.load(db);
    let source_file = file.file(db);
    let model = SemanticModel::new(db, file);

    // a fixture is asked for by name, by its requests' parameters and strings, so renaming one
    // of them is renaming the fixture
    match fixture_at_offset(db, &model, &module, offset) {
        FixtureAtOffset::Fixture(fixture) => {
            return PreparedRename::Ready {
                range: fixture.range,
                placeholder: fixture.name().to_string(),
            };
        }
        FixtureAtOffset::Refused(why) => return PreparedRename::Refused(why),
        FixtureAtOffset::None => {}
    }

    // a string naming a django model field renames the field, and the string with it
    if let Some((range, declared_in, declared_at)) = django_field_string_declaration(&model, offset)
    {
        return match prepare_rename(db, declared_in, declared_at) {
            PreparedRename::Ready { placeholder, .. } => {
                PreparedRename::Ready { range, placeholder }
            }
            unready => unready,
        };
    }

    // Get the definitions for the symbol at the offset
    let Some(goto_target) = find_goto_target(&model, &module, offset) else {
        return PreparedRename::NoSymbol;
    };

    // `None`, `True` and `False` are goto targets like any name, but nothing
    // declares them that a rename could reach
    if let GotoTarget::Expression(expression)
    | GotoTarget::Call {
        callable: expression,
        ..
    } = &goto_target
        && let Some(keyword) = keyword_literal(*expression)
    {
        return PreparedRename::Refused(format!("`{keyword}` is a keyword"));
    }

    // this is the name `references` searches for, so a target without one is
    // nothing a rename could be about: a literal, an operator. a string may yet
    // be one of the django names a module writes as plain text, which is
    // answered once this declines
    let Some(name) = goto_target.to_string() else {
        return PreparedRename::NoSymbol;
    };

    if let Some(why) = django_setting_refusal(&model, &goto_target) {
        return PreparedRename::Refused(why);
    }

    // Don't allow renaming of import module components
    if matches!(goto_target, GotoTarget::ImportModuleComponent { .. }) {
        return PreparedRename::Refused(format!(
            "`{name}` names a module, which is renamed by renaming its file"
        ));
    }

    let current_file_in_project = is_file_in_project(db, source_file);

    let Some(declarations) = goto_target
        .definitions(&model, ReferencesMode::Rename.to_import_alias_resolution())
        .and_then(|definitions| {
            definitions.goto_declaration(&model, &goto_target, ClassCallName::Class)
        })
    else {
        // with no declaration there is nothing to rename, and renaming every
        // other use of the same spelling would be a guess
        return PreparedRename::Refused(format!("cannot find where `{name}` is declared"));
    };

    for declaration in &declarations {
        let target_file = match declaration {
            ResolvedDefinition::Definition(definition) => definition.file(db),
            ResolvedDefinition::Module(module) => module.file(db),
            ResolvedDefinition::FileWithRange(range) => range.file(),
        };

        // If definition is outside the project, refuse rename
        if !is_file_in_project(db, target_file) {
            return PreparedRename::Refused(match declaration {
                ResolvedDefinition::Module(_) => {
                    format!("`{name}` names a module outside this project")
                }
                ResolvedDefinition::Definition(_) | ResolvedDefinition::FileWithRange(_) => {
                    format!("`{name}` is declared outside this project")
                }
            });
        }

        // If current file is not in project and any definition is outside current file, refuse rename
        if !current_file_in_project && target_file != source_file {
            return PreparedRename::Refused(format!(
                "`{name}` is declared in another file, and this file is not part of the project"
            ));
        }
    }

    PreparedRename::Ready {
        range: goto_target.range(),
        placeholder: name.into_owned(),
    }
}

/// basedpython: why the django setting `goto_target` binds or reads can't be renamed: a global
/// of the settings module, of a module it takes the name from by an import, or a read of it off
/// `django.conf.settings`
///
/// django copies the settings module's upper-case globals by their names, and django, apps and
/// the project read each setting by its name, in code and in strings alike, `getattr(settings,
/// "DEBUG")` and `override_settings(DEBUG=True)`, so there is no telling every place a rename
/// would have to change
fn django_setting_refusal(
    model: &SemanticModel<'_>,
    goto_target: &GotoTarget<'_>,
) -> Option<String> {
    let name = match goto_target {
        GotoTarget::Expression(expression) => django_settings::setting_at(model, *expression)?,
        // `from .base import SECRET_KEY` and `from .base import KEY as SECRET_KEY` bind the
        // setting the import names
        _ => {
            let name = ast::name::Name::new(goto_target.to_string()?.as_ref());
            let settings = django_settings::setting_definitions(model, &name);
            let bound = goto_target.definitions(model, ImportAliasResolution::ResolveAliases)?;
            if !bound.iter().any(|definition| settings.contains(definition)) {
                return None;
            }
            name
        }
    };
    Some(format!("`{name}` is a setting django reads by its name"))
}

/// why a symbol cannot be renamed to `new_name`, if it cannot: a name that is
/// not an identifier, or is a keyword, would leave the code unable to parse
pub fn invalid_new_name(new_name: &str) -> Option<String> {
    if is_keyword(new_name) {
        Some(format!("`{new_name}` is a keyword"))
    } else if is_identifier(new_name) {
        None
    } else {
        Some(format!("`{new_name}` is not a valid name"))
    }
}

/// the keyword a `None`, `True` or `False` literal is spelled with
fn keyword_literal(expression: ast::ExprRef<'_>) -> Option<&'static str> {
    match expression {
        ast::ExprRef::NoneLiteral(_) => Some("None"),
        ast::ExprRef::BooleanLiteral(literal) => Some(if literal.value { "True" } else { "False" }),
        _ => None,
    }
}

/// what a rename edits, or why it is refused
#[derive(Debug, Clone)]
pub enum RenameOutcome {
    /// every place that is renamed, each replaced with the new name
    Edits(Vec<ReferenceTarget>),
    /// the rename would change what the code means, and why
    Refused(String),
}

/// Perform a rename operation on the symbol at the given position.
/// Returns all locations that need to be updated with the new name.
pub fn rename(
    db: &dyn Db,
    file: ProgramFile<'_>,
    offset: TextSize,
    new_name: &str,
) -> Option<Vec<ReferenceTarget>> {
    match rename_checked(db, file, offset, new_name)? {
        RenameOutcome::Edits(edits) => Some(edits),
        RenameOutcome::Refused(_) => None,
    }
}

/// why renaming the symbol at `offset` to `new_name` is refused once the new name is known, when
/// [`prepare_rename`] offers it: a fixture's new name that changes what a request is given (see
/// [`rename_checked`]). the new name is not checked to be an identifier, which
/// [`invalid_new_name`] does
pub fn rename_refusal(
    db: &dyn Db,
    file: ProgramFile<'_>,
    offset: TextSize,
    new_name: &str,
) -> Option<String> {
    let parsed = ruff_db::parsed::parsed_module(db, file.python_file(db));
    let module = parsed.load(db);
    let model = SemanticModel::new(db, file);
    match fixture_at_offset(db, &model, &module, offset) {
        FixtureAtOffset::Fixture(fixture) => fixture.refusal(db, file, new_name),
        FixtureAtOffset::Refused(why) => Some(why),
        FixtureAtOffset::None => None,
    }
}

/// [`rename`], saying why when a rename that [`prepare_rename`] offers is refused once the new
/// name is known: a fixture renamed to a name that changes what one of its requests, or another
/// request, is given
pub fn rename_checked(
    db: &dyn Db,
    file: ProgramFile<'_>,
    offset: TextSize,
    new_name: &str,
) -> Option<RenameOutcome> {
    let parsed = ruff_db::parsed::parsed_module(db, file.python_file(db));
    let module = parsed.load(db);
    let model = SemanticModel::new(db, file);

    // Clients shouldn't call us with an empty new name, but just in case...
    if new_name.is_empty() {
        return None;
    }

    match fixture_at_offset(db, &model, &module, offset) {
        FixtureAtOffset::Fixture(fixture) => {
            return Some(match fixture.edits(db, file, new_name) {
                Ok(edits) => RenameOutcome::Edits(edits),
                Err(why) => RenameOutcome::Refused(why),
            });
        }
        FixtureAtOffset::Refused(why) => return Some(RenameOutcome::Refused(why)),
        FixtureAtOffset::None => {}
    }

    // a string naming a django model field renames the field, and only where the string is among
    // what that renames: a file outside the project naming a field of the project's isn't searched
    if let Some((range, declared_in, declared_at)) = django_field_string_declaration(&model, offset)
    {
        if let PreparedRename::Refused(why) = prepare_rename(db, declared_in, declared_at) {
            return Some(RenameOutcome::Refused(why));
        }
        let outcome = rename_checked(db, declared_in, declared_at, new_name)?;
        if let RenameOutcome::Edits(edits) = &outcome
            && !edits
                .iter()
                .any(|edit| edit.file() == file.file(db) && edit.range() == range)
        {
            return Some(RenameOutcome::Refused(format!(
                "the string `{}` names the field, but can't be renamed with it",
                &source_text(db, file.file(db))[range]
            )));
        }
        return Some(outcome);
    }

    // Get the definitions for the symbol at the offset
    let goto_target = find_goto_target(&model, &module, offset)?;

    if let Some(why) = django_setting_refusal(&model, &goto_target) {
        return Some(RenameOutcome::Refused(why));
    }

    // Determine if we should do a multi-file rename or single-file rename
    // based on whether the current file is part of the project
    let current_file_in_project = is_file_in_project(db, file.file(db));

    // Choose the appropriate rename mode:
    // - If current file is in project, do multi-file rename
    // - If current file is not in project, limit to single-file rename
    let rename_mode = if current_file_in_project {
        ReferencesMode::RenameMultiFile
    } else {
        ReferencesMode::Rename
    };

    // Find all references that need to be renamed
    let edits = references(db, file, &goto_target, rename_mode)?;

    // basedpython: a global of a module that another star-imports is renamed with the assignments
    // the other makes to what the star import gave it, so renaming `DEBUG` in `base.py` renames
    // the settings module's `DEBUG = True` after `from .base import *` too
    if goto_target
        .to_string()
        .is_some_and(|name| django_settings::is_setting_name(&name))
    {
        for edit in &edits {
            let program_file = db.program_file(edit.file());
            let model = SemanticModel::new(db, program_file);
            let module = ruff_db::parsed::parsed_module(db, program_file.python_file(db)).load(db);
            if let Some(target) = find_goto_target(&model, &module, edit.range().start())
                && let Some(why) = django_setting_refusal(&model, &target)
            {
                return Some(RenameOutcome::Refused(why));
            }
        }
    }

    Some(RenameOutcome::Edits(edits))
}

/// basedpython: a rename that goes with renaming a symbol, which the user decides on
///
/// the symbol's own rename — its declaration and every use of it — is [`rename`]'s, and is made
/// whatever the user decides. these are the renames PyCharm offers beside a `.py` rename as
/// checkboxes, each its own decision: the methods that override a renamed method, which keep
/// overriding it only if they are renamed too; a parameter of the same name in each of those,
/// which a caller passing it by keyword through the base reaches; and the module a renamed class
/// gives its name to
#[derive(Debug, Clone)]
pub enum RenameExtra {
    /// a method that overrides the renamed one, renamed with every use of it
    Override {
        /// the overriding method, as `Dog.speak`
        member: String,
        /// its declaration and uses, each renamed to the new name
        occurrences: Vec<FileRange>,
    },
    /// the parameter of the same name in a method that overrides the method whose parameter is
    /// renamed, with every use of it, keyword arguments included
    Parameter {
        /// the overriding method, as `Dog.speak`
        member: String,
        /// the parameter's name in it, which is the name being renamed
        parameter: String,
        /// the parameter's declaration and uses, each renamed to the new name
        occurrences: Vec<FileRange>,
    },
    /// the module named after the renamed class, `animal.by` for `Animal`, moved to the name the
    /// class is given, with the import edits that keep the project working
    Module {
        /// where the module is and where it is moved to
        file_move: FileMove,
        /// the edits [`module_rename_edits`] makes for the move
        edits: Vec<FileEdit>,
    },
}

/// basedpython: the renames that go with renaming the symbol at `offset` to `new_name`, besides
/// its own; see [`RenameExtra`]. none of them touches an occurrence [`rename`] already renames
pub fn rename_extras(
    db: &dyn Db,
    file: ProgramFile<'_>,
    offset: TextSize,
    new_name: &str,
) -> Vec<RenameExtra> {
    let parsed = ruff_db::parsed::parsed_module(db, file.python_file(db));
    let module = parsed.load(db);
    let model = SemanticModel::new(db, file);
    if let Some((_, declared_in, declared_at)) = django_field_string_declaration(&model, offset) {
        return rename_extras(db, declared_in, declared_at, new_name);
    }
    let Some(goto_target) = find_goto_target(&model, &module, offset) else {
        return Vec::new();
    };
    let Some(name) = goto_target.to_string() else {
        return Vec::new();
    };
    let Some(declarations) = goto_target
        .definitions(&model, ReferencesMode::Rename.to_import_alias_resolution())
        .and_then(|definitions| {
            definitions.goto_declaration(&model, &goto_target, ClassCallName::Class)
        })
    else {
        return Vec::new();
    };

    // what the rename itself renames, which no extra renames again
    let mut taken: FxHashSet<FileRange> = rename(db, file, offset, new_name)
        .unwrap_or_default()
        .iter()
        .map(ReferenceTarget::file_range)
        .collect();
    let mut extras = Vec::new();
    for declaration in &declarations {
        let ResolvedDefinition::Definition(definition) = declaration else {
            continue;
        };
        let declared_in = ProgramFile::new(db, definition.file(db), file.program(db));
        let declared_module =
            ruff_db::parsed::parsed_module(db, declared_in.python_file(db)).load(db);
        match definition.kind(db) {
            DefinitionKind::Function(_) => {
                let at = definition.focus_range(db, &declared_module);
                for (member, overriding) in overriding_methods(db, declared_in, at) {
                    let occurrences = fresh_occurrences(
                        db,
                        overriding.program_file,
                        overriding.name_start,
                        new_name,
                        &mut taken,
                    );
                    if !occurrences.is_empty() {
                        extras.push(RenameExtra::Override {
                            member,
                            occurrences,
                        });
                    }
                }
            }
            DefinitionKind::Parameter(_) => {
                let Some(function) = definition
                    .scope(db)
                    .node(db)
                    .as_function()
                    .map(|function| function.node(&declared_module))
                else {
                    continue;
                };
                let at = FileRange::new(definition.file(db), function.name.range());
                for (member, overriding) in overriding_methods(db, declared_in, at) {
                    let overriding_module =
                        ruff_db::parsed::parsed_module(db, overriding.program_file.python_file(db))
                            .load(db);
                    let overriding_model = SemanticModel::new(db, overriding.program_file);
                    let Some(GotoTarget::FunctionDef(method)) = find_goto_target(
                        &overriding_model,
                        &overriding_module,
                        overriding.name_start,
                    ) else {
                        continue;
                    };
                    // a parameter a caller can pass by keyword is the same parameter in the
                    // override only under the same name, which is the name being renamed
                    let Some(parameter) = method
                        .parameters
                        .iter_non_variadic_params()
                        .find(|parameter| parameter.name().as_str() == name)
                    else {
                        continue;
                    };
                    let occurrences = fresh_occurrences(
                        db,
                        overriding.program_file,
                        parameter.name().start(),
                        new_name,
                        &mut taken,
                    );
                    if !occurrences.is_empty() {
                        extras.push(RenameExtra::Parameter {
                            member,
                            parameter: name.to_string(),
                            occurrences,
                        });
                    }
                }
            }
            DefinitionKind::Class(_) => {
                if let Some(extra) = module_named_after(db, *definition, &name, new_name) {
                    extras.push(extra);
                }
            }
            _ => {}
        }
    }
    extras
}

/// basedpython: names a symbol could be renamed to, best first, from what it holds: the class
/// its value is an instance of, `http_request` and `request` for an `HttpRequest`, and in the
/// plural for a list of them; and what its value is computed by, `user` for `get_user(...)`, as
/// extracting a variable names one
///
/// every suggestion is a name the rename would take — an identifier, no keyword, no word
/// basedpython reads as one — and none is the name the symbol has
pub fn name_suggestions(db: &dyn Db, file: ProgramFile<'_>, offset: TextSize) -> Vec<String> {
    let PreparedRename::Ready { placeholder, .. } = prepare_rename(db, file, offset) else {
        return Vec::new();
    };
    let parsed = ruff_db::parsed::parsed_module(db, file.python_file(db));
    let module = parsed.load(db);
    let model = SemanticModel::new(db, file);
    let Some(declarations) = find_goto_target(&model, &module, offset).and_then(|goto_target| {
        goto_target
            .definitions(&model, ReferencesMode::Rename.to_import_alias_resolution())?
            .goto_declaration(&model, &goto_target, ClassCallName::Class)
    }) else {
        return Vec::new();
    };

    let minor = file.python_version(db).minor;
    let mut suggestions: Vec<String> = Vec::new();
    for declaration in &declarations {
        let ResolvedDefinition::Definition(definition) = declaration else {
            continue;
        };
        if let Some((class, plural)) = naming_class(db, *definition) {
            let whole = to_snake_case(&class);
            let last = whole.rsplit_once('_').map(|(_, last)| last.to_owned());
            for name in std::iter::once(whole).chain(last) {
                suggestions.push(if plural { plural_of(&name) } else { name });
            }
        }
        let declared_in = ruff_db::parsed::parsed_module(db, definition.python_file(db)).load(db);
        let value = match definition.kind(db) {
            DefinitionKind::Assignment(assignment) => Some(assignment.value(&declared_in)),
            DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&declared_in),
            _ => None,
        };
        if let Some(value) = value {
            suggestions.push(suggest_for_expression(value, minor));
        }
    }

    let mut seen = FxHashSet::default();
    suggestions.retain(|suggestion| {
        is_identifier(suggestion)
            && !is_keyword(suggestion)
            && !BASEDPYTHON_WORDS.contains(&suggestion.as_str())
            && *suggestion != placeholder
            && seen.insert(suggestion.clone())
    });
    suggestions
}

/// `name` in the plural, as English mostly makes it
fn plural_of(name: &str) -> String {
    if let Some(stem) = name.strip_suffix('y')
        && !stem.ends_with(['a', 'e', 'i', 'o', 'u'])
    {
        format!("{stem}ies")
    } else if name.ends_with(['s', 'x', 'z']) || name.ends_with("ch") || name.ends_with("sh") {
        format!("{name}es")
    } else {
        format!("{name}s")
    }
}

/// a method that overrides another, found by [`implementations_at_each`]
struct OverridingMethod<'db> {
    program_file: ProgramFile<'db>,
    name_start: TextSize,
}

/// every method that overrides the method whose name is at `at`, in `file`, named as
/// `Dog.speak`
fn overriding_methods<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    at: FileRange,
) -> Vec<(String, OverridingMethod<'db>)> {
    let Some(Some(implementations)) = implementations_at_each(db, file, &[at.range().start()])
        .into_iter()
        .next()
    else {
        return Vec::new();
    };
    implementations
        .into_iter()
        // the family a method's own name starts from holds the method itself
        .filter(|implementation| {
            implementation.target.file() != at.file()
                || implementation.target.focus_range() != at.range()
        })
        .filter_map(|implementation| {
            let class = implementation.class?;
            let target = implementation.target;
            let method = &source_text(db, target.file())[target.focus_range()];
            let member = format!("{}.{method}", class.qualified_name.unwrap_or(class.name));
            Some((
                member,
                OverridingMethod {
                    program_file: ProgramFile::new(db, target.file(), file.program(db)),
                    name_start: target.focus_range().start(),
                },
            ))
        })
        .collect()
}

/// what renaming the symbol at `offset` in `file` renames, less what is `taken` already, which
/// takes it in turn
fn fresh_occurrences(
    db: &dyn Db,
    file: ProgramFile<'_>,
    offset: TextSize,
    new_name: &str,
    taken: &mut FxHashSet<FileRange>,
) -> Vec<FileRange> {
    let mut occurrences: Vec<FileRange> = rename(db, file, offset, new_name)
        .unwrap_or_default()
        .iter()
        .map(ReferenceTarget::file_range)
        .filter(|occurrence| taken.insert(*occurrence))
        .collect();
    occurrences.sort_by_key(|occurrence| (occurrence.file(), occurrence.range().start()));
    occurrences
}

/// the module named after the class `definition` declares as `name`, moved to `new_name`
///
/// a module is named after a class, as PyCharm judges it, when its file's name is the class's
/// but for case: `animal.by` for `Animal`. the new file is named the way the old one was, in
/// lower case where it was, and beside it. nothing is offered for a class inside a function or
/// another class, for a package's `__init__`, or when a file of the new name is there already
fn module_named_after(
    db: &dyn Db,
    definition: Definition<'_>,
    name: &str,
    new_name: &str,
) -> Option<RenameExtra> {
    if !definition.scope(db).file_scope_id(db).is_global() {
        return None;
    }
    let path = definition.file(db).path(db).as_system_path()?;
    let stem = path.file_stem()?;
    if !stem.eq_ignore_ascii_case(name) {
        return None;
    }
    let new_stem = if stem == name {
        new_name.to_owned()
    } else if stem == name.to_lowercase() {
        new_name.to_lowercase()
    } else {
        new_name.to_owned()
    };
    // what can't be written in an import isn't a module, and the imports of this one would be left
    // pointing at nothing
    if !is_identifier(&new_stem) || is_keyword(&new_stem) {
        return None;
    }
    let new_path = path.parent()?.join(match path.extension() {
        Some(extension) => format!("{new_stem}.{extension}"),
        None => new_stem,
    });
    if new_path.as_path() == path || db.system().path_exists(&new_path) {
        return None;
    }
    let file_move = FileMove {
        old_path: path.to_path_buf(),
        new_path,
    };
    let edits = module_rename_edits(db, std::slice::from_ref(&file_move)).edits;
    Some(RenameExtra::Module { file_move, edits })
}

/// Helper function to check if a file is included in the project.
pub(crate) fn is_file_in_project(db: &dyn Db, file: File) -> bool {
    file.path(db).is_system_virtual_path() || db.project().files(db).contains(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{CursorTest, IntoDiagnostic, cursor_test};
    use insta::assert_snapshot;
    use ruff_db::diagnostic::{Annotation, Diagnostic, DiagnosticId, LintName, Severity, Span};
    use ruff_db::files::FileRange;
    use ruff_ranged_value::ValueSource;
    use ruff_text_size::Ranged;
    use ty_project::metadata::options::Options;

    impl CursorTest {
        fn prepare_rename(&self) -> String {
            let prepared = salsa::attach(&self.db, || {
                prepare_rename(
                    &self.db,
                    self.program_file(self.cursor.file),
                    self.cursor.offset,
                )
            });

            match prepared {
                PreparedRename::Ready { range, placeholder } => {
                    format!("Can rename symbol `{placeholder}` at range {range:?}")
                }
                PreparedRename::Refused(why) => format!("Cannot rename: {why}"),
                PreparedRename::NoSymbol => "Cannot rename".to_string(),
            }
        }

        fn rename(&self, new_name: &str) -> String {
            let rename_results = salsa::attach(&self.db, || {
                can_rename(
                    &self.db,
                    self.program_file(self.cursor.file),
                    self.cursor.offset,
                )?;

                rename(
                    &self.db,
                    self.program_file(self.cursor.file),
                    self.cursor.offset,
                    new_name,
                )
            });

            let Some(rename_results) = rename_results else {
                return "Cannot rename".to_string();
            };

            if rename_results.is_empty() {
                return "No locations to rename".to_string();
            }

            // Create a single diagnostic with multiple annotations
            let rename_diagnostic = RenameResultSet {
                locations: rename_results
                    .into_iter()
                    .map(|ref_item| FileRange::new(ref_item.file(), ref_item.range()))
                    .collect(),
            };

            self.render_diagnostics([rename_diagnostic])
        }
    }

    struct RenameResultSet {
        locations: Vec<FileRange>,
    }

    impl IntoDiagnostic for RenameResultSet {
        fn into_diagnostic(self) -> Diagnostic {
            let mut main = Diagnostic::new(
                DiagnosticId::Lint(LintName::of("rename")),
                Severity::Info,
                format!("Rename symbol (found {} locations)", self.locations.len()),
            );

            // Add the first location as primary annotation (the symbol being renamed)
            if let Some(first_location) = self.locations.first() {
                main.annotate(Annotation::primary(
                    Span::from(first_location.file()).with_range(first_location.range()),
                ));

                // Add remaining locations as secondary annotations
                for location in &self.locations[1..] {
                    main.annotate(Annotation::secondary(
                        Span::from(location.file()).with_range(location.range()),
                    ));
                }
            }

            main
        }
    }

    /// a setting django gives a default is read by its name, in the settings module and off
    /// `django.conf.settings`
    #[test]
    fn rename_django_setting_django_defines() {
        for (path, source) in [
            ("project/settings.py", "DEB<CURSOR>UG = True\n"),
            (
                "project/views.py",
                "from django.conf import settings\n\nassert settings.DEB<CURSOR>UG\n",
            ),
        ] {
            let mut builder = crate::tests::django_settings_test(&[]);
            if path != "project/settings.py" {
                builder.source("project/settings.py", "DEBUG = True\n");
            }
            let test = builder.source(path, source).build();

            assert_eq!(
                test.prepare_rename(),
                "Cannot rename: `DEBUG` is a setting django reads by its name"
            );
            assert_eq!(test.rename("RENAMED"), "Cannot rename");
        }
    }

    /// a setting django gives no default is read by its name all the same, by apps and in
    /// strings no rename sees
    #[test]
    fn rename_django_setting_of_the_projects_own() {
        for (path, source) in [
            ("project/settings.py", "MY_SET<CURSOR>TING = 1\n"),
            (
                "project/views.py",
                "from django.conf import settings\n\nassert settings.MY_<CURSOR>SETTING\n",
            ),
        ] {
            let mut builder = crate::tests::django_settings_test(&[]);
            if path != "project/settings.py" {
                builder.source("project/settings.py", "MY_SETTING = 1\n");
            }
            let test = builder.source(path, source).build();

            assert_eq!(
                test.prepare_rename(),
                "Cannot rename: `MY_SETTING` is a setting django reads by its name"
            );
            assert_eq!(test.rename("RENAMED"), "Cannot rename");
        }
    }

    /// a global of a module of split settings that the settings module binds again is no setting
    /// itself, but renaming it would rename the settings module's assignment with it
    #[test]
    fn rename_django_setting_a_split_settings_module_hides() {
        let test = crate::tests::django_settings_test(&[
            ("project/base.py", "DEB<CURSOR>UG = False\n"),
            (
                "project/settings.py",
                "from .base import *\n\nDEBUG = True\n",
            ),
        ])
        .build();

        assert_eq!(test.rename("RENAMED"), "Cannot rename");
    }

    /// a global the settings module imports is a setting under the name it binds there
    #[test]
    fn rename_django_setting_the_settings_module_imports() {
        let settings = "from .conf import MY_SECRET\nfrom .conf import OTHER as RENAMED_OTHER\n";
        let conf = "MY_SECRET = 1\nOTHER = 2\n";
        let views = "from django.conf import settings\n\nassert settings.RENAMED_OTHER\n";
        for (path, source, name) in [
            (
                "project/conf.py",
                "MY_SEC<CURSOR>RET = 1\nOTHER = 2\n",
                "MY_SECRET",
            ),
            (
                "project/settings.py",
                "from .conf import MY_SEC<CURSOR>RET\nfrom .conf import OTHER as RENAMED_OTHER\n",
                "MY_SECRET",
            ),
            (
                "project/settings.py",
                "from .conf import MY_SECRET\nfrom .conf import OTHER as RENAMED_<CURSOR>OTHER\n",
                "RENAMED_OTHER",
            ),
            (
                "project/views.py",
                "from django.conf import settings\n\nassert settings.RENAMED_<CURSOR>OTHER\n",
                "RENAMED_OTHER",
            ),
        ] {
            let mut builder = crate::tests::django_settings_test(&[]);
            for (other, text) in [
                ("project/settings.py", settings),
                ("project/conf.py", conf),
                ("project/views.py", views),
            ] {
                if other != path {
                    builder.source(other, text);
                }
            }
            let test = builder.source(path, source).build();

            assert_eq!(
                test.prepare_rename(),
                format!("Cannot rename: `{name}` is a setting django reads by its name"),
                "{path}"
            );
        }
    }

    /// a global imported into the settings module under another name keeps the setting's name
    /// when it is renamed
    #[test]
    fn rename_django_setting_alias_imports() {
        let test = crate::tests::django_settings_test(&[
            (
                "project/settings.py",
                "from .conf import OTHER as RENAMED_OTHER\n",
            ),
            ("project/conf.py", "OTH<CURSOR>ER = 2\n"),
            (
                "project/views.py",
                "from django.conf import settings\n\nassert settings.RENAMED_OTHER\n",
            ),
        ])
        .build();

        assert_snapshot!(test.rename("RENAMED"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> src/project/conf.py:1:1
          |
        1 | OTHER = 2
          | ^^^^^
          |
         ::: src/project/settings.py:1:19
          |
        1 | from .conf import OTHER as RENAMED_OTHER
          |                   -----
        ");
    }

    #[test]
    fn rename_django_field_rewrites_the_strings_naming_it() {
        let test = crate::goto_definition::test::django_lookup_test(
            r#"
from django.db import models

from blog.models import Book

class Shelf(models.Model):
    pla<CURSOR>ce = models.CharField(max_length=10)
    book = models.ForeignKey(Book, on_delete=models.CASCADE)

def q():
    Shelf.objects.order_by("-place", "book__title")
    Shelf.objects.filter(**{"place__icontains": "a"})
    # `Book` has no field `place`, so neither string names the one above
    Book.objects.order_by("place")
    Shelf.objects.order_by("book__place")
"#,
        );

        assert_snapshot!(test.rename("spot"), @r#"
        info[rename]: Rename symbol (found 3 locations)
          --> src/blog/queries.by:7:5
           |
         7 |     place = models.CharField(max_length=10)
           |     ^^^^^
           |
          ::: src/blog/queries.by:11:30
           |
        11 |     Shelf.objects.order_by("-place", "book__title")
           |                              -----
        12 |     Shelf.objects.filter(**{"place__icontains": "a"})
           |                              -----
        "#);
    }

    #[test]
    fn rename_django_field_from_a_string_naming_it() {
        let test = crate::goto_definition::test::django_lookup_test(
            r#"
from django.db import models

from blog.models import Book

class Shelf(models.Model):
    place = models.CharField(max_length=10)
    book = models.ForeignKey(Book, on_delete=models.CASCADE)

def q():
    Shelf.objects.order_by("-place", "book__title")
    Shelf.objects.filter(**{"pla<CURSOR>ce__icontains": "a"})
    Book.objects.order_by("place")
"#,
        );

        assert_snapshot!(test.rename("spot"), @r#"
        info[rename]: Rename symbol (found 3 locations)
          --> src/blog/queries.by:7:5
           |
         7 |     place = models.CharField(max_length=10)
           |     ^^^^^
           |
          ::: src/blog/queries.by:11:30
           |
        11 |     Shelf.objects.order_by("-place", "book__title")
           |                              -----
        12 |     Shelf.objects.filter(**{"place__icontains": "a"})
           |                              -----
        "#);
    }

    #[test]
    fn rename_django_relation_from_its_attname() {
        // the attname is the relation's name and `_id`, so the relation's name in it is offered,
        // and renaming it renames the relation
        let test = crate::goto_definition::test::django_lookup_test(
            r#"
from blog.models import Book

def q(book: Book):
    return book.auth<CURSOR>or_id
"#,
        );

        assert_snapshot!(test.prepare_rename(), @"Can rename symbol `author` at range 66..72");
        assert_snapshot!(test.rename("writer"), @"
        info[rename]: Rename symbol (found 2 locations)
          --> src/blog/models.py:10:5
           |
        10 |     author = models.ForeignKey(Author, on_delete=models.CASCADE)
           |     ^^^^^^
           |
          ::: src/blog/queries.by:5:17
           |
         5 |     return book.author_id
           |                 ------
        ");
    }

    #[test]
    fn rename_django_relation_rewrites_its_attname() {
        // django spells a to-one relation's attname `<name>_id` whatever its `db_column`, and
        // reads it wherever it reads the relation's name
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from django.db.models import F
from django.db.models.query_utils import Q

from blog.models import Book
from shelves.models import Shelf

def q(shelf: Shelf):
    Shelf.objects.filter(book_id=1)
    Shelf.objects.exclude(Q(book_id__in=[1]))
    Shelf.objects.order_by("-book_id", F("book_id"))
    Shelf.objects.update(book_id=1)
    Shelf.objects.create(book_id=1)
    Shelf(book_id=1)
    Book.objects.filter(shelf__book_id=1)
    shelf.book_id = shelf.book_id
    # `author_id` is `Book`'s, and `dict` reads no field
    Book.objects.filter(author_id=1)
    dict(book_id=1)
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

from blog.models import Book

class Shelf(models.Model):
    place = models.CharField(max_length=10)
    bo<CURSOR>ok = models.ForeignKey(Book, on_delete=models.CASCADE, db_column="volume")
"#,
        )
        .site_packages(
            "django/db/models/manager.pyi",
            "from typing import Any, Generic, TypeVar\n\
             from django.db.models.query import QuerySet\n\
             \n\
             _M = TypeVar(\"_M\")\n\
             \n\
             class Manager(Generic[_M]):\n\
             \x20   def filter(self, *args: Any, **kwargs: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def exclude(self, *args: Any, **kwargs: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def order_by(self, *field_names: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def update(self, **kwargs: Any) -> int: ...\n\
             \x20   def create(self, **kwargs: Any) -> _M: ...",
        )
        .site_packages(
            "django/db/models/query_utils.pyi",
            "from typing import Any\n\
             \n\
             class Q:\n\
             \x20   def __init__(self, *args: Any, _connector: Any = None, _negated: bool = False, **kwargs: Any) -> None: ...",
        )
        .build();

        assert_snapshot!(test.rename("volume"), @r#"
        info[rename]: Rename symbol (found 11 locations)
          --> src/shelves/models.py:8:5
           |
         8 |     book = models.ForeignKey(Book, on_delete=models.CASCADE, db_column="volume")
           |     ^^^^
           |
          ::: src/blog/queries.by:9:26
           |
         9 |     Shelf.objects.filter(book_id=1)
           |                          ----
        10 |     Shelf.objects.exclude(Q(book_id__in=[1]))
           |                             ----
        11 |     Shelf.objects.order_by("-book_id", F("book_id"))
           |                              ----         ----
        12 |     Shelf.objects.update(book_id=1)
           |                          ----
        13 |     Shelf.objects.create(book_id=1)
           |                          ----
        14 |     Shelf(book_id=1)
           |           ----
        15 |     Book.objects.filter(shelf__book_id=1)
           |                                ----
        16 |     shelf.book_id = shelf.book_id
           |           ----            ----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_its_display_method() {
        // django spells `get_<name>_display` from the name of a field with `choices`
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from shelves.models import Shelf

class Other:
    def get_color_display(self) -> str: ...

def q(shelf: Shelf, other: Other):
    shelf.get_color_display()
    Shelf.get_color_display
    other.get_color_display()
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

class Shelf(models.Model):
    co<CURSOR>lor = models.CharField(max_length=1, choices=[("r", "red")])
"#,
        )
        .build();

        assert_snapshot!(test.rename("hue"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> src/shelves/models.py:5:5
          |
        5 |     color = models.CharField(max_length=1, choices=[("r", "red")])
          |     ^^^^^
          |
         ::: src/blog/queries.by:8:15
          |
        8 |     shelf.get_color_display()
          |               -----
        9 |     Shelf.get_color_display
          |               -----
        "#);
    }

    #[test]
    fn rename_django_date_field_rewrites_its_navigation_methods() {
        // django spells `get_next_by_<name>` and `get_previous_by_<name>` from the name of a
        // date field that isn't `null=True`
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from shelves.models import Shelf

def q(shelf: Shelf):
    shelf.get_next_by_placed()
    shelf.get_previous_by_placed()
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

class Shelf(models.Model):
    pla<CURSOR>ced = models.DateField()
"#,
        )
        .build();

        assert_snapshot!(test.rename("put"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> src/shelves/models.py:5:5
          |
        5 |     placed = models.DateField()
          |     ^^^^^^
          |
         ::: src/blog/queries.by:5:23
          |
        5 |     shelf.get_next_by_placed()
          |                       ------
        6 |     shelf.get_previous_by_placed()
          |                           ------
        ");
    }

    #[test]
    fn rename_django_relation_rewrites_its_attname_in_a_serializer() {
        // a drf model serializer reads `book_id` in its `Meta.fields` as the attribute django
        // adds for the relation's attname
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from rest_framework import serializers

from shelves.models import Shelf

class ShelfSerializer(serializers.ModelSerializer):
    class Meta:
        model = Shelf
        fields = ["id", "book_id", "book"]
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

from blog.models import Book

class Shelf(models.Model):
    bo<CURSOR>ok = models.ForeignKey(Book, on_delete=models.CASCADE)
"#,
        )
        .site_packages("rest_framework/__init__.pyi", "")
        .site_packages(
            "rest_framework/serializers.pyi",
            "class ModelSerializer: ...",
        )
        .build();

        assert_snapshot!(test.rename("volume"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> src/shelves/models.py:7:5
          |
        7 |     book = models.ForeignKey(Book, on_delete=models.CASCADE)
          |     ^^^^
          |
         ::: src/blog/queries.by:9:26
          |
        9 |         fields = ["id", "book_id", "book"]
          |                          ----       ----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_its_display_method_in_a_serializer() {
        // a drf model serializer reads `get_color_display` in its `Meta.fields` as the method
        // django adds for the field, and a method of the serializer's own model of that name
        // isn't one
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from rest_framework import serializers

from shelves.models import Painted, Shelf

class ShelfSerializer(serializers.ModelSerializer):
    class Meta:
        model = Shelf
        fields = ["id", "color", "get_color_display", "get_next_by_placed"]

class PaintedSerializer(serializers.ModelSerializer):
    class Meta:
        model = Painted
        fields = ["get_color_display"]
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

class Shelf(models.Model):
    co<CURSOR>lor = models.CharField(max_length=1, choices=[("r", "red")])
    placed = models.DateField()

class Painted(models.Model):
    def get_color_display(self) -> str: ...
"#,
        )
        .site_packages("rest_framework/__init__.pyi", "")
        .site_packages(
            "rest_framework/serializers.pyi",
            "class ModelSerializer: ...",
        )
        .build();

        assert_snapshot!(test.rename("hue"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> src/shelves/models.py:5:5
          |
        5 |     color = models.CharField(max_length=1, choices=[("r", "red")])
          |     ^^^^^
          |
         ::: src/blog/queries.by:9:26
          |
        9 |         fields = ["id", "color", "get_color_display", "get_next_by_placed"]
          |                          -----        -----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_an_f_named_like_the_keyword_it_is_given_to() {
        // `update()`'s keywords are fields it sets, not names an `F()` reads
        let test = crate::goto_definition::test::django_lookup_test(
            r#"
from django.db import models

class Shelf(models.Model):
    pla<CURSOR>ce = models.CharField(max_length=10)

def q():
    Shelf.objects.update(place=models.F("place"))
"#,
        );

        assert_snapshot!(test.rename("spot"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> src/blog/queries.by:5:5
          |
        5 |     place = models.CharField(max_length=10)
          |     ^^^^^
        6 |
        7 | def q():
        8 |     Shelf.objects.update(place=models.F("place"))
          |                          -----           -----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_fields_of_an_inherited_form_meta() {
        // the derived `Meta` names no model of its own, and reads the one it derives from
        let mut builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from django import forms

from shop.models import Item

class ItemForm(forms.ModelForm):
    class Meta:
        model = Item
        fields = ["title"]

class DatedItemForm(ItemForm):
    class Meta(ItemForm.Meta):
        fields = ["title", "published"]
"#,
        );
        builder
            .site_packages(
                "django/forms/__init__.pyi",
                "from django.forms.models import ModelForm as ModelForm",
            )
            .site_packages(
                "django/forms/models.pyi",
                "class BaseModelForm: ...\n\
                 class ModelForm(BaseModelForm): ...",
            )
            .source(
                "shop/models.py",
                r#"
from django.db import models

class Item(models.Model):
    tit<CURSOR>le = models.CharField(max_length=200)
    published = models.DateField()
"#,
            );
        let test = builder.build();

        assert_snapshot!(test.rename("name"), @r#"
        info[rename]: Rename symbol (found 3 locations)
          --> src/shop/models.py:5:5
           |
         5 |     title = models.CharField(max_length=200)
           |     ^^^^^
           |
          ::: src/blog/queries.by:9:20
           |
         9 |         fields = ["title"]
           |                    -----
        10 |
        11 | class DatedItemForm(ItemForm):
        12 |     class Meta(ItemForm.Meta):
        13 |         fields = ["title", "published"]
           |                    -----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_options_of_an_abstract_models_meta() {
        // `Item` reads the ordering of the `Meta` it inherits, which names `Stamped.stamp`
        let mut builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from shelves.models import Item

def q():
    Item.objects.order_by("stamp")
"#,
        );
        builder
            .with_django_settings()
            .site_packages(
                "django/db/models/base.pyi",
                "from typing import Any, ClassVar\n\
                 from typing_extensions import Self\n\
                 from django.db.models.manager import Manager\n\
                 \n\
                 class ModelBase(type): ...\n\
                 \n\
                 class Model(metaclass=ModelBase):\n\
                 \x20   objects: ClassVar[Manager[Self]]\n\
                 \x20   pk: Any",
            )
            .source(
                "manage.py",
                "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
            )
            .source("settings.py", "INSTALLED_APPS = ['shelves']\n")
            .source("shelves/__init__.py", "")
            .source(
                "shelves/models.py",
                r#"
from django.db import models

class Stamped(models.Model):
    sta<CURSOR>mp = models.DateField()

    class Meta:
        abstract = True
        ordering = ["-stamp"]

class Item(Stamped):
    sku = models.CharField(max_length=10)
"#,
            );
        let test = builder.build();

        assert_snapshot!(test.rename("day"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> src/shelves/models.py:5:5
          |
        5 |     stamp = models.DateField()
          |     ^^^^^
        6 |
        7 |     class Meta:
        8 |         abstract = True
        9 |         ordering = ["-stamp"]
          |                       -----
          |
         ::: src/blog/queries.by:5:28
          |
        5 |     Item.objects.order_by("stamp")
          |                            -----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_relations_and_fields_a_queryset_method_names() {
        let mut builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from shop.models import Novel

def q(novels: list[Novel]):
    Novel.objects.order_by("author")
    Novel.objects.select_related("author")
    Novel.objects.prefetch_related("author")
    Novel.objects.bulk_update(novels, ["author"])
"#,
        );
        builder
            .source(
                "shop/models.py",
                r#"
from django.db import models

class Writer(models.Model):
    name = models.CharField(max_length=100)

class Novel(models.Model):
    auth<CURSOR>or = models.ForeignKey(Writer, on_delete=models.CASCADE)
"#,
            )
            .site_packages(
                "django/db/models/manager.pyi",
                "from typing import Any, Generic, TypeVar\n\
             from django.db.models.query import QuerySet\n\
             \n\
             _M = TypeVar(\"_M\")\n\
             \n\
             class Manager(Generic[_M]):\n\
             \x20   def order_by(self, *field_names: str) -> QuerySet[_M, _M]: ...\n\
             \x20   def select_related(self, *fields: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def prefetch_related(self, *lookups: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def bulk_update(self, objs: Any, fields: Any) -> int: ...",
            );
        let test = builder.build();

        assert_snapshot!(test.rename("writer"), @r#"
        info[rename]: Rename symbol (found 5 locations)
         --> src/shop/models.py:8:5
          |
        8 |     author = models.ForeignKey(Writer, on_delete=models.CASCADE)
          |     ^^^^^^
          |
         ::: src/blog/queries.by:5:29
          |
        5 |     Novel.objects.order_by("author")
          |                             ------
        6 |     Novel.objects.select_related("author")
          |                                   ------
        7 |     Novel.objects.prefetch_related("author")
          |                                     ------
        8 |     Novel.objects.bulk_update(novels, ["author"])
          |                                         ------
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_names_get_or_create_bulk_create_in_bulk_and_dates_take() {
        let mut builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from shop.models import Novel

def q(novels: list[Novel]):
    Novel.objects.get_or_create(title="x", defaults={"published": None})
    Novel.objects.bulk_create(novels, update_conflicts=True, update_fields=["published"])
    Novel.objects.in_bulk([], field_name="published")
    Novel.objects.dates("published", "year")
"#,
        );
        builder
            .source(
                "shop/models.py",
                r#"
from django.db import models

class Novel(models.Model):
    title = models.CharField(max_length=100)
    publi<CURSOR>shed = models.DateField()
"#,
            )
            .site_packages(
                "django/db/models/manager.pyi",
                "from typing import Any, Generic, TypeVar\n\
             from django.db.models.query import QuerySet\n\
             \n\
             _M = TypeVar(\"_M\")\n\
             \n\
             class Manager(Generic[_M]):\n\
             \x20   def get_or_create(self, defaults: Any = None, **kwargs: Any) -> tuple[_M, bool]: ...\n\
             \x20   def bulk_create(self, objs: Any, batch_size: Any = None, ignore_conflicts: bool = False, update_conflicts: bool = False, update_fields: Any = None, unique_fields: Any = None) -> list[_M]: ...\n\
             \x20   def in_bulk(self, id_list: Any = None, *, field_name: str = \"pk\") -> dict[Any, _M]: ...\n\
             \x20   def dates(self, field_name: str, kind: str, order: str = \"ASC\") -> QuerySet[_M, Any]: ...",
            );
        let test = builder.build();

        assert_snapshot!(test.rename("issued"), @r#"
        info[rename]: Rename symbol (found 5 locations)
         --> src/shop/models.py:6:5
          |
        6 |     published = models.DateField()
          |     ^^^^^^^^^
          |
         ::: src/blog/queries.by:5:55
          |
        5 |     Novel.objects.get_or_create(title="x", defaults={"published": None})
          |                                                       ---------
        6 |     Novel.objects.bulk_create(novels, update_conflicts=True, update_fields=["published"])
          |                                                                              ---------
        7 |     Novel.objects.in_bulk([], field_name="published")
          |                                           ---------
        8 |     Novel.objects.dates("published", "year")
          |                          ---------
        "#);
    }

    #[test]
    fn rename_django_field_leaves_a_reverse_name_spelled_like_it() {
        // `related_name` names the relation from `Book`, so `"book"` read on `Book` is renamed
        // only with it
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book
from shelves.models import Shelf

def q():
    Shelf.objects.order_by("book__title")
    Book.objects.order_by("book__place")
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

from blog.models import Book

class Shelf(models.Model):
    bo<CURSOR>ok = models.ForeignKey(Book, on_delete=models.CASCADE, related_name="book")
    place = models.CharField(max_length=10)
"#,
        )
        .build();

        assert_snapshot!(test.rename("volume"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> src/shelves/models.py:7:5
          |
        7 |     book = models.ForeignKey(Book, on_delete=models.CASCADE, related_name="book")
          |     ^^^^
          |
         ::: src/blog/queries.by:6:29
          |
        6 |     Shelf.objects.order_by("book__title")
          |                             ----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_keywords_naming_it() {
        // each keyword a queryset method reads as a field, and each segment of one naming it
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from django.db.models.query_utils import Q

from blog.models import Book
from shelves.models import Shelf

def q():
    Shelf.objects.filter(place="a")
    Shelf.objects.exclude(Q(place__icontains="a") | ~Q(place="b"))
    Shelf.objects.get_or_create(place="a", defaults={"place": "b"})
    Shelf.objects.update(place="b")
    Shelf.objects.create(place="c")
    Book.objects.filter(shelf__place="a")
    # `Book` has no field `place`, and `dict` reads no field
    Book.objects.filter(place="a")
    dict(place="a")
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

from blog.models import Book

class Shelf(models.Model):
    pla<CURSOR>ce = models.CharField(max_length=10)
    book = models.ForeignKey(Book, on_delete=models.CASCADE)
"#,
        )
        .site_packages(
            "django/db/models/manager.pyi",
            "from typing import Any, Generic, TypeVar\n\
             from django.db.models.query import QuerySet\n\
             \n\
             _M = TypeVar(\"_M\")\n\
             \n\
             class Manager(Generic[_M]):\n\
             \x20   def filter(self, *args: Any, **kwargs: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def exclude(self, *args: Any, **kwargs: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def get_or_create(self, defaults: Any = None, **kwargs: Any) -> tuple[_M, bool]: ...\n\
             \x20   def update(self, **kwargs: Any) -> int: ...\n\
             \x20   def create(self, **kwargs: Any) -> _M: ...",
        )
        .site_packages(
            "django/db/models/query_utils.pyi",
            "from typing import Any\n\
             \n\
             class Q:\n\
             \x20   def __init__(self, *args: Any, _connector: Any = None, _negated: bool = False, **kwargs: Any) -> None: ...\n\
             \x20   def __or__(self, other: Q) -> Q: ...\n\
             \x20   def __invert__(self) -> Q: ...",
        )
        .build();

        assert_snapshot!(test.rename("spot"), @r#"
        info[rename]: Rename symbol (found 9 locations)
          --> src/shelves/models.py:7:5
           |
         7 |     place = models.CharField(max_length=10)
           |     ^^^^^
           |
          ::: src/blog/queries.by:8:26
           |
         8 |     Shelf.objects.filter(place="a")
           |                          -----
         9 |     Shelf.objects.exclude(Q(place__icontains="a") | ~Q(place="b"))
           |                             -----                      -----
        10 |     Shelf.objects.get_or_create(place="a", defaults={"place": "b"})
           |                                 -----                 -----
        11 |     Shelf.objects.update(place="b")
           |                          -----
        12 |     Shelf.objects.create(place="c")
           |                          -----
        13 |     Book.objects.filter(shelf__place="a")
           |                                -----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_qs_annotate_adds() {
        // a `Q` `annotate()` or `alias()` adds resolves against the model, an earlier keyword's
        // name aside
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from django.db.models.query_utils import Q

from shelves.models import Shelf

def q():
    Shelf.objects.annotate(n=Q(place="a") | ~Q(place__in=["b"]))
    Shelf.objects.alias(place2=Q(place="a"), n=Q(place2=True))
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

class Shelf(models.Model):
    pla<CURSOR>ce = models.CharField(max_length=10)
"#,
        )
        .site_packages(
            "django/db/models/manager.pyi",
            "from typing import Any, Generic, TypeVar\n\
             from django.db.models.query import QuerySet\n\
             \n\
             _M = TypeVar(\"_M\")\n\
             \n\
             class Manager(Generic[_M]):\n\
             \x20   def annotate(self, *args: Any, **kwargs: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def alias(self, *args: Any, **kwargs: Any) -> QuerySet[_M, _M]: ...",
        )
        .site_packages(
            "django/db/models/query_utils.pyi",
            "from typing import Any\n\
             \n\
             class Q:\n\
             \x20   def __init__(self, *args: Any, _connector: Any = None, _negated: bool = False, **kwargs: Any) -> None: ...\n\
             \x20   def __or__(self, other: Q) -> Q: ...\n\
             \x20   def __invert__(self) -> Q: ...",
        )
        .build();

        assert_snapshot!(test.rename("spot"), @r#"
        info[rename]: Rename symbol (found 4 locations)
         --> src/shelves/models.py:5:5
          |
        5 |     place = models.CharField(max_length=10)
          |     ^^^^^
          |
         ::: src/blog/queries.by:7:32
          |
        7 |     Shelf.objects.annotate(n=Q(place="a") | ~Q(place__in=["b"]))
          |                                -----           -----
        8 |     Shelf.objects.alias(place2=Q(place="a"), n=Q(place2=True))
          |                                  -----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_qs_an_expression_holds() {
        // an aggregate's `filter` and a `When`, its keywords included, resolve against the model
        // wherever the query resolves the expression holding them. a `Value` resolves nothing
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from django.db.models.aggregates import Count
from django.db.models.expressions import Case, Value, When
from django.db.models.query_utils import Q

from shelves.models import Shelf

def q():
    Shelf.objects.annotate(n=Count("id", filter=Q(place="a")))
    Shelf.objects.aggregate(n=Count("id", filter=Q(place="a")))
    Shelf.objects.annotate(n=Case(When(Q(place="a"), then=1), When(place="b", then=2), default=0))
    Shelf.objects.annotate(n=Value(Q(place="c")))
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

class Shelf(models.Model):
    pla<CURSOR>ce = models.CharField(max_length=10)
"#,
        )
        .site_packages(
            "django/db/models/manager.pyi",
            "from typing import Any, Generic, TypeVar\n\
             from django.db.models.query import QuerySet\n\
             \n\
             _M = TypeVar(\"_M\")\n\
             \n\
             class Manager(Generic[_M]):\n\
             \x20   def annotate(self, *args: Any, **kwargs: Any) -> QuerySet[_M, _M]: ...\n\
             \x20   def aggregate(self, *args: Any, **kwargs: Any) -> dict[str, Any]: ...",
        )
        .site_packages(
            "django/db/models/expressions.pyi",
            "from typing import Any\n\
             \n\
             class F:\n\
             \x20   def __init__(self, name: str) -> None: ...\n\
             class Expression: ...\n\
             class Func(Expression):\n\
             \x20   def __init__(self, *expressions: Any, output_field: Any = None, **extra: Any) -> None: ...\n\
             class Value(Expression):\n\
             \x20   def __init__(self, value: Any, output_field: Any = None) -> None: ...\n\
             class When(Expression):\n\
             \x20   def __init__(self, condition: Any = None, then: Any = None, **lookups: Any) -> None: ...\n\
             class Case(Expression):\n\
             \x20   def __init__(self, *cases: Any, default: Any = None, output_field: Any = None) -> None: ...",
        )
        .site_packages(
            "django/db/models/aggregates.pyi",
            "from typing import Any\n\
             from django.db.models.expressions import Func\n\
             \n\
             class Aggregate(Func):\n\
             \x20   def __init__(self, *expressions: Any, filter: Any = None, **extra: Any) -> None: ...\n\
             class Count(Aggregate): ...",
        )
        .site_packages(
            "django/db/models/query_utils.pyi",
            "from typing import Any\n\
             \n\
             class Q:\n\
             \x20   def __init__(self, *args: Any, _connector: Any = None, _negated: bool = False, **kwargs: Any) -> None: ...",
        )
        .build();

        assert_snapshot!(test.rename("spot"), @r#"
        info[rename]: Rename symbol (found 5 locations)
          --> src/shelves/models.py:5:5
           |
         5 |     place = models.CharField(max_length=10)
           |     ^^^^^
           |
          ::: src/blog/queries.by:9:51
           |
         9 |     Shelf.objects.annotate(n=Count("id", filter=Q(place="a")))
           |                                                   -----
        10 |     Shelf.objects.aggregate(n=Count("id", filter=Q(place="a")))
           |                                                    -----
        11 |     Shelf.objects.annotate(n=Case(When(Q(place="a"), then=1), When(place="b", then=2), default=0))
           |                                          -----                     -----
        "#);
    }

    #[test]
    fn rename_django_field_from_a_keyword_naming_it() {
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book
from shelves.models import Shelf

def q():
    Shelf.objects.filter(place="a")
    Book.objects.filter(shelf__pla<CURSOR>ce="a")
"#,
        )
        .with_django_settings()
        .source(
            "manage.py",
            "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
        )
        .source("settings.py", "INSTALLED_APPS = ['blog', 'shelves']\n")
        .source("blog/__init__.py", "")
        .source("shelves/__init__.py", "")
        .source(
            "shelves/models.py",
            r#"
from django.db import models

from blog.models import Book

class Shelf(models.Model):
    place = models.CharField(max_length=10)
    book = models.ForeignKey(Book, on_delete=models.CASCADE)
"#,
        )
        .build();

        assert_snapshot!(test.rename("spot"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> src/shelves/models.py:7:5
          |
        7 |     place = models.CharField(max_length=10)
          |     ^^^^^
          |
         ::: src/blog/queries.by:6:26
          |
        6 |     Shelf.objects.filter(place="a")
          |                          -----
        7 |     Book.objects.filter(shelf__place="a")
          |                                -----
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_lookup_expressions_naming_it() {
        // a lookup expression lowers to the keyword of its path, its leading name included
        let test = crate::goto_definition::test::django_lookup_test(
            r#"
from blog.models import Book

def q():
    Book.objects.filter(author.name == "a")
    Book.objects.filter(auth<CURSOR>or == None)
"#,
        );

        assert_snapshot!(test.rename("writer"), @r#"
        info[rename]: Rename symbol (found 3 locations)
          --> src/blog/models.py:10:5
           |
        10 |     author = models.ForeignKey(Author, on_delete=models.CASCADE)
           |     ^^^^^^
           |
          ::: src/blog/queries.by:5:25
           |
         5 |     Book.objects.filter(author.name == "a")
           |                         ------
         6 |     Book.objects.filter(author == None)
           |                         ------
        "#);
    }

    #[test]
    fn rename_django_field_rewrites_the_strings_of_another_file() {
        let test = crate::goto_definition::test::django_lookup_builder(
            r#"
from django.db import models

class Shelf(models.Model):
    pla<CURSOR>ce = models.CharField(max_length=10)
"#,
        )
        .source(
            "blog/views.py",
            r#"
from blog.queries import Shelf

def v():
    Shelf.objects.filter(**{"place__icontains": "a"})
"#,
        )
        .build();

        assert_snapshot!(test.rename("spot"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> src/blog/queries.by:5:5
          |
        5 |     place = models.CharField(max_length=10)
          |     ^^^^^
          |
         ::: src/blog/views.py:5:30
          |
        5 |     Shelf.objects.filter(**{"place__icontains": "a"})
          |                              -----
        "#);
    }

    /// basedpython: an `extension` method's call sites. `references` found them
    /// all along; rename edited only the `def` and reported success, which left
    /// every call broken.
    #[test]
    fn rename_extension_method_edits_its_call_sites() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "\
extension list:
    def second(self) -> int:
        return 0

xs: list[int] = [1, 2, 3]
print(xs.<CURSOR>second())
print(xs.second())
",
            )
            .build();

        assert_snapshot!(test.rename("second_item"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.by:2:9
          |
        2 |     def second(self) -> int:
          |         ^^^^^^
          |
         ::: main.by:6:10
          |
        6 | print(xs.second())
          |          ------
        7 | print(xs.second())
          |          ------
        ");
    }

    /// basedpython: a name a `let` pattern binds. The binder had no scope
    /// recorded for it, so rename edited the uses and left `let (a, b) :=`
    /// naming something that no longer existed.
    #[test]
    fn rename_let_destructuring_binder_edits_the_binder() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "\
def f() -> tuple[int, str]:
    return (1, \"a\")

let (a, b) := f()
print(<CURSOR>a)
print(a)
",
            )
            .build();

        assert_snapshot!(test.rename("first"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.by:4:6
          |
        4 | let (a, b) := f()
          |      ^
        5 | print(a)
          |       -
        6 | print(a)
          |       -
        ");
    }

    /// basedpython: a type parameter's keyword fields name it in its own file and in every file
    /// its generic is used in
    #[test]
    fn rename_type_parameter_edits_its_keyword_fields_across_files() {
        let test = CursorTest::builder()
            .source("lib.by", "class A[<CURSOR>Foo]\n\nx: A[Foo=int]\n")
            .source("main.by", "from lib import A\n\ny: A[Foo=str]\n")
            .build();

        assert_snapshot!(test.rename("Bar"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> lib.by:1:9
          |
        1 | class A[Foo]
          |         ^^^
        2 |
        3 | x: A[Foo=int]
          |      ---
          |
         ::: main.by:3:6
          |
        3 | y: A[Foo=str]
          |      ---
        ");
    }

    #[test]
    fn rename_does_not_mix_global_and_nonlocal_comprehension_walruses() {
        let test = cursor_test(
            "
last = 0

def outer():
    last = 1

    def write_global():
        global last
        [(last := global_item) for global_item in [2]]

    def write_nonlocal():
        nonlocal last
        [(last := nonlocal_item) for nonlocal_item in [3]]

    write_global()
    write_nonlocal()
    return la<CURSOR>st
",
        );

        assert_snapshot!(test.rename("result"), @"
        info[rename]: Rename symbol (found 4 locations)
          --> main.py:5:5
           |
         5 |     last = 1
           |     ^^^^
           |
          ::: main.py:12:18
           |
        12 |         nonlocal last
           |                  ----
        13 |         [(last := nonlocal_item) for nonlocal_item in [3]]
           |           ----
        14 |
        15 |     write_global()
        16 |     write_nonlocal()
        17 |     return last
           |            ----
        ");
    }

    #[test]
    fn rename_comprehension_walrus_in_function() {
        let test = cursor_test(
            "
def f(items):
    [(la<CURSOR>st := item) for item in items]
    return last
",
        );

        assert_snapshot!(test.rename("result"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:7
          |
        3 |     [(last := item) for item in items]
          |       ^^^^
        4 |     return last
          |            ----
        ");
    }

    #[test]
    fn rename_comprehension_walrus_across_files() {
        let test = CursorTest::builder()
            .source("lib.py", "[(la<CURSOR>st := item) for item in [1]]\n")
            .source("main.py", "from lib import last\nprint(last)\n")
            .build();

        assert_snapshot!(test.rename("result"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> lib.py:1:3
          |
        1 | [(last := item) for item in [1]]
          |   ^^^^
          |
         ::: main.py:1:17
          |
        1 | from lib import last
          |                 ----
        2 | print(last)
          |       ----
        ");
    }

    #[test]
    fn cannot_rename_earlier_mapping_capture() {
        let first = cursor_test(
            "
            match x:
                case {**re<CURSOR>st, **rest}: print(rest)
            ",
        );
        assert_eq!(first.rename("tail"), "Cannot rename");
    }

    #[test]
    fn recovered_mapping_capture_cannot_rename_global() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                "
                first = 1

                def f(subject):
                    match subject:
                        case 1 + {**fi<CURSOR>rst, **last}: pass
                ",
            )
            .source(
                "main.py",
                "
                from lib import first
                print(first)
                ",
            )
            .build();

        assert_eq!(test.rename("other"), "Cannot rename");
    }

    #[test]
    fn renaming_global_skips_recovered_mapping_capture() {
        let test = cursor_test(
            "
            fi<CURSOR>rst = 1

            def f(subject):
                match subject:
                    case 1 + {**first, **last}: pass
                return first
            ",
        );

        assert_snapshot!(test.rename("other"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:2:1
          |
        2 | first = 1
          | ^^^^^
        3 |
        4 | def f(subject):
        5 |     match subject:
        6 |         case 1 + {**first, **last}: pass
        7 |     return first
          |            -----
        ");
    }

    #[test]
    fn rename_last_mapping_capture() {
        let last = cursor_test(
            "
            match x:
                case {**first, **la<CURSOR>st}: print(last)
            ",
        );
        assert_snapshot!(last.rename("tail"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:22
          |
        3 |     case {**first, **last}: print(last)
          |                      ^^^^         ----
        ");
    }

    #[test]
    fn prepare_rename_parameter() {
        let test = cursor_test(
            "
def func(<CURSOR>value: int) -> int:
    value *= 2
    return value

value = 0
",
        );

        assert_snapshot!(test.prepare_rename(), @"Can rename symbol `value` at range 10..15");
    }

    #[test]
    fn rename_parameter() {
        let test = cursor_test(
            "
def func(<CURSOR>value: int) -> int:
    value *= 2
    return value

func(value=42)
",
        );

        assert_snapshot!(test.rename("number"), @"
        info[rename]: Rename symbol (found 4 locations)
         --> main.py:2:10
          |
        2 | def func(value: int) -> int:
          |          ^^^^^
        3 |     value *= 2
          |     -----
        4 |     return value
          |            -----
        5 |
        6 | func(value=42)
          |      -----
        ");
    }

    #[test]
    fn rename_function() {
        let test = cursor_test(
            "
def fu<CURSOR>nc():
    pass

result1 = func()
x = func
",
        );

        assert_snapshot!(test.rename("calculate"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:5
          |
        2 | def func():
          |     ^^^^
        3 |     pass
        4 |
        5 | result1 = func()
          |           ----
        6 | x = func
          |     ----
        ");
    }

    #[test]
    fn rename_class() {
        let test = cursor_test(
            "
class My<CURSOR>Class:
    def __init__(self):
        pass

obj1 = MyClass()
cls = MyClass
",
        );

        assert_snapshot!(test.rename("MyNewClass"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:7
          |
        2 | class MyClass:
          |       ^^^^^^^
        3 |     def __init__(self):
        4 |         pass
        5 |
        6 | obj1 = MyClass()
          |        -------
        7 | cls = MyClass
          |       -------
        ");
    }

    #[test]
    fn rename_invalid_name() {
        let test = cursor_test(
            "
def fu<CURSOR>nc():
    pass
",
        );

        assert_snapshot!(test.rename(""), @"Cannot rename");
        assert_snapshot!(test.rename("valid_name"), @"
        info[rename]: Rename symbol (found 1 locations)
         --> main.py:2:5
          |
        2 | def func():
          |     ^^^^
        ");
    }

    #[test]
    fn multi_file_function_rename() {
        let test = CursorTest::builder()
            .source(
                "utils.py",
                "
def fu<CURSOR>nc(x):
    return x * 2
",
            )
            .source(
                "module.py",
                "
from utils import func

def test(data):
    return func(data)
",
            )
            .source(
                "app.py",
                "
from utils import helper_function

class DataProcessor:
    def __init__(self):
        self.multiplier = helper_function

    def process(self, value):
        return helper_function(value)
",
            )
            .build();

        assert_snapshot!(test.rename("utility_function"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> utils.py:2:5
          |
        2 | def func(x):
          |     ^^^^
          |
         ::: module.py:2:19
          |
        2 | from utils import func
          |                   ----
        3 |
        4 | def test(data):
        5 |     return func(data)
          |            ----
        ");
    }

    #[test]
    fn multi_file_parameter_rename_updates_keyword_argument_labels() {
        let test = CursorTest::builder()
            .source(
                "example_rename_2.py",
                "
class ExampleClass:
    def __init__(self, <CURSOR>old_name: str) -> None:
        self.old_name = old_name
",
            )
            .source(
                "example_rename.py",
                r#"
from example_rename_2 import ExampleClass

instance = ExampleClass(old_name="test")
"#,
            )
            .build();

        assert_snapshot!(test.rename("new_name"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> example_rename_2.py:3:24
          |
        3 |     def __init__(self, old_name: str) -> None:
          |                        ^^^^^^^^
        4 |         self.old_name = old_name
          |                         --------
          |
         ::: example_rename.py:4:25
          |
        4 | instance = ExampleClass(old_name="test")
          |                         --------
        "#);
    }

    #[test]
    fn rename_string_annotation1() {
        let test = cursor_test(
            r#"
        a: "MyCla<CURSOR>ss" = 1

        class MyClass:
            """some docs"""
        "#,
        );

        assert_snapshot!(test.rename("MyNewClass"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:2:5
          |
        2 | a: "MyClass" = 1
          |     ^^^^^^^
        3 |
        4 | class MyClass:
          |       -------
        "#);
    }

    #[test]
    fn rename_string_annotation2() {
        let test = cursor_test(
            r#"
        a: "None | MyCl<CURSOR>ass" = 1

        class MyClass:
            """some docs"""
        "#,
        );

        assert_snapshot!(test.rename("MyNewClass"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:2:12
          |
        2 | a: "None | MyClass" = 1
          |            ^^^^^^^
        3 |
        4 | class MyClass:
          |       -------
        "#);
    }

    #[test]
    fn rename_string_annotation3() {
        let test = cursor_test(
            r#"
        a: "None |<CURSOR> MyClass" = 1

        class MyClass:
            """some docs"""
        "#,
        );

        assert_snapshot!(test.rename("MyNewClass"), @"Cannot rename");
    }

    #[test]
    fn rename_string_annotation4() {
        let test = cursor_test(
            r#"
        a: "None | MyClass<CURSOR>" = 1

        class MyClass:
            """some docs"""
        "#,
        );

        assert_snapshot!(test.rename("MyNewClass"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:2:12
          |
        2 | a: "None | MyClass" = 1
          |            ^^^^^^^
        3 |
        4 | class MyClass:
          |       -------
        "#);
    }

    #[test]
    fn rename_string_annotation5() {
        let test = cursor_test(
            r#"
        a: "None | MyClass"<CURSOR> = 1

        class MyClass:
            """some docs"""
        "#,
        );

        assert_snapshot!(test.rename("MyNewClass"), @"Cannot rename");
    }

    #[test]
    fn rename_string_annotation_dangling1() {
        let test = cursor_test(
            r#"
        a: "MyCl<CURSOR>ass |" = 1

        class MyClass:
            """some docs"""
        "#,
        );

        assert_snapshot!(test.rename("MyNewClass"), @"Cannot rename");
    }

    #[test]
    fn rename_string_annotation_dangling2() {
        let test = cursor_test(
            r#"
        a: "MyCl<CURSOR>ass | No" = 1

        class MyClass:
            """some docs"""
        "#,
        );

        assert_snapshot!(test.rename("MyNewClass"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:2:5
          |
        2 | a: "MyClass | No" = 1
          |     ^^^^^^^
        3 |
        4 | class MyClass:
          |       -------
        "#);
    }

    #[test]
    fn rename_string_annotation_dangling3() {
        let test = cursor_test(
            r#"
        a: "MyClass | N<CURSOR>o" = 1

        class MyClass:
            """some docs"""
        "#,
        );

        assert_snapshot!(test.rename("MyNewClass"), @"Cannot rename");
    }

    #[test]
    fn rename_match_name_stmt() {
        let test = cursor_test(
            r#"
            def my_func(command: str):
                match command.split():
                    case ["get", a<CURSOR>b]:
                        x = ab
            "#,
        );

        assert_snapshot!(test.rename("XY"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:4:22
          |
        4 |         case ["get", ab]:
          |                      ^^
        5 |             x = ab
          |                 --
        "#);
    }

    #[test]
    fn rename_match_name_binding() {
        let test = cursor_test(
            r#"
            def my_func(command: str):
                match command.split():
                    case ["get", ab]:
                        x = a<CURSOR>b
            "#,
        );

        assert_snapshot!(test.rename("XY"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:4:22
          |
        4 |         case ["get", ab]:
          |                      ^^
        5 |             x = ab
          |                 --
        "#);
    }

    #[test]
    fn rename_match_rest_stmt() {
        let test = cursor_test(
            r#"
            def my_func(command: str):
                match command.split():
                    case ["get", *a<CURSOR>b]:
                        x = ab
            "#,
        );

        assert_snapshot!(test.rename("XY"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:4:23
          |
        4 |         case ["get", *ab]:
          |                       ^^
        5 |             x = ab
          |                 --
        "#);
    }

    #[test]
    fn rename_match_rest_binding() {
        let test = cursor_test(
            r#"
            def my_func(command: str):
                match command.split():
                    case ["get", *ab]:
                        x = a<CURSOR>b
            "#,
        );

        assert_snapshot!(test.rename("XY"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:4:23
          |
        4 |         case ["get", *ab]:
          |                       ^^
        5 |             x = ab
          |                 --
        "#);
    }

    #[test]
    fn rename_match_as_stmt() {
        let test = cursor_test(
            r#"
            def my_func(command: str):
                match command.split():
                    case ["get", ("a" | "b") as a<CURSOR>b]:
                        x = ab
            "#,
        );

        assert_snapshot!(test.rename("XY"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:4:37
          |
        4 |         case ["get", ("a" | "b") as ab]:
          |                                     ^^
        5 |             x = ab
          |                 --
        "#);
    }

    #[test]
    fn rename_match_as_binding() {
        let test = cursor_test(
            r#"
            def my_func(command: str):
                match command.split():
                    case ["get", ("a" | "b") as ab]:
                        x = a<CURSOR>b
            "#,
        );

        assert_snapshot!(test.rename("XY"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:4:37
          |
        4 |         case ["get", ("a" | "b") as ab]:
          |                                     ^^
        5 |             x = ab
          |                 --
        "#);
    }

    #[test]
    fn rename_match_keyword_stmt() {
        let test = cursor_test(
            r#"
            class Click:
                __match_args__ = ("position", "button")
                def __init__(self, pos, btn):
                    self.position: int = pos
                    self.button: str = btn

            def my_func(event: Click):
                match event:
                    case Click(x, button=a<CURSOR>b):
                        x = ab
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 2 locations)
          --> main.py:10:30
           |
        10 |         case Click(x, button=ab):
           |                              ^^
        11 |             x = ab
           |                 --
        ");
    }

    #[test]
    fn rename_match_keyword_binding() {
        let test = cursor_test(
            r#"
            class Click:
                __match_args__ = ("position", "button")
                def __init__(self, pos, btn):
                    self.position: int = pos
                    self.button: str = btn

            def my_func(event: Click):
                match event:
                    case Click(x, button=ab):
                        x = a<CURSOR>b
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 2 locations)
          --> main.py:10:30
           |
        10 |         case Click(x, button=ab):
           |                              ^^
        11 |             x = ab
           |                 --
        ");
    }

    #[test]
    fn rename_match_class_name() {
        let test = cursor_test(
            r#"
            class Click:
                __match_args__ = ("position", "button")
                def __init__(self, pos, btn):
                    self.position: int = pos
                    self.button: str = btn

            def my_func(event: Click):
                match event:
                    case Cl<CURSOR>ick(x, button=ab):
                        x = ab
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 3 locations)
          --> main.py:2:7
           |
         2 | class Click:
           |       ^^^^^
           |
          ::: main.py:8:20
           |
         8 | def my_func(event: Click):
           |                    -----
         9 |     match event:
        10 |         case Click(x, button=ab):
           |              -----
        ");
    }

    #[test]
    fn rename_match_class_field_name() {
        let test = cursor_test(
            r#"
            class Click:
                __match_args__ = ("position", "button")
                def __init__(self, pos, btn):
                    self.position: int = pos
                    self.button: str = btn

            def my_func(event: Click):
                match event:
                    case Click(x, but<CURSOR>ton=ab):
                        x = ab
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"Cannot rename");
    }

    #[test]
    fn rename_typevar_name_stmt() {
        let test = cursor_test(
            r#"
            type Alias1[A<CURSOR>B: int = bool] = tuple[AB, list[AB]]
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:13
          |
        2 | type Alias1[AB: int = bool] = tuple[AB, list[AB]]
          |             ^^                      --       --
        ");
    }

    #[test]
    fn rename_typevar_name_binding() {
        let test = cursor_test(
            r#"
            type Alias1[AB: int = bool] = tuple[A<CURSOR>B, list[AB]]
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:13
          |
        2 | type Alias1[AB: int = bool] = tuple[AB, list[AB]]
          |             ^^                      --       --
        ");
    }

    #[test]
    fn rename_typevar_spec_stmt() {
        let test = cursor_test(
            r#"
            from typing import Callable
            type Alias2[**A<CURSOR>B = [int, str]] = Callable[AB, tuple[AB]]
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:3:15
          |
        3 | type Alias2[**AB = [int, str]] = Callable[AB, tuple[AB]]
          |               ^^                          --        --
        ");
    }

    #[test]
    fn rename_typevar_spec_binding() {
        let test = cursor_test(
            r#"
            from typing import Callable
            type Alias2[**AB = [int, str]] = Callable[A<CURSOR>B, tuple[AB]]
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:3:15
          |
        3 | type Alias2[**AB = [int, str]] = Callable[AB, tuple[AB]]
          |               ^^                          --        --
        ");
    }

    #[test]
    fn rename_typevar_tuple_stmt() {
        let test = cursor_test(
            r#"
            type Alias3[*A<CURSOR>B = ()] = tuple[tuple[*AB], tuple[*AB]]
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:14
          |
        2 | type Alias3[*AB = ()] = tuple[tuple[*AB], tuple[*AB]]
          |              ^^                      --          --
        ");
    }

    #[test]
    fn rename_typevar_tuple_binding() {
        let test = cursor_test(
            r#"
            type Alias3[*AB = ()] = tuple[tuple[*A<CURSOR>B], tuple[*AB]]
            "#,
        );

        assert_snapshot!(test.rename("XY"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:14
          |
        2 | type Alias3[*AB = ()] = tuple[tuple[*AB], tuple[*AB]]
          |              ^^                      --          --
        ");
    }

    #[test]
    fn cannot_rename_import_module_component() {
        // Test that we cannot rename parts of module names in import statements
        let test = cursor_test(
            "
import <CURSOR>os.path
x = os.path.join('a', 'b')
",
        );

        assert_snapshot!(test.prepare_rename(), @"Cannot rename: `os` names a module, which is renamed by renaming its file");
    }

    #[test]
    fn cannot_rename_from_import_module_component() {
        // Test that we cannot rename parts of module names in from import statements
        let test = cursor_test(
            "
from os.<CURSOR>path import join
result = join('a', 'b')
",
        );

        assert_snapshot!(test.prepare_rename(), @"Cannot rename: `path` names a module, which is renamed by renaming its file");
    }

    #[test]
    fn cannot_rename_external_file() {
        // This test verifies that we cannot rename a symbol when it's defined in a file
        // that's outside the project (like a standard library function)
        let test = cursor_test(
            "
import os
x = <CURSOR>os.path.join('a', 'b')
",
        );

        assert_snapshot!(test.prepare_rename(), @"Cannot rename: `os` names a module outside this project");
    }

    #[test]
    fn rename_alias_at_import_statement() {
        let test = CursorTest::builder()
            .source(
                "utils.py",
                "
def test(): pass
",
            )
            .source(
                "main.py",
                "
from utils import test as <CURSOR>alias
result = alias()
",
            )
            .build();

        assert_snapshot!(test.rename("new_alias"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:2:27
          |
        2 | from utils import test as alias
          |                           ^^^^^
        3 | result = alias()
          |          -----
        ");
    }

    #[test]
    fn rename_alias_at_usage_site() {
        // Test renaming an alias when the cursor is on the alias in the usage statement
        let test = CursorTest::builder()
            .source(
                "utils.py",
                "
def test(): pass
",
            )
            .source(
                "main.py",
                "
from utils import test as alias
result = <CURSOR>alias()
",
            )
            .build();

        assert_snapshot!(test.rename("new_alias"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:2:27
          |
        2 | from utils import test as alias
          |                           ^^^^^
        3 | result = alias()
          |          -----
        ");
    }

    #[test]
    fn rename_across_import_chain_with_mixed_aliases() {
        // Test renaming a symbol that's imported across multiple files with mixed alias patterns
        // File 1 (source.py): defines the original function
        // File 2 (middle.py): imports without alias from source.py
        // File 3 (consumer.py): imports with alias from middle.py
        let test = CursorTest::builder()
            .source(
                "source.py",
                "
def original_func<CURSOR>tion():
    return 'Hello from source'
",
            )
            .source(
                "middle.py",
                "
from source import original_function

def wrapper():
    return original_function()

result = original_function()
",
            )
            .source(
                "consumer.py",
                "
from middle import original_function as func_alias

def process():
    return func_alias()

value1 = func_alias()
",
            )
            .build();

        assert_snapshot!(test.rename("renamed_function"), @"
        info[rename]: Rename symbol (found 5 locations)
         --> source.py:2:5
          |
        2 | def original_function():
          |     ^^^^^^^^^^^^^^^^^
          |
         ::: consumer.py:2:20
          |
        2 | from middle import original_function as func_alias
          |                    -----------------
          |
         ::: middle.py:2:20
          |
        2 | from source import original_function
          |                    -----------------
        3 |
        4 | def wrapper():
        5 |     return original_function()
          |            -----------------
        6 |
        7 | result = original_function()
          |          -----------------
        ");
    }

    #[test]
    fn rename_alias_in_import_chain() {
        let test = CursorTest::builder()
            .source(
                "file1.py",
                "
def func1(): pass
",
            )
            .source(
                "file2.py",
                "
from file1 import func1 as func2

func2()
",
            )
            .source(
                "file3.py",
                "
from file2 import func2

class App:
    def run(self):
        return fu<CURSOR>nc2()
",
            )
            .build();

        assert_snapshot!(test.rename("new_util_name"), @"
        info[rename]: Rename symbol (found 4 locations)
         --> file3.py:2:19
          |
        2 | from file2 import func2
          |                   ^^^^^
        3 |
        4 | class App:
        5 |     def run(self):
        6 |         return func2()
          |                -----
          |
         ::: file2.py:2:28
          |
        2 | from file1 import func1 as func2
          |                            -----
        3 |
        4 | func2()
          | -----
        ");
    }

    #[test]
    fn cannot_rename_keyword() {
        // Test that we cannot rename Python keywords like "None"
        let test = cursor_test(
            "
def process_value(value):
    if value is <CURSOR>None:
        return 'empty'
    return str(value)
",
        );

        assert_snapshot!(test.prepare_rename(), @"Cannot rename: `None` is a keyword");
    }

    #[test]
    fn cannot_rename_builtin_type() {
        // Test that we cannot rename Python builtin types like "int"
        let test = cursor_test(
            "
def convert_to_number(value):
    return <CURSOR>int(value)
",
        );

        assert_snapshot!(test.prepare_rename(), @"Cannot rename: `int` is declared outside this project");
    }

    /// basedpython: a name that means a `typing` member without an import is a
    /// reference to that member, so renaming it is as impossible as renaming a
    /// builtin.
    #[test]
    fn cannot_rename_implicit_typing_name() {
        let test = CursorTest::builder()
            .source("main.by", "a: M<CURSOR>apping\n")
            .build();

        assert_snapshot!(test.prepare_rename(), @"Cannot rename: `Mapping` is declared outside this project");
    }

    /// a file the project leaves out is renamed in on its own, so a name it takes
    /// from another file cannot be renamed from it
    #[test]
    fn cannot_rename_from_a_file_outside_the_project() {
        let test = CursorTest::builder()
            .options(
                Options::from_toml_str("[src]\nexclude = [\"main.py\"]\n", ValueSource::Cli)
                    .expect("valid options"),
            )
            .source("lib.py", "def f(): ...\n")
            .source("main.py", "from lib import f\n\n<CURSOR>f()\n")
            .build();

        assert_snapshot!(test.prepare_rename(), @"Cannot rename: `f` is declared in another file, and this file is not part of the project");
    }

    /// basedpython: a keyword argument may be named with a string, and that name is
    /// renamed like any other keyword argument's, quotes and all
    #[test]
    fn rename_quoted_keyword_argument() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "
def f(timeout: int): ...

f(\"<CURSOR>timeout\"=1)
",
            )
            .build();

        assert_snapshot!(test.prepare_rename(), @"Can rename symbol `timeout` at range 29..38");
        assert_snapshot!(test.rename("retries"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.by:2:7
          |
        2 | def f(timeout: int): ...
          |       ^^^^^^^
        3 |
        4 | f("timeout"=1)
          |   ---------
        "#);
    }

    #[test]
    fn cannot_rename_private_builtin_helper() {
        // Unresolved references must not resolve to a private typeshed helper that likely does not
        // exist at runtime or rename matching unresolved references in other files.
        let test = CursorTest::builder()
            .source("other.py", "_T_co\n")
            .source("main.py", "<CURSOR>_T_co\n")
            .build();

        assert_snapshot!(test.prepare_rename(), @"Cannot rename: cannot find where `_T_co` is declared");
    }

    #[test]
    fn rename_keyword_argument() {
        // Test renaming a keyword argument and its corresponding parameter
        let test = cursor_test(
            "
def func(x, y=5):
    return x + y

result = func(10, <CURSOR>y=20)
",
        );

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:13
          |
        2 | def func(x, y=5):
          |             ^
        3 |     return x + y
          |                -
        4 |
        5 | result = func(10, y=20)
          |                   -
        ");
    }

    #[test]
    fn rename_parameter_with_keyword_argument() {
        // Test renaming a parameter and its corresponding keyword argument
        let test = cursor_test(
            "
def func(x, <CURSOR>y=5):
    return x + y

result = func(10, y=20)
",
        );

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:13
          |
        2 | def func(x, y=5):
          |             ^
        3 |     return x + y
          |                -
        4 |
        5 | result = func(10, y=20)
          |                   -
        ");
    }

    #[test]
    fn rename_keyword_argument_typeddict_field() {
        let test = cursor_test(
            "
from typing import TypedDict

class TD(TypedDict):
    f<CURSOR>: int
    g: str

TD(f=1)
",
        );

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:5:5
          |
        5 |     f: int
          |     ^
        6 |     g: str
        7 |
        8 | TD(f=1)
          |    -
        ");
    }

    #[test]
    fn rename_typeddict_field_from_keyword_argument() {
        let test = cursor_test(
            "
from typing import TypedDict

class TD(TypedDict):
    f: int
    g: str

TD(f<CURSOR>=1)
",
        );

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:5:5
          |
        5 |     f: int
          |     ^
        6 |     g: str
        7 |
        8 | TD(f=1)
          |    -
        ");
    }

    #[test]
    fn rename_keyword_argument_namedtuple_field() {
        let test = cursor_test(
            "
from typing import NamedTuple

class NT(NamedTuple):
    f<CURSOR>: int
    g: str

NT(f=1)
",
        );

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:5:5
          |
        5 |     f: int
          |     ^
        6 |     g: str
        7 |
        8 | NT(f=1)
          |    -
        ");
    }

    #[test]
    fn rename_keyword_argument_dataclass_field() {
        let test = cursor_test(
            "
from dataclasses import dataclass

@dataclass
class DC:
    f<CURSOR>: int
    g: str

DC(f=1)
",
        );

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:6:5
          |
        6 |     f: int
          |     ^
        7 |     g: str
        8 |
        9 | DC(f=1)
          |    -
        ");
    }

    #[test]
    fn import_alias() {
        let test = CursorTest::builder()
            .source(
                "main.py",
                r#"
                import warnings
                import warnings as <CURSOR>abc

                x = abc
                y = warnings
            "#,
            )
            .build();

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:20
          |
        3 | import warnings as abc
          |                    ^^^
        4 |
        5 | x = abc
          |     ---
        ");
    }

    #[test]
    fn import_alias_to_first_party_definition() {
        let test = CursorTest::builder()
            .source("lib.py", "def deprecated(): pass")
            .source(
                "main.py",
                r#"
                import lib as lib2<CURSOR>

                x = lib2
            "#,
            )
            .build();

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:2:15
          |
        2 | import lib as lib2
          |               ^^^^
        3 |
        4 | x = lib2
          |     ----
        ");
    }

    #[test]
    fn imported_first_party_definition() {
        let test = CursorTest::builder()
            .source("lib.py", "def deprecated(): pass")
            .source(
                "main.py",
                r#"
                from lib import deprecated<CURSOR>

                x = deprecated
            "#,
            )
            .build();

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:17
          |
        2 | from lib import deprecated
          |                 ^^^^^^^^^^
        3 |
        4 | x = deprecated
          |     ----------
          |
         ::: lib.py:1:5
          |
        1 | def deprecated(): pass
          |     ----------
        ");
    }

    #[test]
    fn import_alias_use() {
        let test = CursorTest::builder()
            .source(
                "main.py",
                r#"
                import warnings
                import warnings as abc

                x = abc<CURSOR>
                y = warnings
            "#,
            )
            .build();

        assert_snapshot!(test.rename("z"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:20
          |
        3 | import warnings as abc
          |                    ^^^
        4 |
        5 | x = abc
          |     ---
        ");
    }

    #[test]
    fn rename_submodule_import_from_use() {
        let test = CursorTest::builder()
            .source(
                "mypackage/__init__.py",
                r#"
                from .subpkg.submod import val

                x = sub<CURSOR>pkg
                "#,
            )
            .source("mypackage/subpkg/__init__.py", r#""#)
            .source(
                "mypackage/subpkg/submod.py",
                r#"
                val: int = 0
                "#,
            )
            .build();

        // TODO(submodule-imports): we should refuse to rename this (it's the name of a module)
        assert_snapshot!(test.rename("mypkg"), @"
        info[rename]: Rename symbol (found 1 locations)
         --> mypackage/__init__.py:4:5
          |
        4 | x = subpkg
          |     ^^^^^^
        ");
    }

    #[test]
    fn rename_submodule_import_from_def() {
        let test = CursorTest::builder()
            .source(
                "mypackage/__init__.py",
                r#"
                from .sub<CURSOR>pkg.submod import val

                x = subpkg
                "#,
            )
            .source("mypackage/subpkg/__init__.py", r#""#)
            .source(
                "mypackage/subpkg/submod.py",
                r#"
                val: int = 0
                "#,
            )
            .build();

        // Refusing to rename is correct
        assert_snapshot!(test.rename("mypkg"), @"Cannot rename");
    }

    #[test]
    fn rename_submodule_import_from_wrong_use() {
        let test = CursorTest::builder()
            .source(
                "mypackage/__init__.py",
                r#"
                from .subpkg.submod import val

                x = sub<CURSOR>mod
                "#,
            )
            .source("mypackage/subpkg/__init__.py", r#""#)
            .source(
                "mypackage/subpkg/submod.py",
                r#"
                val: int = 0
                "#,
            )
            .build();

        // Refusing to rename is good/fine here, it's an undefined reference
        assert_snapshot!(test.rename("mypkg"), @"Cannot rename");
    }

    #[test]
    fn rename_submodule_import_from_wrong_def() {
        let test = CursorTest::builder()
            .source(
                "mypackage/__init__.py",
                r#"
                from .subpkg.sub<CURSOR>mod import val

                x = submod
                "#,
            )
            .source("mypackage/subpkg/__init__.py", r#""#)
            .source(
                "mypackage/subpkg/submod.py",
                r#"
                val: int = 0
                "#,
            )
            .build();

        // Refusing to rename is good here, it's a module name
        assert_snapshot!(test.rename("mypkg"), @"Cannot rename");
    }

    #[test]
    fn rename_submodule_import_from_confusing_shadowed_def() {
        let test = CursorTest::builder()
            .source(
                "mypackage/__init__.py",
                r#"
                from .sub<CURSOR>pkg import subpkg

                x = subpkg
                "#,
            )
            .source(
                "mypackage/subpkg/__init__.py",
                r#"
                subpkg: int = 10
                "#,
            )
            .build();

        // Refusing to rename is good here, it's the name of a module
        assert_snapshot!(test.rename("mypkg"), @"Cannot rename");
    }

    #[test]
    fn rename_submodule_import_from_confusing_real_def() {
        let test = CursorTest::builder()
            .source(
                "mypackage/__init__.py",
                r#"
                from .subpkg import sub<CURSOR>pkg

                x = subpkg
                "#,
            )
            .source(
                "mypackage/subpkg/__init__.py",
                r#"
                subpkg: int = 10
                "#,
            )
            .build();

        // Renaming the integer is correct
        assert_snapshot!(test.rename("mypkg"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> mypackage/__init__.py:2:21
          |
        2 | from .subpkg import subpkg
          |                     ^^^^^^
        3 |
        4 | x = subpkg
          |     ------
          |
         ::: mypackage/subpkg/__init__.py:2:1
          |
        2 | subpkg: int = 10
          | ------
        ");
    }

    #[test]
    fn rename_submodule_import_from_confusing_use() {
        let test = CursorTest::builder()
            .source(
                "mypackage/__init__.py",
                r#"
                from .subpkg import subpkg

                x = sub<CURSOR>pkg
                "#,
            )
            .source(
                "mypackage/subpkg/__init__.py",
                r#"
                subpkg: int = 10
                "#,
            )
            .build();

        // Includes import binding and underlying definition in one rename set.
        assert_snapshot!(test.rename("mypkg"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> mypackage/__init__.py:2:21
          |
        2 | from .subpkg import subpkg
          |                     ^^^^^^
        3 |
        4 | x = subpkg
          |     ------
          |
         ::: mypackage/subpkg/__init__.py:2:1
          |
        2 | subpkg: int = 10
          | ------
        ");
    }

    #[test]
    fn rename_overloaded_function() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                from typing import overload, Any

                @overload
                def test<CURSOR>() -> None: ...
                @overload
                def test(a: str) -> str: ...
                @overload
                def test(a: int) -> int: ...

                def test(a: Any) -> Any:
                    return a
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import test

                test("test")
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 6 locations)
          --> lib.py:5:5
           |
         5 | def test() -> None: ...
           |     ^^^^
         6 | @overload
         7 | def test(a: str) -> str: ...
           |     ----
         8 | @overload
         9 | def test(a: int) -> int: ...
           |     ----
        10 |
        11 | def test(a: Any) -> Any:
           |     ----
           |
          ::: main.py:2:17
           |
         2 | from lib import test
           |                 ----
         3 |
         4 | test("test")
           | ----
        "#);
    }

    #[test]
    fn rename_overloaded_method() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                from typing import overload, Any

                class Test:
                    @overload
                    def test<CURSOR>() -> None: ...
                    @overload
                    def test(a: str) -> str: ...
                    @overload
                    def test(a: int) -> int: ...

                    def test(a: Any) -> Any:
                        return a

                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Test

                Test().test("test")
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 5 locations)
          --> lib.py:6:9
           |
         6 |     def test() -> None: ...
           |         ^^^^
         7 |     @overload
         8 |     def test(a: str) -> str: ...
           |         ----
         9 |     @overload
        10 |     def test(a: int) -> int: ...
           |         ----
        11 |
        12 |     def test(a: Any) -> Any:
           |         ----
           |
          ::: main.py:4:8
           |
         4 | Test().test("test")
           |        ----
        "#);
    }

    #[test]
    fn rename_overloaded_function_usage() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                from typing import overload, Any

                @overload
                def test() -> None: ...
                @overload
                def test(a: str) -> str: ...
                @overload
                def test(a: int) -> int: ...

                def test(a: Any) -> Any:
                    return a
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import test

                test<CURSOR>("test")
                "#,
            )
            .build();

        // Includes all overload declarations plus implementation from usage-site rename.
        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 6 locations)
          --> main.py:2:17
           |
         2 | from lib import test
           |                 ^^^^
         3 |
         4 | test("test")
           | ----
           |
          ::: lib.py:5:5
           |
         5 | def test() -> None: ...
           |     ----
         6 | @overload
         7 | def test(a: str) -> str: ...
           |     ----
         8 | @overload
         9 | def test(a: int) -> int: ...
           |     ----
        10 |
        11 | def test(a: Any) -> Any:
           |     ----
        "#);
    }

    #[test]
    fn rename_property() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_property<CURSOR>(self) -> int:
                        return 42
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Foo

                print(Foo().my_property)
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> lib.py:4:9
          |
        4 |     def my_property(self) -> int:
          |         ^^^^^^^^^^^
          |
         ::: main.py:4:13
          |
        4 | print(Foo().my_property)
          |             -----------
        ");
    }

    #[test]
    fn rename_property_with_setter() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_property<CURSOR>(self) -> int:
                        return 42

                    @my_property.setter
                    def my_property(self, value: int) -> None:
                        pass
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Foo

                print(Foo().my_property)
                Foo().my_property = 56
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 5 locations)
         --> lib.py:4:9
          |
        4 |     def my_property(self) -> int:
          |         ^^^^^^^^^^^
        5 |         return 42
        6 |
        7 |     @my_property.setter
          |      -----------
        8 |     def my_property(self, value: int) -> None:
          |         -----------
          |
         ::: main.py:4:13
          |
        4 | print(Foo().my_property)
          |             -----------
        5 | Foo().my_property = 56
          |       -----------
        ");
    }

    #[test]
    fn rename_property_with_deleter() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_property<CURSOR>(self) -> int:
                        return 42

                    @my_property.deleter
                    def my_property(self) -> None:
                        pass
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Foo

                print(Foo().my_property)
                del Foo().my_property
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 5 locations)
         --> lib.py:4:9
          |
        4 |     def my_property(self) -> int:
          |         ^^^^^^^^^^^
        5 |         return 42
        6 |
        7 |     @my_property.deleter
          |      -----------
        8 |     def my_property(self) -> None:
          |         -----------
          |
         ::: main.py:4:13
          |
        4 | print(Foo().my_property)
          |             -----------
        5 | del Foo().my_property
          |           -----------
        ");
    }

    #[test]
    fn rename_property_with_setter_and_deleter() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_property<CURSOR>(self) -> int:
                        return 42

                    @my_property.setter
                    def my_property(self, value: int) -> None:
                        pass

                    @my_property.deleter
                    def my_property(self) -> None:
                        pass
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Foo

                print(Foo().my_property)
                Foo().my_property = 56
                del Foo().my_property
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 8 locations)
          --> lib.py:4:9
           |
         4 |     def my_property(self) -> int:
           |         ^^^^^^^^^^^
         5 |         return 42
         6 |
         7 |     @my_property.setter
           |      -----------
         8 |     def my_property(self, value: int) -> None:
           |         -----------
         9 |         pass
        10 |
        11 |     @my_property.deleter
           |      -----------
        12 |     def my_property(self) -> None:
           |         -----------
           |
          ::: main.py:4:13
           |
         4 | print(Foo().my_property)
           |             -----------
         5 | Foo().my_property = 56
           |       -----------
         6 | del Foo().my_property
           |           -----------
        ");
    }

    /// Renaming from the setter's function name should rename the getter,
    /// the decorator reference, and the setter function name itself.
    #[test]
    fn rename_property_from_setter() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_property(self) -> int:
                        return 42

                    @my_property.setter
                    def my_property<CURSOR>(self, value: int) -> None:
                        pass
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Foo

                print(Foo().my_property)
                Foo().my_property = 56
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 5 locations)
         --> lib.py:4:9
          |
        4 |     def my_property(self) -> int:
          |         ^^^^^^^^^^^
        5 |         return 42
        6 |
        7 |     @my_property.setter
          |      -----------
        8 |     def my_property(self, value: int) -> None:
          |         -----------
          |
         ::: main.py:4:13
          |
        4 | print(Foo().my_property)
          |             -----------
        5 | Foo().my_property = 56
          |       -----------
        ");
    }

    /// Renaming from the decorator reference (`@my_property.setter`)
    /// should rename everything.
    #[test]
    fn rename_property_from_decorator() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_property(self) -> int:
                        return 42

                    @my_<CURSOR>property.setter
                    def my_property(self, value: int) -> None:
                        pass
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Foo

                print(Foo().my_property)
                Foo().my_property = 56
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 5 locations)
         --> lib.py:4:9
          |
        4 |     def my_property(self) -> int:
          |         ^^^^^^^^^^^
        5 |         return 42
        6 |
        7 |     @my_property.setter
          |      -----------
        8 |     def my_property(self, value: int) -> None:
          |         -----------
          |
         ::: main.py:4:13
          |
        4 | print(Foo().my_property)
          |             -----------
        5 | Foo().my_property = 56
          |       -----------
        ");
    }

    /// Renaming from a usage site should rename the property getter,
    /// setter, and decorator.
    #[test]
    fn rename_property_from_usage() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_property(self) -> int:
                        return 42

                    @my_property.setter
                    def my_property(self, value: int) -> None:
                        pass
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Foo

                print(Foo().my_<CURSOR>property)
                Foo().my_property = 56
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 5 locations)
         --> main.py:4:13
          |
        4 | print(Foo().my_property)
          |             ^^^^^^^^^^^
        5 | Foo().my_property = 56
          |       -----------
          |
         ::: lib.py:4:9
          |
        4 |     def my_property(self) -> int:
          |         -----------
        5 |         return 42
        6 |
        7 |     @my_property.setter
          |      -----------
        8 |     def my_property(self, value: int) -> None:
          |         -----------
        ");
    }

    /// Two different properties in the same class: renaming one should
    /// not affect the other.
    #[test]
    fn rename_property_no_cross_contamination() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def alpha<CURSOR>(self) -> int:
                        return 1

                    @alpha.setter
                    def alpha(self, value: int) -> None:
                        pass

                    @property
                    def beta(self) -> str:
                        return "hello"

                    @beta.setter
                    def beta(self, value: str) -> None:
                        pass
                "#,
            )
            .build();

        assert_snapshot!(test.rename("gamma"), @"
        info[rename]: Rename symbol (found 3 locations)
         --> lib.py:4:9
          |
        4 |     def alpha(self) -> int:
          |         ^^^^^
        5 |         return 1
        6 |
        7 |     @alpha.setter
          |      -----
        8 |     def alpha(self, value: int) -> None:
          |         -----
        ");
    }

    /// A non-property decorator that happens to have a `.setter` attribute
    /// should not trigger property rename behavior.
    #[test]
    fn rename_non_property_setter_decorator() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Registry:
                    def setter(self, func):
                        return func

                registry = Registry()

                def my_func<CURSOR>():
                    pass

                @my_func.setter
                def my_func():
                    pass
                "#,
            )
            .build();

        // Only 2 locations should be found (the definition and the decorator reference),
        // not the second `my_func` function definition, because `my_func` is not a property.
        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 2 locations)
          --> lib.py:8:5
           |
         8 | def my_func():
           |     ^^^^^^^
         9 |     pass
        10 |
        11 | @my_func.setter
           |  -------
        ");
    }

    /// When renaming the decorated function (not the one referenced in the decorator),
    /// we should only rename that function, not the one in the decorator.
    #[test]
    fn rename_non_property_setter_decorator_from_decorated() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Registry:
                    def setter(self, func):
                        return func

                registry = Registry()

                def my_func():
                    pass

                @my_func.setter
                def my_func<CURSOR>():
                    pass
                "#,
            )
            .build();

        // The second `my_func` definition should be renamed. The decorator reference
        // is incorrectly included because `definitions_for_name` returns all bindings
        // for a symbol rather than using position-aware lookup (`bindings_at_use`).
        // Note: The first `def my_func` is correctly excluded since it has a distinct
        // `Definition` from the second. The decorator should also be excluded since it
        // semantically refers to the first definition, but fixing this requires using
        // position-aware binding resolution in `definitions_for_name`.
        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 2 locations)
          --> lib.py:12:5
           |
        11 | @my_func.setter
           |  -------
        12 | def my_func():
           |     ^^^^^^^
        ");
    }

    /// A property with differently-named getter and setter should not link them
    /// together during rename. This is an unusual pattern but valid Python.
    #[test]
    fn rename_property_with_different_setter_name() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_getter<CURSOR>(self) -> int:
                        return 42

                    @my_getter.setter
                    def my_setter(self, value: int) -> None:
                        pass
                "#,
            )
            .build();

        // Only the getter should be renamed, not the setter (they have different names).
        assert_snapshot!(test.rename("new_name"), @"
        info[rename]: Rename symbol (found 2 locations)
         --> lib.py:4:9
          |
        4 |     def my_getter(self) -> int:
          |         ^^^^^^^^^
        5 |         return 42
        6 |
        7 |     @my_getter.setter
          |      ---------
        ");
    }

    #[test]
    fn rename_single_dispatch_function() {
        let test = CursorTest::builder()
            .source(
                "foo.py",
                r#"
                from functools import singledispatch

                @singledispatch
                def f<CURSOR>(x: object):
                    raise NotImplementedError

                @f.register
                def _(x: int) -> str:
                    return "int"

                @f.register
                def _(x: str) -> int:
                    return int(x)
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 3 locations)
          --> foo.py:5:5
           |
         5 | def f(x: object):
           |     ^
         6 |     raise NotImplementedError
         7 |
         8 | @f.register
           |  -
         9 | def _(x: int) -> str:
        10 |     return "int"
        11 |
        12 | @f.register
           |  -
        "#);
    }

    #[test]
    fn rename_single_dispatch_function_stacked_register() {
        let test = CursorTest::builder()
            .source(
                "foo.py",
                r#"
                from functools import singledispatch

                @singledispatch
                def f<CURSOR>(x):
                    raise NotImplementedError

                @f.register(int)
                @f.register(float)
                def _(x) -> float:
                    return "int"

                @f.register(str)
                def _(x) -> int:
                    return int(x)
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 4 locations)
          --> foo.py:5:5
           |
         5 | def f(x):
           |     ^
         6 |     raise NotImplementedError
         7 |
         8 | @f.register(int)
           |  -
         9 | @f.register(float)
           |  -
        10 | def _(x) -> float:
        11 |     return "int"
        12 |
        13 | @f.register(str)
           |  -
        "#);
    }

    #[test]
    fn rename_single_dispatchmethod() {
        let test = CursorTest::builder()
            .source(
                "foo.py",
                r#"
                from functools import singledispatchmethod

                class Foo:
                    @singledispatchmethod
                    def f<CURSOR>(self, x: object):
                        raise NotImplementedError

                    @f.register
                    def _(self, x: str) -> float:
                        return "int"

                    @f.register
                    def _(self, x: str) -> int:
                        return int(x)
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 3 locations)
          --> foo.py:6:9
           |
         6 |     def f(self, x: object):
           |         ^
         7 |         raise NotImplementedError
         8 |
         9 |     @f.register
           |      -
        10 |     def _(self, x: str) -> float:
        11 |         return "int"
        12 |
        13 |     @f.register
           |      -
        "#);
    }

    #[test]
    fn rename_single_dispatchmethod_staticmethod() {
        let test = CursorTest::builder()
            .source(
                "foo.py",
                r#"
                from functools import singledispatchmethod

                class Foo:
                    @singledispatchmethod
                    @staticmethod
                    def f<CURSOR>(self, x):
                        raise NotImplementedError

                    @f.register(str)
                    @staticmethod
                    def _(x: int) -> str:
                        return "int"

                    @f.register
                    @staticmethod
                    def _(x: str) -> int:
                        return int(x)
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 3 locations)
          --> foo.py:7:9
           |
         7 |     def f(self, x):
           |         ^
         8 |         raise NotImplementedError
         9 |
        10 |     @f.register(str)
           |      -
        11 |     @staticmethod
        12 |     def _(x: int) -> str:
        13 |         return "int"
        14 |
        15 |     @f.register
           |      -
        "#);
    }

    #[test]
    fn rename_single_dispatchmethod_classmethod() {
        let test = CursorTest::builder()
            .source(
                "foo.py",
                r#"
                from functools import singledispatchmethod

                class Foo:
                    @singledispatchmethod
                    @classmethod
                    def f<CURSOR>(cls, x):
                        raise NotImplementedError

                    @f.register(str)
                    @classmethod
                    def _(cls, x) -> str:
                        return "int"

                    @f.register(int)
                    @f.register(float)
                    @staticmethod
                    def _(cls, x) -> int:
                        return int(x)
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 4 locations)
          --> foo.py:7:9
           |
         7 |     def f(cls, x):
           |         ^
         8 |         raise NotImplementedError
         9 |
        10 |     @f.register(str)
           |      -
        11 |     @classmethod
        12 |     def _(cls, x) -> str:
        13 |         return "int"
        14 |
        15 |     @f.register(int)
           |      -
        16 |     @f.register(float)
           |      -
        "#);
    }

    #[test]
    fn rename_attribute() {
        let test = CursorTest::builder()
            .source(
                "foo.py",
                r#"
                class Test:
                    attribute<CURSOR>: str

                    def __init__(self, value: str):
                        self.attribute = value

                class Child(Test):
                    def test(self):
                        return self.attribute


                c = Child("test")

                print(c.attribute)
                c.attribute = "new_value"
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 5 locations)
          --> foo.py:3:5
           |
         3 |     attribute: str
           |     ^^^^^^^^^
         4 |
         5 |     def __init__(self, value: str):
         6 |         self.attribute = value
           |              ---------
         7 |
         8 | class Child(Test):
         9 |     def test(self):
        10 |         return self.attribute
           |                     ---------
           |
          ::: foo.py:15:9
           |
        15 | print(c.attribute)
           |         ---------
        16 | c.attribute = "new_value"
           |   ---------
        "#);
    }

    #[test]
    fn rename_property_from_assignment_usage() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
                class Foo:
                    @property
                    def my_property(self) -> int:
                        return 42

                    @my_property.setter
                    def my_property(self, value: int) -> None:
                        pass
                "#,
            )
            .source(
                "main.py",
                r#"
                from lib import Foo

                print(Foo().my_property)
                Foo().my_<CURSOR>property = 56
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 5 locations)
         --> main.py:4:13
          |
        4 | print(Foo().my_property)
          |             ^^^^^^^^^^^
        5 | Foo().my_property = 56
          |       -----------
          |
         ::: lib.py:4:9
          |
        4 |     def my_property(self) -> int:
          |         -----------
        5 |         return 42
        6 |
        7 |     @my_property.setter
          |      -----------
        8 |     def my_property(self, value: int) -> None:
          |         -----------
        ");
    }

    // TODO: This should rename all attribute usages
    // Note: Pylance only renames the assignment in `__init__`.
    #[test]
    fn rename_implicit_attribute() {
        let test = CursorTest::builder()
            .source(
                "main.py",
                r#"
                class Test:
                    def __init__(self, value: str):
                        self.<CURSOR>attribute = value

                class Child(Test):
                    def __init__(self, value: str):
                        super().__init__(value)
                        self.attribute = value + "child"

                    def test(self):
                        return self.attribute


                c = Child("test")

                print(c.attribute)
                c.attribute = "new_value"
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @"
        info[rename]: Rename symbol (found 1 locations)
         --> main.py:4:14
          |
        4 |         self.attribute = value
          |              ^^^^^^^^^
        ");
    }

    // TODO: Should not rename the first declaration
    #[test]
    fn rename_redeclarations() {
        let test = CursorTest::builder()
            .source(
                "main.py",
                r#"
                a: str = "test"

                a: int = 10

                print(a<CURSOR>)
                "#,
            )
            .build();

        assert_snapshot!(test.rename("better_name"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:2:1
          |
        2 | a: str = "test"
          | ^
        3 |
        4 | a: int = 10
          | -
        5 |
        6 | print(a)
          |       -
        "#);
    }

    #[test]
    fn multi_file_attribute_rename_updates_slots() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                r#"
class Box:
    __slots__ = ("value",)

    def __init__(self) -> None:
        self.value = 42
"#,
            )
            .source(
                "main.py",
                r#"
from lib import Box

print(Box().<CURSOR>value)
"#,
            )
            .build();

        assert_snapshot!(test.rename("count"), @r#"
        info[rename]: Rename symbol (found 3 locations)
         --> main.py:4:13
          |
        4 | print(Box().value)
          |             ^^^^^
          |
         ::: lib.py:3:19
          |
        3 |     __slots__ = ("value",)
          |                   -----
        4 |
        5 |     def __init__(self) -> None:
        6 |         self.value = 42
          |              -----
        "#);
    }

    #[test]
    fn rename_attribute_updates_slots_tuple() {
        let test = cursor_test(
            r#"
class C:
    __slots__ = ("value", "other")

    def __init__(self):
        self.va<CURSOR>lue = 1
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:19
          |
        3 |     __slots__ = ("value", "other")
          |                   ^^^^^
        4 |
        5 |     def __init__(self):
        6 |         self.value = 1
          |              -----
        "#);
    }

    #[test]
    fn rename_attribute_updates_slots_list() {
        let test = cursor_test(
            r#"
class C:
    __slots__ = ["value", "other"]

    def __init__(self):
        self.va<CURSOR>lue = 1
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:19
          |
        3 |     __slots__ = ["value", "other"]
          |                   ^^^^^
        4 |
        5 |     def __init__(self):
        6 |         self.value = 1
          |              -----
        "#);
    }

    #[test]
    fn rename_attribute_updates_slots_set() {
        let test = cursor_test(
            r#"
class C:
    __slots__ = {"value", "other"}

    def __init__(self):
        self.va<CURSOR>lue = 1
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:19
          |
        3 |     __slots__ = {"value", "other"}
          |                   ^^^^^
        4 |
        5 |     def __init__(self):
        6 |         self.value = 1
          |              -----
        "#);
    }

    #[test]
    fn rename_attribute_updates_slots_dict_key() {
        let test = cursor_test(
            r#"
class C:
    __slots__ = {"value": "doc", "other": "doc"}

    def __init__(self):
        self.va<CURSOR>lue = 1
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:19
          |
        3 |     __slots__ = {"value": "doc", "other": "doc"}
          |                   ^^^^^
        4 |
        5 |     def __init__(self):
        6 |         self.value = 1
          |              -----
        "#);
    }

    #[test]
    fn rename_cannot_start_from_slot_string() {
        // Renaming is driven from the attribute; the `__slots__` string itself
        // is not a renameable symbol, so starting a rename on it is rejected.
        let test = cursor_test(
            r#"
class C:
    __slots__ = ("va<CURSOR>lue",)

    def __init__(self):
        self.value = 1
"#,
        );

        assert_snapshot!(test.rename("amount"), @"Cannot rename");
    }

    #[test]
    fn rename_attribute_does_not_touch_other_class_slots() {
        let test = cursor_test(
            r#"
class C:
    __slots__ = ("value",)

    def __init__(self):
        self.va<CURSOR>lue = 1

class D:
    __slots__ = ("value",)
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:19
          |
        3 |     __slots__ = ("value",)
          |                   ^^^^^
        4 |
        5 |     def __init__(self):
        6 |         self.value = 1
          |              -----
        "#);
    }

    #[test]
    fn rename_attribute_does_not_touch_slots_dict_value() {
        let test = cursor_test(
            r#"
class C:
    __slots__ = {"value": "value"}

    def __init__(self):
        self.va<CURSOR>lue = 1
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:19
          |
        3 |     __slots__ = {"value": "value"}
          |                   ^^^^^
        4 |
        5 |     def __init__(self):
        6 |         self.value = 1
          |              -----
        "#);
    }

    #[test]
    fn rename_class_body_annotation_updates_slots() {
        let test = cursor_test(
            r#"
class C:
    __slots__ = ("value",)
    va<CURSOR>lue: int
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:3:19
          |
        3 |     __slots__ = ("value",)
          |                   ^^^^^
        4 |     value: int
          |     -----
        "#);
    }

    #[test]
    fn rename_attribute_ignores_slots_annotation_container() {
        let test = cursor_test(
            r#"
class C:
    __slots__: ("value",) = ("other",)

    def __init__(self):
        self.va<CURSOR>lue = 1
"#,
        );

        assert_snapshot!(test.rename("amount"), @"
        info[rename]: Rename symbol (found 1 locations)
         --> main.py:6:14
          |
        6 |         self.value = 1
          |              ^^^^^
        ");
    }

    #[test]
    fn rename_stub_ellipsis_valued_attribute_updates_slots() {
        let test = CursorTest::builder()
            .source(
                "main.pyi",
                r#"
class C:
    __slots__ = ("value",)
    va<CURSOR>lue: int = ...
"#,
            )
            .build();

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.pyi:3:19
          |
        3 |     __slots__ = ("value",)
          |                   ^^^^^
        4 |     value: int = ...
          |     -----
        "#);
    }

    #[test]
    fn rename_parameter_does_not_touch_slots() {
        // The parameter `value` is a local symbol, not the instance attribute, so renaming it must
        // leave the `__slots__` string untouched even though it shares the name.
        let test = cursor_test(
            r#"
class C:
    __slots__ = ("value",)

    def __init__(self, va<CURSOR>lue):
        self.value = value
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 2 locations)
         --> main.py:5:24
          |
        5 |     def __init__(self, value):
          |                        ^^^^^
        6 |         self.value = value
          |                      -----
        "#);
    }

    #[test]
    fn rename_nested_class_attribute_does_not_touch_outer_slots() {
        // The instance attribute belongs to `Inner`, whose nearest enclosing class has no matching
        // slot, so renaming it must not touch `Outer.__slots__`.
        let test = cursor_test(
            r#"
class Outer:
    __slots__ = ("value",)

    class Inner:
        def __init__(self):
            self.va<CURSOR>lue = 1
"#,
        );

        assert_snapshot!(test.rename("amount"), @r#"
        info[rename]: Rename symbol (found 1 locations)
         --> main.py:7:18
          |
        7 |             self.value = 1
          |                  ^^^^^
        "#);
    }

    impl CursorTest {
        /// a fixture's rename as one line per edit, `file:line:column old`, in file order, or why
        /// it is refused, whether by `prepare_rename` or once the new name is known
        fn rename_fixture(&self, new_name: &str) -> String {
            let file = self.program_file(self.cursor.file);
            let outcome = salsa::attach(&self.db, || {
                if let PreparedRename::Refused(why) =
                    prepare_rename(&self.db, file, self.cursor.offset)
                {
                    return Some(RenameOutcome::Refused(why));
                }
                rename_checked(&self.db, file, self.cursor.offset, new_name)
            });
            match outcome {
                None => "Cannot rename".to_string(),
                Some(RenameOutcome::Refused(why)) => format!("Refused: {why}"),
                Some(RenameOutcome::Edits(edits)) => {
                    let mut lines: Vec<(String, TextSize, String)> = edits
                        .iter()
                        .map(|edit| {
                            let source = source_text(&self.db, edit.file());
                            let index = ruff_source_file::LineIndex::from_source_text(&source);
                            let location = index.line_column(edit.range().start(), &source);
                            // the same on every platform: windows joins a test's paths with `\`
                            let path = edit.file().path(&self.db).as_str().replace('\\', "/");
                            (
                                path.clone(),
                                edit.range().start(),
                                format!(
                                    "{path}:{}:{} {}",
                                    location.line,
                                    location.column,
                                    &source[edit.range()]
                                ),
                            )
                        })
                        .collect();
                    lines.sort();
                    lines
                        .into_iter()
                        .map(|(_, _, line)| line)
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
        }
    }

    /// pytest, installed with what the checker reads of its fixtures and marks
    fn pytest_builder() -> crate::tests::SitePackagesCursorTestBuilder {
        let mut builder = CursorTest::builder().with_site_packages();
        builder
            .site_packages("_pytest/__init__.pyi", "")
            .site_packages(
                "_pytest/config/__init__.py",
                "default_plugins = ()\nbuiltin_plugins = {*default_plugins}\n",
            )
            .site_packages("_pytest/mark/__init__.pyi", "")
            .site_packages(
                "_pytest/mark/structures.pyi",
                "class MarkDecorator:\n    \
                 def __call__(self, *args: object, **kwargs: object) -> object: ...\n\n\
                 class MarkGenerator:\n    usefixtures: MarkDecorator\n    \
                 parametrize: MarkDecorator\n",
            )
            .site_packages(
                "_pytest/fixtures.pyi",
                "from typing import Any, Callable\n\n\
                 def fixture(\n    function: Callable[..., Any] | None = ...,\n    *,\n    \
                 autouse: bool = ...,\n    name: str | None = ...,\n) -> Any: ...\n\n\
                 class FixtureRequest:\n    def getfixturevalue(self, argname: str) -> Any: ...\n",
            )
            .site_packages(
                "pytest/__init__.pyi",
                "from _pytest.fixtures import fixture as fixture\n\
                 from _pytest.fixtures import FixtureRequest as FixtureRequest\n\
                 from _pytest.mark.structures import MarkGenerator\n\n\
                 mark: MarkGenerator\n",
            );
        builder
    }

    const CONFTEST: &str = r#"
import pytest

@pytest.fixture
def backend() -> str:
    return "sqlite"

@pytest.fixture
def user(backend: str) -> dict[str, str]:
    return {"backend": backend}
"#;

    const TEST_QUERY: &str = r#"
import pytest

def test_query(backend, user):
    assert backend == user["backend"]

@pytest.mark.usefixtures("backend")
def test_marked(): ...

def test_dynamic(request: pytest.FixtureRequest):
    request.getfixturevalue("backend")

class TestGroup:
    def test_method(self, backend):
        print(backend)
"#;

    /// renaming a fixture at its `def` renames every request that finds it, a parameter with its
    /// uses, a fixture's own parameter, a `usefixtures` string and a `getfixturevalue` string
    #[test]
    fn rename_fixture_from_its_def_renames_its_requests() {
        let test = pytest_builder()
            .source(
                "conftest.py",
                CONFTEST.replace("def backend", "def back<CURSOR>end"),
            )
            .source("test_query.py", TEST_QUERY)
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"
        /src/conftest.py:5:5 backend
        /src/conftest.py:9:10 backend
        /src/conftest.py:10:24 backend
        /src/test_query.py:4:16 backend
        /src/test_query.py:5:12 backend
        /src/test_query.py:7:27 backend
        /src/test_query.py:11:30 backend
        /src/test_query.py:14:27 backend
        /src/test_query.py:15:15 backend
        ");
    }

    /// renaming at a parameter that asks for the fixture renames the fixture, not just the
    /// parameter, which would leave it asking for a fixture nothing provides
    #[test]
    fn rename_fixture_from_a_request() {
        let test = pytest_builder()
            .source("conftest.py", CONFTEST)
            .source(
                "test_query.py",
                TEST_QUERY.replace("def test_query(backend", "def test_query(back<CURSOR>end"),
            )
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"
        /src/conftest.py:5:5 backend
        /src/conftest.py:9:10 backend
        /src/conftest.py:10:24 backend
        /src/test_query.py:4:16 backend
        /src/test_query.py:5:12 backend
        /src/test_query.py:7:27 backend
        /src/test_query.py:11:30 backend
        /src/test_query.py:14:27 backend
        /src/test_query.py:15:15 backend
        ");
    }

    /// a `usefixtures` string is a request like a parameter, and renames the fixture too
    #[test]
    fn rename_fixture_from_a_usefixtures_string() {
        let test = pytest_builder()
            .source("conftest.py", CONFTEST)
            .source(
                "test_query.py",
                TEST_QUERY.replace(
                    r#"usefixtures("backend")"#,
                    r#"usefixtures("back<CURSOR>end")"#,
                ),
            )
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"
        /src/conftest.py:5:5 backend
        /src/conftest.py:9:10 backend
        /src/conftest.py:10:24 backend
        /src/test_query.py:4:16 backend
        /src/test_query.py:5:12 backend
        /src/test_query.py:7:27 backend
        /src/test_query.py:11:30 backend
        /src/test_query.py:14:27 backend
        /src/test_query.py:15:15 backend
        ");
    }

    /// a fixture a `name=` names is asked for by that name: renaming it renames the string, and
    /// leaves the function's name, which no request asks for, as it is
    #[test]
    fn rename_fixture_named_by_its_decorator() {
        let test = pytest_builder()
            .source(
                "conftest.py",
                r#"
import pytest

@pytest.fixture(name="backend")
def make_backend() -> str:
    return "sqlite"
"#,
            )
            .source(
                "test_query.py",
                r#"
import pytest

def test_query(back<CURSOR>end):
    print(backend)

@pytest.mark.usefixtures("backend")
def test_marked(): ...
"#,
            )
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"
        /src/conftest.py:4:23 backend
        /src/test_query.py:4:16 backend
        /src/test_query.py:5:11 backend
        /src/test_query.py:7:27 backend
        ");
    }

    /// a fixture of the same name in another directory is another fixture, and its requests stay,
    /// a `parametrize` mark passing it with `indirect` among them
    #[test]
    fn rename_fixture_leaves_a_namesake_elsewhere() {
        let test = pytest_builder()
            .source(
                "a/conftest.py",
                "import pytest\n\n@pytest.fixture\ndef back<CURSOR>end(): ...\n",
            )
            .source("a/test_a.py", "def test_a(backend): ...\n")
            .source(
                "b/conftest.py",
                "import pytest\n\n@pytest.fixture\ndef backend(): ...\n",
            )
            .source(
                "b/test_b.py",
                "import pytest\n\n@pytest.mark.parametrize(\"backend\", [1], indirect=True)\ndef test_b(backend): ...\n",
            )
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"
        /src/a/conftest.py:4:5 backend
        /src/a/test_a.py:1:12 backend
        ");
    }

    /// a rename to a name a test that sees the fixture already finds another fixture by would have
    /// its requests find that one
    #[test]
    fn rename_fixture_to_a_taken_name_is_refused() {
        let test = pytest_builder()
            .source(
                "conftest.py",
                CONFTEST.replace("def backend", "def back<CURSOR>end"),
            )
            .source("test_query.py", TEST_QUERY)
            .build();
        assert_snapshot!(test.rename_fixture("user"), @"Refused: cannot rename the fixture `backend`: the tests that see it already find the fixture at `conftest.py:9` by `user`");
    }

    /// a string that names the fixture with escapes spells the name with other text, which the
    /// rename would leave asking for the old name
    #[test]
    fn rename_fixture_named_by_an_escaped_string_is_refused() {
        let test = pytest_builder()
            .source(
                "conftest.py",
                CONFTEST.replace("def backend", "def back<CURSOR>end"),
            )
            .source(
                "test_escaped.py",
                "import pytest\n\n@pytest.mark.usefixtures(\"back\\x65nd\")\ndef test_marked(): ...\n",
            )
            .build();
        assert_snapshot!(test.rename_fixture("engine"), @"Refused: cannot rename the fixture `backend`: `test_escaped.py:3` names `backend` with escapes, which the rename would not keep");
    }

    /// a test that asks for the new name, where the fixture is seen, would be given the fixture
    #[test]
    fn rename_fixture_to_a_name_a_test_asks_for_is_refused() {
        let test = pytest_builder()
            .source(
                "conftest.py",
                CONFTEST.replace("def backend", "def back<CURSOR>end"),
            )
            .source("test_query.py", "def test_query(database): ...\n")
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"Refused: cannot rename the fixture `backend`: `test_query.py:1` asks for `database`, and would be given this fixture");
    }

    /// a fixture that overrides another of its name, or is overridden by one, takes part in an
    /// override that a rename of either would break
    #[test]
    fn rename_fixture_in_an_override_is_refused() {
        let conftest = "import pytest\n\n@pytest.fixture\ndef backend(): ...\n";
        let module = "import pytest\n\n@pytest.fixture\ndef backend(): ...\n\ndef test_query(backend): ...\n";

        let overridden = pytest_builder()
            .source(
                "conftest.py",
                conftest.replace("def backend", "def back<CURSOR>end"),
            )
            .source("test_query.py", module)
            .build();
        assert_snapshot!(overridden.rename_fixture("database"), @"Refused: cannot rename the fixture `backend`: the fixture at `test_query.py:4` overrides it for some of the tests that see it");

        let overriding = pytest_builder()
            .source("conftest.py", conftest)
            .source(
                "test_query.py",
                module.replace("def backend", "def back<CURSOR>end"),
            )
            .build();
        assert_snapshot!(overriding.rename_fixture("database"), @"Refused: cannot rename the fixture `backend`: it overrides the fixture at `conftest.py:4`, which the tests it serves would find in its place");
    }

    /// the `made` a class body reads before it binds one is the module's
    #[test]
    fn rename_fixture_a_class_reads_and_binds_by_its_name_is_refused() {
        let test = pytest_builder()
            .source(
                "test_made.py",
                "import pytest\n\n@pytest.fixture\ndef ma<CURSOR>de(): ...\n\nclass TestMade:\n    made = staticmethod(made)\n\n    def test_it(self, made): ...\n\ndef test_it(made): ...\n",
            )
            .build();
        assert_snapshot!(test.rename_fixture("built"), @"Refused: cannot rename the fixture `made`: the class at `test_made.py:7` reads it before it binds a `made` of its own");
    }

    /// a fixture asking for its own name asks for the one it overrides
    #[test]
    fn rename_fixture_asking_for_its_own_name_is_refused() {
        let test = pytest_builder()
            .source("conftest.py", "import pytest\n\n@pytest.fixture\ndef backend(): ...\n")
            .source(
                "test_query.py",
                "import pytest\n\n@pytest.fixture\ndef back<CURSOR>end(backend): ...\n\ndef test_query(backend): ...\n",
            )
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"Refused: cannot rename the fixture `backend`: it asks for its own name, which is a request of the fixture it overrides");
    }

    /// a parameter pytest gives `request` asks for it by that name
    #[test]
    fn rename_request_parameter_is_refused() {
        let test = pytest_builder()
            .source(
                "test_query.py",
                "def test_query(requ<CURSOR>est):\n    print(request)\n",
            )
            .build();
        assert_snapshot!(test.rename_fixture("req"), @"Refused: pytest gives `request` itself, so it is asked for by this name");
    }

    /// a fixture a plugin outside the project declares is not the project's to rename, and
    /// renaming a parameter asking for it would have it ask for something else
    #[test]
    fn rename_plugin_fixture_is_refused() {
        let mut builder = pytest_builder();
        builder.site_packages(
            "extplugin.py",
            "import pytest\n\n@pytest.fixture\ndef backend() -> str:\n    return ''\n",
        );
        let test = builder
            .source("conftest.py", "pytest_plugins = [\"extplugin\"]\n")
            .source("test_query.py", "def test_query(back<CURSOR>end): ...\n")
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"Refused: `backend` is a fixture declared outside this project");
    }

    /// a name a `parametrize` mark passes directly asks for no fixture, and stays as it is. one it
    /// passes to the fixture with `indirect` is written in the mark's names, which the rename does
    /// not reach, so it is refused
    #[test]
    fn rename_fixture_passed_by_parametrize() {
        let conftest = "import pytest\n\n@pytest.fixture\ndef back<CURSOR>end(request): ...\n";
        let direct = r#"
import pytest

@pytest.mark.parametrize("backend", ["sqlite"])
def test_direct(backend): ...

def test_fixture(backend): ...
"#;
        let test = pytest_builder()
            .source("conftest.py", conftest)
            .source("test_query.py", direct)
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"
        /src/conftest.py:4:5 backend
        /src/test_query.py:7:18 backend
        ");

        let indirect = r#"
import pytest

@pytest.mark.parametrize("backend", ["sqlite"], indirect=True)
def test_indirect(backend): ...
"#;
        let test = pytest_builder()
            .source("conftest.py", conftest)
            .source("test_query.py", indirect)
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"Refused: cannot rename the fixture `backend`: a `parametrize` mark of the test at `test_query.py:5` passes `backend` to it with `indirect`");
    }

    /// a fixture of a plugin module the project registers serves the tests of the sessions that
    /// register it, and is renamed with their requests
    #[test]
    fn rename_project_plugin_fixture() {
        let test = pytest_builder()
            .source("conftest.py", "pytest_plugins = [\"myplugin\"]\n")
            .source(
                "myplugin.py",
                "import pytest\n\n@pytest.fixture\ndef plug<CURSOR>ged() -> int:\n    return 1\n",
            )
            .source(
                "test_query.py",
                "def test_query(plugged):\n    print(plugged)\n",
            )
            .build();
        assert_snapshot!(test.rename_fixture("plugin_value"), @"
        /src/myplugin.py:4:5 plugged
        /src/test_query.py:1:16 plugged
        /src/test_query.py:2:11 plugged
        ");
    }

    const BACKEND: &str = "import pytest\n\n@pytest.fixture\ndef back<CURSOR>end(): ...\n";

    /// a `getfixturevalue` call made on a test's `request` asks on its behalf wherever it is made,
    /// in a lambda or with the request passed, and its string is renamed
    #[test]
    fn rename_fixture_asked_for_on_a_tests_request() {
        let test = pytest_builder()
            .source("conftest.py", BACKEND)
            .source(
                "test_query.py",
                r#"
import pytest

def test_lambda(request):
    load = lambda: request.getfixturevalue("backend")
    load()

def test_unbound(request):
    pytest.FixtureRequest.getfixturevalue(request, "backend")
"#,
            )
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"
        /src/conftest.py:4:5 backend
        /src/test_query.py:5:45 backend
        /src/test_query.py:9:53 backend
        ");
    }

    /// a `getfixturevalue` call on a request that may be any test's asks for a fixture that cannot
    /// be told, and so does a mark bound to a name that marks tests elsewhere
    #[test]
    fn rename_fixture_asked_for_by_an_unknown_requester_is_refused() {
        let helper = pytest_builder()
            .source("conftest.py", BACKEND)
            .source(
                "helpers.py",
                r#"
import pytest

def load(request: pytest.FixtureRequest):
    return request.getfixturevalue("backend")
"#,
            )
            .source(
                "test_query.py",
                "from helpers import load\n\ndef test_query(request):\n    load(request)\n",
            )
            .build();
        assert_snapshot!(helper.rename_fixture("database"), @"Refused: cannot rename the fixture `backend`: `helpers.py:5` asks for `backend` for tests or a fixture that cannot be told");

        let mark = pytest_builder()
            .source("conftest.py", BACKEND)
            .source(
                "marks.py",
                "import pytest\n\nneeds_backend = pytest.mark.usefixtures(\"backend\")\n",
            )
            .source(
                "test_query.py",
                "from marks import needs_backend\n\n@needs_backend\ndef test_query(): ...\n",
            )
            .build();
        assert_snapshot!(mark.rename_fixture("database"), @"Refused: cannot rename the fixture `backend`: which fixtures the tests that see it find by these names cannot be told");
    }

    /// a request whose name is not written as a string may ask for the fixture by a name the
    /// rename does not reach, which refuses it unless its type says it asks for neither name
    #[test]
    fn rename_fixture_asked_for_by_a_name_not_written_is_refused() {
        let rename = |source: &str| {
            pytest_builder()
                .source("conftest.py", BACKEND)
                .source("test_query.py", source)
                .build()
                .rename_fixture("database")
        };
        assert_snapshot!(rename(r#"
import pytest

NAME = "backend"

@pytest.mark.usefixtures(NAME)
def test_marked(): ...
"#), @"Refused: cannot rename the fixture `backend`: `test_query.py:6` asks for `backend` by a name that is not written as one string");
        assert_snapshot!(rename(r#"
def test_dynamic(request):
    name = "back" + "end"
    request.getfixturevalue(name)
"#), @"Refused: cannot rename the fixture `backend`: `test_query.py:4` asks for `backend` by a name that is not written as one string");
        assert_snapshot!(rename(r#"
import pytest

@pytest.fixture
def any_store(request):
    return request.getfixturevalue(request.param)

def test_store(any_store): ...
"#), @"Refused: cannot rename the fixture `backend`: `test_query.py:6` asks for a fixture by a name that cannot be read");
        assert_snapshot!(rename(r#"
import pytest

NAME = "cache"

@pytest.mark.usefixtures(NAME)
def test_marked(backend): ...
"#), @"
        /src/conftest.py:4:5 backend
        /src/test_query.py:7:17 backend
        ");
    }

    /// a function whose parameter is renamed with its uses must not have the new name already, as
    /// another parameter or as a name its body binds or reads, in a nested function too
    #[test]
    fn rename_fixture_to_a_name_its_requester_has_is_refused() {
        let refused = |source: &str| {
            pytest_builder()
                .source("conftest.py", BACKEND)
                .source("test_query.py", source)
                .build()
                .rename_fixture("database")
        };
        assert_snapshot!(refused(r#"
import pytest

@pytest.mark.parametrize("database", [1])
def test_param(backend, database): ...
"#), @"Refused: cannot rename the fixture `backend`: a function that asks for it already has a parameter `database`, at `test_query.py:5`");
        assert_snapshot!(refused("def test_default(backend, database=1): ...\n"), @"Refused: cannot rename the fixture `backend`: a function that asks for it already has a parameter `database`, at `test_query.py:1`");
        assert_snapshot!(refused(r#"
def test_local(backend):
    database = "x"
    assert backend
"#), @"Refused: cannot rename the fixture `backend`: the function asking for it at `test_query.py:2` already uses the name `database`, which its parameter would be renamed to");
        assert_snapshot!(refused(r#"
database = "global"

def test_nested(backend):
    def inner():
        return database
    assert backend == inner()
"#), @"Refused: cannot rename the fixture `backend`: the function asking for it at `test_query.py:4` already uses the name `database`, which its parameter would be renamed to");
    }

    /// a place outside the project is shown from the search path its module is found on
    #[test]
    fn rename_fixture_refusal_shows_an_installed_place() {
        let mut builder = pytest_builder();
        builder.site_packages(
            "extplugin.py",
            "import pytest\n\n@pytest.fixture\ndef backend() -> str:\n    return ''\n",
        );
        let test = builder
            .source(
                "conftest.py",
                format!("pytest_plugins = [\"extplugin\"]\n\n{BACKEND}"),
            )
            .source("test_query.py", "def test_query(backend): ...\n")
            .build();
        assert_snapshot!(test.rename_fixture("database"), @"Refused: cannot rename the fixture `backend`: it overrides the fixture at `extplugin.py:4`, which the tests it serves would find in its place");
    }
}
