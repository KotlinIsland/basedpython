//! renaming a pytest fixture, with every request that finds it
//!
//! a fixture is asked for by name: a test's or a fixture's parameter, a string of a `usefixtures`
//! mark or of a `request.getfixturevalue` call. renaming only the `def` leaves every request
//! asking for a name nothing provides, and renaming only a parameter has it ask for another
//! fixture. so a rename at any of them, or at the string of a `name=` that names the fixture,
//! renames the fixture and every request that finds it, and each requesting parameter's uses, as
//! the parameter's name changes:
//!
//! ```py
//! @pytest.fixture
//! def backend(): ...  # renamed
//!
//! @pytest.mark.usefixtures("backend")  # renamed
//! def test_query(backend):  # renamed
//!     backend.run()  # renamed
//! ```
//!
//! a rename that would change what any request is given is refused instead (see
//! [`ty_python_semantic::fixture_rename_conflict`])

use rayon::prelude::*;
use ruff_db::files::{File, FileRange};
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::source::{line_index, source_text};
use ruff_python_ast::name::Name;
use ruff_python_trivia::NameMatcher;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashSet;
use ty_module_resolver::file_to_module;
use ty_project::parallel::ParallelIteratorExt;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::{Program, ProgramFile};
use ty_python_semantic::{
    FixtureExposure, FixtureNameSource, FixtureRenameConflict, HasDefinition,
    ImportAliasResolution, ParameterRequest, ResolvedDefinition, SemanticModel,
    fixture_bindings_for_parameter, fixture_exposures_for_definition, fixture_rename_conflict,
    fixture_rename_conflict_in_file, literal_fixture_requests, parameter_request,
    pytest_global_plugin_files, pytest_registered_plugin_files, unread_fixture_request_conflict,
};

use crate::find_references::explicit_fixture_exposure_at_offset;
use crate::goto::{GotoTarget, find_goto_target};
use crate::references::{FixtureReferenceTarget, ReferencesMode, references};
use crate::{Db, ReferenceTarget};

/// a fixture a rename at an offset renames
pub(crate) struct FixtureRename<'db> {
    /// the fixture's exposure the name at the offset asks for, whose name source the rename renames
    exposure: FixtureExposure<'db>,
    /// the name at the offset, which the rename replaces
    pub(crate) range: TextRange,
}

/// what a rename at an offset is, as far as pytest's fixtures go
pub(crate) enum FixtureAtOffset<'db> {
    /// the name of a fixture, or of a request that finds one
    Fixture(FixtureRename<'db>),
    /// a name pytest asks the fixtures for, which cannot be renamed, and why
    Refused(String),
    /// nothing pytest asks the fixtures for by name
    None,
}

/// what the name at `offset` of `file` is to pytest's fixtures
pub(crate) fn fixture_at_offset<'db>(
    db: &'db dyn Db,
    model: &SemanticModel<'db>,
    module: &ParsedModuleRef,
    offset: TextSize,
) -> FixtureAtOffset<'db> {
    let file = model.program_file();

    if let Some(exposure) = explicit_fixture_exposure_at_offset(model, module, offset) {
        let FixtureNameSource::Explicit {
            declaration: Some(declaration),
            ..
        } = exposure.name_source(db)
        else {
            return FixtureAtOffset::None;
        };
        return checked(db, file, &[exposure], declaration.range());
    }

    if let Some(request) = literal_fixture_requests(db, file)
        .iter()
        .find(|request| request.range().contains_inclusive(offset))
    {
        let exposures: Vec<FixtureExposure<'db>> = request
            .exposures()
            .iter()
            .filter(|exposure| exposure.name() == request.name())
            .cloned()
            .collect();
        return checked(db, file, &exposures, request.range());
    }

    let Some(goto_target) = find_goto_target(model, module, offset) else {
        return FixtureAtOffset::None;
    };
    match &goto_target {
        GotoTarget::FunctionDef(function) => {
            let definition = function.definition(model);
            let exposures: Vec<FixtureExposure<'db>> =
                fixture_exposures_for_definition(db, definition)
                    .iter()
                    .filter(|exposure| {
                        exposure.local_binding() == definition
                            && matches!(exposure.name_source(db), FixtureNameSource::Binding(_))
                    })
                    .cloned()
                    .collect();
            // a fixture a `name=` names is not asked for by its function's name, which is renamed
            // as any other function's
            if exposures.is_empty() {
                return FixtureAtOffset::None;
            }
            checked(db, file, &exposures, function.name.range())
        }
        _ => {
            let Some(definitions) =
                goto_target.definitions(model, ImportAliasResolution::PreserveAliases)
            else {
                return FixtureAtOffset::None;
            };
            let Some(parameter) = definitions
                .iter()
                .filter_map(ResolvedDefinition::definition)
                .find(|definition| matches!(definition.kind(db), DefinitionKind::Parameter(_)))
            else {
                return FixtureAtOffset::None;
            };
            let Some(name) = goto_target.to_string() else {
                return FixtureAtOffset::None;
            };
            match parameter_request(db, parameter) {
                None | Some(ParameterRequest::Missing) => FixtureAtOffset::None,
                Some(ParameterRequest::Fixture(_)) => {
                    let exposures: Vec<FixtureExposure<'db>> =
                        fixture_bindings_for_parameter(db, parameter)
                            .iter()
                            .flat_map(ty_python_semantic::FixtureBinding::exposures)
                            .filter(|exposure| exposure.name() == name.as_ref())
                            .cloned()
                            .collect();
                    checked(db, file, &exposures, goto_target.range())
                }
                Some(ParameterRequest::Fixtures) => FixtureAtOffset::Refused(format!(
                    "`{name}` asks for a fixture that is another one for some of its tests"
                )),
                Some(ParameterRequest::Request) => FixtureAtOffset::Refused(format!(
                    "pytest gives `{name}` itself, so it is asked for by this name"
                )),
                Some(ParameterRequest::Undetermined) => FixtureAtOffset::Refused(format!(
                    "pytest asks the fixtures for `{name}`, and which one it is given cannot be told"
                )),
            }
        }
    }
}

/// the rename of the one fixture `exposures` expose, if it can be renamed at all
fn checked<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    exposures: &[FixtureExposure<'db>],
    range: TextRange,
) -> FixtureAtOffset<'db> {
    let Some(exposure) = exposures.first() else {
        return FixtureAtOffset::None;
    };
    let name = exposure.name();
    if exposures
        .iter()
        .any(|other| other.fixture() != exposure.fixture())
    {
        return FixtureAtOffset::Refused(format!(
            "`{name}` is asked for as several fixtures, for different tests"
        ));
    }
    let fixture = exposure.fixture();
    if !crate::rename::is_file_in_project(db, fixture.file(db)) {
        return FixtureAtOffset::Refused(format!(
            "`{name}` is a fixture declared outside this project"
        ));
    }
    if !matches!(fixture.kind(db), DefinitionKind::Function(_)) {
        return FixtureAtOffset::Refused(format!(
            "`{name}` is a fixture that is not declared with a `def`"
        ));
    }
    if let FixtureNameSource::Explicit {
        declaration: None, ..
    } = exposure.name_source(db)
    {
        return FixtureAtOffset::Refused(format!(
            "the name of the fixture `{name}` is not written as one string"
        ));
    }
    if let Some(conflict) = fixture_rename_conflict(db, fixture, name, None) {
        return FixtureAtOffset::Refused(refusal(db, file.program(db), name, None, &conflict));
    }
    FixtureAtOffset::Fixture(FixtureRename {
        exposure: exposure.clone(),
        range,
    })
}

impl<'db> FixtureRename<'db> {
    /// the name the fixture is asked for by
    pub(crate) fn name(&self) -> &Name {
        self.exposure.name()
    }

    /// why renaming the fixture to `new_name` would change what a request is given, if it would
    pub(crate) fn refusal(
        &self,
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        new_name: &str,
    ) -> Option<String> {
        let old = self.exposure.name();
        // keeping the name keeps every request as it is
        if old == new_name {
            return None;
        }
        let new = Name::new(new_name);
        let fixture = self.exposure.fixture();
        if let Some(conflict) = fixture_rename_conflict(db, fixture, old, Some(&new)) {
            return Some(refusal(db, file.program(db), old, Some(&new), &conflict));
        }
        conflict_in_files(db, file, fixture, old, &new)
    }

    /// what renaming the fixture to `new_name` edits, every edit replacing a name with
    /// `new_name`, or why it is refused
    pub(crate) fn edits(
        &self,
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        new_name: &str,
    ) -> Result<Vec<ReferenceTarget>, String> {
        if let Some(why) = self.refusal(db, file, new_name) {
            return Err(why);
        }
        let old = self.exposure.name();

        let mut edits: Vec<ReferenceTarget> = Vec::new();
        let mut taken: FxHashSet<FileRange> = FxHashSet::default();
        let mut add = |reference: ReferenceTarget, edits: &mut Vec<ReferenceTarget>| {
            if taken.insert(reference.file_range()) {
                edits.push(reference);
            }
        };

        let requests = FixtureReferenceTarget::from_exposure(db, &self.exposure)
            .references(db, file, ReferencesMode::References)
            .unwrap_or_default();
        for request in requests {
            // a parameter asking for the fixture is renamed with every use of it
            let in_file = ProgramFile::new(db, request.file(), file.program(db));
            let model = SemanticModel::new(db, in_file);
            let module = parsed_module(db, in_file.python_file(db)).load(db);
            if let Some(target @ GotoTarget::Parameter(_)) =
                find_goto_target(&model, &module, request.range().start())
            {
                for local in
                    references(db, in_file, &target, ReferencesMode::Rename).unwrap_or_default()
                {
                    add(local, &mut edits);
                }
            }
            add(request, &mut edits);
        }

        // a fixture named by its function is that function, which python code may name too
        if let FixtureNameSource::Binding(binding) = self.exposure.name_source(db) {
            let in_file = ProgramFile::new(db, binding.file(db), file.program(db));
            let model = SemanticModel::new(db, in_file);
            let module = parsed_module(db, in_file.python_file(db)).load(db);
            let at = binding.focus_range(db, &module).range().start();
            if let Some(target) = find_goto_target(&model, &module, at) {
                for reference in references(db, in_file, &target, ReferencesMode::RenameMultiFile)
                    .unwrap_or_default()
                {
                    add(reference, &mut edits);
                }
            }
        }

        if let Some(outside) = edits
            .iter()
            .find(|edit| !crate::rename::is_file_in_project(db, edit.file()))
        {
            return Err(format!(
                "cannot rename the fixture `{old}`: it is asked for in `{}`, outside this project",
                shown_path(db, file.program(db), outside.file())
            ));
        }
        Ok(edits)
    }
}

/// why the rename is refused, if a request of the files a fixture's requests may be in would not
/// resolve as it does once the fixture is renamed: the project's, and its plugins' (see
/// [`fixture_rename_conflict_in_file`]). a request of the project's own files whose name the
/// checker does not read, or whose tests it cannot tell, refuses it too when it may ask for either
/// name (see [`unread_fixture_request_conflict`]). those of a plugin installed outside the project
/// are its own machinery, which asks for the names it computes, as pytest's own does for every
/// request it reads, and are left to what the checker reads of its fixtures
fn conflict_in_files<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    fixture: Definition<'db>,
    old: &Name,
    new: &Name,
) -> Option<String> {
    let program = file.program(db);
    let project: FxHashSet<File> = db.project().files(db).iter().collect();
    let mut files = project.clone();
    files.extend(
        pytest_global_plugin_files(db, program)
            .iter()
            .map(|plugin| plugin.file(db)),
    );
    files.extend(
        pytest_registered_plugin_files(db, file)
            .iter()
            .map(|plugin| plugin.file(db)),
    );
    let matchers = [
        NameMatcher::new(old.as_str()),
        NameMatcher::new(new.as_str()),
    ];
    let mut conflicts: Vec<(File, String)> = files
        .into_par_iter()
        .map_with_db(db, |db, other| {
            let other_file = ProgramFile::new(db, other, program);
            let source = source_text(db, other);
            let conflict = if matchers.iter().any(|matcher| matcher.may_match(&source)) {
                fixture_rename_conflict_in_file(db, other_file, fixture, old, new)
            } else {
                None
            };
            // a name that is not written may be either one, whatever the text spells
            let conflict = conflict.or_else(|| {
                project
                    .contains(&other)
                    .then(|| unread_fixture_request_conflict(db, other_file, old, new))
                    .flatten()
            });
            conflict.map(|conflict| (other, refusal(db, program, old, Some(new), &conflict)))
        })
        .flatten()
        .collect();
    // the same refusal whichever thread finds which first
    conflicts.sort_by(|(left, _), (right, _)| left.path(db).as_str().cmp(right.path(db).as_str()));
    conflicts.into_iter().next().map(|(_, why)| why)
}

/// why the fixture `old` cannot be renamed, to `new` when it is known
fn refusal(
    db: &dyn Db,
    program: Program<'_>,
    old: &Name,
    new: Option<&Name>,
    conflict: &FixtureRenameConflict<'_>,
) -> String {
    let new_name = new.map_or("", Name::as_str);
    let place = |range: FileRange| place(db, program, range);
    let place_of_definition = |definition: Definition<'_>| {
        let module = parsed_module(db, definition.python_file(db)).load(db);
        place(FileRange::new(
            definition.file(db),
            definition.focus_range(db, &module).range(),
        ))
    };
    let why = match conflict {
        FixtureRenameConflict::Overrides(other) => format!(
            "it overrides the fixture at `{}`, which the tests it serves would find in its place",
            place_of_definition(*other)
        ),
        FixtureRenameConflict::RequestsItself => {
            "it asks for its own name, which is a request of the fixture it overrides".to_string()
        }
        FixtureRenameConflict::OverriddenBy(other) => format!(
            "the fixture at `{}` overrides it for some of the tests that see it",
            place_of_definition(*other)
        ),
        FixtureRenameConflict::Taken(Some(other)) => format!(
            "the tests that see it already find the fixture at `{}` by `{new_name}`",
            place_of_definition(*other),
        ),
        FixtureRenameConflict::Taken(None) => format!("pytest gives `{new_name}` itself"),
        FixtureRenameConflict::Captures(request) => format!(
            "`{}` asks for `{new_name}`, and would be given this fixture",
            place(*request),
        ),
        FixtureRenameConflict::ReadByClassBindingName(read) => format!(
            "the class at `{}` reads it before it binds a `{old}` of its own",
            place(*read)
        ),
        FixtureRenameConflict::Shared(request) => format!(
            "`{}` asks for it, and is given another fixture for some of its tests",
            place(*request)
        ),
        FixtureRenameConflict::PassedIndirectly(request) => format!(
            "a `parametrize` mark of the test at `{}` passes `{old}` to it with `indirect`",
            place(*request)
        ),
        FixtureRenameConflict::Escaped(request) => format!(
            "`{}` names `{old}` with escapes, which the rename would not keep",
            place(*request)
        ),
        FixtureRenameConflict::Undetermined(Some(request)) => format!(
            "which fixture `{}` asks for cannot be told",
            place(*request)
        ),
        FixtureRenameConflict::Undetermined(None) => {
            "which fixtures the tests that see it find by these names cannot be told".to_string()
        }
        FixtureRenameConflict::Unread {
            request,
            name: None,
            ..
        } => format!(
            "`{}` asks for a fixture by a name that cannot be read",
            place(*request)
        ),
        FixtureRenameConflict::Unread {
            request,
            name: Some(name),
            written: true,
        } => format!(
            "`{}` asks for `{name}` for tests or a fixture that cannot be told",
            place(*request)
        ),
        FixtureRenameConflict::Unread {
            request,
            name: Some(name),
            written: false,
        } => format!(
            "`{}` asks for `{name}` by a name that is not written as one string",
            place(*request)
        ),
        FixtureRenameConflict::ParameterTaken(parameter) => format!(
            "a function that asks for it already has a parameter `{new_name}`, at `{}`",
            place(*parameter)
        ),
        FixtureRenameConflict::NameTaken(request) => format!(
            "the function asking for it at `{}` already uses the name `{new_name}`, which its \
             parameter would be renamed to",
            place(*request)
        ),
    };
    format!("cannot rename the fixture `{old}`: {why}")
}

/// a place in a file as `path:line` (see [`shown_path`])
fn place(db: &dyn Db, program: Program<'_>, range: FileRange) -> String {
    let line = line_index(db, range.file()).line_index(range.start());
    format!("{}:{line}", shown_path(db, program, range.file()))
}

/// the path of `file` relative to the project's root, or for a file outside it, to the search path
/// its module is found on
fn shown_path(db: &dyn Db, program: Program<'_>, file: File) -> String {
    let path = file.path(db);
    path.as_system_path()
        .and_then(|path| {
            path.strip_prefix(db.project().root(db))
                .ok()
                .or_else(|| {
                    let module =
                        file_to_module(db, ProgramFile::new(db, file, program).resolver_file(db))?;
                    path.strip_prefix(module.search_path(db)?.as_system_path()?)
                        .ok()
                })
                .map(|relative| relative.as_str().replace('\\', "/"))
        })
        .unwrap_or_else(|| path.as_str().to_string())
}
