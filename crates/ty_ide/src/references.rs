//! This module implements the core functionality of the "references",
//! "document highlight" and "rename" language server features. It locates
//! all references to a named symbol. Unlike a simple text search for the
//! symbol's name, this is a "semantic search" where the text and the semantic
//! meaning must match.
//!
//! Some symbols (local variables) are visible only within their scope/file.
//! Other symbols can have references in other modules, requiring an expensive cross-module
//! search.
//! * Members can be visible outside the module, even when assigned inside a function.
//! * Parameters can also have cross-file references through keyword argument labels.

use crate::goto::{
    ClassCallName, Definitions, GotoTarget, django_lookup_definitions,
    django_spelled_member_definition, find_goto_target, property_getter_definitions,
    spelled_field_range,
};
use crate::{Db, ReferenceKind, ReferenceTarget};
use memchr::memmem::Finder;
use rayon::prelude::*;
use ruff_db::files::File;
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::find_node::CoveringNode;
use ruff_python_ast::{
    self as ast, AnyNodeRef,
    name::Name,
    visitor::source_order::{SourceOrderVisitor, TraversalSignal},
};
use ruff_python_trivia::NameMatcher;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use ty_project::parallel::{ParallelIteratorExt, minimum_parallel_job_len};
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind, DefinitionState};
use ty_python_core::scope::{FileScopeId, NodeWithScopeKind, ScopeId, ScopeKind};
use ty_python_semantic::types::ide_support::{django_field_string_at, function_definitions_rev};
use ty_python_semantic::{
    DJANGO_FIELD_SPELLED_MEMBERS, Db as SemanticDb, FixtureExposure, FixtureNameSource,
    HasDefinition, ImportAliasResolution, LiteralFixtureRequest, ResolvedDefinition, SemanticModel,
    fixture_bindings_for_parameter, fixture_exposures_for_definition, indirect_fixture_requests,
    literal_fixture_requests, pytest_global_plugin_files, pytest_registered_plugin_files,
};

/// Salsa snapshots coordinate clone and drop through shared state. For cached files that don't
/// contain the target, that coordination can cost more than the file scan and scales poorly when
/// many short-lived jobs finish concurrently. A 64-file minimum on large projects amortizes the
/// task and snapshot overhead. Smaller projects lower the minimum to retain enough work for
/// stealing.
const MAX_MIN_FILES_PER_PARALLEL_JOB: usize = 64;

/// Mode for references search behavior
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferencesMode {
    /// Find all references including the declaration
    References,
    /// Find all references but skip the declaration
    ReferencesSkipDeclaration,
    /// Find references for rename operations, limited to current file only
    Rename,
    /// Find references for multi-file rename operations (searches across all files)
    RenameMultiFile,
    /// Find references for document highlights (limits search to current file)
    DocumentHighlights,
}

impl ReferencesMode {
    pub(super) fn to_import_alias_resolution(self) -> ImportAliasResolution {
        match self {
            // Resolve import aliases for find references:
            // ```py
            // from warnings import deprecated as my_deprecated
            //
            // @my_deprecated
            // def foo
            // ```
            //
            // When finding references on `my_deprecated`, we want to find all usages of `deprecated` across the entire
            // project.
            Self::References | Self::ReferencesSkipDeclaration => {
                ImportAliasResolution::ResolveAliases
            }
            // For rename, don't resolve import aliases.
            //
            // ```py
            // from warnings import deprecated as my_deprecated
            //
            // @my_deprecated
            // def foo
            // ```
            // When renaming `my_deprecated`, only rename the alias, but not the original definition in `warnings`.
            Self::Rename | Self::RenameMultiFile | Self::DocumentHighlights => {
                ImportAliasResolution::PreserveAliases
            }
        }
    }
}

/// Find all references to a symbol at the given position.
/// Search for references across all files in the project.
pub(crate) fn references(
    db: &dyn Db,
    file: ProgramFile<'_>,
    goto_target: &GotoTarget,
    mode: ReferencesMode,
) -> Option<Vec<ReferenceTarget>> {
    let model = SemanticModel::new(db, file);
    let prepared = PreparedSearch::new(db, &model, goto_target, mode)?;
    references_for_search(
        db,
        file,
        &prepared.search,
        mode,
        prepared.is_externally_visible_symbol,
        prepared.is_parameter,
    )
}

/// What [`references`] answers for each of `goto_targets`, all of them in `file`, with the
/// searches across the project done in one pass over its files rather than one pass per target.
///
/// A file is read, and searched for each target whose name it contains, once; [`references`]
/// reads every file once per target. What each target is found to be referenced by is the same:
/// the same search is made for it in the same files. A target that is a pytest fixture is
/// searched for on its own, since its search reaches files outside the project.
pub(crate) fn references_to_each(
    db: &dyn Db,
    file: ProgramFile<'_>,
    goto_targets: &[Option<GotoTarget>],
    mode: ReferencesMode,
) -> Vec<Option<Vec<ReferenceTarget>>> {
    let model = SemanticModel::new(db, file);
    let prepared: Vec<_> = goto_targets
        .iter()
        .map(|goto_target| {
            goto_target
                .as_ref()
                .and_then(|goto_target| PreparedSearch::new(db, &model, goto_target, mode))
        })
        .collect();
    let search_across_files = matches!(
        mode,
        ReferencesMode::References
            | ReferencesMode::ReferencesSkipDeclaration
            | ReferencesMode::RenameMultiFile
    );

    let mut found: Vec<Option<Vec<ReferenceTarget>>> = vec![None; prepared.len()];
    // the targets searched for across the project together, by index into `prepared`
    let mut together = Vec::new();
    for (index, prepared) in prepared.iter().enumerate() {
        let Some(prepared) = prepared else {
            continue;
        };
        if search_across_files
            && prepared.is_externally_visible_symbol
            && prepared.search.fixture_resolution.is_none()
        {
            together.push(index);
        } else {
            found[index] = references_for_search(
                db,
                file,
                &prepared.search,
                mode,
                prepared.is_externally_visible_symbol,
                prepared.is_parameter,
            );
        }
    }
    if together.is_empty() {
        return found;
    }
    let searches: Vec<&LocalReferenceSearch> = together
        .iter()
        .filter_map(|&index| prepared[index].as_ref())
        .map(|prepared| &prepared.search)
        .collect();

    // the targets' own file first, as `references_for_search` has it
    let mut references: Vec<Vec<ReferenceTarget>> = searches
        .iter()
        .map(|search| references_for_file(db, file, search, mode))
        .collect();

    let source_file = file.file(db);
    let program = file.program(db);
    let files: Vec<_> = db
        .project()
        .files(db)
        .iter()
        .filter(|other| *other != source_file)
        .collect();
    let minimum_job_len = minimum_parallel_job_len(files.len(), MAX_MIN_FILES_PER_PARALLEL_JOB);
    let matchers: Vec<_> = searches
        .iter()
        .map(|search| FilePrefilter::new(db, search))
        .collect();
    let in_other_files = files
        .into_par_iter()
        .with_min_len(minimum_job_len)
        .map_with_db(db, |db, other_file| {
            let source = ruff_db::source::source_text(db, other_file);
            let named: Vec<_> = (0..searches.len())
                .filter(|&search| matchers[search].may_match(&source))
                .collect();
            if named.is_empty() {
                return Vec::new();
            }
            let other_file = ProgramFile::new(db, other_file, program);
            let parsed = parsed_module(db, other_file.python_file(db));
            // reference and rename searches can scan the whole project, so release closed files'
            // ASTs as we go
            let module = parsed.load_then_clear_on_drop(db);
            let model = SemanticModel::new(db, other_file);
            named
                .into_iter()
                .map(|search| {
                    (
                        search,
                        references_in_module(&model, &module, searches[search], mode),
                    )
                })
                .collect()
        })
        .collect::<Vec<_>>();
    for (search, in_file) in in_other_files.into_iter().flatten() {
        references[search].extend(in_file);
    }

    for (index, references) in together.into_iter().zip(references) {
        found[index] = (!references.is_empty()).then_some(references);
    }
    found
}

/// basedpython: where the field the django field string at `offset` names is declared, as the
/// file and offset of the declaration's name, with the segment of the string `offset` is in. a
/// keyword's name naming fields, and the leading name of a basedpython lookup expression, are
/// read as one too, and so is a relation's attname, `author_id`, of which the range is the
/// relation's name, `author`
///
/// a search started in the string is the one started at the declaration, which the string takes
/// part in. a segment that spans a relation from the model it points at is spelled by the
/// relation's related name rather than the field's, and one that names more than one declaration
/// could only be renamed with all of them, so neither has one
pub(crate) fn django_field_string_declaration<'db>(
    model: &SemanticModel<'db>,
    offset: TextSize,
) -> Option<(TextRange, ProgramFile<'db>, TextSize)> {
    let db = model.db();
    let (range, definitions) = if let Some(field) = django_field_string_at(model, offset) {
        if field.targets.iter().any(|target| target.reverse) {
            return None;
        }
        let spelling = field
            .targets
            .first()
            .and_then(|target| target.spelling.clone());
        let range = match spelling {
            Some((prefix, suffix))
                if field.targets.iter().all(|target| {
                    target.spelling.as_ref() == Some(&(prefix.clone(), suffix.clone()))
                }) =>
            {
                spelled_field_range(field.range, &prefix, &suffix)?
            }
            _ => field.range,
        };
        let definitions: Vec<_> = field
            .targets
            .into_iter()
            .flat_map(|target| target.definitions)
            .collect();
        (range, definitions)
    } else {
        let parsed = parsed_module(db, model.program_file().python_file(db)).load(db);
        let goto_target = find_goto_target(model, &parsed, offset)?;
        if let Some((range, definition)) = django_spelled_member_definition(model, &goto_target) {
            (range, vec![ResolvedDefinition::Definition(definition)])
        } else {
            if !model.file().source_type(db).is_basedpython() {
                return None;
            }
            let definitions = django_lookup_definitions(model, &parsed, &goto_target)?;
            (goto_target.range(), definitions.iter().cloned().collect())
        }
    };
    let mut definitions = definitions.iter().map(ResolvedDefinition::definition);
    let declaration = definitions.next()??;
    if definitions.any(|definition| definition != Some(declaration)) {
        return None;
    }
    let file = ProgramFile::new(db, declaration.file(db), model.program_file().program(db));
    let module = parsed_module(db, file.python_file(db)).load(db);
    Some((
        range,
        file,
        declaration.focus_range(db, &module).range().start(),
    ))
}

/// The search [`references`] makes for a target, prepared from what is at the target.
struct PreparedSearch<'db> {
    search: LocalReferenceSearch<'db>,
    is_externally_visible_symbol: bool,
    is_parameter: bool,
}

impl<'db> PreparedSearch<'db> {
    fn new(
        db: &dyn Db,
        model: &SemanticModel<'db>,
        goto_target: &GotoTarget,
        mode: ReferencesMode,
    ) -> Option<Self> {
        let target_text = goto_target.to_string()?.into_owned();

        let definitions = goto_target.definitions(model, mode.to_import_alias_resolution())?;
        // what the target is bound by as written, as well as what declares it
        let mut declaring_scopes: FxHashSet<ScopeId<'db>> = definitions
            .iter()
            .filter_map(ResolvedDefinition::definition)
            .map(|definition| definition.scope(model.db()))
            .collect();
        // a decorated `def` resolves to what its decorator returns, which is declared somewhere
        // else, but the `def` declares the name where it is written
        if let GotoTarget::FunctionDef(function) = goto_target {
            declaring_scopes.insert(function.definition(model).scope(model.db()));
        }
        let target_definitions =
            definitions.goto_declaration(model, goto_target, ClassCallName::Class)?;
        declaring_scopes.extend(
            target_definitions
                .iter()
                .filter_map(ResolvedDefinition::definition)
                .map(|definition| definition.scope(model.db())),
        );
        let import_alias_resolution = mode.to_import_alias_resolution();
        // An identifier can have both ordinary Python references and pytest fixture references.
        // Keep its Python definitions alongside any fixture roots used for the same search.
        let fixture_target = matches!(
            mode,
            ReferencesMode::References | ReferencesMode::ReferencesSkipDeclaration
        )
        .then(|| FixtureReferenceTarget::from_goto_target(model, goto_target, &target_text))
        .flatten();
        let fixture_resolution = fixture_target.map(|target| target.resolution);

        let is_externally_visible_symbol =
            has_any_external_visible_definitions(db, &target_definitions);

        let is_parameter = target_definitions.iter().any(|resolved| {
            resolved
                .definition()
                .is_some_and(|definition| definition.kind(db).is_parameter_def())
        });

        Some(Self {
            search: LocalReferenceSearch {
                target_text,
                target_definitions: target_definitions.iter().cloned().collect(),
                declaring_scopes,
                import_alias_resolution,
                fixture_resolution,
            },
            is_externally_visible_symbol,
            is_parameter,
        })
    }
}

fn references_for_search(
    db: &dyn Db,
    file: ProgramFile<'_>,
    search: &LocalReferenceSearch<'_>,
    mode: ReferencesMode,
    is_externally_visible_symbol: bool,
    is_parameter: bool,
) -> Option<Vec<ReferenceTarget>> {
    let source_file = file.file(db);
    let mut references = references_for_file(db, file, search, mode);
    let has_fixture_target = search.fixture_resolution.is_some();
    let search_across_files = matches!(
        mode,
        ReferencesMode::References
            | ReferencesMode::ReferencesSkipDeclaration
            | ReferencesMode::RenameMultiFile
    );

    if search_across_files && (has_fixture_target || is_parameter || is_externally_visible_symbol) {
        let program = file.program(db);
        let files: Vec<_> = if let Some(fixture_resolution) = &search.fixture_resolution {
            let mut files: FxHashSet<File> = db.project().files(db).iter().collect();
            files.extend(fixture_resolution.files.iter().copied());
            files.extend(
                pytest_global_plugin_files(db, program)
                    .iter()
                    .map(|file| file.file(db)),
            );
            // Fixtures in plugins registered through `pytest_plugins` can request the target
            // fixture, and those plugins can be outside the project.
            files.extend(
                pytest_registered_plugin_files(db, file)
                    .iter()
                    .map(|plugin| plugin.file(db)),
            );
            files.remove(&source_file);
            files.into_iter().collect()
        } else {
            db.project()
                .files(db)
                .iter()
                .filter(|other| *other != source_file)
                .collect()
        };
        let minimum_job_len = minimum_parallel_job_len(files.len(), MAX_MIN_FILES_PER_PARALLEL_JOB);
        let prefilter = FilePrefilter::new(db, search);
        let other_references = files
            .into_par_iter()
            .with_min_len(minimum_job_len)
            .map_with_db(db, |db, other_file| {
                let source = ruff_db::source::source_text(db, other_file);
                if !prefilter.may_match(&source) {
                    return Vec::new();
                }

                let other_file = ProgramFile::new(db, other_file, program);
                // A parameter's declaration and body uses must also be searched when the
                // request starts from a keyword argument in another file.
                if has_fixture_target
                    || is_externally_visible_symbol
                    || search.target_definitions.iter().any(|resolved| {
                        resolved
                            .definition()
                            .is_some_and(|definition| definition.program_file(db) == other_file)
                    })
                {
                    references_for_file(db, other_file, search, mode)
                } else {
                    // Outside their defining files, parameters can be referenced via keyword
                    // argument labels (e.g. `f(param=...)`). Only consider keyword arguments here.
                    references_for_keyword_arguments_in_file(db, other_file, search, mode)
                }
            })
            .flat_map_iter(|references| references)
            .collect::<Vec<_>>();
        references.extend(other_references);
    }

    if matches!(mode, ReferencesMode::References)
        && let Some(fixture_resolution) = &search.fixture_resolution
    {
        let declarations: FxHashSet<_> = fixture_resolution
            .roots
            .iter()
            .filter_map(|root| match root {
                FixtureNameSource::Binding(_) => None,
                FixtureNameSource::Explicit { declaration, .. } => *declaration,
            })
            .collect();

        references.extend(declarations.into_iter().map(|declaration| {
            ReferenceTarget::new(
                declaration.file(),
                declaration.range(),
                ReferenceKind::Other,
            )
        }));
    }

    if references.is_empty() {
        None
    } else {
        Some(references)
    }
}

fn references_for_keyword_arguments_in_file(
    db: &dyn Db,
    file: ProgramFile<'_>,
    search: &LocalReferenceSearch<'_>,
    mode: ReferencesMode,
) -> Vec<ReferenceTarget> {
    // This path is used for cross-file parameter keyword-label references.
    // DocumentHighlights is same-file-only and should never route through here.
    debug_assert!(
        !matches!(mode, ReferencesMode::DocumentHighlights),
        "keyword-label cross-file scan should not run in DocumentHighlights mode"
    );

    let parsed = parsed_module(db, file.python_file(db));
    // Reference and rename searches can scan the whole project, so release closed files' ASTs
    // as we go.
    let module = parsed.load_then_clear_on_drop(db);
    let model = SemanticModel::new(db, file);
    let mut references = Vec::new();

    let mut finder = KeywordArgumentReferencesFinder(LocalReferencesFinder {
        model: &model,
        search,
        references: &mut references,
        mode,
        fixture_match_cache: FxHashMap::default(),
        overload_match_cache: FxHashMap::default(),
        ancestors: Vec::new(),
    });

    AnyNodeRef::from(module.syntax()).visit_source_order(&mut finder);

    references
}

/// Returns whether `node` assigns `value` to the sole target `__slots__`, e.g.
/// `__slots__ = (...)` or `__slots__: tuple = (...)`.
fn is_slots_assignment(node: AnyNodeRef<'_>, value: AnyNodeRef<'_>) -> bool {
    match node {
        AnyNodeRef::StmtAssign(assign) => {
            assign.value.range() == value.range()
                && matches!(
                    assign.targets.as_slice(),
                    [ast::Expr::Name(name)] if name.id.as_str() == "__slots__"
                )
        }
        AnyNodeRef::StmtAnnAssign(assign) => {
            assign
                .value
                .as_deref()
                .is_some_and(|assigned| assigned.range() == value.range())
                && matches!(
                    assign.target.as_ref(),
                    ast::Expr::Name(name) if name.id.as_str() == "__slots__"
                )
        }
        _ => false,
    }
}

/// Find all references to a local symbol within the current file.
/// The behavior depends on the provided mode.
fn references_for_file(
    db: &dyn Db,
    file: ProgramFile<'_>,
    search: &LocalReferenceSearch<'_>,
    mode: ReferencesMode,
) -> Vec<ReferenceTarget> {
    let parsed = parsed_module(db, file.python_file(db));
    // Reference and rename searches can scan the whole project, so release closed files' ASTs
    // as we go.
    let module = parsed.load_then_clear_on_drop(db);
    let model = SemanticModel::new(db, file);
    references_in_module(&model, &module, search, mode)
}

/// [`references_for_file`] with the file's module and model already at hand.
fn references_in_module(
    model: &SemanticModel<'_>,
    module: &ParsedModuleRef,
    search: &LocalReferenceSearch<'_>,
    mode: ReferencesMode,
) -> Vec<ReferenceTarget> {
    let mut references = Vec::new();

    let mut finder = LocalReferencesFinder {
        model,
        search,
        references: &mut references,
        mode,
        fixture_match_cache: FxHashMap::default(),
        overload_match_cache: FxHashMap::default(),
        ancestors: Vec::new(),
    };

    AnyNodeRef::from(module.syntax()).visit_source_order(&mut finder);

    references
}

/// Determines whether the resolved definitions can have references outside their file.
pub(crate) fn has_any_external_visible_definitions(
    db: &dyn Db,
    definitions: &Definitions<'_>,
) -> bool {
    definitions.iter().any(|definition| match definition {
        ResolvedDefinition::Definition(definition) => {
            // A member's accessibility does not depend on the scope of its assignment.
            if definition.place(db).is_member() {
                return true;
            }

            match definition.scope(db).scope(db).kind() {
                ScopeKind::Module | ScopeKind::Class => true,
                ScopeKind::Comprehension => {
                    matches!(definition.kind(db), DefinitionKind::NamedExpression(_))
                        && definition.place(db).as_symbol().is_some_and(|symbol_id| {
                            ty_python_core::semantic_index(db, definition.program_file(db))
                                .symbol_resolves_to_global_scope(
                                    symbol_id,
                                    definition.file_scope(db),
                                )
                        })
                }
                // basedpython: a keyword field (`A[Foo=int]`) names a type parameter wherever its
                // generic is used, so one of a generic that other files can reach is theirs too
                ScopeKind::TypeParams => {
                    let index = ty_python_core::semantic_index(db, definition.program_file(db));
                    index
                        .parent_scope(definition.file_scope(db))
                        .is_some_and(|parent| {
                            matches!(parent.kind(), ScopeKind::Module | ScopeKind::Class)
                        })
                }
                ScopeKind::Function | ScopeKind::Lambda | ScopeKind::TypeAlias => false,
            }
        }
        ResolvedDefinition::Module(_) | ResolvedDefinition::FileWithRange(_) => true,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OccurrenceKind {
    /// An identifier that references a symbol.
    Reference,
    /// An identifier that declares a new symbol.
    Declaration,
    /// An identifier that binds a new value to a symbol.
    Binding,
}

impl OccurrenceKind {
    fn to_reference_kind(self) -> ReferenceKind {
        match self {
            Self::Reference => ReferenceKind::Read,
            Self::Declaration => ReferenceKind::Other,
            Self::Binding => ReferenceKind::Write,
        }
    }
}

impl From<ast::ExprContext> for OccurrenceKind {
    fn from(value: ast::ExprContext) -> Self {
        match value {
            ast::ExprContext::Load | ast::ExprContext::Invalid => Self::Reference,
            ast::ExprContext::Store | ast::ExprContext::Del => OccurrenceKind::Binding,
        }
    }
}

/// A name used to request a pytest fixture, selected as the starting point for find-references.
pub(crate) struct FixtureReferenceTarget<'db> {
    name: Name,
    resolution: FixtureReferenceResolution<'db>,
}

impl<'db> FixtureReferenceTarget<'db> {
    /// Finds references starting from an explicit fixture-name declaration.
    pub(crate) fn references(
        self,
        db: &dyn Db,
        file: ProgramFile<'_>,
        mode: ReferencesMode,
    ) -> Option<Vec<ReferenceTarget>> {
        let search = LocalReferenceSearch {
            target_text: self.name.to_string(),
            target_definitions: FxHashSet::default(),
            declaring_scopes: FxHashSet::default(),
            import_alias_resolution: ImportAliasResolution::PreserveAliases,
            fixture_resolution: Some(self.resolution),
        };
        references_for_search(db, file, &search, mode, false, false)
    }

    fn from_goto_target(
        model: &SemanticModel<'db>,
        goto_target: &GotoTarget<'_>,
        name: &str,
    ) -> Option<Self> {
        let definitions = goto_target.definitions(model, ImportAliasResolution::PreserveAliases)?;
        let mut resolution = FixtureReferenceResolution::default();

        for resolved in &definitions {
            let Some(definition) = resolved.definition() else {
                continue;
            };
            resolution.extend(fixture_reference_resolution_for_definition(
                model.db(),
                definition,
                name,
            ));
        }
        // a `def` declares the fixture it registers under each name it registers it by, an
        // explicit `name=` among them, which is what its requests ask for
        if let GotoTarget::FunctionDef(function) = goto_target {
            let db = model.db();
            let definition = function.definition(model);
            for exposure in fixture_exposures_for_definition(db, definition)
                .iter()
                .filter(|exposure| exposure.local_binding() == definition)
            {
                collect_fixture_reference_roots(
                    db,
                    exposure,
                    &mut FxHashSet::default(),
                    &mut resolution,
                );
            }
        }

        (!resolution.roots.is_empty()).then(|| Self {
            name: Name::new(name),
            resolution,
        })
    }

    /// Creates a reference target from a fixture exposure.
    pub(crate) fn from_exposure(db: &'db dyn SemanticDb, exposure: &FixtureExposure<'db>) -> Self {
        Self::from_exposures(db, exposure.name(), std::slice::from_ref(exposure))
    }

    /// a target of the fixtures a request of `name` finds through `exposures`
    pub(crate) fn from_exposures(
        db: &'db dyn SemanticDb,
        name: &Name,
        exposures: &[FixtureExposure<'db>],
    ) -> Self {
        let mut resolution = FixtureReferenceResolution::default();
        for exposure in exposures {
            collect_fixture_reference_roots(
                db,
                exposure,
                &mut FxHashSet::default(),
                &mut resolution,
            );
        }

        Self {
            name: name.clone(),
            resolution,
        }
    }
}

/// what a file's source must hold for a search to find anything in it
struct FilePrefilter<'a> {
    names: Vec<NameMatcher<'a>>,
    /// the target's name as a segment of a django field string, where one may name it
    field_segment: Option<Finder<'a>>,
}

impl<'a> FilePrefilter<'a> {
    fn new(db: &dyn Db, search: &'a LocalReferenceSearch<'_>) -> Self {
        // a django field string names an attribute of a class: a model's field, a form's
        // declared field, an admin's method
        let may_be_field = search
            .target_definitions
            .iter()
            .filter_map(ResolvedDefinition::definition)
            .any(|definition| {
                definition.place(db).is_member() || definition.scope(db).scope(db).kind().is_class()
            });
        Self {
            names: search.names().map(NameMatcher::new).collect(),
            field_segment: (may_be_field && !search.target_text.is_empty())
                .then(|| Finder::new(search.target_text.as_str())),
        }
    }

    fn may_match(&self, source: &str) -> bool {
        if self.names.iter().any(|matcher| matcher.may_match(source)) {
            return true;
        }
        // django splits a field string on `__`, so a segment may sit against it, as `title`
        // does in `"book__title__icontains"`, and a field is named by the members django spells
        // from its name too, as `book` is in `shelf.book_id`
        let Some(finder) = &self.field_segment else {
            return false;
        };
        let bytes = source.as_bytes();
        let is_identifier = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
        let starts_segment = |before: &[u8]| {
            before.last().is_none_or(|byte| !is_identifier(*byte)) || before.ends_with(b"__")
        };
        let ends_segment = |after: &[u8]| {
            after.first().is_none_or(|byte| !is_identifier(*byte)) || after.starts_with(b"__")
        };
        finder.find_iter(bytes).any(|start| {
            let end = start + finder.needle().len();
            let before = &bytes[..start];
            let after = &bytes[end..];
            DJANGO_FIELD_SPELLED_MEMBERS.iter().any(|(prefix, suffix)| {
                before
                    .strip_suffix(prefix.as_bytes())
                    .is_some_and(starts_segment)
                    && after
                        .strip_prefix(suffix.as_bytes())
                        .is_some_and(ends_segment)
            }) || (starts_segment(before) && ends_segment(after))
        })
    }
}

struct LocalReferenceSearch<'db> {
    /// the name the target is written by in python
    target_text: String,
    target_definitions: FxHashSet<ResolvedDefinition<'db>>,
    /// the scopes the target is declared in. without `includeDeclaration`, what declares the
    /// target in one of them is left out, and what binds it anywhere else is a use of it: an
    /// import of it, an attribute assignment through an instance or from another method
    declaring_scopes: FxHashSet<ScopeId<'db>>,
    import_alias_resolution: ImportAliasResolution,
    fixture_resolution: Option<FixtureReferenceResolution<'db>>,
}

impl LocalReferenceSearch<'_> {
    /// every name an occurrence of the target is written by: its python name, and the names the
    /// fixture it declares is requested by, which an explicit `name=` makes another
    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.target_text.as_str()).chain(
            self.fixture_resolution
                .iter()
                .flat_map(|resolution| resolution.names.iter())
                .map(Name::as_str)
                .filter(|name| *name != self.target_text),
        )
    }

    /// whether `name` is one of [`Self::names`]
    fn is_named(&self, name: &str) -> bool {
        name == self.target_text
            || self
                .fixture_resolution
                .as_ref()
                .is_some_and(|resolution| resolution.names.contains(name))
    }
}

/// The name sources used to match fixture references and the files visited to find them.
#[derive(Default)]
struct FixtureReferenceResolution<'db> {
    /// Name sources at the roots of import chains that preserve the fixture and its exposed name.
    roots: FxHashSet<FixtureNameSource<'db>>,
    /// Includes intermediate imports, which may be outside the project's files.
    files: FxHashSet<File>,
    /// the names the fixture is exposed by, which its requests ask for it by
    names: FxHashSet<Name>,
}

impl FixtureReferenceResolution<'_> {
    fn extend(&mut self, other: Self) {
        self.roots.extend(other.roots);
        self.files.extend(other.files);
        self.names.extend(other.names);
    }
}

fn fixture_reference_resolution_for_definition<'db>(
    db: &'db dyn SemanticDb,
    definition: Definition<'db>,
    name: &str,
) -> FixtureReferenceResolution<'db> {
    let mut resolution = FixtureReferenceResolution::default();

    let mut collect = |exposure: &FixtureExposure<'db>| {
        collect_fixture_reference_roots(db, exposure, &mut FxHashSet::default(), &mut resolution);
    };

    match definition.kind(db) {
        DefinitionKind::Parameter(_) => {
            // Fixture requests can use either a binding name or an explicit decorator name.
            for binding in fixture_bindings_for_parameter(db, definition) {
                binding
                    .exposures()
                    .iter()
                    .filter(|exposure| exposure.name() == name)
                    .for_each(&mut collect);
            }
        }
        // Avoid fixture lookup for unrelated source bindings, but allow stubs to describe fixtures
        // as variables rather than functions.
        kind if matches!(
            kind,
            DefinitionKind::Function(_)
                | DefinitionKind::ImportFrom(_)
                | DefinitionKind::StarImport(_)
        ) || (matches!(
            kind,
            DefinitionKind::Assignment(_) | DefinitionKind::AnnotatedAssignment(_)
        ) && definition.file(db).is_stub(db)) =>
        {
            // These definitions refer to Python bindings. Only `Binding` name sources use
            // that Python name as the fixture name; `Explicit` sources instead use the decorator:
            //
            // @pytest.fixture(name="public_name")
            // def implementation(): ...
            // copy = implementation      # Python function reference
            // def test_use(public_name):  # Fixture request
            //     ...
            //
            // Omit the explicit fixture-name group for these Python bindings.
            fixture_exposures_for_definition(db, definition)
                .iter()
                .filter(|exposure| {
                    exposure.name() == name
                        && matches!(exposure.name_source(db), FixtureNameSource::Binding(_))
                })
                .for_each(collect);
        }
        _ => {}
    }

    resolution
}

/// Follows imports that preserve the fixture name, collecting the name sources at their roots.
/// Returns whether this branch supplied a root; a cycle back to the current path returns false.
fn collect_fixture_reference_roots<'db>(
    db: &'db dyn SemanticDb,
    exposure: &FixtureExposure<'db>,
    path: &mut FxHashSet<FixtureExposure<'db>>,
    resolution: &mut FixtureReferenceResolution<'db>,
) -> bool {
    // Stop cycles in the current import path.
    if !path.insert(exposure.clone()) {
        return false;
    }
    // Intermediate imports must be searched too, including files outside the project.
    resolution.files.insert(exposure.local_binding().file(db));
    resolution.names.insert(exposure.name().clone());

    // Re-exports share a root only while both the fixture and its exposed name stay the same.
    // Renaming a default-named fixture (`from fixtures import resource as local`) starts a new group.
    let mut found_source_root = false;
    if let Some(source) = exposure.source_binding() {
        for source_exposure in
            fixture_exposures_for_definition(db, source)
                .iter()
                .filter(|source_exposure| {
                    source_exposure.fixture() == exposure.fixture()
                        && source_exposure.name() == exposure.name()
                })
        {
            found_source_root |=
                collect_fixture_reference_roots(db, source_exposure, path, resolution);
        }
    }

    // With no root from a same-name source, this exposure starts the reference group. This
    // includes direct declarations and renamed imports, as well as chains stopped at a stub
    // or cycle.
    if !found_source_root {
        // Keep references resolved through a stub separate from the explicit-name declaration in
        // its runtime implementation, matching reference behavior for ordinary Python symbols.
        let root = if exposure.local_binding().file(db).is_stub(db) {
            FixtureNameSource::Binding(exposure.local_binding())
        } else {
            exposure.name_source(db)
        };
        resolution.roots.insert(root);
    }

    // Allow other import branches to resolve through this exposure.
    path.remove(exposure);

    true
}

/// AST visitor to find all references to a specific symbol by comparing semantic definitions
struct LocalReferencesFinder<'a> {
    model: &'a SemanticModel<'a>,
    search: &'a LocalReferenceSearch<'a>,
    references: &'a mut Vec<ReferenceTarget>,
    mode: ReferencesMode,
    fixture_match_cache: FxHashMap<Definition<'a>, bool>,
    overload_match_cache: FxHashMap<Definition<'a>, bool>,
    ancestors: Vec<AnyNodeRef<'a>>,
}

impl<'a> SourceOrderVisitor<'a> for LocalReferencesFinder<'a> {
    fn enter_node(&mut self, node: AnyNodeRef<'a>) -> TraversalSignal {
        self.ancestors.push(node);

        match node {
            AnyNodeRef::ExprName(name_expr) => {
                // If the name doesn't match our target text, this isn't a match
                if !self.search.is_named(name_expr.id.as_str()) {
                    return TraversalSignal::Traverse;
                }

                let kind = OccurrenceKind::from(name_expr.ctx);
                let covering_node = CoveringNode::from_ancestors(self.ancestors.clone());
                self.check_covering_node(&covering_node, name_expr.id.as_str(), kind);
            }
            AnyNodeRef::ExprAttribute(attr_expr) => {
                let kind = OccurrenceKind::from(attr_expr.ctx);
                self.check_identifier(&attr_expr.attr, kind);
                self.check_django_spelled_member(
                    &GotoTarget::Expression(ast::ExprRef::Attribute(attr_expr)),
                    &attr_expr.attr,
                    kind.to_reference_kind(),
                );
            }
            // A standalone string cannot be an annotation or a slot name. Skipping it avoids
            // inferring the enclosing scope when a docstring mentions the target.
            AnyNodeRef::StmtExpr(stmt) if stmt.value.is_string_literal_expr() => {
                return TraversalSignal::Skip;
            }
            AnyNodeRef::StmtFunctionDef(func) => {
                self.check_declaration_identifier(&func.name);
            }
            AnyNodeRef::StmtClassDef(class) => {
                self.check_declaration_identifier(&class.name);
            }
            AnyNodeRef::Parameter(parameter) => {
                self.check_declaration_identifier(&parameter.name);
            }
            AnyNodeRef::Keyword(keyword) => {
                if let Some(arg) = &keyword.arg {
                    self.check_reference_identifier(arg);
                    self.check_django_field_text(arg.as_str(), arg.start());
                    // the keyword's parent is the call's arguments
                    if let [.., AnyNodeRef::ExprCall(call_expression), _, _] =
                        self.ancestors.as_slice()
                    {
                        self.check_django_spelled_member(
                            &GotoTarget::KeywordArgument {
                                keyword,
                                call_expression,
                            },
                            arg,
                            ReferenceKind::Other,
                        );
                    }
                }
            }
            AnyNodeRef::StmtGlobal(global_stmt) => {
                for name in &global_stmt.names {
                    self.check_declaration_identifier(name);
                }
            }
            AnyNodeRef::StmtNonlocal(nonlocal_stmt) => {
                for name in &nonlocal_stmt.names {
                    self.check_declaration_identifier(name);
                }
            }
            AnyNodeRef::ExceptHandlerExceptHandler(handler) => {
                if let Some(name) = &handler.name {
                    self.check_binding_identifier(name);
                }
            }
            AnyNodeRef::PatternMatchAs(pattern_as) => {
                if let Some(name) = &pattern_as.name {
                    self.check_binding_identifier(name);
                }
            }
            AnyNodeRef::PatternMatchStar(pattern_star) => {
                if let Some(name) = &pattern_star.name {
                    self.check_binding_identifier(name);
                }
            }
            AnyNodeRef::PatternMatchMapping(pattern_mapping) => {
                if let Some(rest_name) = pattern_mapping.find_rest() {
                    self.check_binding_identifier(rest_name);
                }
            }
            AnyNodeRef::TypeParamParamSpec(param_spec) => {
                self.check_declaration_identifier(&param_spec.name);
            }
            AnyNodeRef::TypeParamTypeVarTuple(param_tuple) => {
                self.check_declaration_identifier(&param_tuple.name);
            }
            AnyNodeRef::TypeParamTypeVar(param_var) => {
                self.check_declaration_identifier(&param_var.name);
            }
            AnyNodeRef::ExprStringLiteral(string_expr) => {
                // A string literal listed in a class's `__slots__` names an
                // instance attribute, so renaming that attribute should rename
                // the matching slot string too.
                self.check_slots_string_literal(string_expr);
                self.check_fixture_request_literal(string_expr);
                self.check_django_field_string(string_expr);

                // Highlight the sub-AST of a string annotation
                if let Some((sub_ast, sub_model)) = self.model.enter_string_annotation(string_expr)
                {
                    let mut sub_finder = LocalReferencesFinder {
                        model: &sub_model,
                        search: self.search,
                        references: self.references,
                        mode: self.mode,
                        fixture_match_cache: FxHashMap::default(),
                        overload_match_cache: FxHashMap::default(),
                        ancestors: Vec::new(),
                    };
                    sub_finder.visit_expr(sub_ast.expr());
                }
            }
            AnyNodeRef::Alias(alias) => {
                // Handle import alias declarations
                if let Some(asname) = &alias.asname {
                    self.check_declaration_identifier(asname);
                }
                // Only check the original name if it matches our target text
                // This is for cases where we're renaming the imported symbol name itself
                if self.search.is_named(alias.name.id.as_str()) {
                    self.check_declaration_identifier(&alias.name);
                }
            }
            _ => {}
        }

        TraversalSignal::Traverse
    }

    fn leave_node(&mut self, node: AnyNodeRef<'a>) {
        debug_assert_eq!(self.ancestors.last(), Some(&node));
        self.ancestors.pop();
    }
}

/// AST visitor that searches only keyword-argument labels for semantic matches against a target.
struct KeywordArgumentReferencesFinder<'a>(LocalReferencesFinder<'a>);

impl<'a> SourceOrderVisitor<'a> for KeywordArgumentReferencesFinder<'a> {
    fn enter_node(&mut self, node: AnyNodeRef<'a>) -> TraversalSignal {
        self.0.ancestors.push(node);

        if let AnyNodeRef::Keyword(keyword) = node {
            if let Some(arg) = &keyword.arg {
                self.0.check_reference_identifier(arg);
            }
        }

        TraversalSignal::Traverse
    }

    fn leave_node(&mut self, node: AnyNodeRef<'a>) {
        debug_assert_eq!(self.0.ancestors.last(), Some(&node));
        self.0.ancestors.pop();
    }
}

impl<'a> LocalReferencesFinder<'a> {
    /// Checks an identifier of a binding (e.g. `x = 10`)
    fn check_binding_identifier(&mut self, identifier: &ast::Identifier) {
        self.check_identifier(identifier, OccurrenceKind::Binding);
    }

    /// Checks an identifier that references a variable (a use).
    fn check_reference_identifier(&mut self, identifier: &ast::Identifier) {
        self.check_identifier(identifier, OccurrenceKind::Reference);
    }

    /// Checks an identifier that's part of a declaration, e.g. the name of the class.
    fn check_declaration_identifier(&mut self, identifier: &ast::Identifier) {
        self.check_identifier(identifier, OccurrenceKind::Declaration);
    }

    fn check_identifier(&mut self, identifier: &ast::Identifier, kind: OccurrenceKind) {
        // Quick text-based check first
        if !self.search.is_named(identifier.id.as_str()) {
            return;
        }

        let mut ancestors_with_identifier = self.ancestors.clone();
        ancestors_with_identifier.push(AnyNodeRef::from(identifier));
        let covering_node = CoveringNode::from_ancestors(ancestors_with_identifier);
        self.check_covering_node(&covering_node, identifier.id.as_str(), kind);
    }

    /// checks an occurrence of `name`, one of the target's names, at `covering_node`
    fn check_covering_node(
        &mut self,
        covering_node: &CoveringNode<'_>,
        name: &str,
        kind: OccurrenceKind,
    ) {
        let Some(goto_target) = GotoTarget::from_name(covering_node) else {
            return;
        };

        // Fixture references match by exposure roots rather than Python definitions.
        let mut fixture_match = false;
        let mut fixture_request_match = false;
        if let Some(fixture_resolution) = &self.search.fixture_resolution
            && let Some(definitions) =
                // Preserve import aliases so an imported fixture requested under a new name keeps its own root.
                goto_target.definitions(self.model, ImportAliasResolution::PreserveAliases)
        {
            for definition in definitions
                .iter()
                .filter_map(ResolvedDefinition::definition)
            {
                // a parameter asks for the fixture where it is declared, and what reads it in the
                // body reads the function's own local
                if matches!(
                    definition.kind(self.model.db()),
                    DefinitionKind::Parameter(_)
                ) && kind != OccurrenceKind::Declaration
                {
                    continue;
                }
                if self.definition_matches_fixture_target(definition, name, fixture_resolution) {
                    fixture_match = true;
                    fixture_request_match |= matches!(
                        definition.kind(self.model.db()),
                        DefinitionKind::Parameter(_)
                    );
                }
            }
        }

        // Fall back to Python definitions if fixture matching did not identify this occurrence.
        // A search starting from an explicit fixture-name literal has no Python definitions.
        let ordinary_match = !fixture_match
            && !self.search.target_definitions.is_empty()
            && (self.matches_declaration(&goto_target)
                || self.is_django_lookup_root_of_target(&goto_target));

        if !fixture_match && !ordinary_match {
            return;
        }

        if matches!(self.mode, ReferencesMode::ReferencesSkipDeclaration) {
            let is_declaration = match kind {
                // A parameter declares a Python local but references the fixture it requests.
                // Keep fixture requests even when the fixture declaration is excluded.
                OccurrenceKind::Declaration if fixture_request_match => false,
                // a fixture is exposed under the name its definition or an import binds, each
                // a declaration of that exposure wherever it is
                OccurrenceKind::Declaration if fixture_match => true,
                OccurrenceKind::Declaration => self.is_in_declaring_scope(covering_node),
                OccurrenceKind::Reference => false,
                OccurrenceKind::Binding => {
                    (fixture_match || self.is_in_declaring_scope(covering_node))
                        && self.is_declaration(covering_node)
                }
            };

            if is_declaration {
                return;
            }
        }

        let target = ReferenceTarget::new(
            self.model.file(),
            covering_node.node().range(),
            kind.to_reference_kind(),
        );
        self.references.push(target);
    }

    /// A reference can expose only part of the target's definitions, or expose
    /// them in a different order. Any shared definition is enough.
    fn matches_declaration(&mut self, target: &GotoTarget<'_>) -> bool {
        let targets = &self.search.target_definitions;
        let aliases = self.search.import_alias_resolution;
        if let GotoTarget::FunctionDef(function) = target {
            let mut chain = function_definitions_rev(self.model, function);
            if chain.next().is_some_and(|definition| {
                targets.contains(&ResolvedDefinition::Definition(definition))
            }) {
                return true;
            }

            // Only cache preceding overloads. The first definition can also appear
            // on its own when a decorator strips the overloads. Each predecessor
            // always includes the same prefix, so we can reuse its match result.
            let mut pending = SmallVec::<[_; 2]>::new();
            let matched = chain
                .find_map(|definition| {
                    if let Some(&matched) = self.overload_match_cache.get(&definition) {
                        return Some(matched);
                    }
                    pending.push(definition);
                    targets
                        .contains(&ResolvedDefinition::Definition(definition))
                        .then_some(true)
                })
                .unwrap_or(false);
            self.overload_match_cache
                .extend(pending.into_iter().map(|definition| (definition, matched)));

            // A getter is a co-definition of this accessor only.
            return matched
                || property_getter_definitions(function, self.model, aliases)
                    .is_some_and(|getters| getters.iter().any(|getter| targets.contains(getter)));
        }

        target
            .definitions(self.model, aliases)
            .and_then(|definitions| {
                definitions.goto_declaration(self.model, target, ClassCallName::Class)
            })
            .is_some_and(|definitions| {
                definitions
                    .iter()
                    .any(|definition| targets.contains(definition))
            })
    }

    /// whether `definition`, which an occurrence of `name` resolves to, requests the target fixture
    fn definition_matches_fixture_target(
        &mut self,
        definition: Definition<'a>,
        name: &str,
        fixture_resolution: &FixtureReferenceResolution<'a>,
    ) -> bool {
        // A parameter and its uses share one definition:
        //
        // def test_use(resource):
        //     print(resource)
        //     print(resource)
        //
        // The search target is fixed for this visitor, so cache the match result instead of
        // resolving and comparing fixture roots for each occurrence.
        *self
            .fixture_match_cache
            .entry(definition)
            .or_insert_with(|| {
                let resolution =
                    fixture_reference_resolution_for_definition(self.model.db(), definition, name);
                !resolution.roots.is_disjoint(&fixture_resolution.roots)
            })
    }

    /// checks a string literal that may name the target fixture: an argument of a `usefixtures`
    /// mark or of `request.getfixturevalue`, which asks pytest for it, or the `argnames` of a
    /// `parametrize` mark that passes the names to the fixtures
    fn check_fixture_request_literal(&mut self, string_expr: &ast::ExprStringLiteral) {
        let Some(fixture_resolution) = &self.search.fixture_resolution else {
            return;
        };
        let [part] = string_expr.value.as_slice() else {
            return;
        };
        let content = ast::StringLikePart::String(part).content_range();
        let db = self.model.db();
        let file = self.model.program_file();
        let mut named: Vec<&LiteralFixtureRequest<'_>> = Vec::new();
        if fixture_resolution.names.contains(part.value.as_ref()) {
            named.extend(
                literal_fixture_requests(db, file)
                    .iter()
                    .find(|request| request.range() == content),
            );
        }
        // a name passed to a fixture is no request of its own, and a fixture passed one is not
        // renamed (see `FixtureRenameConflict::PassedIndirectly`)
        if !matches!(
            self.mode,
            ReferencesMode::Rename | ReferencesMode::RenameMultiFile
        ) && fixture_resolution
            .names
            .iter()
            .any(|name| part.value.contains(name.as_str()))
        {
            named.extend(
                indirect_fixture_requests(db, file)
                    .iter()
                    .filter(|request| content.contains_range(request.range())),
            );
        }
        for request in named {
            let mut resolution = FixtureReferenceResolution::default();
            for exposure in request.exposures() {
                collect_fixture_reference_roots(
                    db,
                    exposure,
                    &mut FxHashSet::default(),
                    &mut resolution,
                );
            }
            if resolution.roots.is_disjoint(&fixture_resolution.roots) {
                continue;
            }
            self.references.push(ReferenceTarget::new(
                self.model.file(),
                request.range(),
                ReferenceKind::Other,
            ));
        }
    }

    /// whether `goto_target` is the leading name of a basedpython django lookup expression that
    /// names the target, `place` in `filter(place == "a")`, which nothing in its scope binds
    fn is_django_lookup_root_of_target(&self, goto_target: &GotoTarget<'_>) -> bool {
        let db = self.model.db();
        if !self.model.file().source_type(db).is_basedpython() {
            return false;
        }
        let parsed = parsed_module(db, self.model.program_file().python_file(db)).load(db);
        django_lookup_definitions(self.model, &parsed, goto_target).is_some_and(|definitions| {
            definitions
                .iter()
                .any(|definition| self.search.target_definitions.contains(definition))
        })
    }

    /// Checks a string literal that may name the target as a field of a django model, or as a
    /// segment of a path of fields, e.g. `"title"` in `order_by("-title")` or in
    /// `filter(**{"book__title": ...})`. Each occurrence of the name is resolved as the
    /// definition and hover of the string resolve it, and is a reference only where the segment
    /// it spans names the target
    fn check_django_field_string(&mut self, string_expr: &ast::ExprStringLiteral) {
        let [part] = string_expr.value.as_slice() else {
            return;
        };
        let value = part.value.as_ref();
        let content = ast::StringLikePart::String(part).content_range();
        // the offsets of the value are the source's only where nothing in it is escaped
        if content.len().to_usize() != value.len() {
            return;
        }
        self.check_django_field_text(value, content.start());
    }

    /// Checks `value`, the text of a string literal or of a keyword's name written from `start`,
    /// that may name the target as a field of a django model, as
    /// [`Self::check_django_field_string`] does: `place` in `filter(place__icontains="a")`
    fn check_django_field_text(&mut self, value: &str, start: TextSize) {
        let target = self.search.target_text.as_str();
        if target.is_empty() || !value.contains(target) {
            return;
        }
        let Ok(target_len) = TextSize::try_from(target.len()) else {
            return;
        };
        for (index, _) in value.match_indices(target) {
            let Ok(index) = TextSize::try_from(index) else {
                continue;
            };
            let occurrence = TextRange::at(start + index, target_len);
            let Some(field) = django_field_string_at(self.model, occurrence.start()) else {
                continue;
            };
            // a segment spanning a relation from the model it points at is spelled by the
            // relation's related name, never by the field's own
            let names_target = field
                .targets
                .iter()
                .filter(|field_target| {
                    !field_target.reverse
                        && match &field_target.spelling {
                            Some((prefix, suffix)) => {
                                spelled_field_range(field.range, prefix, suffix) == Some(occurrence)
                            }
                            None => field.range == occurrence,
                        }
                })
                .flat_map(|field_target| &field_target.definitions)
                .filter_map(ResolvedDefinition::definition)
                .any(|definition| {
                    self.search
                        .target_definitions
                        .iter()
                        .any(|target| target.definition() == Some(definition))
                });
            if names_target {
                self.references.push(ReferenceTarget::new(
                    self.model.file(),
                    occurrence,
                    ReferenceKind::Other,
                ));
            }
        }
    }

    /// Checks `name`, the name of an attribute or a keyword `goto_target` is, that may be a member
    /// django spells from the target field's name, of which the field's name is a reference: the
    /// attname `book_id` in `shelf.book_id` or `Shelf(book_id=1)`, and `get_color_display` in
    /// `shelf.get_color_display()`
    fn check_django_spelled_member(
        &mut self,
        goto_target: &GotoTarget<'_>,
        name: &ast::Identifier,
        kind: ReferenceKind,
    ) {
        let target = self.search.target_text.as_str();
        if target.is_empty()
            || !DJANGO_FIELD_SPELLED_MEMBERS.iter().any(|(prefix, suffix)| {
                name.as_str()
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_suffix(suffix))
                    == Some(target)
            })
        {
            return;
        }
        let Some((range, definition)) = django_spelled_member_definition(self.model, goto_target)
        else {
            return;
        };
        if self
            .search
            .target_definitions
            .iter()
            .any(|target| target.definition() == Some(definition))
        {
            self.references
                .push(ReferenceTarget::new(self.model.file(), range, kind));
        }
    }

    /// Checks a string literal that may be an entry in a class's `__slots__`.
    ///
    /// `__slots__` entries are plain strings, but they name instance
    /// attributes of the enclosing class. When the rename target is one of
    /// those attributes, the matching slot string should be renamed as well.
    /// We only do this when the attribute belongs to the same class that
    /// declares the `__slots__`, so unrelated classes that happen to use the
    /// same slot name are left untouched.
    fn check_slots_string_literal(&mut self, string_expr: &'a ast::ExprStringLiteral) {
        // Quick text-based check first. We only handle single-part string
        // literals; implicitly concatenated strings ("a" "b") can't name a
        // single attribute, so they never match an identifier here.
        if string_expr.value.is_implicit_concatenated() {
            return;
        }
        let [part] = string_expr.value.as_slice() else {
            return;
        };
        if part.value.as_ref() != self.search.target_text {
            return;
        }

        // The literal must sit directly inside a tuple/list/set container, or
        // be a key in a dict, that is the value of a `__slots__` assignment in
        // a class body.
        let Some(class) = self.enclosing_slots_class() else {
            return;
        };

        // Only rename the slot if the target attribute belongs to this class.
        if !self.target_belongs_to_class(class) {
            return;
        }

        // Rename the inner content of the string, leaving the quotes intact.
        let content_range = ast::StringLikePart::String(part).content_range();
        let target = ReferenceTarget::new(self.model.file(), content_range, ReferenceKind::Other);
        self.references.push(target);
    }

    /// Returns the class definition whose `__slots__` assignment contains the
    /// string literal currently being visited, if the ancestor chain matches
    /// one of the supported `__slots__` shapes.
    ///
    /// Supported shapes (v1):
    /// - `__slots__ = ("a", "b")` / `["a", "b"]` / `{"a", "b"}`
    /// - `__slots__ = {"a": ..., "b": ...}` (dict keys only)
    fn enclosing_slots_class(&self) -> Option<&'a ast::StmtClassDef> {
        // `self.ancestors` ends with the string literal itself. Walk outward.
        let mut ancestors = self.ancestors.iter().rev();

        // The string is either a direct element of a tuple/list/set, or a key
        // of a dict. Skip the immediate container node.
        match ancestors.next()? {
            AnyNodeRef::ExprStringLiteral(_) => {}
            _ => return None,
        }
        let container = *ancestors.next()?;
        match container {
            AnyNodeRef::ExprTuple(_) | AnyNodeRef::ExprList(_) | AnyNodeRef::ExprSet(_) => {}
            // For a dict, both keys and values have the `ExprDict` as their
            // direct parent, so `is_dict_key` checks that this string is one of
            // the keys before we treat it as a slot name.
            AnyNodeRef::ExprDict(dict) => {
                if !self.is_dict_key(dict) {
                    return None;
                }
            }
            _ => return None,
        }

        // The container must be the value of an assignment to `__slots__`.
        let assignment = ancestors.next()?;
        if !is_slots_assignment(*assignment, container) {
            return None;
        }

        // That assignment must live directly in a class body.
        match ancestors.next()? {
            AnyNodeRef::StmtClassDef(class) => Some(class),
            _ => None,
        }
    }

    /// Returns whether the string literal currently being visited is a *key*
    /// of `dict`, as opposed to one of its values.
    fn is_dict_key(&self, dict: &'a ast::ExprDict) -> bool {
        let Some(AnyNodeRef::ExprStringLiteral(string_expr)) = self.ancestors.last() else {
            return false;
        };
        dict.items.iter().any(|item| {
            item.key
                .as_ref()
                .is_some_and(|key| key.range() == string_expr.range())
        })
    }

    /// Returns whether any of the rename target's definitions is an instance attribute of `class`.
    ///
    /// The target must name an actual instance attribute of `class`, either a member access like
    /// `self.value = ...` or a class-body declaration like `value: int` (optionally using `...` as
    /// the value in a stub), and its nearest enclosing class must be `class` itself. A parameter or
    /// local that merely shares the name, or an attribute of a nested class, is not treated as the
    /// slot.
    fn target_belongs_to_class(&self, class: &'a ast::StmtClassDef) -> bool {
        let db = self.model.db();
        let file = self.model.file();
        let class_range = class.range();
        let module = ruff_db::parsed::parsed_module(db, self.model.python_file()).load(db);
        let index = ty_python_core::semantic_index(db, self.model.program_file());

        // The nearest class scope lexically enclosing `scope`, if any. `ancestor_scopes` skips
        // class scopes for name resolution, so we walk the lexical parents directly to stop at the
        // innermost enclosing class rather than an outer one.
        let nearest_enclosing_class_scope = |mut scope: FileScopeId| loop {
            let node = index.scope(scope);
            if node.kind() == ScopeKind::Class {
                return Some(scope);
            }
            scope = node.parent()?;
        };

        self.search.target_definitions.iter().any(|resolved| {
            let Some(definition) = resolved.definition() else {
                return false;
            };
            if definition.file(db) != file {
                return false;
            }

            // The target's nearest enclosing class must be the one declaring the `__slots__`, so an
            // attribute of a nested class doesn't rename an outer class's slot.
            let definition_scope = definition.file_scope(db);
            let Some(owning_class_scope) = nearest_enclosing_class_scope(definition_scope) else {
                return false;
            };
            match index.scope(owning_class_scope).node() {
                NodeWithScopeKind::Class(node) if node.node(&module).range() == class_range => {}
                _ => return false,
            }

            // Accept only a member access (`self.value = ...`) or a class-body attribute declaration
            // (`value: int` or `value: int = ...` in a stub), so a parameter or local sharing the
            // name is not treated as the slot.
            let place = definition.place(db);
            let is_class_attribute_declaration = definition_scope == owning_class_scope
                && place.is_symbol()
                && matches!(
                    definition.kind(db),
                    DefinitionKind::AnnotatedAssignment(assignment)
                        if assignment.value(&module).is_none_or(|value| {
                            file.is_stub(db) && value.is_ellipsis_literal_expr()
                        })
                );
            place.is_member() || is_class_attribute_declaration
        })
    }

    /// whether the occurrence binds the target in one of the scopes the target is declared in,
    /// where binding it declares it, as opposed to using it. an import declares a name of the
    /// importing module's own, an attribute assignment through an instance or from another
    /// method writes the attribute, and a `global` statement names it
    fn is_in_declaring_scope(&self, covering_node: &CoveringNode<'_>) -> bool {
        self.model
            .first_local_definition(covering_node)
            .is_some_and(|definition| {
                self.search
                    .declaring_scopes
                    .contains(&definition.scope(self.model.db()))
            })
    }

    fn is_declaration(&self, covering_node: &CoveringNode<'_>) -> bool {
        let db = self.model.db();

        let Some(local_definition) = self.model.first_local_definition(covering_node) else {
            return false;
        };

        let file = local_definition.file(db);
        let module = ruff_db::parsed::parsed_module(db, local_definition.python_file(db)).load(db);
        let kind = local_definition.kind(db);
        let category = kind.category(file.is_stub(db), &module);

        if category.is_declaration() {
            return true;
        }

        if self.binding_has_reachable_explicit_declaration(local_definition) {
            return false;
        }

        self.binding_is_first_assignment_on_some_path(local_definition)
    }

    fn binding_has_reachable_explicit_declaration(&self, binding: Definition<'a>) -> bool {
        let db = self.model.db();
        let use_def = ty_python_core::use_def_map(db, binding.scope(db));
        use_def
            .declarations_at_binding(binding)
            .any(|declaration| declaration.declaration.definition().is_some())
    }

    fn binding_is_first_assignment_on_some_path(&self, binding: Definition<'a>) -> bool {
        let db = self.model.db();
        let use_def = ty_python_core::use_def_map(db, binding.scope(db));
        use_def
            .bindings_at_definition(binding)
            .any(|prior_binding| {
                matches!(
                    prior_binding.binding,
                    DefinitionState::Deleted | DefinitionState::Undefined
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goto::find_goto_target;
    use crate::tests::{CursorTest, cursor_test};

    fn cursor_target_is_externally_visible(test: &CursorTest) -> bool {
        let model = SemanticModel::new(&test.db, test.program_file(test.cursor.file));
        let goto_target =
            find_goto_target(&model, &test.cursor.parsed, test.cursor.offset).unwrap();
        let definitions = goto_target
            .definitions(
                &model,
                ReferencesMode::References.to_import_alias_resolution(),
            )
            .unwrap();

        has_any_external_visible_definitions(&test.db, &definitions)
    }

    #[test]
    fn externally_visible_definitions_can_have_cross_file_references() {
        for (case, source) in [
            ("module-global", "x<CURSOR> = 1"),
            (
                "module comprehension walrus",
                "[(x<CURSOR> := item) for item in [1]]",
            ),
            (
                "nested module comprehension walrus",
                "[[(x<CURSOR> := item) for item in [1]] for _ in [1]]",
            ),
            (
                "explicit global comprehension walrus",
                "
x = 0
def f():
    global x
    [(x<CURSOR> := item) for item in [1]]
",
            ),
            (
                "class",
                "
class C:
    x<CURSOR> = 1
",
            ),
        ] {
            let test = cursor_test(source);
            assert!(cursor_target_is_externally_visible(&test), "{case}");
        }
    }

    #[test]
    fn non_public_scope_definitions_stay_in_file() {
        for (case, source) in [
            (
                "function",
                "
def f():
    x<CURSOR> = 1
    return x
",
            ),
            ("lambda", "f = lambda x<CURSOR>: x"),
            ("comprehension", "xs = [x for x<CURSOR> in range(3)]"),
            (
                "function comprehension walrus",
                "
def f():
    [(x<CURSOR> := item) for item in [1]]
    return x
",
            ),
            (
                "nested function comprehension walrus",
                "
def f():
    [[(x<CURSOR> := item) for item in [1]] for _ in [1]]
    return x
",
            ),
            (
                "lambda comprehension walrus",
                "f = lambda: [(x<CURSOR> := item) for item in [1]]",
            ),
            (
                "explicit nonlocal comprehension walrus",
                "
def outer():
    x = 0
    def inner():
        nonlocal x
        [(x<CURSOR> := item) for item in [1]]
    inner()
    return x
",
            ),
            // basedpython: a type parameter of a generic other files can reach is theirs too,
            // see `type_parameters_of_a_reachable_generic_leave_the_file`
            (
                "type parameters",
                "
def f():
    type Alias[T<CURSOR>] = list[T]
",
            ),
        ] {
            let test = cursor_test(source);
            assert!(!cursor_target_is_externally_visible(&test), "{case}");
        }
    }

    /// basedpython: a keyword field (`Alias[T=int]`) names a type parameter in any file that uses
    /// its generic
    #[test]
    fn type_parameters_of_a_reachable_generic_leave_the_file() {
        for (case, source) in [
            ("type alias", "type Alias[T<CURSOR>] = list[T]"),
            ("class", "class A[T<CURSOR>]: ..."),
            (
                "method",
                "
class A:
    def m[T<CURSOR>](self, x: T) -> T: ...
",
            ),
        ] {
            let test = cursor_test(source);
            assert!(cursor_target_is_externally_visible(&test), "{case}");
        }
    }
}
