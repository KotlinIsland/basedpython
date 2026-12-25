use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, binary_heap};
use ty_python_semantic::ProgramEnvironment;

use compact_str::{CompactString, CompactStringExt};
use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::source::{SourceText, source_text};
use ruff_diagnostics::Edit;
use ruff_python_ast::PythonVersion;
use ruff_python_ast::find_node::{CoveringNode, covering_node};
use ruff_python_ast::name::{Name, UnqualifiedName};
use ruff_python_ast::str::Quote;
use ruff_python_ast::token::{Token, TokenKind, Tokens};
use ruff_python_ast::{self as ast, AnyNodeRef, PySourceType, StringFlags};
use ruff_python_codegen::Stylist;
use ruff_python_literal::escape::{Escape, UnicodeEscape};
use ruff_python_literal::format::FormatSpec;
use ruff_python_literal::mini_language::FormatSpecComponent;
use ruff_python_literal::strftime;
use ruff_python_stdlib::basedpython::implicit_typing_name;
use ruff_python_stdlib::identifiers::{is_identifier_continuation, is_identifier_start};
use ruff_python_trivia::leading_indentation;
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashSet;
use ty_module_resolver::{
    ImportingFile, KnownModule, Module, ModuleName, resolve_real_shadowable_module,
};
use ty_python_core::{ProgramFile, semantic_index};
use ty_python_semantic::HasType;
use ty_python_semantic::dependencies::{self, ImportStanding};
use ty_python_semantic::importer::{ImportAction, ImportRequest, Importer, MembersInScope};
use ty_python_semantic::types::format::{SpecLanguage, spec_language};
use ty_python_semantic::types::ide_support::{
    DjangoFieldStringAt, ValueUse, call_result_assignable_to, class_binds_member,
    context_sensitive_members, declared_assignment_type, django_field_string_completions_at,
    django_setting_path_completions_at, expected_return_type, extension_members,
    extension_members_gained_by_import, is_awaitable, is_known_assignable_to, overridable_members,
    takes_no_arguments, value_supports,
};
use ty_python_semantic::types::type_arguments::parameters_given_by_name;
use ty_python_semantic::types::{SpecialFormType, UnionType};
use ty_python_semantic::{
    Completion as SemanticCompletion, FixtureCompletion, HasDefinition, NameKind, ParameterSlot,
    ResolvedDefinition, SemanticModel, SubscriptTypeArguments, default_lint_registry,
    django_settings, fixture_parameter_completions, fixture_string_completions, implicit_names,
    suppression_code_written_at,
    types::{CycleDetector, KnownClass, Type},
};

use crate::all_symbols::{modules_binding_name, modules_declaring_extensions};
use crate::annotation_expression::is_in_annotation_expression;
use crate::common_aliases;
use crate::django_template::django_string_completions;
use crate::docstring::Docstring;
use crate::goto::Definitions;
use crate::hover::setting_facts;
use crate::import_order;
use crate::override_members;
use crate::pytest_markers::offered_markers;
use crate::signature_help::{is_within_subscript_brackets, subscript_signature_help};
use crate::symbols::QueryPattern;
use crate::{Db, all_symbols, signature_help};
use ruff_db::files::File;

pub fn completion<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    settings: &CompletionSettings,
    capabilities: CompletionCapabilities,
    file: ProgramFile<'db>,
    offset: TextSize,
) -> Vec<Completion<'db>> {
    let program_file = file;
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let file = file.file(db);
    let source = source_text(db, file);
    let source_type = file.source_type(db);

    // a code being written in a suppression comment is the one thing a comment completes
    if let Some(completions) =
        suppression_code_completions(db, program_file, &parsed, &source, offset)
    {
        return completions;
    }

    let Some(context) = Context::new(db, program_file, &parsed, &source, offset) else {
        return vec![];
    };
    let model = SemanticModel::new(db, program_file);

    // a format spec is inside an f-string's literal text, so this has to come
    // before the string branch below, which has nothing to offer there
    if let Some(completions) =
        format_spec_completions(db, env, program_file, &model, &source, &context.cursor)
    {
        // a clause is written at the cursor, after what the spec has already
        return replacing(completions.into_completions(), TextRange::empty(offset));
    }

    if !matches!(context.kind, ContextKind::Keywords(_)) && context.cursor.is_in_string() {
        // a name written inside a plain string's braces, which the string only
        // reads as a name once it is an f-string
        if let Some(completions) =
            string_field_completions(db, env, program_file, &model, &source, &context.cursor)
        {
            return completions.into_completions();
        }

        let Some(string_expr) = context.cursor.enclosing_string_literal_expr() else {
            return vec![];
        };

        // a string pytest reads a fixture's name from offers nothing but fixtures
        if let Some(fixtures) = fixture_string_completions(db, program_file, string_expr, offset) {
            let mut completions = Completions::new(
                db,
                program_file,
                CollectionContext::none(),
                UserQuery::fuzzy(Some(&source[fixtures.typed]).filter(|typed| !typed.is_empty())),
            );
            add_fixture_completions(db, fixtures.completions, &mut completions);
            return replacing(completions.into_completions(), fixtures.typed);
        }

        // a string naming a django model's fields offers nothing but the fields of the model
        // the path before the cursor reaches
        if let Some(field) = django_field_string_completions_at(&model, offset) {
            let typed = TextRange::new(field.range.start(), offset.max(field.range.start()));
            let mut completions = Completions::new(
                db,
                program_file,
                CollectionContext::none(),
                UserQuery::fuzzy(Some(&source[typed]).filter(|typed| !typed.is_empty())),
            );
            add_django_field_completions(&field, &mut completions);
            return replacing(completions.into_completions(), field.range);
        }

        // a dotted path of the settings module django imports offers the modules, and the
        // members, that can follow the segments before the cursor
        if let Some(path) = django_setting_path_completions_at(&model, offset) {
            let typed = TextRange::new(path.range.start(), offset.max(path.range.start()));
            let mut completions = Completions::new(
                db,
                program_file,
                CollectionContext::none(),
                UserQuery::fuzzy(Some(&source[typed]).filter(|typed| !typed.is_empty())),
            );
            let env = ProgramEnvironment::from_file(program_file);
            completions.extend(
                path.candidates.into_iter().map(|candidate| {
                    CompletionBuilder::from_semantic_completion(db, &env, candidate)
                }),
            );
            return replacing(completions.into_completions(), path.range);
        }

        let mut completions = Completions::new(
            db,
            program_file,
            CollectionContext::none(),
            UserQuery::fuzzy(context.cursor.typed_string_prefix()),
        );

        add_django_name_completions(db, &context.cursor, &mut completions);
        add_string_literal_completions(
            &model,
            string_expr,
            context.cursor.subscript_for_string(string_expr),
            context.cursor.string_quote_style(),
            &mut completions,
        );

        // a literal's value stands for all the string holds before the cursor, not the word
        // before it: `"slow-mo` completes to `"slow-mode`
        let typed = string_expr
            .value
            .iter()
            .find(|part| part.range().contains_inclusive(offset))
            .map(|part| part.content_range().start())
            .filter(|start| *start <= offset)
            .map_or(TextRange::empty(offset), |start| {
                TextRange::new(start, offset)
            });
        return replacing(completions.into_completions(), typed);
    }

    // the name of a keyword naming a django model's fields offers the fields of the model the
    // path before the cursor reaches. a name written where an argument goes may be any other
    // expression too, so where it is the first segment of its path they join the rest
    let mut field_keyword = django_field_string_completions_at(&model, offset);
    if let Some(field) = field_keyword.take_if(|field| !field.is_argument || !field.is_first) {
        let typed = TextRange::new(field.range.start(), offset.max(field.range.start()));
        let mut completions = Completions::new(
            db,
            program_file,
            CollectionContext::none(),
            UserQuery::fuzzy(Some(&source[typed]).filter(|typed| !typed.is_empty())),
        );
        add_django_field_completions(&field, &mut completions);
        return replacing(completions.into_completions(), field.range);
    }

    let query = UserQuery::fuzzy(context.cursor.typed);
    let mut completions = Completions::new(
        db,
        program_file,
        context.collection_context(db, &model, settings, capabilities, source_type),
        query,
    );
    match context.kind {
        ContextKind::Keywords(keywords) => {
            for &keyword in keywords {
                completions
                    .add(CompletionBuilder::keyword(keyword.as_str()).context_specific(true));
            }
        }
        ContextKind::OverrideName { class, def_keyword } => {
            add_override_name_completions(
                &model,
                class,
                def_keyword,
                &context.cursor,
                source_type,
                capabilities,
                &mut completions,
            );
            add_dunder_completions(
                &model,
                &parsed,
                class,
                Some(def_keyword),
                &context.cursor,
                source_type,
                capabilities,
                &mut completions,
            );
        }
        ContextKind::TypeParamModifiers(modifiers) => {
            for &modifier in modifiers {
                completions.add(CompletionBuilder::keyword(modifier).context_specific(true));
            }
        }
        ContextKind::ParameterName { function, slot } => {
            add_fixture_parameter_completions(db, &model, function, slot, &mut completions);
        }
        ContextKind::Import(ref import) => {
            import.add_completions(db, program_file, &mut completions);
        }
        ContextKind::NonImport(ref non_import) => match non_import.target {
            CompletionTargetAst::ObjectDot { expr } => {
                // after `pytest.mark.` the markers a run of the module registers stand for the
                // marks it makes, in place of the attributes `MarkGenerator` declares for pytest's
                // own markers
                let markers = offered_markers(&model, &expr.value).unwrap_or_default();
                let env = model.program_environment();
                let candidates = if completions.query.pattern.will_match_everything() {
                    model.attribute_completions(expr)
                } else {
                    model.attribute_completions_matching(expr, |name| {
                        completions.query.is_match(name)
                    })
                };
                for completion in candidates {
                    if markers
                        .iter()
                        .any(|marker| marker.name.as_str() == completion.name.as_str())
                    {
                        continue;
                    }
                    completions.add_skip_query(CompletionBuilder::from_semantic_completion(
                        db, &env, completion,
                    ));
                }
                for marker in markers {
                    let mut builder = Completion::builder(marker.name.as_str())
                        .kind(CompletionKind::Property)
                        .detail(marker.listed.as_str())
                        .context_specific(true);
                    if !marker.description.is_empty() {
                        builder = builder.documentation(marker.description);
                    }
                    completions.add(builder);
                }
                add_extension_completions(expr, &model, file, &mut completions);
                add_postfix_completions(
                    expr,
                    &context.cursor,
                    &model,
                    source_type,
                    &source,
                    capabilities,
                    settings.postfix_templates,
                    &mut completions,
                );
                if settings.auto_import {
                    let importer = import_order::importer(db, program_file, &parsed);
                    let members = importer.members_in_scope_at(expr.into(), expr.start());
                    add_aliased_module_completions(
                        db,
                        program_file,
                        &model,
                        &importer,
                        &members,
                        expr,
                        &mut completions,
                    );
                    add_unimported_attribute_completions(
                        db,
                        program_file,
                        &model,
                        &importer,
                        &members,
                        expr,
                        &mut completions,
                    );
                    add_unimported_extension_completions(
                        db,
                        program_file,
                        &model,
                        &importer,
                        &members,
                        expr,
                        &mut completions,
                    );
                }
            }
            CompletionTargetAst::Scoped(scoped) => {
                let env = model.program_environment();
                // the aliases that could be offered here, which is usually none of them: a query
                // is a subsequence of what it matches, so anything longer than a two- or
                // three-letter alias rules every one of them out
                let aliases: Vec<_> = if settings.auto_import {
                    matching_aliases(db, &completions.query)
                } else {
                    Vec::new()
                };
                let settings_writes = (context.cursor.is_at_statement_start()
                    && context.cursor.is_at_module_level())
                .then(|| django_settings::settings_writes(db, file))
                .flatten();
                // only basedpython's implicit names, the aliases above and django's settings have
                // to know what the scope already carries, so nothing else pays for collecting it
                let collect_in_scope = source_type.is_basedpython()
                    || !aliases.is_empty()
                    || settings_writes.is_some();
                let mut in_scope = FxHashSet::default();
                for semantic_completion in model.scoped_completions(scoped.node) {
                    let module_dependency_kind = if semantic_completion.builtin {
                        ModuleDependencyKind::Builtin
                    } else {
                        ModuleDependencyKind::Current
                    };
                    if collect_in_scope {
                        in_scope.insert(semantic_completion.name.clone());
                    }
                    completions.add(
                        CompletionBuilder::from_semantic_completion(db, &env, semantic_completion)
                            .module_dependency_kind(module_dependency_kind),
                    );
                }
                add_keyword_completions(db, &env, &mut completions);
                if let Some(writes) = &settings_writes {
                    add_django_setting_completions(&model, writes, &in_scope, &mut completions);
                }
                add_type_keyword_completions(
                    &context.cursor,
                    &model,
                    source_type,
                    &mut completions,
                );
                add_implicit_name_completions(
                    &context.cursor,
                    &model,
                    source_type,
                    &in_scope,
                    &mut completions,
                );
                add_statement_keyword_completions(&context.cursor, source_type, &mut completions);
                add_context_sensitive_completions(
                    &context.cursor,
                    &model,
                    source_type,
                    &mut completions,
                );
                add_override_completions(
                    &context.cursor,
                    source_type,
                    capabilities,
                    &mut completions,
                );
                if context.cursor.is_at_statement_start()
                    && context.cursor.is_in_class_body()
                    && let Some(class) = context.cursor.enclosing_class_body()
                {
                    add_dunder_completions(
                        &model,
                        &parsed,
                        class,
                        None,
                        &context.cursor,
                        source_type,
                        capabilities,
                        &mut completions,
                    );
                }
                add_main_completion(
                    &parsed,
                    &source,
                    &context.cursor,
                    source_type,
                    capabilities,
                    &mut completions,
                );
                add_python_class_completions(
                    &parsed,
                    &source,
                    scoped.node,
                    &context.cursor,
                    source_type,
                    capabilities,
                    &mut completions,
                );
                add_argument_completions(
                    db,
                    program_file,
                    &model,
                    &context.cursor,
                    &mut completions,
                );
                if let Some(field) = &field_keyword {
                    add_django_field_completions(field, &mut completions);
                }
                // an import is only ever offered for something the user has begun to name: a
                // query that matches everything would drag in every symbol of every module
                if settings.auto_import && !completions.query.will_match_everything() {
                    let importer = import_order::importer(db, program_file, &parsed);
                    let members = importer.members_in_scope_at(scoped.node, scoped.node.start());
                    add_alias_completions(
                        db,
                        program_file,
                        &importer,
                        &members,
                        &aliases,
                        &in_scope,
                        &mut completions,
                    );
                    add_unimported_completions(
                        db,
                        program_file,
                        &importer,
                        &members,
                        context.cursor.is_in_type_expression(&model),
                        AutoImportTargets::Completions(&mut completions, settings.import_style),
                    );
                }
            }
        },
    }

    replacing(completions.into_completions(), context.cursor.range)
}

/// the completions at `offset` that fit the type the position expects: what an editor's smart,
/// type-matching completion offers
///
/// the positions read are an argument, which expects its parameter's type; a `return`, which
/// expects what its function declares it returns; the value of a declared assignment, which
/// expects the declared type; and a `case` pattern, which expects the subject's. of the
/// completions [`completion`] answers there, the ones kept are a value whose type is assignable
/// to the expected one, and a function or class whose call gives such a value: on `x: Shape = `
/// the variables holding a `Shape`, and `Circle` and `make_shape`. a completion whose type is
/// `Any` or `Unknown`, or not known at all, fits nothing for certain, and is left out. nothing is
/// imported, since smart completion offers what is already at hand
///
/// `None` where the position expects no type the source states, or one that is `Any` or
/// `Unknown`
pub fn smart_completion<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    settings: &CompletionSettings,
    capabilities: CompletionCapabilities,
    file: ProgramFile<'db>,
    offset: TextSize,
) -> Option<Vec<Completion<'db>>> {
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let source = source_text(db, file.file(db));
    let context = Context::new(db, file, &parsed, &source, offset)?;
    let model = SemanticModel::new(db, file);
    let expected = context.cursor.smart_expected_type(db, file, &model)?;
    if matches!(expected, Type::Dynamic(_)) {
        return None;
    }
    let settings = CompletionSettings {
        auto_import: false,
        ..settings.clone()
    };
    Some(
        completion(db, env, &settings, capabilities, file, offset)
            .into_iter()
            // a keyword argument's name, which is what writes `name=`, is no value
            .filter(|completion| {
                !completion
                    .insert
                    .as_deref()
                    .is_some_and(|insert| insert.ends_with('='))
            })
            .filter(|completion| {
                completion.ty.is_some_and(|ty| {
                    is_known_assignable_to(db, env, ty, expected)
                        || call_result_assignable_to(db, env, ty, expected)
                })
            })
            .collect(),
    )
}

/// the lints a `# ty: ignore[...]` or a `# type: ignore[...]` can name, when `offset` is where one of
/// its codes is being written: each lint whose name starts with what is written of the code, with
/// its default level and its documentation as `by explain rule` gives it
///
/// a `# type: ignore[...]` is read for the codes prefixed `ty:`, the others being another
/// checker's, so there each is offered with the prefix, whether or not it is written yet, and
/// nothing is where the project does not respect `type: ignore` comments
fn suppression_code_completions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    parsed: &ParsedModuleRef,
    source: &str,
    offset: TextSize,
) -> Option<Vec<Completion<'db>>> {
    let comment = parsed
        .tokens(db)
        .at_offset(offset)
        .find(|token| token.kind().is_comment() && token.start() < offset)?;
    let (typed, prefix) = suppression_code_written_at(db, file.file(db), comment.range(), offset)?;
    let written = &source[typed];

    let mut completions = Completions::new(
        db,
        file,
        CollectionContext::none(),
        UserQuery::fuzzy(Some(written).filter(|written| !written.is_empty())),
    );
    // the registry's lints are those not removed
    for lint in default_lint_registry().lints() {
        let name = lint.name().as_str();
        let code = format!("{prefix}{name}");
        let builder = if code.starts_with(written) {
            Completion::builder(code)
        } else if name.starts_with(written) {
            // `unres` in a `# type: ignore[...]`: the client matches it against the name
            Completion::builder(code).filter_text(name)
        } else {
            continue;
        };
        completions.add_skip_query(
            builder
                .kind(CompletionKind::EnumMember)
                .detail(lint.default_level().to_string())
                .docstring(Docstring::markdown(lint.documentation_markdown()))
                .context_specific(true),
        );
    }
    Some(replacing(completions.into_completions(), typed))
}

/// `completions`, each saying what it replaces: `typed` for one that does not say already
///
/// a client that is not told works the range out from its own idea of the word before the
/// cursor, which is not python's: inside an f-string's `{car` it is the whole string token, and
/// every name is filtered out against `f"{car`
///
/// what was typed is matched against the name, so a completion whose label is more than its
/// name says so in its filter text: a client matches the typed text against the filter text, or
/// the label when there is none, and `walktre` is not how `inspect.walktree` starts
fn replacing(completions: Vec<Completion<'_>>, typed: TextRange) -> Vec<Completion<'_>> {
    completions
        .into_iter()
        .map(|mut completion| {
            if completion.replace.is_none() {
                completion.replace = Some(typed);
                if completion.filter.is_none() && completion.label() != completion.name.as_str() {
                    completion.filter = Some(completion.name.clone());
                }
            }
            completion
        })
        .collect()
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CompletionCapabilities {
    /// Whether the client supports snippets.
    snippets: bool,
    /// whether the client indents each new line of a completion's text as the line the
    /// completion is accepted on, rather than inserting the text as it is. a completion that
    /// opens a line then writes it indented relative to that line, or the client indents it
    /// twice
    adjusts_indentation: bool,
}

impl CompletionCapabilities {
    #[must_use]
    pub fn snippets(self, snippets: bool) -> Self {
        Self { snippets, ..self }
    }

    #[must_use]
    pub fn adjusts_indentation(self, adjusts_indentation: bool) -> Self {
        Self {
            adjusts_indentation,
            ..self
        }
    }
}

/// A collection of completions built up from various sources.
struct Completions<'db> {
    db: &'db dyn Db,
    program_file: ProgramFile<'db>,
    context: CollectionContext<'db>,
    items: BinaryHeap<CompletionRanker<'db>>,
    /// The query used to match against candidate completions.
    ///
    /// If a completion's name doesn't match this query, then
    /// it isn't included in the collection.
    query: UserQuery,
}

impl<'db> Completions<'db> {
    /// A limit on the total number of completions we'll return.
    ///
    /// A user should refine its completion request if the searched symbol
    /// doesn't appear in the first 1k results. Serializing/deserializing 1k
    /// completions can be expensive and result in noticeable lag.
    const LIMIT: usize = 1_000;

    /// Create a new empty collection of completions.
    ///
    /// The given typed text should correspond to what we believe
    /// the user has typed as part of the next symbol they are writing.
    /// This collection will treat it as a query when present, and only
    /// add completions that match it.
    fn new(
        db: &'db dyn Db,
        program_file: ProgramFile<'db>,
        context: CollectionContext<'db>,
        query: UserQuery,
    ) -> Completions<'db> {
        Completions {
            db,
            program_file,
            context,
            items: BinaryHeap::new(),
            query,
        }
    }

    /// Convert this collection into a simple
    /// sequence of completions.
    fn into_completions(self) -> Vec<Completion<'db>> {
        self.items
            .into_sorted_vec()
            .into_iter()
            .map(|CompletionRanker(c)| c)
            .collect()
    }

    // Convert this collection into a list of "import..." fixes
    fn into_imports(self) -> Vec<ImportEdit> {
        self.items
            .into_sorted_vec()
            .into_iter()
            .map(|CompletionRanker(c)| c)
            .filter_map(|item| {
                Some(ImportEdit {
                    label: format!("import {}", item.qualified?),
                    edit: item.import?,
                })
            })
            .collect()
    }

    // Convert this collection into a list of "qualify..." fixes
    fn into_qualifications(self, range: TextRange) -> Vec<ImportEdit> {
        self.items
            .into_sorted_vec()
            .into_iter()
            .map(|CompletionRanker(c)| c)
            .filter_map(|item| {
                // If we would have to actually import something, don't suggest the qualification
                // (we could, maybe we should, but for now, we don't)
                if item.import.is_some() {
                    return None;
                }

                Some(ImportEdit {
                    label: format!("qualify {}", item.insert.as_ref()?),
                    edit: Edit::replacement(item.insert?.to_string(), range.start(), range.end()),
                })
            })
            .collect()
    }

    /// Whether nothing has been added to this collection.
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Attempts to adds the given completion to this collection.
    ///
    /// When added, `true` is returned.
    ///
    /// This might not add the completion for a variety of reasons.
    /// For example, if the symbol name does not match this collection's
    /// query.
    fn add(&mut self, builder: CompletionBuilder<'db>) -> bool {
        if !self.query.is_match(builder.name.as_str()) {
            return false;
        }
        self.add_skip_query(builder)
    }

    /// Whether the user has typed something `name` starts with.
    ///
    /// This is what tells a request for a particular name apart from a list the
    /// user is browsing, which is the difference between offering something the
    /// project cannot rely on and hiding it.
    fn query_names(&self, name: &str) -> bool {
        matches!(
            self.query.match_quality(name),
            MatchQuality::Exact | MatchQuality::Prefix
        )
    }

    /// Attempts to add the given completion to this collection.
    ///
    /// Unlike `Completion::add`, this will skip matching the query
    /// pattern associated with this collection of completions. This
    /// is useful, for example, when the completions have been filtered
    /// by the query pattern already.
    ///
    /// This may still choose not to add the completion. For example,
    /// when the completion context determines that the given suggestion
    /// is never valid.
    fn add_skip_query(&mut self, builder: CompletionBuilder<'db>) -> bool {
        if self.context.exclude(self.db, &builder) {
            return false;
        }
        let completion =
            CompletionRanker(builder.build(self.db, self.program_file, &self.context, &self.query));
        if self.items.len() >= Completions::LIMIT {
            // OK because `self.items` is guaranteed to be non-empty here.
            let worst = self.items.peek_mut().unwrap();
            if *worst <= completion {
                return false;
            }
            binary_heap::PeekMut::pop(worst);
        }
        self.items.push(completion);
        true
    }
}

impl<'db> Extend<CompletionBuilder<'db>> for Completions<'db> {
    fn extend<T>(&mut self, it: T)
    where
        T: IntoIterator<Item = CompletionBuilder<'db>>,
    {
        for builder in it {
            self.add(builder);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Completion<'db> {
    /// The name used when matching the query and ranking this suggestion.
    pub name: CompactString,
    /// The label shown to the user for this suggestion.
    ///
    /// This is only set when the label differs from the insert text.
    label: Option<CompactString>,
    /// The fully qualified name, when available.
    ///
    /// This is only set when `module_name` is available.
    pub qualified: Option<CompactString>,
    /// The text that should be inserted at the cursor
    /// when the completion is selected.
    ///
    /// When this is not set, [`Self::label`] is used.
    pub insert: Option<CompactString>,
    /// The format of [`Self::insert`].
    pub insert_text_format: CompletionInsertTextFormat,
    /// The range that [`Self::insert`] replaces.
    ///
    /// [`completion`] answers every completion with one: what was typed of
    /// the word before the cursor, or more where the completion stands for
    /// more, as a django template path or a namespaced url name does
    pub replace: Option<TextRange>,
    /// The text the client should match the user's typing against, when
    /// [`Self::label`] is not it.
    ///
    /// A client matches against the text spanned by [`Self::replace`], so a
    /// completion that replaces more than the word under the cursor has to say
    /// what that whole span will read as.
    pub filter: Option<CompactString>,
    /// An editor action the client should perform after applying this
    /// completion, if any. See [`CompletionCommand`].
    pub command: Option<CompletionCommand>,
    /// The type of this completion, if available.
    ///
    /// Generally speaking, this is always available
    /// *unless* this was a completion corresponding to
    /// an unimported symbol. In that case, computing the
    /// type of all such symbols could be quite expensive.
    pub ty: Option<Type<'db>>,
    /// The "kind" of this completion.
    ///
    /// Usually this is set when `ty` is `None`, since it
    /// may be cheaper to compute at scale (e.g., for
    /// unimported symbol completions).
    pub kind: Option<CompletionKind>,
    /// The name of the module that this completion comes from.
    ///
    /// This is generally only present when this is a completion
    /// suggestion for an unimported symbol.
    pub module_name: Option<&'db ModuleName>,
    /// The broad origin of the module that this completion comes from,
    /// when available.
    ///
    /// This is used to rank completions, but doesn't appear in the LSP
    /// response.
    module_dependency_kind: Option<ModuleDependencyKind>,
    /// An import statement to insert (or ensure is already
    /// present) when this completion is selected.
    pub import: Option<Edit>,
    /// further edits the client should apply along with this completion,
    /// without which the completion would not mean what it says
    ///
    /// a name completed inside the braces of a plain string is one that needs
    /// this: `"hello {na"` only reads `name` as a name once the string carries
    /// the `f` that makes it an f-string, so that `f` rides along. an override
    /// brings the modifiers before a `def` already written, and every import
    /// its types need
    pub additional_edits: Vec<Edit>,
    /// Whether this suggestion came from builtins or not.
    ///
    /// At time of writing (2025-06-26), this information
    /// doesn't make it into the LSP response. Instead, we
    /// use it mainly in tests so that we can write less
    /// noisy tests.
    pub builtin: bool,
    /// Whether this item only exists for type checking purposes and
    /// will be missing at runtime
    pub is_type_check_only: bool,
    /// Whether this item can definitively be used in the current context.
    ///
    /// Some completions are computed based on contextual information.
    /// If that's the case, we know this is a very precise completion
    /// that should always be valid and can be preferred when
    /// ordering completions.
    pub is_context_specific: bool,
    /// A few words describing this item, shown beside the label in the
    /// completion list.
    ///
    /// Only set when there is no type to render there instead — a format spec
    /// clause is punctuation, and a list of bare `<`, `%`, `,` says nothing
    /// without it.
    pub detail: Option<CompactString>,
    /// The documentation associated with this item, if
    /// available.
    pub documentation: Option<Docstring>,
    /// Information used to sort this completion relative to others
    /// in the same collection.
    relevance: Relevance,
}

impl<'db> Completion<'db> {
    pub fn label(&self) -> &str {
        self.label
            .as_deref()
            .or(self.insert.as_deref())
            .unwrap_or(self.name.as_str())
    }

    fn builder(name: impl Into<CompactString>) -> CompletionBuilder<'db> {
        CompletionBuilder::new(name)
    }
}

/// A builder for construction a `Completion`.
#[derive(Debug)]
#[expect(clippy::struct_excessive_bools)]
struct CompletionBuilder<'db> {
    // See comments on `Completion` for the meaning of fields.
    name: CompactString,
    label: Option<CompactString>,
    qualified: Option<CompactString>,
    insert: Option<CompactString>,
    insert_text_format: CompletionInsertTextFormat,
    replace: Option<TextRange>,
    filter: Option<CompactString>,
    ty: Option<Type<'db>>,
    kind: Option<CompletionKind>,
    module_name: Option<&'db ModuleName>,
    import: Option<Edit>,
    additional_edits: Vec<Edit>,
    builtin: bool,
    is_context_specific: bool,
    is_type_check_only: bool,
    detail: Option<CompactString>,
    documentation: Option<Docstring>,
    module_dependency_kind: Option<ModuleDependencyKind>,
    deprecated: bool,
}

impl<'db> CompletionBuilder<'db> {
    /// Start building a new completion with the given name.
    ///
    /// All other values given to the completion by default are
    /// valid, but callers will generally want to fill in as much
    /// as is appropriate.
    fn new(name: impl Into<CompactString>) -> CompletionBuilder<'db> {
        CompletionBuilder {
            name: name.into(),
            label: None,
            qualified: None,
            insert: None,
            insert_text_format: CompletionInsertTextFormat::PlainText,
            replace: None,
            filter: None,
            ty: None,
            kind: None,
            module_name: None,
            import: None,
            additional_edits: Vec::new(),
            builtin: false,
            is_context_specific: false,
            is_type_check_only: false,
            detail: None,
            documentation: None,
            module_dependency_kind: None,
            deprecated: false,
        }
    }

    fn from_semantic_completion(
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        semantic: SemanticCompletion<'db>,
    ) -> CompletionBuilder<'db> {
        let definition = semantic.ty.and_then(|ty| Definitions::from_ty(db, env, ty));
        let documentation = definition.and_then(|def| def.docstring(db));
        Completion::builder(semantic.name)
            .ty(semantic.ty)
            .builtin(semantic.builtin)
            .type_check_only(semantic.is_type_check_only)
            .docstring(documentation)
    }

    /// A convenience constructor for a "keyword" completion.
    ///
    /// This is just like `CompletionBuilder::new`, but sets the kind
    /// to "keyword."
    fn keyword(name: impl Into<CompactString>) -> CompletionBuilder<'db> {
        Completion::builder(name).kind(CompletionKind::Keyword)
    }

    /// A convenience constructor for an "argument" completion.
    ///
    /// This is used for either class or function based arguments.
    fn argument(name: impl Into<Name>) -> CompletionBuilder<'db> {
        let name = name.into();
        let insert = compact_str::format_compact!("{name}=");
        Completion::builder(CompactString::new(name))
            .kind(CompletionKind::Variable)
            .insert(insert)
            .context_specific(true)
    }

    /// Use this builder to construct a `Completion`.
    ///
    /// `env` is any information about the position of the
    /// cursor in the source code that could impact the relevance
    /// ranking of the completion.
    ///
    /// `query` is the pattern that the completion must match in
    /// order to be suggested as a candidate.
    fn build(
        mut self,
        db: &'db dyn Db,
        program_file: ProgramFile<'db>,
        collection_context: &CollectionContext<'db>,
        query: &UserQuery,
    ) -> Completion<'db> {
        if let Some(ty) = self.ty {
            self.is_type_check_only |= ty.is_type_check_only(db);
            // Tags completions with context-specific if they are
            // known to be usable in an exception context and we have
            // determined an `exception_ty`.
            //
            // It's possible that some completions are usable in an exception
            // but aren't marked here. That is, false negatives are
            // possible but false positives are not.
            if let Some(exception_ty) = collection_context.exception_ty {
                let env = ProgramEnvironment::from_file(program_file);
                self.is_context_specific |= ty.is_assignable_to(db, &env, exception_ty);
            }
            if collection_context.is_in_class_def() {
                self.is_context_specific |= ty.is_class_literal()
                    || matches!(
                        ty,
                        Type::SpecialForm(
                            SpecialFormType::Protocol
                                | SpecialFormType::Generic
                                | SpecialFormType::TypedDict(_)
                                | SpecialFormType::NamedTuple
                        )
                    );
            }

            self.deprecated = ty.is_deprecated(db);
        }
        let kind = self
            .kind
            .or_else(|| self.ty.and_then(|ty| completion_kind_from_type(db, ty)));
        let relevance = Relevance::new(db, program_file, collection_context, query, &self);
        // a completion that writes its own text is only a candidate for
        // parentheses when that text is a plain (possibly qualified) name.
        // `typing.is_typeddict` wants them; a template that already spells out a
        // whole construct does not — an `override def greet(self) -> str:` came
        // back as `override def greet(self) -> str:()` before this said so, and
        // so would every postfix rewrite
        let insert_is_a_bare_name = self.insert.as_ref().is_none_or(|insert| {
            insert
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
        });
        let (label, insert, insert_text_format, command) = if insert_is_a_bare_name
            && collection_context.should_complete_callable_parentheses(db, kind, self.ty)
        {
            let label = self.insert.unwrap_or_else(|| self.name.clone());
            // a call that takes nothing has nothing to type between its parentheses, so the
            // caret goes after them, and there is no signature to show
            let takes_no_arguments = self.ty.is_some_and(|ty| {
                takes_no_arguments(db, &ProgramEnvironment::from_file(program_file), ty)
            });
            if collection_context.capabilities.snippets && !takes_no_arguments {
                let insert = compact_str::format_compact!("{label}($0)");
                (
                    Some(label),
                    Some(insert),
                    CompletionInsertTextFormat::Snippet,
                    Some(CompletionCommand::TriggerSignatureHelp),
                )
            } else {
                let insert = compact_str::format_compact!("{label}()");
                (
                    Some(label),
                    Some(insert),
                    CompletionInsertTextFormat::PlainText,
                    None,
                )
            }
        } else {
            (self.label, self.insert, self.insert_text_format, None)
        };
        Completion {
            name: self.name,
            label,
            qualified: self.qualified,
            insert,
            insert_text_format,
            replace: self.replace,
            filter: self.filter,
            command,
            ty: self.ty,
            kind,
            module_name: self.module_name,
            module_dependency_kind: self.module_dependency_kind,
            import: self.import,
            additional_edits: self.additional_edits,
            builtin: self.builtin,
            is_type_check_only: self.is_type_check_only,
            is_context_specific: self.is_context_specific,
            detail: self.detail,
            documentation: self.documentation,
            relevance,
        }
    }

    /// The text shown to the user, when it differs from what gets inserted.
    fn label(mut self, label: impl Into<CompactString>) -> CompletionBuilder<'db> {
        self.label = Some(label.into());
        self
    }

    /// Insert [snippet syntax] rather than plain text.
    ///
    /// [snippet syntax]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#snippet_syntax
    fn snippet(mut self, insert: impl Into<CompactString>) -> CompletionBuilder<'db> {
        self.insert = Some(insert.into());
        self.insert_text_format = CompletionInsertTextFormat::Snippet;
        self
    }

    fn qualified(mut self, qualified: impl Into<CompactString>) -> CompletionBuilder<'db> {
        self.qualified = Some(qualified.into());
        self
    }

    fn insert(mut self, insert: impl Into<CompactString>) -> CompletionBuilder<'db> {
        self.insert = Some(insert.into());
        self
    }

    fn replace(mut self, range: TextRange) -> CompletionBuilder<'db> {
        self.replace = Some(range);
        self
    }

    /// The text the client matches the user's typing against.
    fn filter_text(mut self, filter: impl Into<CompactString>) -> CompletionBuilder<'db> {
        self.filter = Some(filter.into());
        self
    }

    fn ty(mut self, ty: impl Into<Option<Type<'db>>>) -> CompletionBuilder<'db> {
        self.ty = ty.into();
        self
    }

    fn kind(mut self, kind: impl Into<Option<CompletionKind>>) -> CompletionBuilder<'db> {
        self.kind = kind.into();
        self
    }

    fn module_name(mut self, name: &'db ModuleName) -> CompletionBuilder<'db> {
        self.module_name = Some(name);
        self
    }

    fn import(mut self, edit: impl Into<Option<Edit>>) -> CompletionBuilder<'db> {
        self.import = edit.into();
        self
    }

    fn additional_edit(mut self, edit: Edit) -> CompletionBuilder<'db> {
        self.additional_edits.push(edit);
        self
    }

    fn additional_edits(mut self, edits: impl IntoIterator<Item = Edit>) -> CompletionBuilder<'db> {
        self.additional_edits.extend(edits);
        self
    }

    fn deprecated(mut self, deprecated: bool) -> CompletionBuilder<'db> {
        self.deprecated = deprecated;
        self
    }

    fn builtin(mut self, yes: bool) -> CompletionBuilder<'db> {
        self.builtin = yes;
        self
    }

    fn type_check_only(mut self, yes: bool) -> CompletionBuilder<'db> {
        self.is_type_check_only = yes;
        self
    }

    fn context_specific(mut self, yes: bool) -> CompletionBuilder<'db> {
        self.is_context_specific = yes;
        self
    }

    fn documentation(self, docs: impl Into<String>) -> CompletionBuilder<'db> {
        self.docstring(Docstring::new(docs.into()))
    }

    /// A few words shown beside the label, where a typed completion would show
    /// its type.
    fn detail(mut self, detail: impl Into<CompactString>) -> CompletionBuilder<'db> {
        self.detail = Some(detail.into());
        self
    }

    fn docstring(mut self, docs: impl Into<Option<Docstring>>) -> CompletionBuilder<'db> {
        self.documentation = docs.into();
        self
    }

    fn module_dependency_kind(mut self, kind: ModuleDependencyKind) -> CompletionBuilder<'db> {
        self.module_dependency_kind = Some(kind);
        self
    }

    /// Returns true when this completion refers to the
    /// `NotImplemented` builtin.
    fn is_notimplemented(&self, db: &dyn Db) -> bool {
        let Some(ty) = self.ty else { return false };
        ty.is_notimplemented(db)
    }
}

/// The "kind" of a completion.
///
/// This is taken directly from the LSP completion specification:
/// <https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#completionItemKind>
///
/// The idea here is that [`Completion::kind`] defines the mapping to this from
/// `Type` (and possibly other information), which might be interesting and
/// contentious. Then the outer edges map this to the LSP types, which is
/// expected to be mundane and boring.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionKind {
    Text,
    Method,
    Function,
    Constructor,
    Field,
    Variable,
    Class,
    Interface,
    Module,
    Property,
    Unit,
    Value,
    Enum,
    Keyword,
    Snippet,
    Color,
    File,
    Reference,
    Folder,
    EnumMember,
    Constant,
    Struct,
    Event,
    Operator,
    TypeParameter,
}

/// An editor action the client should perform after applying this completion.
///
/// This is an editor-neutral *intent* produced by the analysis layer. The
/// language server maps it to a concrete command (for example
/// `ty.triggerParameterHints`) when building the LSP response, and only
/// attaches it when the client advertised support for that command, so this
/// enum never names a particular editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionCommand {
    /// The completion inserts an opening parenthesis with the cursor placed
    /// inside it (e.g. `foo($0)`). Because that parenthesis is inserted
    /// programmatically rather than typed, the client will not auto-trigger
    /// signature help, so it should be asked to open it explicitly.
    TriggerSignatureHelp,
}

/// The format of a completion's insertion text.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CompletionInsertTextFormat {
    /// Plain text to insert as-is.
    #[default]
    PlainText,
    /// [Snippet syntax] text.
    ///
    /// [Snippet syntax]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#snippet_syntax
    Snippet,
}

#[derive(Clone, Debug)]
pub struct CompletionSettings {
    pub auto_import: bool,
    /// whether `.` after an expression offers the postfix templates that rewrite it
    pub postfix_templates: bool,
    /// Whether callable completions should insert parentheses.
    pub complete_function_parentheses: bool,
    /// how an auto-import brings a member of a module the file does not import yet into scope
    pub import_style: AutoImportStyle,
}

/// how an auto-import brings a module's member into a file that imports nothing from that
/// module yet. a module the file already imports is imported from the way the file does it
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoImportStyle {
    /// `from pathlib import Path`, and `Path` where the completion was
    #[default]
    FromImport,
    /// `import pathlib`, and `pathlib.Path` where the completion was
    ModuleImport,
}

// N.B. It's important for the defaults here to match the defaults
// established by `CompletionOptions::into_settings`. This is
// because `WorkspaceSettings::default()` uses this definition.
// But `WorkspaceOptions::default().into_settings()` will use the
// `CompletionOptions::into_settings` definition.
impl Default for CompletionSettings {
    fn default() -> CompletionSettings {
        CompletionSettings {
            auto_import: true,
            postfix_templates: true,
            // basedpython defaults this on where upstream ty leaves it off. A
            // callable completion exists to be called, and typing the parentheses
            // back is work the editor already knows how to do — the machinery
            // below writes `name($0)` and asks for signature help, so accepting
            // one leaves the caret where the first argument goes
            complete_function_parentheses: true,
            import_style: AutoImportStyle::FromImport,
        }
    }
}

/// The completion context.
///
/// This context is used to determine how to find the
/// initial set of completions to offer to a user.
///
/// The lifetime parameter `'m` refers to the parsed module containing
/// the cursor.
struct Context<'m> {
    kind: ContextKind<'m>,
    cursor: ContextCursor<'m>,
}

#[derive(Debug)]
enum ContextKind<'m> {
    Keywords(&'static [ContextualKeyword]),
    /// the name of a `def` written directly in a class body, which names
    /// either a new member or one the class overrides
    OverrideName {
        class: &'m ast::StmtClassDef,
        /// the `def` keyword, before which an `override` modifier goes
        def_keyword: TextRange,
    },
    /// basedpython: the modifiers a type parameter opens with. A type
    /// parameter is being named, so nothing else is valid there.
    TypeParamModifiers(&'static [&'static str]),
    /// the name of a parameter of a `def`, which pytest fills from the
    /// fixture of that name when the `def` is a test's or a fixture's
    ParameterName {
        function: &'m ast::StmtFunctionDef,
        slot: ParameterSlot,
    },
    Import(ImportStatement<'m>),
    NonImport(ContextNonImport<'m>),
}

/// A Python keyword offered only when it is valid in the incomplete syntax at the cursor.
///
/// ```python
/// for item <CURSOR>          # `in`
/// with resource <CURSOR>     # `as`
/// match value:
///     case pattern <CURSOR>  # `as` or `if`
/// ```
#[derive(Clone, Copy, Debug)]
enum ContextualKeyword {
    As,
    If,
    In,
}

impl ContextualKeyword {
    const fn as_str(self) -> &'static str {
        match self {
            ContextualKeyword::As => "as",
            ContextualKeyword::If => "if",
            ContextualKeyword::In => "in",
        }
    }

    const fn token_kind(self) -> TokenKind {
        match self {
            ContextualKeyword::As => TokenKind::As,
            ContextualKeyword::If => TokenKind::If,
            ContextualKeyword::In => TokenKind::In,
        }
    }
}

/// Context for non-import completions.
#[derive(Debug)]
struct ContextNonImport<'m> {
    /// The AST of the completion target.
    target: CompletionTargetAst<'m>,
}

impl<'m> Context<'m> {
    /// Create a new context for finding completions.
    fn new(
        db: &'_ dyn Db,
        file: ProgramFile<'_>,
        parsed: &'m ParsedModuleRef,
        source: &'m SourceText,
        offset: TextSize,
    ) -> Option<Context<'m>> {
        let cursor = ContextCursor::new(db, parsed, source, offset);
        if cursor.is_in_comment() || cursor.is_in_number_literal() {
            return None;
        }

        let kind = if let Some(keywords) = cursor.incomplete_keywords() {
            ContextKind::Keywords(keywords)
        } else if let Some(modifiers) = cursor.type_param_modifiers(file.file(db).source_type(db)) {
            ContextKind::TypeParamModifiers(modifiers)
        } else if let Some((class, def_keyword)) = cursor.class_body_def_name() {
            ContextKind::OverrideName { class, def_keyword }
        } else if let Some((function, slot)) = cursor.parameter_being_named() {
            ContextKind::ParameterName { function, slot }
        } else if cursor.is_in_definition_place() {
            return None;
        } else if let Some(import) =
            ImportStatement::detect(db, file.as_importing_file(db), &cursor)
        {
            ContextKind::Import(import)
        } else {
            let target_token = CompletionTargetTokens::find(&cursor)?;
            let target = target_token.ast(&cursor)?;
            ContextKind::NonImport(ContextNonImport { target })
        };

        Some(Context { kind, cursor })
    }

    /// Returns a filtering context for use with a completion collector.
    fn collection_context<'db>(
        &self,
        db: &'db dyn Db,
        model: &SemanticModel<'db>,
        settings: &CompletionSettings,
        capabilities: CompletionCapabilities,
        source_type: PySourceType,
    ) -> CollectionContext<'db> {
        let type_checking_block = Some(TypeCheckingBlock::at_cursor(self.cursor.range));

        match self.kind {
            ContextKind::Keywords(_)
            | ContextKind::OverrideName { .. }
            | ContextKind::TypeParamModifiers(_)
            | ContextKind::ParameterName { .. }
            | ContextKind::Import(_) => CollectionContext {
                type_checking_block,
                ..CollectionContext::none()
            },
            ContextKind::NonImport(_) => {
                let env = model.program_environment();
                let exception_ty = self.cursor.exception_ty(db, &env);
                let complete_callable_parentheses = settings.complete_function_parentheses
                    && !self.cursor.suppress_callable_parentheses();
                let existing_class_bases = self.cursor.enclosing_class_def().map(|class_def| {
                    let mut bases = extract_base_class_names(class_def);
                    // Exclude the class being defined from its own base class
                    // completions, unless the name was previously bound in the
                    // same scope (in which case the bases refer to the prior
                    // definition).
                    if !model.is_class_name_reassigned(class_def) {
                        bases.insert(CompactString::new(&class_def.name.id));
                    }
                    bases
                });
                CollectionContext {
                    exception_ty,
                    is_raising_exception: exception_ty.is_some(),
                    type_checking_block,
                    complete_class_parentheses: complete_callable_parentheses
                        && existing_class_bases.is_none()
                        && !self.cursor.suppress_class_parentheses(model),
                    existing_class_bases,
                    valid_keywords: self.cursor.valid_keywords(model, source_type),
                    complete_function_and_method_parentheses: complete_callable_parentheses,
                    capabilities,
                }
            }
        }
    }
}

/// Extracts information about the cursor position.
///
/// This includes text that was typed and the cursor's
/// byte offset in the source code.
///
/// The lifetime parameter `'m` refers to the shorter of the following
/// lifetimes: the parsed module the cursor is in and the actual bytes
/// making up the source file containing the cursor.
struct ContextCursor<'m> {
    /// The parsed module containing the cursor.
    parsed: &'m ParsedModuleRef,
    /// The source code of the module containing the cursor.
    source: &'m SourceText,
    /// The typed text up to the cursor offset.
    ///
    /// When `Some`, the text is guaranteed to be non-empty.
    typed: Option<&'m str>,
    /// The byte offset of the cursor.
    offset: TextSize,
    /// The byte range of the typed text when non-empty.
    /// When empty, this is just an empty range at the
    /// position of the cursor.
    range: TextRange,
    /// All tokens in the module.
    tokens: &'m Tokens,
    /// The tokens that appear before the cursor.
    tokens_before: &'m [Token],
    /// The covering node based on `parsed` and `range`.
    covering_node: CoveringNode<'m>,
}

/// The cursor position relative to an AST range and its surrounding parentheses.
enum RangeEndPosition {
    /// The cursor follows the complete range, including any surrounding parentheses.
    After,
    /// The cursor follows the AST range but precedes a surrounding closing parenthesis.
    InsideParentheses,
}

impl RangeEndPosition {
    /// Selects the keywords valid at this position.
    ///
    /// `after` applies after the complete, possibly parenthesized range, while
    /// `inside_parentheses` applies before its closing parenthesis. For example:
    ///
    /// ```python
    /// case (400 <CURSOR>)  # `as`
    /// case (400) <CURSOR>  # `as` or `if`
    /// ```
    fn select_keywords(
        self,
        after: &'static [ContextualKeyword],
        inside_parentheses: &'static [ContextualKeyword],
    ) -> &'static [ContextualKeyword] {
        match self {
            RangeEndPosition::After => after,
            RangeEndPosition::InsideParentheses => inside_parentheses,
        }
    }
}

impl<'m> ContextCursor<'m> {
    /// Returns information about the context of the cursor.
    fn new(
        db: &dyn Db,
        parsed: &'m ParsedModuleRef,
        source: &'m SourceText,
        offset: TextSize,
    ) -> ContextCursor<'m> {
        let tokens = parsed.tokens(db);
        let tokens_before = tokens_start_before(tokens, offset);
        let Some(range) = ContextCursor::find_typed_text_range(tokens_before, offset) else {
            let range = TextRange::empty(offset);
            let covering_node = covering_node(parsed.syntax().into(), range);
            return ContextCursor {
                parsed,
                source,
                typed: None,
                offset,
                range,
                tokens,
                tokens_before,
                covering_node,
            };
        };

        let text = &source[range];
        assert!(
            !text.is_empty(),
            "expected typed text, when found, to be non-empty"
        );

        let covering_node = covering_node(parsed.syntax().into(), range);
        ContextCursor {
            parsed,
            source,
            typed: Some(text),
            offset,
            range,
            tokens,
            tokens_before,
            covering_node,
        }
    }

    /// Looks for the byte range of the text typed immediately before
    /// the cursor offset given. `tokens_before` should be the tokens
    /// from the start of the file up until `offset`.
    ///
    /// If there isn't any typed text or it could not otherwise be
    /// found, then `None` is returned.
    ///
    /// When `Some` is returned, the range guaranteed to be non-empty.
    fn find_typed_text_range(tokens_before: &[Token], offset: TextSize) -> Option<TextRange> {
        let last = tokens_before.last()?;
        // It's odd to include `TokenKind::Import` here (among other
        // keywords), but it indicates that the user has typed
        // `import`. This is useful to know in some contexts. And this
        // applies also to the other keywords.
        if !is_name_like_token(last) {
            return None;
        }
        // This one's weird, but if the cursor is beyond
        // what is in the closest `Identifier` token, then it's
        // likely we can't infer anything about what has
        // been typed. This likely means there is whitespace
        // or something that isn't represented in the token
        // stream. So just give up.
        if last.end() < offset || last.range().is_empty() {
            return None;
        }
        Some(TextRange::new(last.start(), offset))
    }

    /// Convenience method for `covering_node(cursor.parsed.syntax().into(), ...)`.
    fn covering_node(&self, range: TextRange) -> CoveringNode<'m> {
        covering_node(self.parsed.syntax().into(), range)
    }

    /// Whether the last token is within a comment or not.
    fn is_in_comment(&self) -> bool {
        self.tokens_before
            .last()
            .is_some_and(|t| t.kind().is_comment())
    }

    /// Whether the cursor is in a number literal, where nothing can be written but more of the
    /// number: `1‸`, `0x1f‸`, `1.‸`, `1j‸`, `12‸34`, and the ones the tokenizer cannot read yet,
    /// `0b‸`, or splits in two, `1e‸` and `1.5e‸`, which are an int or a float with a name touching
    /// it. A name can never touch a number, `1if x else y` being one that python deprecates, so
    /// nothing in scope is offered there. Once a space ends the number an operator or a keyword
    /// can follow it, `1 if`, and completions are back.
    fn is_in_number_literal(&self) -> bool {
        let source = self.source.as_str();
        let is_number = |token: &Token| match token.kind() {
            TokenKind::Int | TokenKind::Float | TokenKind::Complex => true,
            TokenKind::Unknown => source[token.range()].starts_with(|c: char| c.is_ascii_digit()),
            _ => false,
        };
        match self.tokens_before {
            [.., last] if self.offset > last.end() => false,
            [.., number, name] if is_name_like_token(name) => {
                number.end() == name.start() && is_number(number)
            }
            [.., last] => is_number(last),
            [] => false,
        }
    }

    /// Whether the last token is positioned within a string token (regular, f-string, t-string, etc).
    ///
    /// Note that this will return `false` when the last token is positioned within an
    /// interpolation block in an f-string or a t-string.
    fn is_in_string(&self) -> bool {
        self.tokens_before.last().is_some_and(|t| {
            matches!(
                t.kind(),
                TokenKind::String | TokenKind::FStringMiddle | TokenKind::TStringMiddle
            )
        })
    }

    /// Returns the string literal expression that the cursor is positioned within, if any.
    fn enclosing_string_literal_expr(&self) -> Option<&'m ast::ExprStringLiteral> {
        match self.covering_node.parent() {
            Some(ast::AnyNodeRef::ExprStringLiteral(string_expr)) => Some(string_expr),
            _ => None,
        }
    }

    /// returns the string literal expression the cursor is in, when that
    /// string is a plain one
    ///
    /// an f-string and a t-string are already read for the names they hold,
    /// and a bytes literal can never hold one, so only a plain string has
    /// anything to gain from becoming an f-string
    fn enclosing_plain_string_literal_expr(&self) -> Option<&'m ast::ExprStringLiteral> {
        if self
            .tokens_before
            .last()
            .is_none_or(|token| token.kind() != TokenKind::String)
        {
            return None;
        }
        self.enclosing_string_literal_expr()
    }

    /// Returns the subscript whose complete slice is this string.
    fn subscript_for_string(
        &self,
        string_expr: &ast::ExprStringLiteral,
    ) -> Option<&'m ast::ExprSubscript> {
        let parent = self
            .covering_node
            .ancestors()
            .skip_while(|node| {
                !matches!(
                    node,
                    ast::AnyNodeRef::ExprStringLiteral(expr)
                        if expr.range() == string_expr.range()
                )
            })
            .nth(1)?;
        let ast::AnyNodeRef::ExprSubscript(subscript) = parent else {
            return None;
        };

        (subscript.slice.range() == string_expr.range()).then_some(subscript)
    }

    /// Returns the quote style of the string literal that the cursor is positioned within, if any.
    fn string_quote_style(&self) -> Option<Quote> {
        self.tokens_before
            .last()
            .map(|token| token.string_quote_style())
    }

    /// Returns the source text between the current string's opener and the cursor.
    fn typed_string_prefix(&self) -> Option<&'m str> {
        let token = self.tokens_before.last()?;
        if token.kind() != TokenKind::String || token.end() < self.offset {
            return None;
        }

        let content_start = token.start() + token.string_flags()?.opener_len();
        if content_start >= self.offset {
            return None;
        }

        Some(&self.source[TextRange::new(content_start, self.offset)])
    }

    fn suppress_callable_parentheses(&self) -> bool {
        self.next_token_is_open_parenthesis() || self.is_in_decorator_name()
    }

    fn next_token_is_open_parenthesis(&self) -> bool {
        // the name the cursor is in is the one completed, so the `(` that counts is the one
        // after that name: `ca<CURSOR>ll()` is already a call
        let mut completed_name_end = self.offset;
        for token in self.tokens.at_offset(self.offset) {
            if token.start() < self.offset
                && self.offset < token.end()
                && !is_name_like_token(&token)
            {
                return false;
            }
            if token.start() < self.offset && is_name_like_token(&token) {
                completed_name_end = token.end();
            }
        }
        self.tokens
            .after(completed_name_end)
            .first()
            .is_some_and(|token| {
                token.kind() == TokenKind::Lpar && token.start() == completed_name_end
            })
    }

    fn is_in_decorator_name(&self) -> bool {
        self.covering_node
            .ancestors()
            // We bail if we're specifying arguments as we don't want
            // to suppress suggestions there.
            .take_while(|node| {
                !matches!(node, ast::AnyNodeRef::Arguments(_)) && !node.is_statement()
            })
            .any(|node| matches!(node, ast::AnyNodeRef::Decorator(_)))
    }

    fn suppress_class_parentheses(&self, model: &SemanticModel<'_>) -> bool {
        self.is_in_type_expression(model)
    }

    /// Whether the cursor sits in a position the grammar reads as a type,
    /// where a value-level suggestion means nothing.
    fn is_in_type_expression(&self, model: &SemanticModel<'_>) -> bool {
        if self.covers_a_type_expression(model) {
            return true;
        }
        // a type that has only been opened is not a node covering the cursor:
        // `a: ` parks an empty annotation on the colon and the statement ends
        // there, so the cursor falls outside everything. the token that opened
        // the type still says what is being written
        self.typed.is_none() && self.opens_a_type_expression()
    }

    /// Whether the token before the cursor opens a type that has not been
    /// written yet.
    fn opens_a_type_expression(&self) -> bool {
        let Some(token) = self
            .tokens_before
            .iter()
            .rev()
            .find(|token| !token.kind().is_trivia())
        else {
            return false;
        };
        if !matches!(token.kind(), TokenKind::Colon | TokenKind::Rarrow) {
            return false;
        }
        self.covering_node(token.range())
            .ancestors()
            .any(|node| match node {
                // `a: <CURSOR>` — the colon between a target and its annotation
                ast::AnyNodeRef::StmtAnnAssign(stmt) => {
                    stmt.target.range().end() <= token.start()
                        && stmt.annotation.range().start() >= token.end()
                }
                // `def f() -> <CURSOR>` — the arrow before a return type
                ast::AnyNodeRef::StmtFunctionDef(stmt) => {
                    token.kind() == TokenKind::Rarrow
                        && stmt.parameters.range().end() <= token.start()
                }
                _ => false,
            })
    }

    /// Whether a node covering the cursor reads it as part of a type.
    fn covers_a_type_expression(&self, model: &SemanticModel<'_>) -> bool {
        is_in_annotation_expression(model, &self.covering_node, self.range)
            || self.covering_node.ancestors().any(|node| match node {
                ast::AnyNodeRef::ExceptHandlerExceptHandler(handler) => handler
                    .type_
                    .as_deref()
                    .is_some_and(|expr| expr.range().contains_range(self.range)),
                _ => false,
            })
    }

    /// the class, and the `def` keyword, when the cursor is on the name of a
    /// `def` written directly in that class's body: `def are<CURSOR>`
    fn class_body_def_name(&self) -> Option<(&'m ast::StmtClassDef, TextRange)> {
        let def_keyword = match self.tokens_before {
            [.., penultimate, _] if self.typed.is_some() => penultimate,
            [.., last] if self.typed.is_none() => last,
            _ => return None,
        };
        if def_keyword.kind() != TokenKind::Def {
            return None;
        }
        // the `def` being written is a statement of its own, around the cursor
        // or, before its name is, just ahead of it
        let mut ancestors = self.covering_node.ancestors().skip_while(|node| {
            !matches!(
                node,
                ast::AnyNodeRef::StmtClassDef(_) | ast::AnyNodeRef::StmtFunctionDef(_)
            )
        });
        let mut next = ancestors.next()?;
        if let ast::AnyNodeRef::StmtFunctionDef(function) = next {
            if function.range().start() > def_keyword.start()
                || !function.name.range().contains_range(self.range)
            {
                return None;
            }
            next = ancestors.next()?;
        }
        match next {
            ast::AnyNodeRef::StmtClassDef(class) => Some((class, def_keyword.range())),
            _ => None,
        }
    }

    /// the parameter of a `def` whose name is being written at the cursor:
    /// one already named there, or a new one right after the `(` or a `,`
    ///
    /// ```python
    /// def test_query(data<CURSOR>): ...       # the parameter `data`
    /// def test_query(database, <CURSOR>): ... # a new one, after `database`
    /// def test_query(*, <CURSOR>): ...        # a new keyword-only one
    /// ```
    ///
    /// a variadic parameter's name, an annotation and a default are no such
    /// place, nor is a lambda's parameter
    fn parameter_being_named(&self) -> Option<(&'m ast::StmtFunctionDef, ParameterSlot)> {
        let mut ancestors = self.covering_node.ancestors();
        let parameters = ancestors.find_map(|node| match node {
            ast::AnyNodeRef::Parameters(parameters) => Some(parameters),
            _ => None,
        })?;
        let ast::AnyNodeRef::StmtFunctionDef(function) = ancestors.next()? else {
            return None;
        };
        let listed = || {
            parameters
                .posonlyargs
                .iter()
                .chain(&parameters.args)
                .chain(&parameters.kwonlyargs)
        };
        if let Some(named) =
            listed().find(|parameter| parameter.name().range.contains_range(self.range))
        {
            return Some((function, ParameterSlot::Named(named.name().range)));
        }
        if parameters
            .iter()
            .any(|parameter| parameter.range().contains_range(self.range))
        {
            return None;
        }
        // a new parameter starts after the parameter list's `(` or a `,`,
        // and a line break or a comment between them changes nothing
        let previous = self
            .tokens_before
            .iter()
            .rev()
            .find(|token| !token.kind().is_trivia())?;
        let opens_list = previous.kind() == TokenKind::Lpar
            && previous.end() == parameters.start() + TextSize::new(1);
        if !opens_list && previous.kind() != TokenKind::Comma
            || !parameters.range.contains_range(self.range)
        {
            return None;
        }
        // a `/` after the cursor makes the parameter positional-only
        let tokens = self.tokens;
        let after = &tokens[tokens.partition_point(|token| token.end() <= self.offset)..];
        if after
            .iter()
            .take_while(|token| token.end() <= parameters.end())
            .filter(|token| {
                !parameters
                    .iter()
                    .any(|parameter| parameter.range().contains_range(token.range()))
            })
            .any(|token| token.kind() == TokenKind::Slash)
        {
            return None;
        }
        // a `*` before the cursor, alone or naming the variadic parameter,
        // makes the parameters after it keyword-only, and nothing follows a
        // `**` one
        let mut keyword_only = false;
        for token in self.tokens_before.iter().rev() {
            if token.start() < parameters.start() {
                break;
            }
            if listed().any(|parameter| parameter.range().contains_range(token.range())) {
                continue;
            }
            match token.kind() {
                TokenKind::Star => keyword_only = true,
                TokenKind::DoubleStar => return None,
                _ => {}
            }
        }
        let list = if keyword_only {
            &parameters.kwonlyargs
        } else {
            &parameters.args
        };
        let index = list
            .iter()
            .take_while(|parameter| parameter.end() <= self.offset)
            .count();
        Some((
            function,
            ParameterSlot::New {
                keyword_only,
                index,
            },
        ))
    }

    /// Returns true when the tokens indicate that the definition of a new
    /// name is being introduced at the end.
    fn is_in_definition_place(&self) -> bool {
        fn is_definition_token(token: &Token) -> bool {
            matches!(
                token.kind(),
                TokenKind::Def
                    | TokenKind::Class
                    | TokenKind::Type
                    | TokenKind::As
                    | TokenKind::For
            )
        }

        let is_definition_keyword = |token: &Token| {
            if is_definition_token(token) {
                true
            } else if token.kind() == TokenKind::Identifier {
                &self.source[token.range()] == "type"
            } else {
                false
            }
        };
        if match self.tokens_before {
            [.., penultimate, _] if self.typed.is_some() => is_definition_keyword(penultimate),
            [.., last] if self.typed.is_none() => is_definition_keyword(last),
            _ => false,
        } {
            return true;
        }
        // Analyze the AST if token matching is insufficient
        // to determine if we're inside a name definition.
        self.is_in_variable_binding()
    }

    /// Returns true when the cursor sits on a binding statement.
    /// E.g. naming a parameter, type parameter, or `for` `<name>`).
    fn is_in_variable_binding(&self) -> bool {
        self.covering_node.ancestors().any(|node| match node {
            ast::AnyNodeRef::Alias(alias) => alias
                .asname
                .as_ref()
                .is_some_and(|name| name.range.contains_range(self.range)),
            ast::AnyNodeRef::Parameter(param) => param.name.range.contains_range(self.range),
            ast::AnyNodeRef::TypeParamTypeVar(type_param) => {
                type_param.name.range.contains_range(self.range)
            }
            ast::AnyNodeRef::StmtFor(stmt_for) => {
                stmt_for.target.range().contains_range(self.range)
            }
            // The AST does not produce `ast::AnyNodeRef::Parameter` nodes for keywords
            // or otherwise invalid syntax. Rather they are captured in a
            // `ast::AnyNodeRef::Parameters` node as "empty space". To ensure
            // we still suppress suggestions even when the syntax is technically
            // invalid we extract the token under the self and check if it makes
            // up that "empty space" inside the Parameters Node. If it does, we know
            // that we are still binding variables, just that the current state is
            // syntactically invalid. Hence we suppress autocomplete suggestions
            // also in those cases.
            ast::AnyNodeRef::Parameters(params) => {
                if !params.range.contains_range(self.range) {
                    return false;
                }
                params
                    .iter()
                    .map(|param| param.range())
                    .all(|r| !r.contains_range(self.range))
            }
            _ => false,
        })
    }

    /// Returns the paired closing parentheses surrounding `range`, from innermost to outermost.
    fn closing_parentheses(
        &self,
        range: TextRange,
        parent: AnyNodeRef,
    ) -> impl Iterator<Item = &Token> {
        let right_parentheses = self
            .tokens
            .in_range(TextRange::new(range.end(), parent.end()))
            .iter()
            .filter(|token| !token.kind().is_trivia())
            .take_while(|token| token.kind() == TokenKind::Rpar);
        let left_parentheses = self
            .tokens
            .before(range.start())
            .iter()
            .rev()
            .filter(|token| !token.kind().is_trivia())
            .take_while(|token| token.kind() == TokenKind::Lpar);

        right_parentheses
            .zip(left_parentheses)
            .map(|(right, _)| right)
    }

    /// Returns the cursor position after `range`, accounting for surrounding parentheses.
    fn range_end_position(
        &self,
        range: TextRange,
        parent: AnyNodeRef,
        token: &Token,
    ) -> Option<RangeEndPosition> {
        let range_ends_at_token = range.contains_range(token.range()) && range.end() == token.end();
        let mut closing_parentheses = self.closing_parentheses(range, parent).peekable();
        let position = |inside_parentheses| {
            if inside_parentheses {
                RangeEndPosition::InsideParentheses
            } else {
                RangeEndPosition::After
            }
        };

        if range_ends_at_token {
            return Some(position(closing_parentheses.peek().is_some()));
        }

        while let Some(right) = closing_parentheses.next() {
            if right.range() == token.range() {
                return Some(position(closing_parentheses.peek().is_some()));
            }
        }

        None
    }

    /// Returns only the candidates that can precede an already present contextual keyword.
    ///
    /// `candidates` must be ordered as the keywords can appear in source.
    fn before_already_present(
        &self,
        candidates: &'static [ContextualKeyword],
    ) -> &'static [ContextualKeyword] {
        if self
            .tokens_before
            .last()
            .is_some_and(|token| token.end() > self.offset)
        {
            return candidates;
        }

        let Some(next) = self
            .tokens
            .after(self.offset)
            .iter()
            .find(|token| !token.kind().is_trivia())
        else {
            return candidates;
        };
        candidates
            .iter()
            .position(|keyword| keyword.token_kind() == next.kind())
            .map_or(candidates, |position| &candidates[..position])
    }

    /// Returns keywords when the cursor follows syntax that can only be
    /// continued by those keywords.
    ///
    /// This first identifies keywords compatible with the typed prefix, then finds the
    /// complete token immediately before the cursor, and finally checks its enclosing syntax.
    fn incomplete_keywords(&self) -> Option<&'static [ContextualKeyword]> {
        const IN: &[ContextualKeyword] = std::slice::from_ref(&ContextualKeyword::In);
        const AS: &[ContextualKeyword] = std::slice::from_ref(&ContextualKeyword::As);
        const IF: &[ContextualKeyword] = std::slice::from_ref(&ContextualKeyword::If);
        const MATCH: &[ContextualKeyword] = &[ContextualKeyword::As, ContextualKeyword::If];
        const NONE: &[ContextualKeyword] = &[];

        // Phase 1: Identify the keyword groups compatible with the typed prefix.
        let typed_matches = |keywords: &[ContextualKeyword]| {
            self.typed.is_none_or(|typed| {
                keywords
                    .iter()
                    .any(|keyword| keyword.as_str().starts_with(typed))
            })
        };
        let matches_in = typed_matches(IN);
        let matches_as = typed_matches(AS);
        let matches_if = typed_matches(IF);
        if !matches_in && !matches_as && !matches_if {
            return None;
        }

        // Phase 2: Find the complete token immediately preceding the completion target.
        let (tokens, start) = match self.typed {
            Some(_) => (
                self.tokens_before.get(..self.tokens_before.len() - 1)?,
                self.range.start(),
            ),
            None => (self.tokens_before, self.offset),
        };
        let token = tokens
            .iter()
            .rev()
            .find(|token| !token.kind().is_trivia())?;
        if token.kind() == TokenKind::Newline
            || token.end() >= start
            || self
                .tokens
                .in_range(TextRange::new(token.end(), start))
                .iter()
                .any(|token| !token.kind().is_trivia())
        {
            return None;
        }
        let covering_node = self.covering_node(token.range());

        // Phase 3: Determine which contextual keywords can follow that token from its
        // enclosing syntax.

        // Loop and comprehension targets can only be followed by `in`.
        if matches_in
            && let Some(keywords) = covering_node.ancestors().find_map(|node| match node {
                ast::AnyNodeRef::StmtFor(stmt) => self
                    .range_end_position(stmt.target.range(), node, token)
                    .map(|position| position.select_keywords(IN, NONE)),
                ast::AnyNodeRef::Comprehension(comprehension) => self
                    .range_end_position(comprehension.target.range(), node, token)
                    .map(|position| position.select_keywords(IN, NONE)),
                _ => None,
            })
        {
            return Some(self.before_already_present(keywords));
        }

        // Context managers and exception types can be followed by `as`.
        if matches_as
            && let Some(keywords) = covering_node.ancestors().find_map(|node| match node {
                ast::AnyNodeRef::StmtWith(stmt) => stmt.items.iter().find_map(|item| {
                    let range = item.context_expr.range();
                    self.range_end_position(range, item.into(), token)
                        .map(|position| position.select_keywords(AS, NONE))
                        .or_else(|| self.range_end_position(range, node, token).map(|_| AS))
                }),
                ast::AnyNodeRef::ExceptHandlerExceptHandler(handler) => handler
                    .type_
                    .as_deref()
                    .and_then(|type_| self.range_end_position(type_.range(), node, token))
                    .map(|position| position.select_keywords(AS, NONE)),
                _ => None,
            })
        {
            return Some(self.before_already_present(keywords));
        }

        // Match patterns can be followed by `as` or `if`; an existing alias can only be
        // followed by `if`.
        if (matches_as || matches_if)
            && let Some(keywords) = covering_node.ancestors().find_map(|node| {
                let ast::AnyNodeRef::MatchCase(case) = node else {
                    return None;
                };
                match &case.pattern {
                    ast::Pattern::MatchAs(ast::PatternMatchAs {
                        pattern: Some(pattern),
                        name: Some(name),
                        ..
                    }) => {
                        if name.is_valid()
                            && let Some(position) =
                                self.range_end_position(case.pattern.range(), node, token)
                        {
                            Some(position.select_keywords(IF, NONE))
                        } else {
                            self.range_end_position(pattern.range(), node, token)
                                .map(|position| position.select_keywords(MATCH, AS))
                        }
                    }
                    pattern => self
                        .range_end_position(pattern.range(), node, token)
                        .map(|position| position.select_keywords(MATCH, AS)),
                }
            })
        {
            return Some(self.before_already_present(keywords));
        }

        None
    }

    /// Returns the expected type when the cursor sits inside
    /// a `raise` or `except` expression.
    ///
    /// The return value is always `None` if the cursor is not
    /// inside a `raise` or `except` context.
    fn exception_ty<'db>(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<Type<'db>> {
        let base_exception_ty = KnownClass::BaseException.to_subclass_of(db, env);
        let base_exception_instance = KnownClass::BaseException.to_instance(db, env);
        let raise_ty =
            UnionType::from_elements(db, env, [base_exception_ty, base_exception_instance]);
        let cause_ty = UnionType::from_elements(db, env, [raise_ty, Type::none(db, env)]);
        let except_ty = UnionType::from_elements(
            db,
            env,
            [
                base_exception_ty,
                Type::homogeneous_tuple(db, env, base_exception_ty),
            ],
        );

        let contains = |expr: &ast::Expr| expr.range().contains_range(self.range);

        for node in self.covering_node.ancestors() {
            match node {
                ast::AnyNodeRef::StmtRaise(stmt) => {
                    if stmt.exc.as_deref().is_some_and(contains) {
                        return Some(raise_ty);
                    } else if stmt.cause.as_deref().is_some_and(contains) {
                        return Some(cause_ty);
                    }
                }
                ast::AnyNodeRef::ExceptHandlerExceptHandler(handler)
                    if handler.type_.as_deref().is_some_and(contains) =>
                {
                    return Some(except_ty);
                }
                _ => {}
            }
            if node.is_statement() {
                return None;
            }
        }
        None
    }

    /// Returns the class definition if the cursor is within its
    /// arguments node.
    ///
    /// E.g. `class Foo(Bar<CURSOR>)`
    fn enclosing_class_def(&self) -> Option<&'m ast::StmtClassDef> {
        for node in self.covering_node.ancestors() {
            if let ast::AnyNodeRef::StmtClassDef(class_def) = node {
                return class_def
                    .arguments
                    .as_ref()
                    .is_some_and(|args| args.range.contains_range(self.range))
                    .then_some(class_def);
            }
            if node.is_statement() {
                return None;
            }
        }
        None
    }

    /// Returns a set of keywords that are valid at
    /// the current cursor position.
    ///
    /// Returns None if no context-based exclusions can
    /// be identified. Meaning that all keywords are valid.
    fn valid_keywords(
        &self,
        model: &SemanticModel<'_>,
        source_type: PySourceType,
    ) -> Option<FxHashSet<&'static str>> {
        if self.is_in_decorator_name() {
            return Some(FxHashSet::from_iter(["lambda"]));
        }
        // a type has only just been opened, so a type is the only thing that
        // can follow — not a statement, and not a `lambda` either
        if self.typed.is_none() && self.opens_a_type_expression() {
            let mut keywords: FxHashSet<&'static str> =
                TYPE_EXPRESSION_KEYWORDS.iter().copied().collect();
            if source_type.is_basedpython() {
                keywords.extend(TYPE_KEYWORDS.iter().copied());
                keywords.insert("not");
            }
            return Some(keywords);
        }
        let mut keywords = self.covering_node.ancestors().find_map(|node| {
            self.is_in_for_statement_iterable(node)
                .then(|| FxHashSet::from_iter(["yield", "lambda", "await"]))
                .or_else(|| {
                    self.is_expecting_expression(node).then(|| {
                        FxHashSet::from_iter([
                            "await", "lambda", "yield", "for", "if", "else", "and", "or", "not",
                            "in", "is", "True", "False", "None",
                        ])
                    })
                })
        });
        // further into a type, basedpython's type words are valid alongside
        // whatever the position already admits — `Annotated`'s metadata is an
        // ordinary expression, so nothing is taken away here
        if source_type.is_basedpython()
            && let Some(keywords) = keywords.as_mut()
            && self.is_in_type_expression(model)
        {
            keywords.extend(TYPE_KEYWORDS.iter().copied());
        }
        keywords
    }

    /// The modifiers valid where the cursor sits, when it sits at the start of
    /// a basedpython type parameter.
    ///
    /// A type parameter is a name being bound, so completion otherwise offers
    /// nothing there — but the name may be preceded by a modifier, and that is
    /// worth suggesting. After `in`, only `out` can follow, completing the
    /// two-word invariant marker.
    fn type_param_modifiers(&self, source_type: PySourceType) -> Option<&'static [&'static str]> {
        const AFTER_IN: &[&str] = &["out"];

        if !source_type.is_basedpython() || !self.is_in_type_params() {
            return None;
        }
        let preceding = match self.typed {
            Some(_) => &self.tokens_before[..self.tokens_before.len().saturating_sub(1)],
            None => self.tokens_before,
        };
        let token = preceding
            .iter()
            .rev()
            .find(|token| !token.kind().is_trivia())?;
        match token.kind() {
            // the start of the list, or of a parameter after the first
            TokenKind::Lsqb | TokenKind::Comma => Some(TYPE_PARAM_MODIFIERS),
            // `in <CURSOR>` can still become the `in out` marker
            TokenKind::In => Some(AFTER_IN),
            _ => None,
        }
    }

    /// Whether the cursor sits inside a type parameter list.
    fn is_in_type_params(&self) -> bool {
        self.covering_node
            .ancestors()
            .any(|node| matches!(node, ast::AnyNodeRef::TypeParams(_)))
    }

    /// Whether the cursor opens a statement, rather than continuing one.
    ///
    /// A construct spelled with more than one keyword is only offered whole
    /// here: once `async ` is written, the plain `def` keyword completes the
    /// rest, and offering `async def` again would repeat the word.
    fn is_at_statement_start(&self) -> bool {
        let preceding = match self.typed {
            // the typed text is the start of the statement being written, so
            // what precedes it is the token before that
            Some(_) => &self.tokens_before[..self.tokens_before.len().saturating_sub(1)],
            None => self.tokens_before,
        };
        preceding
            .iter()
            .rev()
            .find(|token| !token.kind().is_trivia())
            .is_none_or(|token| {
                matches!(
                    token.kind(),
                    TokenKind::Newline
                        | TokenKind::Indent
                        | TokenKind::Dedent
                        | TokenKind::Colon
                        | TokenKind::Semi
                )
            })
    }

    /// Whether the cursor sits in the body of an `async def`, where `await`,
    /// `async for` and `async with` are valid.
    ///
    /// A `lambda` in between rules it out: its body is a scope of its own, and
    /// it cannot be asynchronous.
    fn is_in_async_function(&self) -> bool {
        self.covering_node
            .ancestors()
            .find_map(|node| match node {
                ast::AnyNodeRef::StmtFunctionDef(function) => Some(function.is_async),
                ast::AnyNodeRef::ExprLambda(_) => Some(false),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// The type the position under the cursor expects a value of, when the
    /// source says what it is.
    ///
    /// Only the two positions a bare enum member is written in are read: the
    /// value of a declared assignment, and a `case` pattern, whose expected
    /// type is the subject the `match` is over.
    fn expected_type<'db>(&self, model: &SemanticModel<'db>) -> Option<Type<'db>> {
        if let Some(ty) = self.expected_type_at(model, self.range) {
            return Some(ty);
        }
        // a position that has only been opened holds no node the cursor falls
        // in — `a: Color = ` ends at the `=` — so ask again from the token
        // that opened it
        let preceding = match self.typed {
            Some(_) => &self.tokens_before[..self.tokens_before.len().saturating_sub(1)],
            None => self.tokens_before,
        };
        let token = preceding
            .iter()
            .rev()
            .find(|token| !token.kind().is_trivia())?;
        self.expected_type_at(model, token.range())
    }

    /// the type the position under the cursor expects a value of, for smart
    /// completion: an argument's parameter type, a `return`'s declared return
    /// type, and what [`Self::expected_type`] reads. the innermost position the
    /// cursor is in decides: in `x: int = f(<CURSOR>)` it is `f`'s parameter
    fn smart_expected_type<'db>(
        &self,
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        model: &SemanticModel<'db>,
    ) -> Option<Type<'db>> {
        // a position that has only been opened holds no node the cursor falls in, `return `
        // ends before it, so it is asked again from the token that opened it
        let preceding = match self.typed {
            Some(_) => &self.tokens_before[..self.tokens_before.len().saturating_sub(1)],
            None => self.tokens_before,
        };
        let opener = preceding
            .iter()
            .rev()
            .find(|token| !token.kind().is_trivia())
            .map(Ranged::range);
        for probe in std::iter::once(self.range).chain(opener) {
            for node in self.covering_node(probe).ancestors() {
                match node {
                    ast::AnyNodeRef::ExprCall(call)
                        if call.arguments.start() < self.offset
                            && call.arguments.range().contains_inclusive(self.offset) =>
                    {
                        let help = signature_help::signature_help(db, file, self.offset)?;
                        let signature = help.signatures.get(help.active_signature?)?;
                        let parameter = signature.parameters.get(signature.active_parameter?)?;
                        return Some(parameter.ty);
                    }
                    ast::AnyNodeRef::StmtReturn(_) => {
                        let function = self.covering_node(probe).ancestors().find_map(
                            |node| match node {
                                ast::AnyNodeRef::StmtFunctionDef(function) => Some(Some(function)),
                                ast::AnyNodeRef::ExprLambda(_)
                                | ast::AnyNodeRef::StmtClassDef(_) => Some(None),
                                _ => None,
                            },
                        )??;
                        return expected_return_type(model, function);
                    }
                    // the declared type, whatever the value typed so far makes of the target
                    ast::AnyNodeRef::StmtAnnAssign(assignment) => {
                        return (probe.start() >= assignment.annotation.end())
                            .then(|| declared_assignment_type(model, assignment))
                            .flatten();
                    }
                    ast::AnyNodeRef::StmtMatch(_) => {
                        return self.expected_type_at(model, probe);
                    }
                    _ if node.is_statement() => break,
                    _ => {}
                }
            }
        }
        None
    }

    /// The expected type at `probe`, which is either the cursor or the token
    /// that opened the position it sits in.
    fn expected_type_at<'db>(
        &self,
        model: &SemanticModel<'db>,
        probe: TextRange,
    ) -> Option<Type<'db>> {
        self.covering_node(probe)
            .ancestors()
            .find_map(|node| match node {
                // everything past the annotation is the value being declared
                ast::AnyNodeRef::StmtAnnAssign(stmt) => (probe.start()
                    >= stmt.annotation.range().end())
                .then(|| stmt.target.inferred_type(model))
                .flatten(),
                // every pattern is matched against the subject
                ast::AnyNodeRef::StmtMatch(stmt) => (probe.start() > stmt.subject.range().end())
                    .then(|| stmt.subject.inferred_type(model))
                    .flatten(),
                _ => None,
            })
    }

    /// The class whose body the cursor sits directly in.
    ///
    /// Unlike [`Self::enclosing_class_def`], which finds the class whose
    /// *bases* are being written, this is the class a member would be declared
    /// on.
    fn enclosing_class_body(&self) -> Option<&'m ast::StmtClassDef> {
        self.covering_node.ancestors().find_map(|node| match node {
            ast::AnyNodeRef::StmtClassDef(class) => Some(Some(class)),
            ast::AnyNodeRef::StmtFunctionDef(_) | ast::AnyNodeRef::ExprLambda(_) => Some(None),
            _ => None,
        })?
    }

    /// Whether the cursor sits directly in a class body, where a method
    /// modifier can be written.
    fn is_in_class_body(&self) -> bool {
        self.covering_node
            .ancestors()
            .find_map(|node| match node {
                ast::AnyNodeRef::StmtClassDef(_) => Some(true),
                ast::AnyNodeRef::StmtFunctionDef(_) | ast::AnyNodeRef::ExprLambda(_) => Some(false),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// The statement `expr` makes up the whole of, when it does.
    ///
    /// A statement-shaped postfix rewrite replaces a statement, so it is only
    /// offered where the expression it is written on is one — `x.print` at the
    /// start of a line, not the `x.print` inside `f(x.print)`.
    fn statement_expression(&self, expr: &ast::ExprAttribute) -> Option<TextRange> {
        self.covering_node.ancestors().find_map(|node| {
            let ast::AnyNodeRef::StmtExpr(statement) = node else {
                return node.is_statement().then_some(None)?;
            };
            (statement.value.range() == expr.range()).then(|| statement.range())
        })
    }

    /// Whether the cursor sits at module level, outside every class and
    /// function.
    fn is_at_module_level(&self) -> bool {
        !self.covering_node.ancestors().any(|node| {
            matches!(
                node,
                ast::AnyNodeRef::StmtClassDef(_)
                    | ast::AnyNodeRef::StmtFunctionDef(_)
                    | ast::AnyNodeRef::ExprLambda(_)
            )
        })
    }

    /// Returns true when only an expression is valid after the cursor
    /// according to the python grammar.
    ///
    /// `node` should be the smallest AST node fully covering the
    /// typed text.
    fn is_expecting_expression(&self, node: ast::AnyNodeRef) -> bool {
        let contains = |expr: &ast::Expr| expr.range().contains_range(self.range);

        match node {
            // All checks here are intended to find cases where
            // the python grammar disallows anything but expressions.

            // if_stmt := 'if' named_expression ':' block elif_stmt
            ast::AnyNodeRef::StmtIf(stmt) => {
                contains(&stmt.test)
                    || stmt
                        .elif_else_clauses
                        .iter()
                        .any(|clause| clause.test.as_ref().is_some_and(contains))
            }
            // while_stmt := 'while' named_expression ':' block [else_block]
            ast::AnyNodeRef::StmtWhile(stmt) => contains(&stmt.test),

            // for_stmt := 'for' star_targets 'in' ~ star_expressions ':' [TYPE_COMMENT] block [else_block]
            ast::AnyNodeRef::StmtFor(stmt) => contains(&stmt.iter),
            // with_item := expression
            ast::AnyNodeRef::StmtWith(stmt) => {
                stmt.items.iter().any(|item| contains(&item.context_expr))
            }
            // match_stmt := "match" subject_expr ':' NEWLINE INDENT case_block+ DEDENT
            ast::AnyNodeRef::StmtMatch(stmt) => contains(&stmt.subject),
            // case_guard := 'if' named_expression
            ast::AnyNodeRef::MatchCase(case) => {
                case.guard.as_deref().is_some_and(contains)
                    || case.pattern.range().contains_range(self.range)
            }
            // assert_stmt := 'assert' expression [',' expression ]
            ast::AnyNodeRef::StmtAssert(stmt) => {
                contains(&stmt.test) || stmt.msg.as_deref().is_some_and(contains)
            }
            // raise_stmt := 'raise' expression ['from' expression ]
            ast::AnyNodeRef::StmtRaise(stmt) => {
                stmt.exc.as_deref().is_some_and(contains)
                    || stmt.cause.as_deref().is_some_and(contains)
            }
            // return_stmt := 'return' [star_expressions]
            ast::AnyNodeRef::StmtReturn(stmt) => stmt.value.as_deref().is_some_and(contains),

            ast::AnyNodeRef::StmtAssign(stmt) => contains(&stmt.value),
            ast::AnyNodeRef::StmtAugAssign(stmt) => contains(&stmt.value),
            ast::AnyNodeRef::StmtAnnAssign(stmt) => {
                contains(&stmt.annotation) || stmt.value.as_deref().is_some_and(contains)
            }
            // type_alias := "type" NAME [type_params] '=' expression
            ast::AnyNodeRef::StmtTypeAlias(stmt) => contains(&stmt.value),
            // except_clause := 'except' expression ':' block
            ast::AnyNodeRef::ExceptHandlerExceptHandler(handler) => {
                handler.type_.as_deref().is_some_and(contains)
            }

            ast::AnyNodeRef::ExprList(expr) => expr.elts.iter().any(contains),
            ast::AnyNodeRef::ExprTuple(expr) => expr.elts.iter().any(contains),
            ast::AnyNodeRef::ExprSet(expr) => expr.elts.iter().any(contains),
            ast::AnyNodeRef::ExprDict(expr) => expr
                .items
                .iter()
                .any(|item| item.range().contains_range(self.range)),

            // with_item := expression
            ast::AnyNodeRef::WithItem(item) => contains(&item.context_expr),

            // lambdef := 'lambda' [lambda_params] ':' expression
            ast::AnyNodeRef::ExprLambda(expr) => contains(&expr.body),

            // arguments := (positional arguments | keyword arguments | "*" expression | "**" expression)*
            ast::AnyNodeRef::Arguments(args) => {
                args.args.iter().any(contains) || args.keywords.iter().any(|kw| contains(&kw.value))
            }
            ast::AnyNodeRef::Parameter(param) => param.annotation.as_deref().is_some_and(contains),
            ast::AnyNodeRef::ParameterWithDefault(param) => {
                param.default.as_deref().is_some_and(contains)
            }
            _ => false,
        }
    }

    /// Returns true when the cursor is after the `in` keyword in a
    /// `for x in <CURSOR>` statement.
    ///
    /// `node` should be the smallest AST node fully covering the
    /// typed text.
    fn is_in_for_statement_iterable(&self, node: AnyNodeRef) -> bool {
        match node {
            ast::AnyNodeRef::StmtFor(stmt_for) => stmt_for.iter.range().contains_range(self.range),
            // Detects `for x in <CURSOR>` statements inside comprehensions.
            // E.g. `[for x in <CURSOR>]`
            ast::AnyNodeRef::Comprehension(comprehension) => {
                comprehension.target.range().contains_range(self.range)
                    || comprehension.iter.range().contains_range(self.range)
                    || comprehension
                        .ifs
                        .iter()
                        .any(|expr| expr.range().contains_range(self.range))
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct UserQuery {
    pattern: QueryPattern,
    exact: Option<Box<str>>,
}

impl UserQuery {
    fn fuzzy(typed: Option<&str>) -> UserQuery {
        let pattern = typed
            .map(QueryPattern::fuzzy)
            .unwrap_or_else(QueryPattern::matches_all_symbols);
        let exact = typed.map(Into::into);
        UserQuery { pattern, exact }
    }

    fn exactly(name: &str) -> UserQuery {
        let pattern = QueryPattern::exactly(name);
        let exact = Some(name.into());
        UserQuery { pattern, exact }
    }

    fn will_match_everything(&self) -> bool {
        self.pattern.will_match_everything()
    }

    fn is_match(&self, name: &str) -> bool {
        self.pattern.is_match_symbol_name(name)
    }

    fn is_match_exact(&self, name: &str) -> bool {
        self.exact
            .as_ref()
            .map(|exact| &**exact == name)
            .unwrap_or(false)
    }

    /// The text a client should match a completion for `name` against, when the
    /// user reached the name only by writing it in another case.
    ///
    /// ty folds case when it decides what the typed text reaches, so writing
    /// `false` finds `False`. But a client filters the list it is handed a
    /// second time, and one that does not fold case throws that suggestion
    /// straight back out — which is how typing `false` ends up offering
    /// `filterfalse` and nothing else. Handing the client the typed text as the
    /// thing to match keeps the suggestion in the list the user sees.
    ///
    /// This is deliberately generous about what a client would keep: a name
    /// whose letters appear in the typed order, anywhere in it, is left alone,
    /// because some client will find it. Only a name that no case-sensitive
    /// matcher could reach is given a filter text of its own.
    fn filter_text_folding_case(&self, name: &str) -> Option<CompactString> {
        let typed = self.exact.as_deref()?;
        if typed.is_empty() || is_subsequence(typed, name) {
            return None;
        }
        Some(CompactString::from(typed))
    }

    fn match_quality(&self, name: &str) -> MatchQuality {
        let Some(query) = self.exact.as_deref() else {
            return MatchQuality::Fuzzy;
        };

        if query == name {
            return MatchQuality::Exact;
        }

        let query = query.to_lowercase();
        let name = name.to_lowercase();
        if name.starts_with(&query) {
            MatchQuality::Prefix
        } else if name.contains(&query) {
            MatchQuality::Substring
        } else {
            MatchQuality::Fuzzy
        }
    }
}

/// Whether `needle`'s characters appear in `haystack` in order, which is the
/// loosest thing a completion client calls a match.
fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut haystack = haystack.chars();
    needle
        .chars()
        .all(|wanted| haystack.any(|found| found == wanted))
}

#[derive(Clone, Debug)]
struct TypeCheckingBlock {
    range: TextRange,
    is_inside: OnceCell<bool>,
}

impl TypeCheckingBlock {
    fn at_cursor(range: TextRange) -> Self {
        Self {
            range,
            is_inside: OnceCell::new(),
        }
    }

    fn is_inside<'db>(&self, db: &'db dyn Db, file: ProgramFile<'db>) -> bool {
        // Most completions are ranked independently of `TYPE_CHECKING`, so only query the
        // semantic index when a typing-only completion needs to know the cursor's context.
        *self.is_inside.get_or_init(|| {
            let parsed = parsed_module(db, file.python_file(db)).load(db);
            let index = semantic_index(db, file);

            covering_node(parsed.syntax().into(), self.range)
                .ancestors()
                .find_map(|node| {
                    let ast::AnyNodeRef::StmtIf(statement) = node else {
                        return None;
                    };
                    index.try_expression_scope_id(statement.test.as_ref())
                })
                .is_some_and(|scope| index.is_in_type_checking_block(scope, self.range))
        })
    }
}

/// Context used to help filter completions when collecting them.
#[derive(Clone, Debug, Default)]
struct CollectionContext<'db> {
    /// A pre-computed type corresponding to what is
    /// expected in an exception expression.
    ///
    /// This is only `Some` when `is_raising_exception` is `true`.
    exception_ty: Option<Type<'db>>,
    /// Whether we're in an exception context (`raise` or `except`) or not.
    is_raising_exception: bool,
    /// Whether the cursor is inside a type-checking-only block, if a cursor is available.
    type_checking_block: Option<TypeCheckingBlock>,
    /// Names of base classes that are already specified in the class definition,
    /// including the class being defined (unless its name was previously bound).
    /// Used to filter out duplicate and self-referential base class suggestions.
    /// This is only `Some` when we're in a class definition context.
    existing_class_bases: Option<FxHashSet<CompactString>>,
    /// When set, the context dictates that only *these* keywords
    /// are acceptable in this context.
    valid_keywords: Option<FxHashSet<&'static str>>,
    /// Whether function and method completions should insert call parentheses.
    complete_function_and_method_parentheses: bool,
    /// Whether class completions should insert constructor parentheses.
    complete_class_parentheses: bool,
    /// The supported completion capabilities
    capabilities: CompletionCapabilities,
}

impl<'db> CollectionContext<'db> {
    /// Return a collection context not derived from anything.
    ///
    /// This is useful when one wants to collect completions
    /// outside of any known or specific context. In general,
    /// the "none" context does no additional filtering.
    fn none() -> CollectionContext<'db> {
        CollectionContext::default()
    }

    /// Whether we're in a class definition context.
    fn is_in_class_def(&self) -> bool {
        self.existing_class_bases.is_some()
    }

    /// Whether the completion that would be built from the
    /// given builder should be excluded based on this context.
    ///
    /// This only returns `true` when it is definitively known that the
    /// completion would never be valid for this context.
    fn exclude(&self, db: &dyn Db, builder: &CompletionBuilder<'_>) -> bool {
        if self.is_raising_exception && builder.is_notimplemented(db) {
            return true;
        }
        if builder.kind == Some(CompletionKind::Keyword)
            && let Some(ref valid_keywords) = self.valid_keywords
        {
            return !valid_keywords.contains(builder.name.as_str());
        }
        // Exclude classes that are already listed as base classes in the class definition.
        if let Some(ref existing_class_bases) = self.existing_class_bases {
            // For in-scope completions, check if the simple name matches.
            if builder.import.is_none() && existing_class_bases.contains(&builder.name) {
                return true;
            }
            // For auto-import completions, check if the qualified name matches.
            // This handles cases like `class Foo(mod.Bar, ...)` where we want to
            // filter out auto-import suggestions for `Bar` from module `mod`.
            if let Some(ref qualified) = builder.qualified
                && existing_class_bases.contains(qualified)
            {
                return true;
            }
        }
        false
    }

    fn should_complete_callable_parentheses(
        &self,
        db: &'db dyn Db,
        kind: Option<CompletionKind>,
        ty: Option<Type<'db>>,
    ) -> bool {
        match kind {
            Some(CompletionKind::Function | CompletionKind::Method) => {
                self.complete_function_and_method_parentheses
            }
            Some(CompletionKind::Class) => {
                // Prefer member access when an enum has known members. An empty enum
                // can instead be called to create a new enum class.
                self.complete_class_parentheses
                    && !ty
                        .and_then(Type::as_class_literal)
                        .is_some_and(|class| class.has_known_enum_members(db))
            }
            _ => false,
        }
    }
}

/// Extracts the names of base classes from a class definition.
///
/// For simple name references (e.g., `Foo`), returns the name as-is.
/// For attribute accesses (e.g., `mod.Foo`), returns the full dotted path.
fn extract_base_class_names(class_def: &ast::StmtClassDef) -> FxHashSet<CompactString> {
    class_def
        .bases()
        .iter()
        .filter_map(UnqualifiedName::from_expr)
        .map(|name| name.segments().join_compact("."))
        .collect()
}

/// Relevance information assigned to a single completion.
///
/// A "lesser" rank means the completion appears higher in the
/// completion results shown to an end user. That is, we sort
/// completions in ascending order, so the completion with the minimal
/// rank appears first.
///
/// At time of writing (2025-12-16), this type derives `PartialOrd` and
/// `Ord`. This means that the ordering of the fields on this struct
/// matter. The most important or overriding criteria should appear
/// first.
#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
struct Relevance {
    /// This is set when we know that a symbol in the current context
    /// is affirmatively usable or not. That is, other symbols in the
    /// results may not be usable (we may not know for sure), but
    /// symbols that we know for sure are usable should get ranked
    /// above symbols that we're unsure about.
    definitively_usable: Sort,
    /// When there's an *exact* name match from the end user's query
    /// with the completion's name, we give strong deference to it.
    exact: Sort,
    /// At time of writing (2025-11-11), keyword completions are
    /// classified as builtins, which makes them sort after everything
    /// else. But we probably want keyword completions to sort *before*
    /// anything else since they are so common. Moreover, it seems
    /// VS Code forcefully does this sorting. By doing it ourselves,
    /// we make our natural sorting match VS Code's, and thus our
    /// completion evaluation framework should be more representative
    /// of real world conditions.
    keyword: Sort,
    /// Sorts based on the "kind" of a name. i.e., Its export status.
    /// We sort normal names the highest. Then dunder names and finally
    /// any other name that starts with a single underscore.
    name_kind: NameKind,
    /// When the symbol is already in scope, we want to rank it higher
    /// than symbols not in scope.
    ///
    /// This is redundant with `module_dependency_kind`, but lets us
    /// add extra weight to symbols in scope over, e.g., other weights
    /// like `is_module`.
    is_in_scope: Sort,
    /// If the symbol refers to a module, we give it priority over
    /// other non-module symbols, even when those symbols are in
    /// the user's project.
    is_module: Sort,
    /// Sorts based on whether this symbol is only available during
    /// type checking and not at runtime. This does not lower its rank in a stub file.
    type_check_only: Sort,
    /// Deprecated symbols appear lower in the completion result.
    deprecated: Sort,
    /// A broad origin ranking for completions.
    ///
    /// Regular stdlib, namespace package and third-party completions
    /// intentionally tie here so match quality and label ordering can
    /// rank different-label matches (i.e. "fuzzy" matches) before full
    /// origin breaks same-label ties.
    module_origin: Option<ModuleOriginRank>,
    /// A coarse measure of how tightly the completion label matches
    /// the user's query.
    match_quality: MatchQuality,
}

impl Relevance {
    /// Return a rank for the given completion.
    ///
    /// A smaller rank means the completion should appear higher in the
    /// results shown to end users.
    fn new<'db>(
        db: &'db dyn Db,
        program_file: ProgramFile<'db>,
        ctx: &CollectionContext,
        query: &UserQuery,
        c: &CompletionBuilder,
    ) -> Relevance {
        Relevance {
            definitively_usable: if c.is_context_specific {
                Sort::Higher
            } else {
                Sort::Even
            },
            exact: if query.is_match_exact(&c.name) {
                Sort::Higher
            } else {
                Sort::Even
            },
            keyword: if c.kind == Some(CompletionKind::Keyword) {
                Sort::Higher
            } else {
                Sort::Even
            },
            name_kind: NameKind::classify(&c.name),
            is_in_scope: if c.module_dependency_kind == Some(ModuleDependencyKind::Current) {
                Sort::Higher
            } else {
                Sort::Even
            },
            // We only up-rank top-level modules.
            // Doing this for sub-modules generates too much noise.
            is_module: if c.kind == Some(CompletionKind::Module)
                && !c
                    .qualified
                    .as_ref()
                    .map(|q| q.contains('.'))
                    .unwrap_or(true)
            {
                Sort::Higher
            } else {
                Sort::Even
            },
            type_check_only: if c.is_type_check_only
                && !program_file.file(db).source_type(db).is_stub()
                && !ctx
                    .type_checking_block
                    .as_ref()
                    .is_some_and(|block| block.is_inside(db, program_file))
            {
                Sort::Lower
            } else {
                Sort::Even
            },
            deprecated: if c.deprecated {
                Sort::Lower
            } else {
                Sort::Even
            },
            module_origin: c
                .module_dependency_kind
                .map(ModuleDependencyKind::origin_rank),
            match_quality: query.match_quality(&c.name),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
enum ModuleOriginRank {
    Current,
    Builtin,
    Project,
    StdlibSpecial,
    Other,
    /// Only installed because something else needed it, so it ranks below
    /// everything the project actually asked for.
    Transitive,
}

#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
enum MatchQuality {
    Exact,
    Prefix,
    Substring,
    Fuzzy,
}

/// Classifies a completion symbol by origin.
///
/// The variant order in this enum contributes to the ranking order for
/// completions after the preceding fields in `Relevance`; earlier origins in
/// this list rank higher in completions.
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
enum ModuleDependencyKind {
    /// Symbols already in scope in the user's current module.
    ///
    /// Note that this doesn't necessarily mean that the symbol is
    /// *defined* in the current module. e.g., `numpy.arra<CURSOR>`
    /// will return `array` from `numpy`, and its module dependency
    /// kind is considered `Current`.
    Current,
    /// Reserved for the Python initial basis. We want these
    /// symbols to appear high since they are used so frequently,
    /// but not higher than symbols already in scope in the
    /// current module.
    Builtin,
    /// Symbols defined somewhere in the user's project.
    Project,
    /// Symbols from "special" standard library modules that
    /// are so commonly used---but commonly have names in
    /// conflict with other stdlib modules---that we want to
    /// prioritize them above third-party re-exports and
    /// other stdlib modules.
    ///
    /// `typing` is a good example of this. It has lots of
    /// symbols that also exist in other modules. e.g.,
    /// `TypeVar` in `ast`, `cast` in `ctypes` and
    /// `Protocol` in `asyncio`.
    ///
    /// We also include `collections`
    /// for similar reasons.
    StdlibSpecial,
    /// Symbols from the standard library.
    Stdlib,
    /// A namespace package somewhat defies classification, since
    /// it can exist over multiple search paths. Since std doesn't
    /// use namespace packages, we just assume that they are roughly
    /// equivalent to third party packages.
    ///
    /// This is an erroneous assumption when the namespace
    /// package is within the user's project. Probably we
    /// could do better once we know how to navigate namespace
    /// packages better.
    Namespace,
    /// Symbols from a distribution the project depends on, or from
    /// one it cannot be told apart from a dependency: an environment
    /// with no install metadata, or a project that declares nothing,
    /// answers this for everything installed.
    DirectDependency,
    /// Symbols from a distribution that is only installed because
    /// something else the project depends on needed it.
    ///
    /// The project cannot rely on it being there, so these rank last
    /// and are kept out of the lists a user did not ask for by name.
    TransitiveDependency,
}

impl ModuleDependencyKind {
    fn origin_rank(self) -> ModuleOriginRank {
        match self {
            ModuleDependencyKind::Current => ModuleOriginRank::Current,
            ModuleDependencyKind::Builtin => ModuleOriginRank::Builtin,
            ModuleDependencyKind::Project => ModuleOriginRank::Project,
            ModuleDependencyKind::StdlibSpecial => ModuleOriginRank::StdlibSpecial,
            ModuleDependencyKind::Stdlib
            | ModuleDependencyKind::Namespace
            | ModuleDependencyKind::DirectDependency => ModuleOriginRank::Other,
            ModuleDependencyKind::TransitiveDependency => ModuleOriginRank::Transitive,
        }
    }

    /// Whether a symbol of this kind belongs only in a list the user asked for
    /// by name.
    fn is_transitive(self) -> bool {
        matches!(self, ModuleDependencyKind::TransitiveDependency)
    }

    /// Determines the "kind" of a symbol based on the module it is
    /// defined in, as seen from `importing_from`.
    ///
    /// Note that this can never return `ModuleDependencyKind::Current`.
    /// Callers are expected to handle that case themselves.
    fn from_module<'db>(
        db: &'db dyn Db,
        importing_from: File,
        module: Module<'db>,
    ) -> ModuleDependencyKind {
        if module.is_known(db, KnownModule::Builtins) {
            return ModuleDependencyKind::Builtin;
        }
        let Some(sp) = module.search_path(db) else {
            return ModuleDependencyKind::Namespace;
        };
        if sp.is_standard_library() {
            if module.is_known(db, KnownModule::Typing)
                || module.is_known(db, KnownModule::Collections)
            {
                ModuleDependencyKind::StdlibSpecial
            } else {
                ModuleDependencyKind::Stdlib
            }
        } else if sp.is_site_packages() {
            match dependencies::import_standing(db, importing_from, module) {
                ImportStanding::Undeclared { .. } => ModuleDependencyKind::TransitiveDependency,
                // a distribution declared in a group this file may not use is
                // still a dependency, and is still worth completing: the fix is
                // to move it, which is what the diagnostic on the import says
                ImportStanding::Unknown
                | ImportStanding::Available
                | ImportStanding::Misplaced { .. } => ModuleDependencyKind::DirectDependency,
            }
        } else {
            // We assume anything else, including
            // "extra" search paths and editable installs,
            // are part of the end user's code.
            ModuleDependencyKind::Project
        }
    }
}

/// Returns whether importing this module would require a typing-only runtime context.
fn is_type_check_only_module<'db>(
    db: &'db dyn Db,
    importing_from: ProgramFile<'db>,
    module: Module<'db>,
) -> bool {
    if !module.is_bundled_typing_stub(db) {
        return false;
    }

    // basedpython: a transpile binds what a basedpython file imports from an extension module to
    // what it is at run time, so the file needs nothing installed
    if importing_from.file(db).source_type(db).is_basedpython()
        && module
            .known(db)
            .is_some_and(KnownModule::is_extension_module)
    {
        return false;
    }

    if module.name(db).first_component() != "typing_extensions" {
        return true;
    }

    // typeshed bundles `typing_extensions` with its standard-library stubs even
    // though the actual module is a third-party package. Since the bundled stub
    // takes precedence during module resolution, look past it to check whether a
    // corresponding runtime module is also available from the project or site-packages.
    resolve_real_shadowable_module(
        db,
        importing_from.as_importing_file(db),
        &KnownModule::TypingExtensions.name(),
    )
    .is_none()
}

/// An instruction to indicate an ordering preference.
#[derive(Clone, Debug, Default, Eq, PartialEq, PartialOrd, Ord)]
enum Sort {
    /// Assign a higher rank. The suggestion will appear higher
    /// in the completion results.
    Higher,
    /// Assign an even rank. i.e., A "push" to the next
    /// criteria.
    #[default]
    Even,
    /// Assign a smaller rank. The suggestion will appear lower
    /// in the completion results.
    Lower,
}

/// adds the names a segment of a string, or of a keyword, naming a django model's fields may be
/// completed to, each replacing the whole segment. a name written where an argument goes is
/// completed to a keyword, `name=`, as a parameter's name is
fn add_django_field_completions<'db>(
    field: &DjangoFieldStringAt<'db>,
    completions: &mut Completions<'db>,
) {
    for candidate in &field.candidates {
        let mut builder = Completion::builder(candidate.name.as_str())
            .kind(CompletionKind::Field)
            .context_specific(true)
            .replace(field.range);
        if let Some(ty) = candidate.ty {
            builder = builder.ty(ty);
        }
        if field.is_argument {
            builder = builder.insert(compact_str::format_compact!("{}=", candidate.name));
        }
        completions.add(builder);
    }
}

/// Detect and add completions for unset arguments.
fn add_argument_completions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    model: &SemanticModel<'db>,
    cursor: &ContextCursor<'_>,
    completions: &mut Completions<'db>,
) {
    let mut in_arguments = false;
    for node in cursor.covering_node.ancestors() {
        match node {
            // Do not suggest argument completions in value positions for
            // keyword arguments
            ast::AnyNodeRef::Keyword(kw) => {
                if kw.value.range().contains_range(cursor.range) {
                    return;
                }
            }
            ast::AnyNodeRef::Arguments(_) => {
                in_arguments = true;
            }
            ast::AnyNodeRef::ExprCall(_) => {
                if in_arguments {
                    add_function_arg_completions(db, file, cursor, completions);
                }
                return;
            }
            // basedpython: nor in the value of a keyword field of a subscript
            ast::AnyNodeRef::ExprNamed(named)
                if named.label().is_some() && named.value.range().contains_range(cursor.range) =>
            {
                return;
            }
            ast::AnyNodeRef::ExprSubscript(subscript)
                if is_within_subscript_brackets(subscript, cursor.offset)
                    && let Some(type_arguments) = model.subscript_type_arguments(subscript) =>
            {
                // a `.py` file has no keyword fields to complete
                if model.file().source_type(db).is_basedpython() {
                    add_type_argument_keyword_completions(
                        db,
                        model,
                        cursor,
                        subscript,
                        &type_arguments,
                        completions,
                    );
                }
                return;
            }
            ast::AnyNodeRef::StmtClassDef(class_def) => {
                if let Some(arguments) = class_def.arguments.as_deref()
                    && arguments.range().contains_range(cursor.range)
                {
                    add_class_arg_completions(model, class_def, completions);
                }
                return;
            }
            node => {
                if node.is_statement() {
                    return;
                }
            }
        }
    }
}

/// Detect and add completions for unset class arguments.
///
/// Some arguments we know are always valid and thus they are easy
/// to provide. The `metaclass` keyword is always valid.
/// For `typing.TypedDict` subclasses, we add
/// `TypedDict` specific keywords like `total`.
fn add_class_arg_completions<'db>(
    model: &SemanticModel<'db>,
    class_def: &ast::StmtClassDef,
    completions: &mut Completions<'db>,
) {
    let db = model.db();
    let is_set = |name| {
        class_def
            .arguments
            .as_ref()
            .is_some_and(|args| args.find_keyword(name).is_some())
    };
    let env = model.program_environment();

    if !is_set("metaclass") {
        let ty = KnownClass::Type.to_subclass_of(db, &env);
        completions.add(CompletionBuilder::argument("metaclass").ty(ty));
    }

    let is_typed_dict = class_def
        .inferred_type(model)
        .and_then(Type::as_class_literal)
        .is_some_and(|t| t.is_typed_dict(db));

    // TODO: Handle PEP 728 that adds two extra keywords,
    // closed and extra_items.
    //
    // See https://peps.python.org/pep-0728/
    if is_typed_dict && !is_set("total") {
        let ty = KnownClass::Bool.to_instance(db, &env);
        completions.add(CompletionBuilder::argument("total").ty(ty));
    }
}

/// Detect and add completions for unset function arguments.
///
/// Suggestions are only provided if the cursor is currently inside a
/// function call and the function arguments have not 1) already been
/// set and 2) been defined as positional-only.
fn add_function_arg_completions<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    cursor: &ContextCursor<'_>,
    completions: &mut Completions<'db>,
) {
    debug_assert!(
        cursor
            .covering_node
            .ancestors()
            .take_while(|node| !node.is_statement())
            .any(|node| node.is_arguments()),
        "Should only be called if we're already certain we're in an arguments node to avoid \
        adding completions for something like `(<CURSOR>)(arg1, arg2)`-style expressions"
    );

    let Some(sig_help) = signature_help(db, file, cursor.offset) else {
        return;
    };
    let mut set_function_args = detect_set_function_args(cursor);

    for sig in &sig_help.signatures {
        for p in &sig.parameters {
            if p.is_positional_only
                || p.is_variadic
                || p.is_keyword_variadic
                || !set_function_args.insert(p.name.as_str())
            {
                continue;
            }
            let mut builder = CompletionBuilder::argument(&p.name).ty(p.ty);
            if let Some(ref docs) = p.documentation {
                builder = builder.documentation(docs);
            }
            completions.add(builder);
        }
    }
}

/// basedpython: adds a keyword field (`Foo=`) for each type parameter of the generic `subscript`
/// specializes that a keyword can name and no keyword names yet, when the cursor is where a type
/// argument of the subscript is written rather than inside one (`A[list[<CURSOR>]]`)
fn add_type_argument_keyword_completions<'db>(
    db: &'db dyn Db,
    model: &SemanticModel<'db>,
    cursor: &ContextCursor<'_>,
    subscript: &ast::ExprSubscript,
    type_arguments: &SubscriptTypeArguments<'_, 'db>,
    completions: &mut Completions<'db>,
) {
    let index = type_arguments.argument_at(cursor.offset);
    if type_arguments
        .arguments
        .get(index)
        .is_some_and(|argument| !argument.is_name_expr())
    {
        return;
    }
    let Some(sig_help) = subscript_signature_help(db, model, subscript, index) else {
        return;
    };
    let nameable: FxHashSet<usize> = parameters_given_by_name(&type_arguments.parameters).collect();
    let named: FxHashSet<&str> = type_arguments
        .arguments
        .iter()
        .filter_map(|argument| match argument {
            ast::Expr::Named(named) => named.label().map(|label| label.id.as_str()),
            _ => None,
        })
        .collect();
    for sig in &sig_help.signatures {
        for (index, p) in sig.parameters.iter().enumerate() {
            if !nameable.contains(&index) || named.contains(p.name.as_str()) {
                continue;
            }
            let mut builder = CompletionBuilder::argument(&p.name).ty(p.ty);
            if let Some(ref docs) = p.documentation {
                builder = builder.documentation(docs);
            }
            completions.add(builder);
        }
    }
}

/// Returns function arguments that have already been set.
///
/// If `offset` is inside an arguments node, this returns
/// the list of argument names that are already set.
///
/// For example, given:
///
/// ```python
/// def abc(foo, bar, baz): ...
/// abc(foo=1, bar=2, b<CURSOR>)
/// ```
///
/// the resulting value is `["foo", "bar"]`
///
/// This is useful to be able to exclude autocomplete suggestions
/// for arguments that have already been set to some value.
///
/// If the parent node is not an arguments node, the return value
/// is an empty Vec.
fn detect_set_function_args<'m>(cursor: &ContextCursor<'m>) -> FxHashSet<&'m str> {
    cursor
        .covering_node
        .parent()
        .and_then(|node| match node {
            ast::AnyNodeRef::Arguments(args) => Some(args),
            _ => None,
        })
        .map_or_default(|args| {
            args.keywords
                .iter()
                .filter_map(|kw| kw.arg.as_ref().map(|ident| ident.id.as_str()))
                .collect()
        })
}

pub(crate) struct ImportEdit {
    pub label: String,
    pub edit: Edit,
}

/// The fixes that would resolve an unresolved name, by how each one does it.
pub(crate) struct UnresolvedFixes {
    /// Imports that bind the name: one for each module with a member of that name, and the
    /// import of a module under the common alias the name is, like `import numpy as np`.
    pub imports: Vec<ImportEdit>,
    /// Rewrites of the name into an attribute of a module the file imports already, like
    /// `re.search` for `search` when the file has `import re`. Each names a module one of
    /// [`Self::imports`] imports from too.
    pub qualifications: Vec<ImportEdit>,
}

/// Get fixes that would resolve an unresolved reference
pub(crate) fn unresolved_fixes<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    parsed: &ParsedModuleRef,
    symbol: &str,
    node: AnyNodeRef,
) -> UnresolvedFixes {
    let query = UserQuery::exactly(symbol);

    let importer = import_order::importer(db, file, parsed);
    let members = importer.members_in_scope_at(node, node.start());

    let mut imports = Completions::new(db, file, CollectionContext::none(), query.clone());
    let mut qualifications = Completions::new(db, file, CollectionContext::none(), query);
    add_unimported_completions(
        db,
        file,
        &importer,
        &members,
        // the name this fixes is unresolved, so it is not one of the names a
        // basedpython file has without an import — those resolve
        false,
        AutoImportTargets::QuickFixes {
            imports: &mut imports,
            qualifications: &mut qualifications,
        },
    );
    let mut imports = imports.into_imports();
    let qualifications = qualifications.into_qualifications(node.range());

    // an unresolved `np` is the name a common alias would have bound, so offer to write the
    // import that binds it — the same one the completions above `np.` carry
    imports.extend(alias_import(db, file, &importer, &members, symbol));

    UnresolvedFixes {
        imports,
        qualifications,
    }
}

/// The import that would bind `symbol`, when it is a common alias of a module the project has.
fn alias_import<'ast>(
    db: &dyn Db,
    file: ProgramFile<'_>,
    importer: &Importer<'ast>,
    members: &MembersInScope<'ast>,
    symbol: &str,
) -> Option<ImportEdit> {
    let module_name = common_aliases::module_of(db, symbol)?;
    SemanticModel::new(db, file).resolve_module_name(&module_name)?;

    let request = ImportRequest::module_as(module_name.as_str(), symbol);
    let label = request.to_string();
    let edit = importer.import(request, members).import()?.clone();
    Some(ImportEdit { label, edit })
}

/// Adds completions derived from keywords.
///
/// This should generally only be used when offering "scoped" completions.
/// This will include keywords corresponding to Python values (like `None`)
/// and general language keywords (like `raise`).
fn add_keyword_completions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    completions: &mut Completions<'db>,
) {
    let keyword_values = [
        ("None", Type::none(db, env)),
        ("True", Type::bool_literal(true)),
        ("False", Type::bool_literal(false)),
    ];
    for (name, ty) in keyword_values {
        let mut builder = CompletionBuilder::keyword(name).ty(ty).builtin(true);
        // `true`, `false` and `none` are how a reader of most other languages
        // spells these three, so they are worth reaching from that spelling.
        // ty finds them there because it folds case, but a client filters the
        // list a second time and a case-sensitive one drops them right back
        // out, so each has to say what the client should match instead
        if let Some(filter) = completions.query.filter_text_folding_case(name) {
            builder = builder.filter_text(filter);
        }
        completions.add(builder);
    }

    // Note that we specifically omit the `type` keyword here, since
    // it will be included via `builtins`. This does make its sorting
    // priority slightly different than other keywords, but it's not
    // clear (to me, AG) if that's an issue or not. Since the builtin
    // completion has an actual type associated with it, we use that
    // instead of a keyword completion.
    let keywords = [
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is",
        "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with",
        "yield", "case", "match",
    ];
    for name in keywords {
        completions.add(CompletionBuilder::keyword(name));
    }
}

/// The keywords a type expression admits in any python file. A type is not an
/// expression, so none of the statement keywords read there.
const TYPE_EXPRESSION_KEYWORDS: &[&str] = &["None", "True", "False"];

/// basedpython's type-expression keywords — the words a type may open with
/// that python has no keyword for.
const TYPE_KEYWORDS: &[&str] = &["literal", "final", "dynamic", "some", "protocol", "typeof"];

/// The modifiers a basedpython type parameter may open with, before its name.
///
/// `in out` is the two-word invariant marker, offered whole for the same
/// reason a compound statement keyword is.
const TYPE_PARAM_MODIFIERS: &[&str] = &["in", "out", "in out", "overlapping", "reified"];

/// basedpython: adds the type keywords, where a type is what is being written.
///
/// These are not python keywords, so unlike `not` they have to be offered
/// rather than merely left in.
fn add_type_keyword_completions(
    cursor: &ContextCursor<'_>,
    model: &SemanticModel<'_>,
    source_type: PySourceType,
    completions: &mut Completions<'_>,
) {
    if !source_type.is_basedpython() || !cursor.is_in_type_expression(model) {
        return;
    }
    for &keyword in TYPE_KEYWORDS {
        completions.add(CompletionBuilder::keyword(keyword).context_specific(true));
    }
}

/// basedpython: adds the names that mean a module member the file never
/// imported — `Mapping`, `Character`, the `dynamic` spelling of `Any`.
///
/// They are written bare, so the completion for one inserts nothing but the
/// name. That is also what tells them apart from the auto-import suggestions for
/// the same names, which are suppressed in their favour.
///
/// A name `in_scope` already carries is left to the scope: whatever a file binds
/// under one of these names is what the name means there, and offering the
/// implicit meaning alongside it would be offering something the file cannot
/// reach.
fn add_implicit_name_completions<'db>(
    cursor: &ContextCursor<'_>,
    model: &SemanticModel<'db>,
    source_type: PySourceType,
    in_scope: &FxHashSet<CompactString>,
    completions: &mut Completions<'db>,
) {
    if !source_type.is_basedpython() {
        return;
    }
    let in_type_expression = cursor.is_in_type_expression(model);
    for name in implicit_names() {
        // both before asking for the type, which resolves the member in its
        // module: there is no reason to pay for a name that is not on offer
        if !completions.query.is_match(name) || in_scope.contains(name) {
            continue;
        }
        let Some(ty) = model.implicit_name_type(name, in_type_expression) else {
            continue;
        };
        completions.add(
            Completion::builder(name)
                .ty(ty)
                .builtin(true)
                .module_dependency_kind(ModuleDependencyKind::Builtin),
        );
    }
}

/// basedpython: adds the enum members the expected type admits by bare name.
///
/// `a: Color = Red` resolves `Red` against the type the position expects, so
/// the completion list there should offer what that resolution would accept.
fn add_context_sensitive_completions<'db>(
    cursor: &ContextCursor<'_>,
    model: &SemanticModel<'db>,
    source_type: PySourceType,
    completions: &mut Completions<'db>,
) {
    let env = &model.program_environment();
    if !source_type.is_basedpython() {
        return;
    }
    let Some(target) = cursor.expected_type(model) else {
        return;
    };
    for (name, ty) in context_sensitive_members(model.db(), env, target) {
        completions.add(
            Completion::builder(name.as_str())
                .ty(ty)
                .context_specific(true),
        );
    }
}

/// basedpython: adds the members an `extension` block in scope declares on the
/// receiver's type.
///
/// An extension's methods are reached through ordinary attribute access, but
/// they do not live on the class, so the attribute completions never see them.
fn add_extension_completions<'db>(
    expr: &ast::ExprAttribute,
    model: &SemanticModel<'db>,
    file: File,
    completions: &mut Completions<'db>,
) {
    let env = &model.program_environment();
    let Some(receiver) = model.attribute_receiver_type(expr) else {
        return;
    };
    for (name, ty) in extension_members(model.db(), env, file, receiver) {
        completions.add(
            Completion::builder(name.as_str())
                .ty(ty)
                .detail("extension"),
        );
    }
}

/// basedpython: adds the superclass members a class could override, each as
/// the whole declaration it would be written with, the way kotlin offers
/// `override fun bar() {...}` in a class body
///
/// Offered wherever a member can be declared in a class body, once a name has
/// been begun — the modifier keyword the completion list already carries says
/// `override`, and this says what there is to override. the declaration is the
/// one *Override Methods* writes ([`override_members::override_completions`]),
/// its body a tab stop to type over
fn add_override_completions(
    cursor: &ContextCursor<'_>,
    source_type: PySourceType,
    capabilities: CompletionCapabilities,
    completions: &mut Completions<'_>,
) {
    if !source_type.is_basedpython()
        || completions.query.will_match_everything()
        || !cursor.is_at_statement_start()
        || !cursor.is_in_class_body()
    {
        return;
    }
    let Some(class) = cursor.enclosing_class_body() else {
        return;
    };

    let (db, file) = (completions.db, completions.program_file);
    for member in override_members::override_completions(db, file, class.range(), cursor.offset) {
        let declaration = format!("{}{}", member.modifiers, member.header);
        let builder = override_completion(&member, capabilities, &declaration)
            .label(format!("{}{}", member.modifiers, member.signature));
        completions.add(builder);
    }
}

/// the completion writing `member`'s override as `declaration` — its header
/// lines, from wherever the completion starts — followed by its body
fn override_completion<'db>(
    member: &override_members::OverrideCompletion,
    capabilities: CompletionCapabilities,
    declaration: &str,
) -> CompletionBuilder<'db> {
    let builder = Completion::builder(member.name.as_str())
        .kind(CompletionKind::Method)
        .detail(format!("override {}", member.superclass))
        .documentation(format!("override `{}.{}`", member.superclass, member.name))
        .context_specific(true)
        .additional_edits(member.imports.iter().cloned());
    // the body goes one level in from the header: the client indents every
    // line as the line the completion is taken on, so this is the level the
    // body is written at. a client that takes snippets gets it as a tab stop,
    // selected to type over
    if capabilities.snippets {
        builder.snippet(format!(
            "{}\n{}${{1:{}}}$0",
            escape_snippet(declaration),
            member.indent,
            escape_snippet(&member.body)
        ))
    } else {
        builder.insert(format!("{declaration}\n{}{}", member.indent, member.body))
    }
}

/// the superclass members a class could override, offered at the name of a
/// `def` written in its body, each as the rest of the declaration it would be
/// written with: `def are` completes to `def area(self) -> float:`
///
/// in a basedpython file the declaration is the one *Override Methods* writes,
/// and the modifiers it needs — `override`, `class`, `async` — replace those
/// written before the `def`. in python the header is all there is to write
fn add_override_name_completions<'db>(
    model: &SemanticModel<'db>,
    class: &ast::StmtClassDef,
    def_keyword: TextRange,
    cursor: &ContextCursor<'_>,
    source_type: PySourceType,
    capabilities: CompletionCapabilities,
    completions: &mut Completions<'db>,
) {
    if source_type.is_basedpython() {
        // the modifiers already written before the `def`, which the override's own replace
        let written = cursor
            .tokens_before
            .iter()
            .rev()
            .skip_while(|token| token.range() != def_keyword)
            .skip(1)
            .filter(|token| !token.kind().is_trivia())
            .take_while(|token| METHOD_MODIFIERS.contains(&&cursor.source[token.range()]))
            .last()
            .map_or(def_keyword.start(), Ranged::start);
        let written = TextRange::new(written, def_keyword.end());
        let (db, file) = (completions.db, completions.program_file);
        for member in override_members::override_completions(db, file, class.range(), cursor.offset)
        {
            let mut builder = override_completion(&member, capabilities, &member.header)
                .label(member.signature.clone());
            let modifiers = member.modifiers.trim_end();
            if &cursor.source[written] != modifiers {
                builder = builder
                    .additional_edit(Edit::range_replacement(modifiers.to_string(), written));
            }
            completions.add(builder);
        }
        return;
    }

    let env = &model.program_environment();
    let Some(class) = class.inferred_type(model) else {
        return;
    };
    for member in overridable_members(model.db(), env, class) {
        let header = format!("{}{}:", member.name, member.signature);
        let builder = Completion::builder(member.name.as_str())
            .kind(CompletionKind::Method)
            .label(format!("{}{}", member.name, member.signature))
            .ty(member.ty)
            .detail(format!("override {}", member.superclass))
            .documentation(format!("override `{}.{}`", member.superclass, member.name))
            .context_specific(true);
        completions.add(if capabilities.snippets {
            builder.snippet(format!("{header}\n$0"))
        } else {
            builder.insert(header)
        });
    }
}

/// the words a method's declaration may open with before its `def`
const METHOD_MODIFIERS: &[&str] = &[
    "override",
    "protected",
    "private",
    "public",
    "final",
    "abstract",
    "class",
    "static",
    "async",
];

/// A statement opener the completion list has to carry itself.
///
/// Either a construct spelled with several keywords, each of which the list
/// already offers on its own, or a basedpython opener that python's keyword list
/// has never heard of. Both are only worth offering where the construct they
/// open is valid.
struct StatementKeyword {
    text: &'static str,
    /// Where the construct it opens may be written.
    position: KeywordPosition,
    /// Whether the construct is basedpython syntax.
    basedpython: bool,
}

/// The positions a [`StatementKeyword`] is offered in.
enum KeywordPosition {
    /// Wherever a statement may start.
    Anywhere,
    /// Outside every class and function.
    ModuleLevel,
    /// Directly in a class body.
    ClassBody,
    /// In the body of an `async def`.
    AsyncFunction,
}

const STATEMENT_KEYWORDS: &[StatementKeyword] = &[
    StatementKeyword {
        text: "async def",
        position: KeywordPosition::Anywhere,
        basedpython: false,
    },
    StatementKeyword {
        text: "async for",
        position: KeywordPosition::AsyncFunction,
        basedpython: false,
    },
    StatementKeyword {
        text: "async with",
        position: KeywordPosition::AsyncFunction,
        basedpython: false,
    },
    StatementKeyword {
        text: "data class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "frozen data class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "enum class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "final class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "abstract class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "open class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "sealed class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "private class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "public class",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "private def",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "public def",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "decorator def",
        position: KeywordPosition::ModuleLevel,
        basedpython: true,
    },
    StatementKeyword {
        text: "class def",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
    StatementKeyword {
        text: "static def",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
    StatementKeyword {
        text: "override def",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
    StatementKeyword {
        text: "abstract def",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
    StatementKeyword {
        text: "final def",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
    StatementKeyword {
        text: "static var",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
    StatementKeyword {
        text: "static let",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
    StatementKeyword {
        text: "late var",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
    StatementKeyword {
        text: "private type",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "public type",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    // the single-word openers. python's own keyword list covers `class`, `def`
    // and the rest; these are basedpython's, and they are statements in their own
    // right rather than the first word of something longer
    StatementKeyword {
        text: "extension",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "let",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "var",
        position: KeywordPosition::Anywhere,
        basedpython: true,
    },
    StatementKeyword {
        text: "init",
        position: KeywordPosition::ClassBody,
        basedpython: true,
    },
];

/// Adds the keywords a statement may open with, beyond the ones
/// [`add_keyword_completions`] offers unconditionally.
///
/// Those are python's keyword list verbatim, so every basedpython statement
/// opener belongs here — the compound ones (`enum class`, `static let`) and the
/// single words alike. A word offered in only one of the two places is offered
/// only where it happens to head a compound form, which is how `extension` came
/// to be offered nowhere at all.
fn add_statement_keyword_completions(
    cursor: &ContextCursor<'_>,
    source_type: PySourceType,
    completions: &mut Completions<'_>,
) {
    if !cursor.is_at_statement_start() {
        return;
    }
    for keyword in STATEMENT_KEYWORDS {
        if keyword.basedpython && !source_type.is_basedpython() {
            continue;
        }
        let valid = match keyword.position {
            KeywordPosition::Anywhere => true,
            KeywordPosition::ModuleLevel => cursor.is_at_module_level(),
            KeywordPosition::ClassBody => cursor.is_in_class_body(),
            KeywordPosition::AsyncFunction => cursor.is_in_async_function(),
        };
        if valid {
            completions.add(CompletionBuilder::keyword(keyword.text));
        }
    }
}

/// basedpython: adds the whole entry point as a completion for `main`.
///
/// A module-level `def main` is where the program starts, so writing the name
/// says everything the definition needs. The async form is offered beside it:
/// the transpiler drives it through `asyncio.run`, so it is as much an entry
/// point as the sync one.
fn add_main_completion(
    parsed: &ParsedModuleRef,
    source: &SourceText,
    cursor: &ContextCursor<'_>,
    source_type: PySourceType,
    capabilities: CompletionCapabilities,
    completions: &mut Completions<'_>,
) {
    const MAIN: &str = "main";
    const ASYNC_MAIN: &str = "async main";

    if !source_type.is_basedpython()
        || !(completions.query.is_match(MAIN) || completions.query.is_match(ASYNC_MAIN))
        || !cursor.is_at_statement_start()
        || !cursor.is_at_module_level()
    {
        return;
    }
    // the module already has an entry point, so the name is a reference to it
    if parsed.syntax().body.iter().any(
        |stmt| matches!(stmt, ast::Stmt::FunctionDef(function) if function.name.as_str() == MAIN),
    ) {
        return;
    }

    let stylist = Stylist::from_tokens(cursor.tokens, source.as_str());
    let indent = stylist.indentation().as_str();
    for (name, prefix, documentation) in [
        (
            MAIN,
            "",
            "the module-level `main` a basedpython program starts from. \
             its parameters become the command line interface",
        ),
        (
            ASYNC_MAIN,
            "async ",
            "an asynchronous entry point. the transpiler drives it through \
             `asyncio.run` and adds the import",
        ),
    ] {
        let body = format!("{prefix}def {MAIN}():\n{indent}");
        let builder = Completion::builder(name)
            .kind(CompletionKind::Snippet)
            .label(name)
            .detail("entry point")
            .documentation(documentation);
        completions.add(if capabilities.snippets {
            builder.snippet(format!("{body}$0"))
        } else {
            builder.insert(body)
        });
    }
}

/// A class a python file writes by hand where basedpython has a keyword for
/// it — `enum class`, `data class`, `protocol` — completed whole, with the
/// imports it needs.
struct PythonClassSnippet {
    /// what is typed for it, and its label
    name: &'static str,
    detail: &'static str,
    /// the names it imports, as `(module, member)`
    imports: &'static [(&'static str, &'static str)],
    /// the class in [snippet syntax], with `{0}`, `{1}`, … where each of
    /// [`Self::imports`] is written, as the importer says to write it, and
    /// `{indent}` for one level of the file's indentation
    ///
    /// [snippet syntax]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#snippet_syntax
    template: &'static str,
}

const PYTHON_CLASS_SNIPPETS: &[PythonClassSnippet] = &[
    PythonClassSnippet {
        name: "enum",
        detail: "Enum class",
        imports: &[("enum", "Enum"), ("enum", "auto")],
        template: "class ${1:MyEnum}({0}):\n{indent}${2:VALUE} = {1}()$0",
    },
    PythonClassSnippet {
        name: "dataclass",
        detail: "dataclass",
        imports: &[("dataclasses", "dataclass")],
        template: "@{0}\nclass ${1:MyData}:\n{indent}${2:field}: ${3:int}$0",
    },
    PythonClassSnippet {
        name: "protocol",
        detail: "Protocol class",
        imports: &[("typing", "Protocol")],
        template: "class ${1:MyProtocol}({0}):\n{indent}$0",
    },
];

impl PythonClassSnippet {
    /// the class with each import written as `names` says, as a snippet or as
    /// the plain text a client without snippets is given, its placeholders'
    /// defaults in place of the placeholders
    fn expand(&self, names: &[&str], indent: &str, line_ending: &str, snippets: bool) -> String {
        let mut text = self
            .template
            .replace("{indent}", indent)
            .replace('\n', line_ending);
        for (index, name) in names.iter().enumerate() {
            text = text.replace(&format!("{{{index}}}"), name);
        }
        if snippets {
            text
        } else {
            snippet_as_plain_text(&text)
        }
    }
}

/// `snippet` as the plain text a client without snippets is given: each
/// placeholder's default in its place, and nothing for a bare tab stop
fn snippet_as_plain_text(snippet: &str) -> String {
    let mut plain = String::with_capacity(snippet.len());
    let mut rest = snippet;
    while let Some(dollar) = rest.find('$') {
        plain.push_str(&rest[..dollar]);
        rest = &rest[dollar + 1..];
        if let Some(placeholder) = rest.strip_prefix('{') {
            let colon = placeholder.find(':').map_or(0, |colon| colon + 1);
            let close = placeholder.find('}').unwrap_or(placeholder.len());
            plain.push_str(&placeholder[colon.min(close)..close]);
            rest = placeholder.get(close + 1..).unwrap_or("");
        } else {
            rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        }
    }
    plain.push_str(rest);
    plain
}

/// A special method a class declares to take part in one of python's
/// protocols — `__exit__`, `__iter__`, `__add__` — offered whole to a class
/// that does not have it yet.
struct Dunder {
    name: String,
    /// the parameters, in [snippet syntax] with a tab stop for each type the
    /// class decides. each of [`DUNDER_NAMES`] is written `{Name}`, and spelled
    /// as the file reaches it, and an optional type is written `T{?}`
    ///
    /// [snippet syntax]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#snippet_syntax
    parameters: String,
    /// the return type, written as the parameters are, or `None` for a method
    /// that returns nothing
    returns: Option<String>,
    is_async: bool,
}

impl Dunder {
    /// what follows the name, the parameters and return type, as a file of
    /// `source_type` writes them, with [`DUNDER_NAMES`] still to be spelled:
    /// basedpython writes an optional type `T?`, and leaves out the return type
    /// of a method that returns nothing
    fn signature(&self, source_type: PySourceType) -> String {
        let is_basedpython = source_type.is_basedpython();
        let returns = match &self.returns {
            Some(returns) => format!(" -> {returns}"),
            None if is_basedpython => String::new(),
            None => " -> None".to_string(),
        };
        let optional = if is_basedpython { "?" } else { " | None" };
        format!("{}{returns}", self.parameters).replace("{?}", optional)
    }
}

/// The names a [`Dunder`]'s signature may write.
const DUNDER_NAMES: &[&str] = &["Self", "Iterator", "AsyncIterator", "TracebackType"];

/// Where python imports one of [`DUNDER_NAMES`] from, for a file targeting
/// `version`: `Self` is `typing`'s from 3.11, `typing_extensions`' before.
fn dunder_name_module(name: &str, version: PythonVersion) -> &'static str {
    match name {
        "Self" if version >= PythonVersion::PY311 => "typing",
        "Self" => "typing_extensions",
        "TracebackType" => "types",
        _ => "collections.abc",
    }
}

/// The special methods worth declaring, with the signature each is declared
/// with. a type the class decides — what it iterates, what it indexes with —
/// is a tab stop. the methods every class has from `object` are not here:
/// overriding one is an override, offered with the class's other overrides
fn dunders() -> Vec<Dunder> {
    const EXIT: &str = "(self, exc_type: type[BaseException]{?}, \
                        exc_value: BaseException{?}, \
                        traceback: {TracebackType}{?})";
    let mut dunders = Vec::new();
    let mut add = |name: &str, parameters: &str, returns: Option<&str>, is_async: bool| {
        dunders.push(Dunder {
            name: format!("__{name}__"),
            parameters: parameters.to_string(),
            returns: returns.map(str::to_string),
            is_async,
        });
    };
    add("enter", "(self)", Some("{Self}"), false);
    add("exit", EXIT, None, false);
    add("aenter", "(self)", Some("{Self}"), true);
    add("aexit", EXIT, None, true);
    add("call", "(self)", Some("${1:object}"), false);
    add("len", "(self)", Some("int"), false);
    add("iter", "(self)", Some("{Iterator}[${1:object}]"), false);
    add("next", "(self)", Some("${1:object}"), false);
    add("reversed", "(self)", Some("{Iterator}[${1:object}]"), false);
    add(
        "aiter",
        "(self)",
        Some("{AsyncIterator}[${1:object}]"),
        false,
    );
    add("anext", "(self)", Some("${1:object}"), true);
    add("contains", "(self, item: object)", Some("bool"), false);
    add(
        "getitem",
        "(self, key: ${1:int})",
        Some("${2:object}"),
        false,
    );
    add(
        "setitem",
        "(self, key: ${1:int}, value: ${2:object})",
        None,
        false,
    );
    add("delitem", "(self, key: ${1:int})", None, false);
    add(
        "missing",
        "(self, key: ${1:object})",
        Some("${2:object}"),
        false,
    );
    for (name, returns) in [
        ("bool", "bool"),
        ("int", "int"),
        ("float", "float"),
        ("complex", "complex"),
        ("index", "int"),
        ("bytes", "bytes"),
        ("fspath", "str"),
    ] {
        add(name, "(self)", Some(returns), false);
    }
    for name in ["lt", "le", "gt", "ge"] {
        add(name, "(self, other: {Self})", Some("bool"), false);
    }
    for name in ["neg", "pos", "abs", "invert"] {
        add(name, "(self)", Some("{Self}"), false);
    }
    for name in [
        "add", "sub", "mul", "matmul", "truediv", "floordiv", "mod", "pow", "lshift", "rshift",
        "and", "xor", "or",
    ] {
        for prefix in ["", "r", "i"] {
            add(
                &format!("{prefix}{name}"),
                "(self, other: {Self})",
                Some("{Self}"),
                false,
            );
        }
    }
    add("getattr", "(self, name: str)", Some("${1:object}"), false);
    add(
        "get",
        "(self, instance: object, owner: type{?} = None)",
        Some("${1:object}"),
        false,
    );
    add(
        "set",
        "(self, instance: object, value: ${1:object})",
        None,
        false,
    );
    add("delete", "(self, instance: object)", None, false);
    add("set_name", "(self, owner: type, name: str)", None, false);
    add("copy", "(self)", Some("{Self}"), false);
    add(
        "deepcopy",
        "(self, memo: dict[int, object])",
        Some("{Self}"),
        false,
    );
    dunders
}

/// adds the special methods `class` does not have yet, each as the whole
/// declaration it is written with, the caret left in its body: `__exit__`
/// on a class that has no `__exit__` from itself or anything it inherits
///
/// offered at the start of a statement in the class body (`def_keyword` is
/// `None`), and at the name of a `def` written there, which they complete the
/// rest of, writing `async` before the `def` for an async one. only once a name
/// has been begun, so an empty line is not handed every one of them. the names
/// a signature writes are imported, except in basedpython, which reaches
/// `typing`'s without an import
#[expect(clippy::too_many_arguments)] // every one of them is a distinct input
fn add_dunder_completions(
    model: &SemanticModel<'_>,
    parsed: &ParsedModuleRef,
    class: &ast::StmtClassDef,
    def_keyword: Option<TextRange>,
    cursor: &ContextCursor<'_>,
    source_type: PySourceType,
    capabilities: CompletionCapabilities,
    completions: &mut Completions<'_>,
) {
    if completions.query.will_match_everything() {
        return;
    }
    let env = &model.program_environment();
    let Some(class_type) = class.inferred_type(model) else {
        return;
    };
    let db = completions.db;
    let file = completions.program_file;
    let missing: Vec<Dunder> = dunders()
        .into_iter()
        .filter(|dunder| completions.query.is_match(&dunder.name))
        .filter(|dunder| !class_binds_member(model.db(), env, class_type, &dunder.name))
        .collect();
    if missing.is_empty() {
        return;
    }

    let importer = import_order::importer(db, file, parsed);
    let members = importer.members_in_scope_at(class.into(), class.start());
    let stylist = Stylist::from_tokens(parsed.tokens(db), cursor.source.as_str());
    // the body goes one level in from the line the header is written on. a
    // client that indents each new line as that line adds its indentation itself
    let own_indent = if capabilities.adjusts_indentation {
        ""
    } else {
        leading_indentation(cursor.source.line_str(cursor.offset))
    };
    let body = match (source_type.is_stub(), source_type.is_basedpython()) {
        // a stub's declaration is whole without a body to go on writing
        (true, true) => "$0".to_string(),
        (true, false) => ": ...$0".to_string(),
        (false, _) => format!(":\n{own_indent}{}$0", stylist.indentation().as_str()),
    };
    let version = file.python_version(db);
    // whether `async` is written before the `def` already
    let says_async = def_keyword.is_some_and(|def_keyword| {
        cursor
            .tokens_before
            .iter()
            .rev()
            .skip_while(|token| token.range() != def_keyword)
            .skip(1)
            .filter(|token| !token.kind().is_trivia())
            .take_while(|token| METHOD_MODIFIERS.contains(&&cursor.source[token.range()]))
            .any(|token| &cursor.source[token.range()] == "async")
    });

    for dunder in missing {
        let mut signature = dunder.signature(source_type);
        let mut actions = Vec::new();
        for &name in DUNDER_NAMES {
            let written = format!("{{{name}}}");
            if !signature.contains(&written) {
                continue;
            }
            let spelled = if source_type.is_basedpython()
                && implicit_typing_name(name).is_some()
                && members.find_member(name).is_none()
            {
                name.to_string()
            } else {
                let action = importer.import(
                    ImportRequest::import_from(dunder_name_module(name, version), name),
                    &members,
                );
                let spelled = action.symbol_text().to_string();
                actions.push(action);
                spelled
            };
            signature = signature.replace(&written, &spelled);
        }

        let keyword = if dunder.is_async {
            "async def "
        } else {
            "def "
        };
        let head = match def_keyword {
            Some(_) => format!("{}{signature}", dunder.name),
            None => format!("{keyword}{}{signature}", dunder.name),
        };
        let snippet = format!("{head}{body}");
        let mut builder = Completion::builder(dunder.name.as_str())
            .kind(CompletionKind::Method)
            .label(snippet_as_plain_text(&head))
            .detail("special method")
            .context_specific(true)
            .additional_edits(importer.combined_edits(&actions));
        if let Some(def_keyword) = def_keyword
            && dunder.is_async
            && !says_async
        {
            builder =
                builder.additional_edit(Edit::insertion("async ".to_string(), def_keyword.start()));
        }
        completions.add(if capabilities.snippets {
            builder.snippet(snippet)
        } else {
            builder.insert(snippet_as_plain_text(&snippet))
        });
    }
}

/// python: adds the classes basedpython has a keyword for, `enum`, `dataclass`
/// and `protocol`, each written whole with the imports it needs
///
/// a python file's counterparts of basedpython's `enum class`, `data class` and
/// `protocol`, which a `.py` is not written in. the imports are part of the
/// completion rather than left to an unresolved-reference fix: the class is
/// unusable without them, and a name like `Enum` is one other modules export
/// too, so the fix would ask which. the importer says how each name is written,
/// so a file that already has `import enum` gets `enum.Enum` and no new import,
/// one that has `from enum import Enum` gets `auto` added to it, and a file
/// whose own `Enum` an import would shadow keeps it
fn add_python_class_completions(
    parsed: &ParsedModuleRef,
    source: &SourceText,
    node: AnyNodeRef<'_>,
    cursor: &ContextCursor<'_>,
    source_type: PySourceType,
    capabilities: CompletionCapabilities,
    completions: &mut Completions<'_>,
) {
    // offered for what has been begun, as an import is: every statement start
    // listing three classes would bury what is in scope
    if !matches!(source_type, PySourceType::Python | PySourceType::Ipynb)
        || !cursor.is_at_statement_start()
        || completions.query.will_match_everything()
    {
        return;
    }
    let matching: Vec<_> = PYTHON_CLASS_SNIPPETS
        .iter()
        .filter(|snippet| completions.query.is_match(snippet.name))
        .collect();
    if matching.is_empty() {
        return;
    }

    let importer = import_order::importer(completions.db, completions.program_file, parsed);
    let members = importer.members_in_scope_at(node, node.start());
    let stylist = Stylist::from_tokens(cursor.tokens, source.as_str());
    let indent = stylist.indentation().as_str();
    // the class is written with the file's own line endings, as its import is
    let line_ending = stylist.line_ending().as_str();
    for snippet in matching {
        let actions: Vec<_> = snippet
            .imports
            .iter()
            .map(|&(module, member)| {
                importer.import(ImportRequest::import_from(module, member), &members)
            })
            .collect();
        // placed together, so a file that imports none of them gets a single
        // `from enum import Enum, auto`
        let mut edits = importer.combined_edits(&actions).into_iter();
        let import = edits.next();

        let names: Vec<&str> = actions.iter().map(ImportAction::symbol_text).collect();
        let builder = Completion::builder(snippet.name)
            .kind(CompletionKind::Snippet)
            .label(snippet.name)
            .detail(snippet.detail)
            .documentation(format!(
                "```python\n{}\n```",
                snippet.expand(&names, indent, "\n", false)
            ))
            .import(import)
            .additional_edits(edits);
        completions.add(if capabilities.snippets {
            builder.snippet(snippet.expand(&names, indent, line_ending, true))
        } else {
            builder.insert(snippet.expand(&names, indent, line_ending, false))
        });
    }
}

/// A postfix template: written after an expression's `.`, selecting one
/// rewrites the whole `expr.name` rather than reading as attribute access.
///
/// the set is PyCharm's python one, under its names, less `cast` and `main`,
/// with basedpython's `let` and `var` and python's `match`, `type` and `repr`
/// besides. basedpython's `.await` is not one of these — it is real syntax, and
/// so completes as an ordinary word
#[derive(Clone, Copy)]
enum Postfix {
    Print,
    Not,
    Type,
    Repr,
    Len,
    Str,
    List,
    Set,
    Tuple,
    Dict,
    Isinstance,
    Par,
    Compl,
    Comps,
    Compg,
    Compd,
    Return,
    Raise,
    Yield,
    If,
    Ifn,
    Ifnn,
    While,
    With,
    Let,
    Var,
    For,
    Iter,
    Fore,
    Itere,
    Enum,
    Match,
}

impl Postfix {
    const ALL: &'static [Postfix] = &[
        Postfix::Print,
        Postfix::Not,
        Postfix::Type,
        Postfix::Repr,
        Postfix::Len,
        Postfix::Str,
        Postfix::List,
        Postfix::Set,
        Postfix::Tuple,
        Postfix::Dict,
        Postfix::Isinstance,
        Postfix::Par,
        Postfix::Compl,
        Postfix::Comps,
        Postfix::Compg,
        Postfix::Compd,
        Postfix::Return,
        Postfix::Raise,
        Postfix::Yield,
        Postfix::If,
        Postfix::Ifn,
        Postfix::Ifnn,
        Postfix::While,
        Postfix::With,
        Postfix::Let,
        Postfix::Var,
        Postfix::For,
        Postfix::Iter,
        Postfix::Fore,
        Postfix::Itere,
        Postfix::Enum,
        Postfix::Match,
    ];

    const fn name(self) -> &'static str {
        match self {
            Postfix::Print => "print",
            Postfix::Not => "not",
            Postfix::Type => "type",
            Postfix::Repr => "repr",
            Postfix::Len => "len",
            Postfix::Str => "str",
            Postfix::List => "list",
            Postfix::Set => "set",
            Postfix::Tuple => "tuple",
            Postfix::Dict => "dict",
            Postfix::Isinstance => "isinstance",
            Postfix::Par => "par",
            Postfix::Compl => "compl",
            Postfix::Comps => "comps",
            Postfix::Compg => "compg",
            Postfix::Compd => "compd",
            Postfix::Return => "return",
            Postfix::Raise => "raise",
            Postfix::Yield => "yield",
            Postfix::If => "if",
            Postfix::Ifn => "ifn",
            Postfix::Ifnn => "ifnn",
            Postfix::While => "while",
            Postfix::With => "with",
            Postfix::Let => "let",
            Postfix::Var => "var",
            Postfix::For => "for",
            Postfix::Iter => "iter",
            Postfix::Fore => "fore",
            Postfix::Itere => "itere",
            Postfix::Enum => "enum",
            Postfix::Match => "match",
        }
    }

    /// Whether the rewrite is a statement, and so is only offered where the
    /// expression is the whole statement.
    const fn is_statement(self) -> bool {
        matches!(
            self,
            Postfix::Return
                | Postfix::Raise
                | Postfix::Yield
                | Postfix::If
                | Postfix::Ifn
                | Postfix::Ifnn
                | Postfix::While
                | Postfix::With
                | Postfix::Let
                | Postfix::Var
                | Postfix::For
                | Postfix::Iter
                | Postfix::Fore
                | Postfix::Itere
                | Postfix::Enum
                | Postfix::Match
        )
    }

    /// Whether the rewrite spells basedpython-only syntax. The rest are valid
    /// python, and are offered in a `.py` file too.
    const fn is_basedpython(self) -> bool {
        matches!(self, Postfix::Let | Postfix::Var)
    }

    /// what the rewrite puts the expression to, which a template is not offered
    /// for an expression known not to support
    const fn needs(self) -> Option<ValueUse> {
        match self {
            Postfix::For
            | Postfix::Iter
            | Postfix::Fore
            | Postfix::Itere
            | Postfix::Enum
            | Postfix::Compl
            | Postfix::Comps
            | Postfix::Compg
            | Postfix::Compd => Some(ValueUse::Iterate),
            Postfix::Len => Some(ValueUse::Measure),
            Postfix::With => Some(ValueUse::Enter),
            Postfix::Ifn | Postfix::Ifnn => Some(ValueUse::TestForNone),
            _ => None,
        }
    }

    /// Whether the rewrite leaves somewhere for the cursor to go — a name to
    /// fill in, or a suite to write.
    const fn has_tab_stops(self) -> bool {
        matches!(
            self,
            Postfix::Isinstance
                | Postfix::Compl
                | Postfix::Comps
                | Postfix::Compg
                | Postfix::Compd
                | Postfix::If
                | Postfix::Ifn
                | Postfix::Ifnn
                | Postfix::While
                | Postfix::With
                | Postfix::Let
                | Postfix::Var
                | Postfix::For
                | Postfix::Iter
                | Postfix::Fore
                | Postfix::Itere
                | Postfix::Enum
                | Postfix::Match
        )
    }

    const fn documentation(self) -> &'static str {
        match self {
            Postfix::Print => "print the expression",
            Postfix::Not => "negate the expression",
            Postfix::Type => "the expression's runtime type",
            Postfix::Repr => "the expression's `repr`",
            Postfix::Len => "the expression's length",
            Postfix::Str => "the expression as a `str`",
            Postfix::List => "collect the expression into a `list`",
            Postfix::Set => "collect the expression into a `set`",
            Postfix::Tuple => "collect the expression into a `tuple`",
            Postfix::Dict => "make a `dict` of the expression",
            Postfix::Isinstance => "test the expression's class",
            Postfix::Par => "wrap the expression in parentheses",
            Postfix::Compl => "a list comprehension over the expression",
            Postfix::Comps => "a set comprehension over the expression",
            Postfix::Compg => "a generator expression over the expression",
            Postfix::Compd => "a dict comprehension over the expression",
            Postfix::Return => "return the expression",
            Postfix::Raise => "raise the expression",
            Postfix::Yield => "yield the expression",
            Postfix::If => "branch on the expression",
            Postfix::Ifn => "branch on the expression being `None`",
            Postfix::Ifnn => "branch on the expression not being `None`",
            Postfix::While => "loop while the expression holds",
            Postfix::With => "enter the expression as a context manager",
            Postfix::Let => "bind the expression to a `let`",
            Postfix::Var => "bind the expression to a `var`",
            Postfix::For | Postfix::Iter => "loop over the expression",
            Postfix::Fore | Postfix::Itere | Postfix::Enum => {
                "loop over the expression with each element's index"
            }
            Postfix::Match => "match on the expression",
        }
    }

    /// The text this rewrites `expr` into.
    ///
    /// `indent` is the indentation a line the rewrite opens takes. Tab stops
    /// are only written when the client takes snippets; otherwise they
    /// collapse to their default text.
    fn expand(self, expr: &str, indent: &str, snippets: bool) -> String {
        let expr = if snippets {
            escape_snippet(expr)
        } else {
            expr.to_string()
        };
        let stop = |number: u32, text: &str| {
            if snippets {
                format!("${{{number}:{text}}}")
            } else {
                text.to_string()
            }
        };
        // the same stop again, which a snippet mirrors as its first is typed
        let again = |number: u32, text: &str| {
            if snippets {
                format!("${number}")
            } else {
                text.to_string()
            }
        };
        let end = if snippets { "$0" } else { "" };
        match self {
            Postfix::Print => format!("print({expr})"),
            Postfix::Not => format!("not {expr}"),
            Postfix::Type => format!("type({expr})"),
            Postfix::Repr => format!("repr({expr})"),
            Postfix::Len => format!("len({expr})"),
            Postfix::Str => format!("str({expr})"),
            Postfix::List => format!("list({expr})"),
            Postfix::Set => format!("set({expr})"),
            Postfix::Tuple => format!("tuple({expr})"),
            Postfix::Dict => format!("dict({expr})"),
            Postfix::Isinstance => format!("isinstance({expr}, {}){end}", stop(1, "object")),
            Postfix::Par => format!("({expr})"),
            Postfix::Compl => format!(
                "[{} for {} in {expr}]{end}",
                stop(1, "item"),
                again(1, "item")
            ),
            Postfix::Comps => format!(
                "{{{} for {} in {expr}}}{end}",
                stop(1, "item"),
                again(1, "item")
            ),
            Postfix::Compg => format!(
                "({} for {} in {expr}){end}",
                stop(1, "item"),
                again(1, "item")
            ),
            Postfix::Compd => format!(
                "{{{}: {} for {} in {expr}}}{end}",
                stop(1, "item"),
                again(1, "item"),
                again(1, "item")
            ),
            Postfix::Return => format!("return {expr}"),
            Postfix::Raise => format!("raise {expr}"),
            Postfix::Yield => format!("yield {expr}"),
            Postfix::If => format!("if {expr}:\n{indent}{end}"),
            Postfix::Ifn => format!("if {expr} is None:\n{indent}{end}"),
            Postfix::Ifnn => format!("if {expr} is not None:\n{indent}{end}"),
            Postfix::While => format!("while {expr}:\n{indent}{end}"),
            Postfix::With => format!("with {expr} as {}:\n{indent}{end}", stop(1, "name")),
            Postfix::Let => format!("let {} = {expr}{end}", stop(1, "name")),
            Postfix::Var => format!("var {} = {expr}{end}", stop(1, "name")),
            Postfix::For | Postfix::Iter => {
                format!("for {} in {expr}:\n{indent}{end}", stop(1, "item"))
            }
            Postfix::Fore | Postfix::Itere | Postfix::Enum => format!(
                "for {}, {} in enumerate({expr}):\n{indent}{end}",
                stop(1, "index"),
                stop(2, "item")
            ),
            Postfix::Match => format!("match {expr}:\n{indent}case {end}"),
        }
    }
}

/// Escapes the characters [snippet syntax] gives a meaning to, so an
/// expression spliced into a snippet reads as itself.
///
/// [snippet syntax]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#snippet_syntax
fn escape_snippet(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '\\' | '$' | '}') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// The indentation of the line `offset` sits on, when the line opens with it.
///
/// A statement written after something else on its line (`if a: x.print`) has
/// no indentation of its own to continue from.
fn line_indentation(source: &str, offset: TextSize) -> &str {
    let start = source[..offset.to_usize()]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let before = &source[start..offset.to_usize()];
    if before.trim().is_empty() { before } else { "" }
}

/// Adds the postfix constructs written after an expression's `.`.
///
/// `.await` is real basedpython syntax, so it completes as an ordinary word.
/// A [`Postfix`] template is not: selecting `.print` rewrites the whole
/// `x.print` into `print(x)`, which is why each spells out the range it
/// replaces and the text that range will read as.
#[expect(clippy::too_many_arguments)] // every one of them is a distinct input
fn add_postfix_completions<'db>(
    expr: &ast::ExprAttribute,
    cursor: &ContextCursor<'_>,
    model: &SemanticModel<'db>,
    source_type: PySourceType,
    source: &SourceText,
    capabilities: CompletionCapabilities,
    templates: bool,
    completions: &mut Completions<'db>,
) {
    let env = &model.program_environment();
    // a postfix construct applies to the whole receiver, where `?.` reads through the receiver
    // that is present, so a rewrite of `x?.` would drop the `?`
    if expr.optional
        || expr.ctx.is_store()
        || expr.ctx.is_del()
        || cursor.is_in_type_expression(model)
    {
        return;
    }

    // basedpython's postfix `await`, which is written rather than rewritten
    if source_type.is_basedpython()
        && cursor.is_in_async_function()
        // an expression whose type cannot be read says nothing either way, and
        // a half-written line often has one
        && expr
            .value
            .inferred_type(model)
            .is_none_or(|ty| is_awaitable(model.db(), env, ty))
    {
        completions.add(
            CompletionBuilder::keyword("await")
                .documentation("await the expression, as a postfix operator"),
        );
    }

    // the templates can be switched off, while `.await` is syntax and stays
    let value = expr.value.range();
    if !templates || value.is_empty() {
        return;
    }
    let Some(text) = source.get(value.start().to_usize()..value.end().to_usize()) else {
        return;
    };
    // the client's own idea of the word under the cursor is the attribute
    // alone, but a rewrite consumes the expression it is written on as well
    let replace = TextRange::new(value.start(), expr.range().end().max(cursor.offset));
    // a statement-shaped rewrite needs a line of its own to continue onto, indented a level past
    // the statement's own. a client that indents each new line as the line the completion is
    // accepted on adds the statement's own indentation itself
    let indent = cursor.statement_expression(expr).map(|statement| {
        let own = if capabilities.adjusts_indentation {
            ""
        } else {
            line_indentation(source.as_str(), statement.start())
        };
        let stylist = Stylist::from_tokens(cursor.tokens, source.as_str());
        format!("{own}{}", stylist.indentation().as_str())
    });

    // an expression whose type cannot be read could be anything, and is offered every template
    let ty = expr.value.inferred_type(model);
    for &postfix in Postfix::ALL {
        if postfix.is_basedpython() && !source_type.is_basedpython() {
            continue;
        }
        if let (Some(ty), Some(use_)) = (ty, postfix.needs())
            && !value_supports(model.db(), env, ty, use_)
        {
            continue;
        }
        let indent = match (postfix.is_statement(), indent.as_deref()) {
            (true, None) => continue,
            (true, Some(indent)) => indent,
            (false, _) => "",
        };
        let snippets = capabilities.snippets && postfix.has_tab_stops();
        let insert = postfix.expand(text, indent, snippets);
        // the label is the template's name, as an editor lists a postfix template, rather than
        // the text it writes, which would otherwise stand in for it
        let builder = Completion::builder(postfix.name())
            .label(postfix.name())
            .kind(CompletionKind::Snippet)
            .replace(replace)
            .filter_text(format!("{text}.{}", postfix.name()))
            .detail("postfix")
            .documentation(postfix.documentation());
        completions.add(if snippets {
            builder.snippet(insert)
        } else {
            builder.insert(insert)
        });
    }
}

/// completions for the clauses of an f-string format spec
///
/// returns `None` when the cursor is not in a spec — including when it is in a
/// replacement field *inside* one, where ordinary expression completions are
/// what is wanted
fn format_spec_completions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    model: &SemanticModel<'db>,
    source: &str,
    cursor: &ContextCursor<'_>,
) -> Option<Completions<'db>> {
    // the innermost replacement field around the cursor. a cursor inside a
    // field *nested in* a spec finds that inner field, which has no spec of
    // its own, so ordinary expression completions are what it gets
    let field = cursor
        .covering_node
        .ancestors()
        .find_map(|node| match node {
            AnyNodeRef::InterpolatedElement(field) => Some(field),
            _ => None,
        })?;
    let spec = field.format_spec.as_deref()?;
    // everything before the spec is the field's expression
    if !spec.range().contains_inclusive(cursor.offset) {
        return None;
    }

    let text = source.get(spec.range().start().to_usize()..spec.range().end().to_usize())?;
    let written = cursor.offset.checked_sub(spec.range().start())?.to_usize();
    let language = field
        .expression
        .inferred_type(model)
        .and_then(|ty| spec_language(db, env, ty));

    let mut completions =
        Completions::new(db, file, CollectionContext::none(), UserQuery::fuzzy(None));
    let mut offer = |insert: String, summary: &str, documentation: String| {
        completions.add_skip_query(
            Completion::builder(insert)
                // every clause is one of a fixed set of spellings, so they all
                // get the same icon — a list where only some entries carry one
                // reads as though the rest were a different kind of thing
                .kind(CompletionKind::EnumMember)
                // punctuation on its own says nothing, so the list carries the
                // summary where a typed completion would show its type
                .detail(summary)
                .documentation(documentation)
                .context_specific(true),
        );
    };
    // a strftime directive can appear anywhere in the spec, so unlike the
    // mini-language there is no ordering to narrow the offer by
    if language == Some(SpecLanguage::Strftime) {
        for (code, documentation) in strftime::completions() {
            offer(format!("%{code}"), documentation, documentation.to_string());
        }
        return Some(completions);
    }
    let target = match language {
        Some(SpecLanguage::MiniLanguage(target)) => Some(target),
        _ => None,
    };
    for component in remaining_spec_components(text.get(..written).unwrap_or(text)) {
        for choice in component.choices(target) {
            let documentation = choice.documentation();
            offer(choice.insert, choice.summary, documentation);
        }
    }
    Some(completions)
}

/// the clauses that may still be written, given the text before the cursor
///
/// the mini-language is strictly ordered, so a spec that already has a width
/// can only take a grouping, a precision or a presentation type
fn remaining_spec_components(before: &str) -> Vec<FormatSpecComponent> {
    let last_written = |text: &str| match FormatSpec::parse_spanned(text) {
        Ok((FormatSpec::Static(_), spans)) => {
            Some(spans.iter().map(|(component, _)| component).last())
        }
        // a nested replacement field, which says nothing statically
        Ok(_) => Some(None),
        Err(_) => None,
    };
    // a precision that has its point but not yet its digits does not parse, so
    // it is completed before being read; anything else that fails to parse
    // says nothing about what is still to come, and rules nothing out
    let written = last_written(before)
        .or_else(|| last_written(&format!("{before}0")))
        .flatten();
    FormatSpecComponent::ALL
        .into_iter()
        // the fill is only recognised by the align that follows it, so there is
        // nothing to suggest for it, and the conversion is not part of the spec
        .filter(|component| {
            !matches!(
                component,
                FormatSpecComponent::Fill | FormatSpecComponent::Conversion
            )
        })
        .filter(|component| match written {
            Some(written) => position_of(*component) > position_of(written),
            None => true,
        })
        .collect()
}

fn position_of(component: FormatSpecComponent) -> usize {
    FormatSpecComponent::ALL
        .into_iter()
        .position(|candidate| candidate == component)
        .unwrap_or(0)
}

/// completions for a name being typed inside a plain string's braces
///
/// `"hello {na"` is only text to python, so the `na` in it names nothing and
/// nothing is offered for it today. but the braces say what the user is
/// reaching for, so the names in scope are offered, and taking one writes the
/// `f` that makes the string an f-string along with the brace that closes the
/// replacement field:
///
/// ```python
/// name = "john"
/// f"hello {name}"
/// ```
///
/// `None` when the string says nothing about a field, and also when it says
/// so but nothing in scope matches what has been typed. the string is then
/// still an ordinary string to everything that reads one, so the completions
/// it would otherwise offer — a django name, an expected literal — are the
/// ones the user gets
fn string_field_completions<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    file: ProgramFile<'db>,
    model: &SemanticModel<'db>,
    source: &str,
    cursor: &ContextCursor<'_>,
) -> Option<Completions<'db>> {
    let string = cursor.enclosing_plain_string_literal_expr()?;
    // the text is checked first because it rejects most cursors outright, and
    // it costs nothing next to the semantic question below
    let field = StringField::being_typed(source, cursor, string)?;
    if !can_become_an_fstring(model, cursor, string) {
        return None;
    }

    let mut completions = Completions::new(
        db,
        file,
        CollectionContext::none(),
        UserQuery::fuzzy(Some(&source[field.typed])),
    );
    // the brace the user has yet to write. one they already wrote is left
    // alone, so completing into `{na}` doesn't leave `{name}}`
    let closing = if field.closed { "" } else { "}" };
    for semantic in model.scoped_completions(string.into()) {
        let name = semantic.name.clone();
        let module_dependency_kind = if semantic.builtin {
            ModuleDependencyKind::Builtin
        } else {
            ModuleDependencyKind::Current
        };
        completions.add(
            CompletionBuilder::from_semantic_completion(db, env, semantic)
                .label(name.clone())
                .insert(compact_str::format_compact!("{name}{closing}"))
                .replace(field.replace)
                .additional_edit(Edit::insertion("f".to_string(), field.prefix_at))
                .module_dependency_kind(module_dependency_kind),
        );
    }
    if completions.is_empty() {
        return None;
    }
    Some(completions)
}

/// a replacement field the user is part way through writing inside a plain
/// string
struct StringField {
    /// where an `f` goes to make the string holding the field an f-string
    ///
    /// this is the start of the one part the cursor is in: only that part of
    /// an implicitly concatenated string needs the prefix
    prefix_at: TextSize,
    /// the name written so far, between the brace and the cursor
    typed: TextRange,
    /// the name the completion stands in for, which runs past the cursor when
    /// the user went back to correct one they had already written
    replace: TextRange,
    /// whether a brace already closes the field
    closed: bool,
}

impl StringField {
    /// looks for the field the cursor sits in the middle of writing
    ///
    /// `None` when the cursor is somewhere in the string that says nothing
    /// about a field: ordinary text, a brace pair that is already closed, or a
    /// `{{` that spells one literal brace the moment the string becomes an
    /// f-string
    fn being_typed(
        source: &str,
        cursor: &ContextCursor<'_>,
        string: &ast::ExprStringLiteral,
    ) -> Option<StringField> {
        let part = string
            .value
            .iter()
            .find(|part| part.content_range().contains_inclusive(cursor.offset))?;
        // `u` and `f` cannot both prefix one string
        if part.flags.prefix().is_unicode() {
            return None;
        }
        let content = part.content_range();
        let before = source.get(content.start().to_usize()..cursor.offset.to_usize())?;
        let open = before.rfind('{')?;
        // a field the user has already closed
        if before[open + 1..].contains('}') {
            return None;
        }
        // braces pair up into escapes from the left, so the brace that opens a
        // field is the last of a run of odd length. an even run is all escapes,
        // and spells literal braces the user wants left as they are
        let braces = before[..=open].bytes().rev().take_while(|b| *b == b'{');
        if braces.count() % 2 == 0 {
            return None;
        }
        let typed = &before[open + 1..];
        if !is_name_prefix(typed) {
            return None;
        }
        // the rest of a name the user went back into the middle of. it belongs
        // to the field, so the completion stands in for it rather than pushing
        // it along
        let after = source.get(cursor.offset.to_usize()..content.end().to_usize())?;
        let trailing = after
            .find(|c: char| !is_identifier_continuation(c))
            .unwrap_or(after.len());
        Some(StringField {
            prefix_at: part.start(),
            typed: TextRange::new(cursor.offset - TextSize::of(typed), cursor.offset),
            replace: TextRange::new(
                cursor.offset - TextSize::of(typed),
                cursor.offset + TextSize::try_from(trailing).ok()?,
            ),
            closed: after[trailing..].starts_with('}'),
        })
    }
}

/// whether the string the cursor sits in could be an f-string instead
///
/// python reads a string in some positions for something other than the text
/// it holds, and an f-string is not read that way. a docstring stops being a
/// docstring, a `case` pattern and a type expression stop being valid, and a
/// `str.format` template already spells its fields for `format` to fill in
/// later
fn can_become_an_fstring(
    model: &SemanticModel<'_>,
    cursor: &ContextCursor<'_>,
    string: &ast::ExprStringLiteral,
) -> bool {
    !is_docstring(cursor, string)
        && !is_match_pattern(cursor)
        && !is_format_template(cursor)
        && !cursor.is_in_type_expression(model)
}

/// whether the string under the cursor is the docstring of what encloses it
///
/// the string has to be the whole of the first statement, not merely somewhere
/// inside it: `print("hi")` opening a body is not a docstring
fn is_docstring(cursor: &ContextCursor<'_>, string: &ast::ExprStringLiteral) -> bool {
    let mut ancestors = ancestors_above_string(cursor);
    let Some(AnyNodeRef::StmtExpr(statement)) = ancestors.next() else {
        return false;
    };
    if statement.value.range() != string.range() {
        return false;
    }
    let body = match ancestors.next() {
        Some(AnyNodeRef::StmtFunctionDef(function)) => &function.body,
        Some(AnyNodeRef::StmtClassDef(class)) => &class.body,
        Some(AnyNodeRef::ModModule(module)) => &module.body,
        _ => return false,
    };
    body.first()
        .is_some_and(|first| first.range() == statement.range())
}

/// whether the string under the cursor is part of a `case` pattern
///
/// a pattern may only match a literal, so an f-string there is a syntax error
/// python raises and ty does not yet report
fn is_match_pattern(cursor: &ContextCursor<'_>) -> bool {
    ancestors_above_string(cursor)
        .take_while(|node| !node.is_statement())
        .any(AnyNodeRef::is_pattern)
}

/// whether the string under the cursor is a template `str.format` fills in
fn is_format_template(cursor: &ContextCursor<'_>) -> bool {
    matches!(
        ancestors_above_string(cursor).next(),
        Some(AnyNodeRef::ExprAttribute(attribute))
            if matches!(attribute.attr.as_str(), "format" | "format_map")
    )
}

/// the nodes enclosing the string the cursor is in, nearest first
fn ancestors_above_string<'m>(cursor: &ContextCursor<'m>) -> impl Iterator<Item = AnyNodeRef<'m>> {
    cursor
        .covering_node
        .ancestors()
        .skip_while(|node| !matches!(node, AnyNodeRef::ExprStringLiteral(_)))
        .skip(1)
}

/// whether `text` could be the start of a name
///
/// this is the text between the brace and the cursor, so it is a name only
/// part written: `na` on the way to `name`, and empty the moment the brace
/// itself is typed
fn is_name_prefix(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    is_identifier_start(first) && chars.all(is_identifier_continuation)
}

/// the fixtures pytest may fill the parameter `slot` of `function` from, a
/// test's or a fixture's, less the names its other parameters already take
fn add_fixture_parameter_completions<'db>(
    db: &'db dyn Db,
    model: &SemanticModel<'db>,
    function: &ast::StmtFunctionDef,
    slot: ParameterSlot,
    completions: &mut Completions<'db>,
) {
    let taken: FxHashSet<&str> = function
        .parameters
        .iter()
        .map(ast::AnyParameterRef::name)
        .filter(|name| slot != ParameterSlot::Named(name.range))
        .map(ast::Identifier::as_str)
        .collect();
    // a name the query leaves out is not looked up
    let fixtures = fixture_parameter_completions(db, function.definition(model), slot, |name| {
        !taken.contains(name) && completions.query.is_match(name)
    });
    add_fixture_completions(db, fixtures, completions);
}

/// `fixtures`, each with the type a parameter it fills is given and the
/// fixture's docstring
fn add_fixture_completions<'db>(
    db: &'db dyn Db,
    fixtures: Vec<FixtureCompletion<'db>>,
    completions: &mut Completions<'db>,
) {
    for fixture in fixtures {
        let documentation = fixture.fixture.and_then(|definition| {
            Definitions::new(vec![ResolvedDefinition::Definition(definition)]).docstring(db)
        });
        completions.add(
            Completion::builder(fixture.name.as_str())
                .ty(fixture.ty)
                .kind(CompletionKind::Variable)
                .context_specific(true)
                .docstring(documentation),
        );
    }
}

/// adds the settings django gives a default that the module doesn't bind yet and that, written at
/// the cursor, would be a global the settings module takes, which django copies off it
fn add_django_setting_completions<'db>(
    model: &SemanticModel<'db>,
    writes: &django_settings::SettingsWrites,
    in_scope: &FxHashSet<CompactString>,
    completions: &mut Completions<'db>,
) {
    let db = model.db();
    for name in django_settings::default_setting_names(model) {
        if in_scope.contains(name.as_str())
            || !completions.query.is_match(name.as_str())
            || !writes.reach(db, &name)
        {
            continue;
        }
        let mut builder = Completion::builder(name.as_str())
            .kind(CompletionKind::Constant)
            .detail("django setting")
            .context_specific(true);
        if let Some(summary) =
            django_settings::setting_summary(db, model.program_file().as_importing_file(db), &name)
        {
            builder = builder.documentation(setting_facts(summary));
        }
        completions.add(builder);
    }
}

/// Adds the django names the string literal under the cursor could be spelling.
///
/// A template name and a url name are ordinary strings to python, so only the
/// literal's position tells them apart from any other. Nothing is looked up
/// unless that position is one django reads a name from.
fn add_django_name_completions<'db>(
    db: &'db dyn Db,
    cursor: &ContextCursor<'_>,
    completions: &mut Completions<'db>,
) {
    for candidate in django_string_completions(db, cursor.covering_node.ancestors()) {
        completions.add_skip_query(
            Completion::builder(candidate.name)
                .kind(candidate.kind)
                .replace(candidate.range)
                .context_specific(true),
        );
    }
}

fn add_string_literal_completions<'db>(
    model: &SemanticModel<'db>,
    string_expr: &ast::ExprStringLiteral,
    subscript: Option<&ast::ExprSubscript>,
    quote_style: Option<Quote>,
    completions: &mut Completions<'db>,
) {
    fn force_escape_quote(body: &str, quote: Quote) -> String {
        let quote_char = quote.as_char();
        let mut escaped = String::with_capacity(body.len());
        let mut consecutive_backslashes = 0usize;

        for ch in body.chars() {
            if ch == '\\' {
                consecutive_backslashes += 1;
                escaped.push(ch);
                continue;
            }

            if ch == quote_char && consecutive_backslashes.is_multiple_of(2) {
                escaped.push('\\');
            }
            consecutive_backslashes = 0;
            escaped.push(ch);
        }

        escaped
    }

    // When we insert a completion for a string literal, we need to make sure
    // to properly escape any special characters in the completion value and
    // to use the appropriate quote style.
    fn escape_for_quote(value: &str, quote: Quote) -> Option<String> {
        let escaped = UnicodeEscape::with_preferred_quote(value, quote);
        let mut out = String::new();
        escaped.write_body(&mut out).ok()?;
        Some(force_escape_quote(&out, quote))
    }

    let candidates = model.expected_string_literal_completions(string_expr, subscript);
    if candidates.is_empty() {
        return;
    }

    let quote_style = quote_style.unwrap_or(Quote::Double);
    for candidate in candidates {
        let Some(insert) = escape_for_quote(&candidate.value, quote_style) else {
            continue;
        };
        if !completions.query.is_match(&insert) {
            continue;
        }
        completions.add_skip_query(
            Completion::builder(candidate.value.as_str())
                .insert(insert)
                .ty(candidate.ty)
                .context_specific(true),
        );
    }
}

enum AutoImportTargets<'a, 'db> {
    /// basedpython: a module's member is imported in `style`
    Completions(&'a mut Completions<'db>, AutoImportStyle),
    /// Rank imports and qualifications independently, but share the symbol search and scope.
    QuickFixes {
        imports: &'a mut Completions<'db>,
        qualifications: &'a mut Completions<'db>,
    },
}

/// Find importable symbols once, even when a quick fix needs both import styles.
fn add_unimported_completions<'db, 'ast>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    importer: &Importer<'ast>,
    members: &MembersInScope<'ast>,
    // basedpython: whether a type is being written here, which is where some of
    // the names that need no import mean what they do
    in_type_expression: bool,
    mut targets: AutoImportTargets<'_, 'db>,
) {
    let query = match &targets {
        AutoImportTargets::Completions(completions, _) => &completions.query,
        AutoImportTargets::QuickFixes { imports, .. } => &imports.query,
    };
    let symbols = all_symbols(db, file, &query.pattern);
    if symbols.is_empty() {
        return;
    }
    let typed = query.exact.clone();

    let source_file = file.file(db);
    let importing_file = ImportingFile::File(source_file, file.resolver_environment(db));
    let model = SemanticModel::new(db, file);

    for symbol in symbols {
        if symbol.file() == source_file || symbol.module().is_known(db, KnownModule::Builtins) {
            continue;
        }

        let module_name = symbol.module().name(db);
        let module = module_name.as_str();
        let member = symbol.name_in_file();
        let name = member.unwrap_or(module);

        // basedpython: a name the file has not imported is one the user is
        // recalling by how it begins, so the letters typed have to start where a
        // word of it does. `ret` offers `return` and `reveal_type` but not the
        // import of `secrets` or `urlretrieve`, which only contain the letters in
        // order, and which would otherwise crowd out the names in scope
        if let Some(typed) = typed.as_deref()
            && !matches_from_a_word_start(typed, name)
        {
            continue;
        }

        // basedpython: nor an import of what the file already has without one.
        // `Mapping` names `typing.Mapping` bare, and `typing_extensions` and
        // `collections.abc` re-export that very class, so each of those imports
        // is a second spelling of a completion the list already carries.
        if model.import_is_implicitly_available(name, symbol.file(), in_type_expression) {
            continue;
        }

        let add = |target: &mut Completions<'db>, request: Option<ImportRequest<'_>>| {
            let request = request.unwrap_or(ImportRequest::module(module));
            // Don't suggest symbols that are already imported.
            if members.satisfies(db, importing_file, &request) {
                return;
            }

            let action = importer.import(request, members);
            // We use `add_skip_query` because `all_symbols` has already matched the query.
            target.add_skip_query(
                Completion::builder(name)
                    .qualified(symbol.qualified())
                    .insert(action.symbol_text())
                    .kind(symbol.kind().to_completion_kind())
                    .module_name(module_name)
                    .import(action.import().cloned())
                    .deprecated(symbol.deprecated())
                    .type_check_only(is_type_check_only_module(db, file, symbol.module()))
                    .module_dependency_kind(ModuleDependencyKind::from_module(
                        db,
                        source_file,
                        symbol.module(),
                    )),
            );
        };
        let from_import = member.map(|name| ImportRequest::import_from(module, name));
        match &mut targets {
            AutoImportTargets::Completions(completions, style) => {
                let request = match style {
                    AutoImportStyle::FromImport => from_import,
                    AutoImportStyle::ModuleImport => {
                        member.map(|name| ImportRequest::import(module, name))
                    }
                };
                add(completions, request);
            }
            AutoImportTargets::QuickFixes {
                imports,
                qualifications,
            } => {
                add(imports, from_import.map(ImportRequest::force));
                add(
                    qualifications,
                    member.map(|name| ImportRequest::import(module, name).force()),
                );
            }
        }
    }
}

/// whether `typed` matches `name` from the start of one of its words, ignoring case: its first
/// letter is where a word of `name` starts, and the rest of `typed` follows in order. `rt`
/// matches `reveal_type` and `NoReturn` but not `secrets`
///
/// a word starts at the start of `name` and after a character that is not a letter or a digit,
/// as `_` and `.` are. within a run of letters and digits, a word starts at an upper-case letter
/// after a lower-case one (`NoReturn`'s `R`), at the last of a run of upper-case letters when a
/// lower-case one follows it (`HTTPServer`'s `S`), and at a letter after a digit (`md5sum`'s
/// `s`)
fn matches_from_a_word_start(typed: &str, name: &str) -> bool {
    let mut typed = typed.chars();
    let Some(first) = typed.next() else {
        return true;
    };
    let rest: Vec<char> = typed.collect();
    let chars: Vec<char> = name.chars().collect();
    (0..chars.len()).any(|start| {
        if !is_word_start(&chars, start) || !chars[start].to_lowercase().eq(first.to_lowercase()) {
            return false;
        }
        let mut remaining = chars[start + 1..].iter();
        rest.iter().all(|wanted| {
            remaining.any(|candidate| candidate.to_lowercase().eq(wanted.to_lowercase()))
        })
    })
}

/// whether a word of `chars` starts at `index`, as [`matches_from_a_word_start`] splits words
fn is_word_start(chars: &[char], index: usize) -> bool {
    let current = chars[index];
    let Some(&previous) = index
        .checked_sub(1)
        .and_then(|previous| chars.get(previous))
    else {
        return true;
    };
    if !previous.is_alphanumeric() {
        return true;
    }
    if previous.is_numeric() {
        return current.is_alphabetic();
    }
    if !current.is_uppercase() {
        return false;
    }
    previous.is_lowercase()
        || (previous.is_uppercase() && chars.get(index + 1).is_some_and(|next| next.is_lowercase()))
}

/// The aliases the user could be part-way through writing.
///
/// An alias is only ever offered as something to import, so this answers with nothing where
/// auto-import would also answer with nothing: for a query that matches everything, the aliases
/// would be twenty names nobody asked for.
fn matching_aliases<'db>(db: &'db dyn Db, query: &UserQuery) -> Vec<(&'db str, ModuleName)> {
    if query.will_match_everything() {
        return Vec::new();
    }
    common_aliases::all(db)
        .filter(|(alias, _)| query.is_match(alias))
        .filter_map(|(alias, module)| Some((alias, ModuleName::new(module)?)))
        .collect()
}

/// Adds a completion for each name that is an alias of a module the project has.
///
/// Accepting one writes the `import numpy as np` that binds the name, so this is the same offer
/// auto-import makes for a symbol, for the module a name conventionally stands for.
fn add_alias_completions<'db, 'ast>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    importer: &Importer<'ast>,
    members: &MembersInScope<'ast>,
    aliases: &[(&str, ModuleName)],
    in_scope: &FxHashSet<CompactString>,
    completions: &mut Completions<'db>,
) {
    let model = SemanticModel::new(db, file);
    // a name the scope already carries is not free for an alias to take, whether it is a local,
    // an import, or a builtin
    let aliases = aliases
        .iter()
        .filter(|(alias, _)| !in_scope.contains(*alias))
        .filter_map(|(alias, module_name)| Some((*alias, model.resolve_module_name(module_name)?)));

    for (alias, module) in aliases {
        let module_name = module.name(db);
        let import_action = importer.import(
            ImportRequest::module_as(module_name.as_str(), alias),
            members,
        );
        // N.B. `matching_aliases` already took the query into account.
        completions.add_skip_query(
            Completion::builder(alias)
                .kind(CompletionKind::Module)
                .insert(import_action.symbol_text())
                .qualified(module_name.as_str())
                .module_name(module_name)
                .import(import_action.import().cloned())
                .module_dependency_kind(ModuleDependencyKind::from_module(
                    db,
                    file.file(db),
                    module,
                )),
        );
    }
}

/// Adds the members of the module an unbound `np.` names.
///
/// `np` means numpy in a file that never imported it just as surely as in one that did, so this
/// offers what an `import numpy as np` would have made available, and carries that import along
/// with whatever the user accepts.
fn add_aliased_module_completions<'db, 'ast>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    model: &SemanticModel<'db>,
    importer: &Importer<'ast>,
    members: &MembersInScope<'ast>,
    expr: &ast::ExprAttribute,
    completions: &mut Completions<'db>,
) {
    let ast::Expr::Name(name) = &*expr.value else {
        return;
    };
    let Some(module_name) = common_aliases::module_of(db, &name.id) else {
        return;
    };
    // a name that already means something is not standing in for a module, whatever it is spelled
    // like. an unbound one infers as `Unknown`, which is also what a binding of unknown type
    // infers as, so the scope is asked about that case below
    if expr
        .value
        .inferred_type(model)
        .is_some_and(|ty| !ty.is_unknown())
    {
        return;
    }
    let Some(module) = model.resolve_module_name(&module_name) else {
        return;
    };

    if members.find_member(&name.id).is_some() {
        return;
    }

    let import_action = importer.import(
        ImportRequest::module_as(module_name.as_str(), &name.id),
        members,
    );
    let Some(import) = import_action.import() else {
        return;
    };
    let env = model.program_environment();
    let module_dependency_kind = ModuleDependencyKind::from_module(db, file.file(db), module);
    for semantic_completion in model.module_completions(&module_name) {
        completions.add(
            CompletionBuilder::from_semantic_completion(db, &env, semantic_completion)
                .module_name(module.name(db))
                .import(import.clone())
                .module_dependency_kind(module_dependency_kind),
        );
    }
}

/// Adds the members of what an unimported dotted name would have named.
///
/// `Asdf.n` in a file that never imported `Asdf` still names the class an import would bind, so
/// this offers that class's members, and carries the `from mod import Asdf` along with whatever
/// the user accepts. The same goes for a whole module: `mod.A` offers what `import mod` reaches.
fn add_unimported_attribute_completions<'db, 'ast>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    model: &SemanticModel<'db>,
    importer: &Importer<'ast>,
    members: &MembersInScope<'ast>,
    expr: &ast::ExprAttribute,
    completions: &mut Completions<'db>,
) {
    // an import is only ever offered for something the user has begun to name, the same bargain
    // auto-import strikes in a scope: a query that matches everything would answer a bare `mod.`
    // with every member of every symbol spelled `mod`
    if completions.query.will_match_everything() {
        return;
    }
    let Some((root, attributes)) = attribute_chain(expr) else {
        return;
    };
    // a name that already means something is not waiting to be imported. an unbound one infers as
    // `Unknown`, which is also what a binding of unknown type infers as, so the scope is asked
    // about that case below
    if root.inferred_type(model).is_some_and(|ty| !ty.is_unknown())
        || members.find_member(&root.id).is_some()
    {
        return;
    }

    let source_file = file.file(db);
    let env = model.program_environment();
    // several modules can export one name — `Mapping` is `typing`'s, and `collections.abc` and
    // `typing_extensions` re-export it — and each would otherwise contribute a full copy of the
    // same members, told apart only by an import edit the list does not show
    let mut seen = FxHashSet::default();
    for candidate in root_candidates(db, file, &root.id) {
        if candidate.file == source_file {
            continue;
        }
        let (import_module, import_member) = candidate.import(db);
        let request = match import_member {
            Some(ref member) => ImportRequest::import_from(import_module.as_str(), member).force(),
            None => ImportRequest::module(import_module.as_str()),
        };
        let import_action = importer.import(request, members);
        // the import has to bind the name the user already wrote: an importer that sidesteps a
        // conflict by qualifying the symbol instead leaves the `Asdf.` in the file naming nothing
        if import_action.symbol_text() != root.id.as_str() {
            continue;
        }
        // the root is what the import writes, so the whole chain has to be walked from it: what
        // the user is completing is the far end, and what they would be importing is the near one
        let root_path: Vec<&str> = candidate.step.as_deref().into_iter().collect();
        let path: Vec<&str> = root_path
            .iter()
            .copied()
            .chain(attributes.iter().copied())
            .collect();
        let (Some(root_ty), Some(ty)) = (
            model.path_type(candidate.module, &root_path),
            model.path_type(candidate.module, &path),
        ) else {
            continue;
        };
        if !seen.insert(ty) {
            continue;
        }
        let module_name = candidate.module.name(db);
        let module_dependency_kind =
            ModuleDependencyKind::from_module(db, source_file, candidate.module);
        // an import of a root that is only there while type checking is itself only there while
        // type checking, however ordinary the member reached through it
        let type_check_only =
            is_type_check_only_module(db, file, candidate.module) || root_ty.is_type_check_only(db);
        for semantic_completion in model.type_completions(ty) {
            let type_check_only = type_check_only || semantic_completion.is_type_check_only;
            completions.add(
                CompletionBuilder::from_semantic_completion(db, &env, semantic_completion)
                    .type_check_only(type_check_only)
                    .deprecated(candidate.deprecated)
                    .module_name(module_name)
                    .import(import_action.import().cloned())
                    .module_dependency_kind(module_dependency_kind),
            );
        }
    }
}

/// basedpython: adds the members an `extension` block in a module the file has not imported
/// declares on the receiver's type.
///
/// An import of the module is what makes its extensions applicable, so each carries the
/// `import mod` that does along with whatever the user accepts. That import is always of the
/// module: an extension has no name for a `from mod import` to take.
fn add_unimported_extension_completions<'db, 'ast>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    model: &SemanticModel<'db>,
    importer: &Importer<'ast>,
    members: &MembersInScope<'ast>,
    expr: &ast::ExprAttribute,
    completions: &mut Completions<'db>,
) {
    // as for any auto-import, the name has to be one the user has begun to write
    let Some(typed) = completions
        .query
        .exact
        .clone()
        .filter(|typed| !typed.is_empty())
    else {
        return;
    };
    // an extension declares nothing that can be assigned or deleted
    if !expr.ctx.is_load() {
        return;
    }
    let source_file = file.file(db);
    for module in modules_declaring_extensions(db, file) {
        let gained = extension_members_gained_by_import(model, expr, module, |name| {
            completions.query.is_match(name) && matches_from_a_word_start(&typed, name)
        });
        if gained.is_empty() {
            continue;
        }
        let module_name = module.name(db);
        let action = importer.import(ImportRequest::module(module_name.as_str()), members);
        let type_check_only = is_type_check_only_module(db, file, module);
        let module_dependency_kind = ModuleDependencyKind::from_module(db, source_file, module);
        for (name, ty) in gained {
            completions.add_skip_query(
                Completion::builder(name.as_str())
                    .ty(ty)
                    .detail("extension")
                    .module_name(module_name)
                    .import(action.import().cloned())
                    .type_check_only(type_check_only)
                    .module_dependency_kind(module_dependency_kind),
            );
        }
    }
}

/// Something an import could bind the root of a dotted name to.
struct RootCandidate<'db> {
    /// The module whose members the root name reaches.
    module: Module<'db>,
    /// The step from that module to the root, absent when the root names the module itself.
    step: Option<Name>,
    /// The file the root is defined in.
    file: File,
    /// Whether what the import would bind is deprecated.
    deprecated: bool,
}

impl<'db> RootCandidate<'db> {
    /// The module an import of this candidate names, and the member it takes from it.
    ///
    /// A module is imported from its package — `from pkg import sub` — because `import pkg.sub`
    /// binds `pkg`, not the `sub` the file wrote. Only a module with no package left to name is
    /// bound by an `import` of its own.
    fn import(&self, db: &'db dyn Db) -> (ModuleName, Option<Name>) {
        let name = self.module.name(db);
        match self.step {
            Some(ref step) => (name.clone(), Some(step.clone())),
            None => match name.parent() {
                Some(parent) => (parent, Some(Name::new(name.last_component()))),
                None => (name.clone(), None),
            },
        }
    }
}

/// Everything an import could bind `name` to.
fn root_candidates<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    name: &str,
) -> Vec<RootCandidate<'db>> {
    // `all_symbols` matches a module against the whole of its dotted name, which is the name a
    // bare completion offers but not one an import can bind, so the modules come from the lookup
    // that asks the binding question instead
    let symbols = all_symbols(db, file, &QueryPattern::exactly(name))
        .into_iter()
        // a builtin is in scope with no import at all, so it never reaches here as an unbound
        // name — and offering one would be offering an import nothing needs
        .filter(|symbol| !symbol.module().is_known(db, KnownModule::Builtins))
        .filter_map(|symbol| {
            Some(RootCandidate {
                module: symbol.module(),
                step: Some(Name::new(symbol.name_in_file()?)),
                file: symbol.file(),
                deprecated: symbol.deprecated(),
            })
        });
    let modules = modules_binding_name(db, file, name)
        .into_iter()
        .filter_map(|module| {
            Some(RootCandidate {
                module,
                step: None,
                file: module.file(db)?,
                deprecated: false,
            })
        });
    symbols.chain(modules).collect()
}

/// The name a dotted expression starts from, and the attributes reached from it.
///
/// The attribute under the cursor is not one of them, so `mod.Asdf.n` answers with `mod` and
/// `["Asdf"]`. A chain that starts from anything but a name — a call or a subscript, say —
/// has no name for an import to bind, and answers with nothing.
fn attribute_chain(expr: &ast::ExprAttribute) -> Option<(&ast::ExprName, Vec<&str>)> {
    let mut path = vec![];
    let mut value = &*expr.value;
    loop {
        match value {
            ast::Expr::Name(name) => {
                path.reverse();
                return Some((name, path));
            }
            ast::Expr::Attribute(attribute) => {
                path.push(attribute.attr.as_str());
                value = &attribute.value;
            }
            _ => return None,
        }
    }
}

/// Whether `token` is a `.` an attribute is read through: python's `.`, or basedpython's `?.`
fn is_attribute_dot(token: &Token) -> bool {
    matches!(token.kind(), TokenKind::Dot | TokenKind::QuestionDot)
}

/// The kind of tokens identified under the cursor.
#[derive(Debug)]
enum CompletionTargetTokens<'t> {
    /// A dot from a possible `object.attribute` access, or a `?.` from a possible
    /// `object?.attribute` one.
    /// The attribute name may be missing.
    PossibleObjectDot { dot: &'t Token },
    /// A token was found under the cursor, but it didn't
    /// match any of our anticipated token patterns.
    Generic { token: &'t Token },
    /// No token was found. We generally treat this like
    /// `Generic` (i.e., offer scope based completions).
    Unknown,
}

impl<'t> CompletionTargetTokens<'t> {
    /// Look for the best matching token pattern at the given offset.
    fn find(cursor: &ContextCursor<'t>) -> Option<CompletionTargetTokens<'t>> {
        let before = cursor.tokens_before;
        Some(
            if let [.., dot] = before
                && is_attribute_dot(dot)
            {
                CompletionTargetTokens::PossibleObjectDot { dot }
            } else if let [.., dot, attribute] = before
                && is_attribute_dot(dot)
                && is_name_like_token(attribute)
            {
                CompletionTargetTokens::PossibleObjectDot { dot }
            } else if let Some([_]) = token_suffix_by_kinds(before, [TokenKind::Ellipsis]) {
                // Similarly as above. If we've just typed an ellipsis,
                // then we shouldn't show completions. Note that
                // this doesn't prevent `....<CURSOR>` from showing
                // completions (which would be the attributes available
                // on an `ellipsis` object).
                return None;
            } else {
                let Some(last) = before.last() else {
                    return Some(CompletionTargetTokens::Unknown);
                };
                CompletionTargetTokens::Generic { token: last }
            },
        )
    }

    /// Returns a corresponding AST node for these tokens.
    ///
    /// If no plausible AST node could be found, then `None` is returned.
    fn ast(&self, cursor: &ContextCursor<'t>) -> Option<CompletionTargetAst<'t>> {
        match *self {
            CompletionTargetTokens::PossibleObjectDot { dot } => {
                match cursor.covering_node(dot.range()).node() {
                    ast::AnyNodeRef::ExprAttribute(expr) => {
                        Some(CompletionTargetAst::ObjectDot { expr })
                    }
                    _ => None,
                }
            }
            CompletionTargetTokens::Generic { token } => {
                let node = cursor.covering_node(token.range()).node();
                Some(CompletionTargetAst::Scoped(ScopedTarget { node }))
            }
            CompletionTargetTokens::Unknown => Some(CompletionTargetAst::Scoped(ScopedTarget {
                node: cursor.covering_node.node(),
            })),
        }
    }
}

/// The AST node patterns that we support identifying under the cursor.
#[derive(Debug)]
enum CompletionTargetAst<'t> {
    /// A `object.attribute` scenario, where we want to
    /// list attributes on `object` for completions.
    ObjectDot { expr: &'t ast::ExprAttribute },
    /// A scoped scenario, where we want to list all items available in
    /// the most narrow scope containing the giving AST node.
    Scoped(ScopedTarget<'t>),
}

#[derive(Clone, Copy, Debug)]
struct ScopedTarget<'t> {
    /// The node with the smallest range that fully covers
    /// the token under the cursor.
    node: ast::AnyNodeRef<'t>,
}

/// A representation of the completion context for a possibly incomplete import
/// statement.
#[derive(Clone, Debug)]
enum ImportStatement<'a> {
    FromImport(FromImport<'a>),
    Import(Import<'a>),
    Incomplete(IncompleteImport),
}

/// A representation of the completion context for a possibly incomplete
/// `from ... import ...` statement.
#[derive(Clone, Debug)]
struct FromImport<'a> {
    ast: &'a ast::StmtImportFrom,
    kind: FromImportKind,
}

/// The kind of completions to offer for a `from import` statement.
///
/// This is either something like `from col<CURSOR>`, where we should
/// offer module completions, or `from collections.<CURSOR>`, where
/// we should offer submodule completions or
/// `from collections import default<CURSOR>` where we should offer
/// submodule/attribute completions.
#[derive(Clone, Debug)]
enum FromImportKind {
    Module,
    Submodule {
        parent: ModuleName,
    },
    Relative {
        parent: ModuleName,
        /// When `true`, an `import` keyword is allowed next.
        /// For example, `from ...<CURSOR>` should offer `import`
        /// but also submodule completions.
        import_keyword_allowed: bool,
    },
    Attribute,
}

/// A representation of the completion context for a possibly incomplete
/// `import ...` statement.
#[derive(Clone, Debug)]
struct Import<'a> {
    #[expect(dead_code)]
    ast: &'a ast::StmtImport,
    kind: ImportKind,
}

/// The kind of completions to offer for an `import` statement.
///
/// This is either something like `import col<CURSOR>`, where we should
/// offer module completions, or `import collections.<CURSOR>`, where
/// we should offer submodule completions.
#[derive(Clone, Debug)]
enum ImportKind {
    Module,
    Submodule { parent: ModuleName },
}

/// Occurs when we detect that an import statement
/// is likely incomplete by virtue of a missing or
/// in-progress `as` or `import` keyword.
#[derive(Clone, Debug)]
enum IncompleteImport {
    As,
    Import,
}

impl<'a> ImportStatement<'a> {
    /// The number of tokens we're willing to consume backwards from
    /// the cursor's position until we give up looking for an import
    /// statement. The state machine below has lots of opportunities
    /// to bail way earlier than this, but if there's, e.g., a long
    /// list of identifier tokens for something that isn't an import, then we
    /// could end up doing a lot of wasted work here. Probably humans
    /// aren't often working with single import statements over 1,000
    /// tokens long.
    ///
    /// The other thing to consider here is that, by the time we get to
    /// this point, ty has already done some work proportional to the
    /// length of `tokens` anyway. The unit of work we do below is very
    /// small.
    const LIMIT: usize = 1_000;

    /// Attempts to detect an import statement in reverse starting at
    /// the end of `tokens`. That is, `tokens` should correspond to the
    /// sequence of tokens up to the end user's cursor. `typed` should
    /// correspond to the text the user has typed, which is usually,
    /// but not always, the text corresponding to the last token in
    /// `tokens`.
    fn detect(
        db: &'_ dyn Db,
        file: ImportingFile<'_>,
        cursor: &ContextCursor<'a>,
    ) -> Option<ImportStatement<'a>> {
        use TokenKind as TK;

        // This state machine moves backwards through the token stream,
        // starting at where the user's cursor is and ending when
        // either a `from` token is found, or a token that cannot
        // possibly appear in an import statement at a particular
        // position is found.
        //
        // To understand this state machine, it's recommended to become
        // familiar with the grammar for Python import statements:
        // https://docs.python.org/3/reference/grammar.html

        /// The current state of the parser below.
        #[derive(Clone, Copy, Debug)]
        enum S {
            /// Our initial state.
            Start,
            /// We just saw an `import` token.
            Import,
            /// We just saw a first "name" token. That is,
            /// a name-like token that appears just before
            /// the end user's cursor.
            ///
            /// This isn't just limited to `TokenKind::Identifier`.
            /// This also includes keywords and things like
            /// "unknown" tokens that can stand in for names
            /// at times.
            FirstName,
            /// A name seen immediately after the first name. This
            /// indicates we have an incomplete import statement like
            /// `import foo a<CURSOR>` or `from foo imp<CURSOR>`. But
            /// we mush on.
            AdjacentName,

            /// A state where we expect to see the start of or
            /// continuation of a list of names following `import`.
            /// In the [grammar], this is either `dotted_as_names`
            /// or `import_from_as_names`.
            ///
            /// [grammar]: https://docs.python.org/3/reference/grammar.html
            NameList,
            /// Occurs after seeing a name-like token at the end
            /// of a name list. This could be an alias, a dotted
            /// name or a non-dotted name.
            NameListNameOrAlias,
            /// Occurs when we've seen an `as` in a list of names.
            As,
            /// Occurs when we see a name-like token after an `as`
            /// keyword.
            AsName,

            /// Occurs when we see a `.` between name-like tokens
            /// after an `as` keyword. This implies we must parse
            /// a `from` statement, since an `as` in a `from` can
            /// never alias a dotted name.
            AsDottedNameDot,
            /// Occurs when we see a name-like token after a
            /// `.name as`.
            AsDottedName,
            /// Occurs when we see a comma right before `a.b as foo`.
            AsDottedNameComma,
            /// Occurs before `, a.b as foo`. In this state, we can
            /// see either a non-dotted alias or a dotted name.
            AsDottedNameOrAlias,
            /// Occurs before `bar, a.b as foo`. In this state, we can
            /// see a `.`, `as`, or `import`.
            AsDottedNameOrAliasName,

            /// Occurs when we've seen a dot right before the cursor
            /// or after the first name-like token. That is, `.name`.
            /// This could be from `import module.name` or `from ..name
            /// import blah`.
            InitialDot,
            /// Occurs when we see `foo.bar<CURSOR>`. When we enter
            /// this state, it means we must be in an `import`
            /// statement, since `from foo.bar` is always invalid.
            InitialDotName,
            /// Occurs when we see `.foo.bar<CURSOR>`. This lets us
            /// continue consuming a dotted name.
            InitialDottedName,

            // When the states below occur, we are locked into
            // recognizing a `from ... import ...` statement.
            /// Occurs when we've seen an ellipsis right before the
            /// cursor or after the first name-like token. That is,
            /// `...name`. This must be from a
            /// `from ...name import blah` statement.
            FromEllipsisName,
            /// A state for consuming `.` and `...` in a `from` import
            /// statement. We enter this after seeing a `.` or a `...`
            /// right after an `import` statement or a `...` right
            /// before the end user's cursor. Either way, we have to
            /// consume only dots at this point until we find a `from`
            /// token.
            FromDots,
            /// Occurs when we've seen an `import` followed by a name-like
            /// token. i.e., `from name import` or `from ...name import`.
            FromDottedName,
            /// Occurs when we've seen an `import` followed by a
            /// name-like token with a dot. i.e., `from .name import`
            /// or `from ..name import`.
            FromDottedNameDot,
            /// A `*` was just seen, which must mean the import is of
            /// the form `from module import *`.
            FromStar,
            /// A left parenthesis was just seen.
            FromLpar,

            // Below are terminal states. Once we reach one
            // of these, the state machine ends.
            /// We just saw a `from` token. We never have any
            /// outgoing transitions from this.
            From,
            /// This is like `import`, but used in a context
            /// where we know we're in an import statement and
            /// specifically *not* a `from ... import ...`
            /// statement.
            ImportFinal,
        }

        let mut state = S::Start;
        // The token immediate before (or at) the cursor.
        let last = cursor.tokens_before.last()?;
        // A token corresponding to `import`, if found.
        let mut import: Option<&Token> = None;
        // A token corresponding to `from`, if found.
        let mut from: Option<&Token> = None;
        // Whether an initial dot was found right before the cursor,
        // or right before the name at the cursor.
        let mut initial_dot = false;
        // An incomplete import statement was found.
        // Usually either `from foo imp<CURSOR>`
        // or `import foo a<CURSOR>`.
        let mut incomplete_as_or_import = false;
        // Whether the cursor is at the name being defined by `as`.
        let mut completing_alias = false;
        for token in cursor.tokens_before.iter().rev().take(Self::LIMIT) {
            if token.kind().is_trivia() {
                continue;
            }
            state = match (state, token.kind()) {
                // These cases handle our "initial" condition.
                // Basically, this is what detects how to drop us into
                // the full state machine below for parsing any kind of
                // import statement. There are also some cases we try
                // to detect here that indicate the user is probably
                // typing an `import` or `as` token. In effect, we
                // try to pluck off the initial name-like token that
                // represents where the cursor likely is. And then
                // we move on to try and detect the type of import
                // statement that we're dealing with.
                // (S::Start, TK::Newline) => S::Start,
                (S::Start, TK::Star) => S::FromStar,
                (S::Start, TK::Identifier) if cursor.typed.is_none() => S::AdjacentName,
                (S::Start, TK::Identifier) => S::FirstName,
                (S::Start | S::FirstName | S::AdjacentName, TK::Import) => S::Import,
                (S::Start | S::FirstName | S::AdjacentName, TK::Lpar) => S::FromLpar,
                (S::Start | S::FirstName | S::AdjacentName, TK::Comma) => S::NameList,
                (S::Start | S::FirstName | S::AdjacentName, TK::Dot) => S::InitialDot,
                (S::Start | S::FirstName | S::AdjacentName, TK::Ellipsis) => S::FromEllipsisName,
                (S::Start | S::FirstName, TK::As) => {
                    completing_alias = true;
                    S::As
                }
                (S::Start | S::AdjacentName, TK::From) => S::From,
                (S::FirstName, TK::From) => S::From,
                (S::FirstName, TK::Identifier) => S::AdjacentName,

                // This handles the case where we see `.name`. Here,
                // we could be in `from .name`, `from ..name`, `from
                // ...name`, `from foo.name`, `import foo.name`,
                // `import bar, foo.name` and so on.
                (S::InitialDot, TK::Dot | TK::Ellipsis) => S::FromDots,
                (S::InitialDot, TK::Identifier) => S::InitialDotName,
                (S::InitialDot, TK::From) => S::From,
                (S::InitialDotName, TK::Dot) => S::InitialDottedName,
                (S::InitialDotName, TK::Ellipsis) => S::FromDots,
                (S::InitialDotName, TK::As) => S::AsDottedNameDot,
                (S::InitialDotName, TK::Comma) => S::AsDottedNameOrAlias,
                (S::InitialDotName, TK::Import) => S::ImportFinal,
                (S::InitialDotName, TK::From) => S::From,
                (S::InitialDottedName, TK::Dot | TK::Ellipsis) => S::FromDots,
                (S::InitialDottedName, TK::Identifier) => S::InitialDotName,
                (S::InitialDottedName, TK::From) => S::From,

                // This state machine parses `dotted_as_names` or
                // `import_from_as_names`. It has a carve out for when
                // it finds a dot, which indicates it must parse only
                // `dotted_as_names`.
                (S::NameList, TK::Identifier | TK::Unknown) => S::NameListNameOrAlias,
                (S::NameList, TK::Lpar) => S::FromLpar,
                (S::NameListNameOrAlias, TK::As) => S::As,
                (S::NameListNameOrAlias, TK::Comma) => S::NameList,
                (S::NameListNameOrAlias, TK::Import) => S::Import,
                (S::NameListNameOrAlias, TK::Lpar) => S::FromLpar,
                (S::NameListNameOrAlias, TK::Unknown) => S::NameListNameOrAlias,
                // This pops us out of generic name-list parsing
                // and puts us firmly into `dotted_as_names` in
                // the grammar.
                (S::NameListNameOrAlias, TK::Dot) => S::AsDottedNameDot,

                // This identifies aliasing via `as`. The main trick
                // here is that if we see a `.`, then we move to a
                // different set of states since we know we must be in
                // an `import` statement. Without a `.` though, we
                // could be in an `import` or a `from`. For example,
                // `import numpy as np` or
                // `from collections import defaultdict as dd`.
                (S::As, TK::Identifier) => S::AsName,
                (S::AsName, TK::Dot) => S::AsDottedNameDot,
                (S::AsName, TK::Import) => S::Import,
                (S::AsName, TK::Comma) => S::NameList,
                (S::AsName, TK::Lpar) if !completing_alias => S::FromLpar,

                // This is the mini state machine for handling
                // `dotted_as_names`. We enter it when we see
                // `foo.bar as baz`. We therefore know this must
                // be an `import` statement and not a `from import`
                // statement.
                (S::AsDottedName, TK::Dot) => S::AsDottedNameDot,
                (S::AsDottedName, TK::Comma) => S::AsDottedNameComma,
                (S::AsDottedName, TK::Import) => S::ImportFinal,
                (S::AsDottedNameDot, TK::Identifier) => S::AsDottedName,
                (S::AsDottedNameComma, TK::Identifier) => S::AsDottedNameOrAlias,
                (S::AsDottedNameOrAlias, TK::Identifier) => S::AsDottedNameOrAliasName,
                (S::AsDottedNameOrAlias, TK::Dot) => S::AsDottedNameDot,
                (S::AsDottedNameOrAliasName, TK::Dot | TK::As) => S::AsDottedNameDot,
                (S::AsDottedNameOrAliasName, TK::Import) => S::ImportFinal,

                // A `*` and `(` immediately constrains what we're allowed to see.
                // We can jump right to expecting an `import` keyword.
                (S::FromStar | S::FromLpar, TK::Import) => S::Import,

                // The transitions below handle everything from `from`
                // to `import`. Basically, once we see an `import`
                // token or otherwise know we're parsing the module
                // section of a `from` import statement, we end up in
                // one of the transitions below.
                (S::Import, TK::Dot | TK::Ellipsis) => S::FromDots,
                (S::Import, TK::Identifier | TK::Unknown) => S::FromDottedName,
                (S::FromDottedName, TK::Dot) => S::FromDottedNameDot,
                (S::FromDottedName, TK::Ellipsis) => S::FromDots,
                (S::FromDottedNameDot, TK::Identifier) => S::FromDottedName,
                (S::FromDottedNameDot, TK::Dot | TK::Ellipsis) => S::FromDots,
                (S::FromEllipsisName | S::FromDots, TK::Dot | TK::Ellipsis) => S::FromDots,
                (
                    S::FromEllipsisName | S::FromDots | S::FromDottedName | S::FromDottedNameDot,
                    TK::From,
                ) => S::From,

                _ => break,
            };
            // If we transition into a few different special
            // states, we record the token.
            match state {
                S::Import | S::ImportFinal => {
                    import = Some(token);
                }
                S::From => {
                    from = Some(token);
                }
                S::AdjacentName => {
                    // We've seen two adjacent name-like tokens
                    // right before the cursor. At this point,
                    // we continue on to try to recognize a nearly
                    // valid import statement, and to figure out
                    // what kinds of completions we should offer
                    // (if any).
                    incomplete_as_or_import = true;
                }
                S::InitialDot | S::FromEllipsisName => {
                    initial_dot = true;
                }
                _ => {}
            }
        }

        // Now find a possibly dotted name up to where the current
        // cursor is. This could be an item inside a module, a module
        // name, a submodule name or even a relative module. The
        // point is that it is the thing that the end user is trying
        // to complete.
        let mut to_complete = String::new();
        let end = last.range().end();
        let mut start = end;
        for token in cursor.tokens_before.iter().rev().take(Self::LIMIT) {
            match token.kind() {
                TK::Identifier | TK::Dot | TK::Ellipsis => {
                    start = token.range().start();
                }
                _ => break,
            }
        }
        to_complete.push_str(&cursor.source[TextRange::new(start, end)]);

        // If the typed text corresponds precisely to a keyword,
        // then as a special case, consider it "incomplete" for that
        // keyword. This occurs when the cursor is immediately at the
        // end of `import` or `as`, e.g., `import<CURSOR>`. So we
        // should provide it as a completion so that the end user can
        // confirm it as-is. We special case this because a complete
        // `import` or `as` gets special recognition as a special token
        // kind, and it isn't worth complicating the state machine
        // above to account for this.
        //
        // We also handle the more general "incomplete" cases here too.
        // Basically, `incomplete_as_or_import` is set to `true` when
        // we detect an "adjacent" name in an import statement. Some
        // examples:
        //
        //     from foo <CURSOR>
        //     from foo imp<CURSOR>
        //     from foo import bar <CURSOR>
        //     from foo import bar a<CURSOR>
        //     import foo <CURSOR>
        //     import foo a<CURSOR>
        //
        // Since there is a very limited number of cases, we can
        // suggest `import` when an `import` token isn't present. And
        // `as` when an `import` token *is* present. Notably, `as` can
        // only appear after an `import` keyword!
        if cursor.typed == Some("import") || (incomplete_as_or_import && import.is_none()) {
            return Some(ImportStatement::Incomplete(IncompleteImport::Import));
        } else if cursor.typed == Some("as") || (incomplete_as_or_import && import.is_some()) {
            return Some(ImportStatement::Incomplete(IncompleteImport::As));
        }
        match (from, import) {
            (None, None) => None,
            (None, Some(import)) => {
                let ast = find_ast_for_import(cursor.parsed, import)?;
                // If we found a dot near the cursor, then this
                // must be a request for submodule completions.
                let kind = if initial_dot {
                    let (parent, _) = to_complete.rsplit_once('.')?;
                    let module_name = ModuleName::new(parent)?;
                    ImportKind::Submodule {
                        parent: module_name,
                    }
                } else {
                    ImportKind::Module
                };
                Some(ImportStatement::Import(Import { ast, kind }))
            }
            (Some(from), import) => {
                let ast = find_ast_for_from_import(cursor.parsed, from)?;
                // If we saw an `import` keyword, then that means the
                // cursor must be *after* the `import`. And thus we
                // only ever need to offer completions for importable
                // elements from the module being imported.
                let kind = if import.is_some() {
                    FromImportKind::Attribute
                } else if !initial_dot {
                    FromImportKind::Module
                } else {
                    let to_complete_without_leading_dots = to_complete.trim_start_matches('.');

                    // When there aren't any leading dots to trim, then we
                    // have a regular absolute import. Otherwise, it's relative.
                    if to_complete == to_complete_without_leading_dots {
                        let (parent, _) = to_complete.rsplit_once('.')?;
                        let parent = ModuleName::new(parent)?;
                        FromImportKind::Submodule { parent }
                    } else {
                        let all_dots = to_complete.chars().all(|c| c == '.');
                        // We should suggest `import` in `from ...<CURSOR>`
                        // and `from ...imp<CURSOR>`.
                        let import_keyword_allowed =
                            all_dots || !to_complete_without_leading_dots.contains('.');
                        let parent = if all_dots {
                            ModuleName::from_import_statement(db, file, ast).ok()?
                        } else {
                            // We know `to_complete` is not all dots.
                            // But that it starts with a dot.
                            // So we must have one of `..foo`, `..foo.`
                            // or `..foo.bar`. We drop the leading dots,
                            // since those are captured by `ast.level`.
                            // From there, we can treat it like a normal
                            // module name. We want to list submodule
                            // completions, so we pop off the last element
                            // if there are any remaining dots.
                            let parent = to_complete_without_leading_dots
                                .rsplit_once('.')
                                .map(|(parent, _)| parent);
                            ModuleName::from_identifier_parts(db, file, parent, ast.level).ok()?
                        };
                        FromImportKind::Relative {
                            parent,
                            import_keyword_allowed,
                        }
                    }
                };
                Some(ImportStatement::FromImport(FromImport { ast, kind }))
            }
        }
    }

    /// Add completions, if any and if appropriate, based on the detected
    /// import statement.
    fn add_completions<'db>(
        &self,
        db: &'db dyn Db,
        file: ProgramFile<'db>,
        completions: &mut Completions<'db>,
    ) {
        let model = SemanticModel::new(db, file);
        match *self {
            ImportStatement::Import(Import { ref kind, .. }) => match *kind {
                ImportKind::Module => {
                    add_import_completions(
                        db,
                        file.file(db),
                        completions,
                        model.import_completions(),
                    );
                }
                ImportKind::Submodule { ref parent } => {
                    add_import_completions(
                        db,
                        file.file(db),
                        completions,
                        model.import_submodule_completions_for_name(parent),
                    );
                }
            },
            ImportStatement::FromImport(FromImport { ast, ref kind }) => match *kind {
                FromImportKind::Module => {
                    add_import_completions(
                        db,
                        file.file(db),
                        completions,
                        model.import_completions(),
                    );
                }
                FromImportKind::Submodule { ref parent } => {
                    add_import_completions(
                        db,
                        file.file(db),
                        completions,
                        model.import_submodule_completions_for_name(parent),
                    );
                }
                FromImportKind::Relative {
                    ref parent,
                    import_keyword_allowed,
                } => {
                    add_import_completions(
                        db,
                        file.file(db),
                        completions,
                        model.import_submodule_completions_for_name(parent),
                    );
                    if import_keyword_allowed {
                        completions.add(CompletionBuilder::keyword("import"));
                    }
                }
                FromImportKind::Attribute => {
                    let module_dependency_kind = model
                        .resolve_module(ast.module.as_ref().map(ast::Identifier::as_str), ast.level)
                        .map(|module| ModuleDependencyKind::from_module(db, file.file(db), module));
                    add_import_completions_with_module_dependency_kind(
                        db,
                        completions,
                        model.from_import_completions(ast),
                        module_dependency_kind,
                    );
                }
            },
            ImportStatement::Incomplete(IncompleteImport::As) => {
                completions.add(CompletionBuilder::keyword("as"));
            }
            ImportStatement::Incomplete(IncompleteImport::Import) => {
                completions.add(CompletionBuilder::keyword("import"));
            }
        }
    }
}

fn add_import_completions_with_module_dependency_kind<'db>(
    db: &'db dyn Db,
    completions: &mut Completions<'db>,
    semantic_completions: impl IntoIterator<Item = SemanticCompletion<'db>>,
    module_dependency_kind: Option<ModuleDependencyKind>,
) {
    add_import_completions_impl(db, completions, semantic_completions, |_, _| {
        Some(module_dependency_kind)
    });
}

/// Adds the module names offered for an `import <CURSOR>` position.
///
/// A distribution the project only has because something else needed it is left
/// out unless the query names it: it is not a module the project can rely on, so
/// offering it unprompted is offering a broken import.
fn add_import_completions<'db>(
    db: &'db dyn Db,
    file: File,
    completions: &mut Completions<'db>,
    semantic_completions: impl IntoIterator<Item = SemanticCompletion<'db>>,
) {
    add_import_completions_impl(
        db,
        completions,
        semantic_completions,
        |completions, semantic| {
            let Some(Type::ModuleLiteral(module_literal)) = semantic.ty else {
                return Some(None);
            };
            let kind = ModuleDependencyKind::from_module(db, file, module_literal.module(db));
            if kind.is_transitive() && !completions.query_names(semantic.name.as_str()) {
                return None;
            }
            Some(Some(kind))
        },
    );
}

/// `classify` answers `None` for a completion that should not be offered at all,
/// and otherwise the kind to rank it by.
fn add_import_completions_impl<'db>(
    db: &'db dyn Db,
    completions: &mut Completions<'db>,
    semantic_completions: impl IntoIterator<Item = SemanticCompletion<'db>>,
    classify: impl Fn(
        &Completions<'db>,
        &SemanticCompletion<'db>,
    ) -> Option<Option<ModuleDependencyKind>>,
) {
    let env = ProgramEnvironment::from_file(completions.program_file);
    for semantic in semantic_completions {
        // Check the name before looking up module information and documentation.
        if !completions.query.is_match(semantic.name.as_str()) {
            continue;
        }

        let Some(module_dependency_kind) = classify(completions, &semantic) else {
            continue;
        };
        let is_from_type_check_only_module = matches!(
            semantic.ty,
            Some(Type::ModuleLiteral(module))
                if is_type_check_only_module(db, completions.program_file, module.module(db))
        );
        let mut builder = CompletionBuilder::from_semantic_completion(db, &env, semantic);
        if is_from_type_check_only_module {
            builder = builder.type_check_only(true);
        }
        if let Some(module_dependency_kind) = module_dependency_kind {
            builder = builder.module_dependency_kind(module_dependency_kind);
        }
        completions.add_skip_query(builder);
    }
}

/// Finds the AST node, if available, corresponding to the given `from`
/// token.
///
/// This always returns `None` when the `token` is not a `from` token.
fn find_ast_for_from_import<'p>(
    parsed: &'p ParsedModuleRef,
    token: &Token,
) -> Option<&'p ast::StmtImportFrom> {
    let covering_node = covering_node(parsed.syntax().into(), token.range())
        .find_first(|node| node.is_stmt_import_from())
        .ok()?;
    let ast::AnyNodeRef::StmtImportFrom(from_import) = covering_node.node() else {
        return None;
    };
    Some(from_import)
}

/// Finds the AST node, if available, corresponding to the given `import`
/// token.
///
/// This always returns `None` when the `token` is not a `import` token.
fn find_ast_for_import<'p>(
    parsed: &'p ParsedModuleRef,
    token: &Token,
) -> Option<&'p ast::StmtImport> {
    let covering_node = covering_node(parsed.syntax().into(), token.range())
        .find_first(|node| node.is_stmt_import())
        .ok()?;
    let ast::AnyNodeRef::StmtImport(import) = covering_node.node() else {
        return None;
    };
    Some(import)
}

/// Returns a slice of tokens that all start before the given
/// [`TextSize`] offset.
///
/// If the given offset is between two tokens, the returned slice will end just
/// before the following token. In other words, if the offset is between the
/// end of previous token and start of next token, the returned slice will end
/// just before the next token.
///
/// Unlike `Tokens::before`, this never panics. If `offset` is within a token's
/// range (including if it's at the very beginning), then that token will be
/// included in the slice returned.
fn tokens_start_before(tokens: &Tokens, offset: TextSize) -> &[Token] {
    let partition_point = tokens.partition_point(|token| token.start() < offset);

    &tokens[..partition_point]
}

/// Returns a suffix of `tokens` corresponding to the `kinds` given.
///
/// If a suffix of `tokens` with the given `kinds` could not be found,
/// then `None` is returned.
///
/// This is useful for matching specific patterns of token sequences
/// in order to identify what kind of completions we should offer.
fn token_suffix_by_kinds<const N: usize>(
    tokens: &[Token],
    kinds: [TokenKind; N],
) -> Option<[&Token; N]> {
    if kinds.len() > tokens.len() {
        return None;
    }
    for (token, expected_kind) in tokens.iter().rev().zip(kinds.iter().rev()) {
        if &token.kind() != expected_kind {
            return None;
        }
    }
    Some(std::array::from_fn(|i| {
        &tokens[tokens.len() - (kinds.len() - i)]
    }))
}

/// Returns `true` if the token is an `Identifier` or a keyword.
///
/// Keywords are included because the lexer will lex a partially-typed
/// attribute name as a keyword token when it happens to match one
/// (e.g., `{1}.is` lexes `is` as `TokenKind::Is` rather than `TokenKind::Identifier`).
fn is_name_like_token(token: &Token) -> bool {
    matches!(token.kind(), TokenKind::Identifier) || token.kind().is_keyword()
}

/// Returns the "kind" of a completion using just its type information.
///
/// This is meant to be a very general classification of this completion.
/// Typically, this is communicated from the LSP server to a client, and
/// the client uses this information to help improve the UX (perhaps by
/// assigning an icon of some kind to the completion).
///
/// This is done on a best effort basis and may not return anything. In
/// general, if callers have more specific knowledge about the kind of
/// a completion, then they should use that to explicitly set its kind
/// on `CompletionBuilder`.
fn completion_kind_from_type<'db>(db: &'db dyn Db, ty: Type<'db>) -> Option<CompletionKind> {
    type CompletionKindVisitor<'db> =
        CycleDetector<'db, CompletionKind, Type<'db>, Option<CompletionKind>, 3>;

    fn imp<'db>(
        db: &'db dyn Db,
        ty: Type<'db>,
        visitor: &CompletionKindVisitor<'db>,
    ) -> Option<CompletionKind> {
        Some(match ty {
            Type::FunctionLiteral(_)
            | Type::DataclassDecorator(_)
            | Type::WrapperDescriptor(_)
            | Type::DataclassTransformer(_)
            | Type::Callable(_) => CompletionKind::Function,
            Type::BoundMethod(_) | Type::KnownBoundMethod(_) => CompletionKind::Method,
            Type::ModuleLiteral(_) => CompletionKind::Module,
            Type::ClassLiteral(_) | Type::GenericAlias(_) | Type::SubclassOf(_) => {
                CompletionKind::Class
            }
            // This is a little weird for "struct." I'm mostly interpreting
            // "struct" here as a more general "object." ---AG
            Type::NominalInstance(_)
            | Type::PropertyInstance(_)
            | Type::SlotDescriptor(_)
            | Type::BoundSuper(_)
            | Type::TypedDict(_)
            | Type::NewTypeInstance(_)
            | Type::EnumComplement(_) => CompletionKind::Struct,
            Type::LiteralValue(literal) if literal.is_enum() => CompletionKind::Enum,
            Type::LiteralValue(_)
            | Type::TypeIs(_)
            | Type::TypeGuard(_)
            | Type::TypeForm(_)
            // parameter-only marker; never actually a completion target
            | Type::Overlapping(_)
            // a use-site type modifier; the value it wraps is what completes
            | Type::Restricted(_)
            // a deferred type-level operation, treated as a value
            | Type::Deferred(_) => {
                CompletionKind::Value
            }
            Type::ProtocolInstance(_) => CompletionKind::Interface,
            Type::TypeVar(_) => CompletionKind::TypeParameter,
            Type::Union(union) => union
                .elements(db)
                .iter()
                .find_map(|&ty| imp(db, ty, visitor))?,
            Type::Intersection(intersection) => intersection
                .iter_positive(db)
                .find_map(|ty| imp(db, ty, visitor))?,
            Type::UnsafeUnion(unsafe_union) => unsafe_union
                .elements(db)
                .iter()
                .find_map(|&ty| imp(db, ty, visitor))?,
            Type::Dynamic(_)
            | Type::Divergent(_)
            | Type::Never
            | Type::SpecialForm(_)
            | Type::KnownInstance(_)
            | Type::AlwaysTruthy
            | Type::AlwaysFalsy => return None,
            Type::TypeAlias(alias) => {
                visitor.visit(db, ty, || imp(db, alias.value_type(db), visitor))?
            }
            Type::Recursive(recursive) => visitor.visit(db, ty, || {
                imp(
                    db,
                    recursive.unfold(db, &recursive.environment(db)).into_type(),
                    visitor,
                )
            })?,
            Type::RecursiveVar(_) => {
                unreachable!("semantic operation on an unbound recursive variable")
            }
        })
    }
    imp(db, ty, &CompletionKindVisitor::default())
}

/// Defines an ordering relating the two completions for ranking purposes.
///
/// A `Ordering::Less` is returned when `c1` should be ranked above `c2`. A
/// `Ordering::Greater` is returned when `c1` should be ranked below `c2`.
/// In other words, an ascending sort used with this comparison routine will
/// yields the "best ranked" completions first. This scheme was chosen so that
/// this type works with a max-heap (such as `std::collections::BinaryHeap`).
///
/// Note that this could have been implemented via `Eq` and `Ord` impls on
/// `Completion` directly, but is instead a separate type to avoid conflating
/// relevance ranking with identity.
#[derive(Debug)]
struct CompletionRanker<'db>(Completion<'db>);

impl Eq for CompletionRanker<'_> {}

impl PartialEq for CompletionRanker<'_> {
    fn eq(&self, rhs: &CompletionRanker<'_>) -> bool {
        self.cmp(rhs).is_eq()
    }
}

impl Ord for CompletionRanker<'_> {
    fn cmp(&self, rhs: &CompletionRanker<'_>) -> Ordering {
        (
            &self.0.relevance,
            &self.0.name,
            self.0.module_dependency_kind,
            &self.0.module_name,
        )
            .cmp(&(
                &rhs.0.relevance,
                &rhs.0.name,
                rhs.0.module_dependency_kind,
                &rhs.0.module_name,
            ))
            // A module and a member it exports can have the same name. Prefer
            // the module itself if only one fits, regardless of discovery order.
            .then_with(|| self.0.qualified.cmp(&rhs.0.qualified))
    }
}

impl PartialOrd for CompletionRanker<'_> {
    fn partial_cmp(&self, rhs: &CompletionRanker<'_>) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}

#[cfg(test)]
mod tests {
    use insta::assert_snapshot;
    use ruff_python_ast::helpers::is_dunder;
    use ruff_python_ast::token::{TokenKind, Tokens};
    use ruff_python_parser::{Mode, ParseOptions};
    use ruff_python_trivia::textwrap::dedent;
    use ruff_text_size::{Ranged, TextRange, TextSize};
    use ty_module_resolver::ModuleName;
    use ty_project::metadata::options::{EditorOptions, Options};

    use crate::CompletionCapabilities;
    use crate::completion::{Completion, completion};
    use crate::tests::{CursorTest, CursorTestBuilder, SitePackagesCursorTestBuilder};

    use super::{CompletionKind, CompletionSettings, token_suffix_by_kinds};

    #[test]
    fn token_suffixes_match() {
        insta::assert_debug_snapshot!(
            token_suffix_by_kinds(&tokenize("foo.x"), [TokenKind::Newline]),
            @"
        Some(
            [
                Newline 5..5,
            ],
        )
        ",
        );

        insta::assert_debug_snapshot!(
            token_suffix_by_kinds(&tokenize("foo.x"), [TokenKind::Identifier, TokenKind::Newline]),
            @"
        Some(
            [
                Identifier 4..5,
                Newline 5..5,
            ],
        )
        ",
        );

        let all = [
            TokenKind::Identifier,
            TokenKind::Dot,
            TokenKind::Identifier,
            TokenKind::Newline,
        ];
        insta::assert_debug_snapshot!(
            token_suffix_by_kinds(&tokenize("foo.x"), all),
            @"
        Some(
            [
                Identifier 0..3,
                Dot 3..4,
                Identifier 4..5,
                Newline 5..5,
            ],
        )
        ",
        );
    }

    #[test]
    fn token_suffixes_nomatch() {
        insta::assert_debug_snapshot!(
            token_suffix_by_kinds(&tokenize("foo.x"), [TokenKind::Identifier]),
            @"None",
        );

        let too_many = [
            TokenKind::Dot,
            TokenKind::Identifier,
            TokenKind::Dot,
            TokenKind::Identifier,
            TokenKind::Newline,
        ];
        insta::assert_debug_snapshot!(
            token_suffix_by_kinds(&tokenize("foo.x"), too_many),
            @"None",
        );
    }

    #[test]
    fn empty() {
        let test = completion_test_builder(
            "\
<CURSOR>
",
        );

        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn builtins() {
        let builder = completion_test_builder(
            "\
<CURSOR>
",
        );
        let test = builder.build();

        test.contains("filter");
        // Sunder items should be filtered out
        test.not_contains("_T");
        // Dunder attributes should not be stripped
        test.contains("__annotations__");
        // See `private_symbols_in_stub` for more comprehensive testing private of symbol filtering.
    }

    #[test]
    fn keywords() {
        let test = completion_test_builder(
            "\
<CURSOR>
",
        );

        assert_snapshot!(
            test.skip_builtins().build().snapshot(),
            @"
        and
        as
        assert
        async
        async def
        await
        break
        case
        class
        continue
        def
        del
        elif
        else
        except
        finally
        for
        from
        global
        if
        import
        in
        is
        lambda
        match
        nonlocal
        not
        or
        pass
        raise
        return
        try
        while
        with
        yield
        ",
        );
    }

    #[test]
    fn inside_token() {
        let test = completion_test_builder(
            "\
foo_bar_baz = 1
x = foo<CURSOR>bad
",
        );

        assert_snapshot!(
            test.skip_builtins().skip_auto_import().build().snapshot(),
            @"foo_bar_baz",
        );
    }

    #[test]
    fn type_keyword_dedup() {
        let test = completion_test_builder(
            "\
type<CURSOR>
",
        );

        assert_snapshot!(
            test.type_signatures().skip_auto_import().build().snapshot(),
            @"
        type() :: <class 'type'>
        TypeError() :: <class 'TypeError'>
        ",
        );
    }

    #[test]
    fn builtins_not_included_object_attr() {
        let builder = completion_test_builder(
            "\
import re

re.<CURSOR>
",
        );
        builder.build().not_contains("filter");
    }

    #[test]
    fn builtins_not_included_import() {
        let builder = completion_test_builder(
            "\
from re import <CURSOR>
",
        );
        builder.build().not_contains("filter");
    }

    #[test]
    fn imports1() {
        let builder = completion_test_builder(
            "\
import re

<CURSOR>
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"re");
    }

    #[test]
    fn imports2() {
        let builder = completion_test_builder(
            "\
from os import path

<CURSOR>
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"path");
    }

    // N.B. We don't currently explore module APIs. This
    // is still just emitting symbols from the detected scope.
    #[test]
    fn module_api() {
        let builder = completion_test_builder(
            "\
import re

re.<CURSOR>
",
        );
        builder.build().contains("findall");
    }

    #[test]
    fn private_symbols_in_stub() {
        let builder = CursorTest::builder()
            .source(
                "package/__init__.pyi",
                r#"\
from types import UnionType
from typing import TYPE_CHECKING, Literal, ParamSpec, Protocol, TypeAlias, TypeVar, TypeVarTuple, type_check_only

public_name = 1
_private_name = 1
__mangled_name = 1
__dunder_name__ = 1

public_type_var = TypeVar("public_type_var")
_private_type_var = TypeVar("_private_type_var")
__mangled_type_var = TypeVar("__mangled_type_var")

public_param_spec = ParamSpec("public_param_spec")
_private_param_spec = ParamSpec("_private_param_spec")

public_type_var_tuple = TypeVarTuple("public_type_var_tuple")
_private_type_var_tuple = TypeVarTuple("_private_type_var_tuple")

public_explicit_type_alias: TypeAlias = Literal[1]
_private_explicit_type_alias: TypeAlias = Literal[1]

public_implicit_union_alias = int | str
_private_implicit_union_alias = int | str

def make_union() -> UnionType: ...
def make_typevar() -> TypeVar: ...
def identity[T](value: T) -> T: ...

_private_runtime_union = make_union()
_private_runtime_typevar = make_typevar()
_private_precise_runtime_union = identity(int | str)

class PublicProtocol(Protocol):
    def method(self) -> None: ...

class _PrivateProtocol(Protocol):
    def method(self) -> None: ...

@type_check_only
class PublicTypeOnlyProtocol(Protocol):
    def method(self) -> None: ...

@type_check_only
class _PrivateTypeOnlyProtocol(Protocol):
    def method(self) -> None: ...

if TYPE_CHECKING:
    class PublicTypeCheckingProtocol(Protocol):
        def method(self) -> None: ...

    class _PrivateTypeCheckingProtocol(Protocol):
        def method(self) -> None: ...
"#,
            )
            .source("main.py", "import package; package.<CURSOR>")
            .completion_test_builder();

        let test = builder.build();
        test.contains("public_name");
        test.contains("_private_name");
        test.contains("__mangled_name");
        test.contains("__dunder_name__");
        test.contains("public_type_var");
        test.contains("public_param_spec");
        test.contains("public_type_var_tuple");
        test.contains("public_explicit_type_alias");
        test.contains("public_implicit_union_alias");
        test.contains("_private_runtime_union");
        test.contains("_private_runtime_typevar");
        test.contains("_private_precise_runtime_union");
        test.contains("PublicProtocol");
        test.contains("_PrivateProtocol");

        for name in [
            "_private_type_var",
            "__mangled_type_var",
            "_private_param_spec",
            "_private_type_var_tuple",
            "_private_explicit_type_alias",
            "_private_implicit_union_alias",
            "PublicTypeOnlyProtocol",
            "_PrivateTypeOnlyProtocol",
            "PublicTypeCheckingProtocol",
            "_PrivateTypeCheckingProtocol",
        ] {
            assert!(
                test.completions()
                    .iter()
                    .any(|completion| completion.name == name && completion.is_type_check_only),
                "Expected `{name}` to be marked as typing-only",
            );
        }
    }

    #[test]
    fn private_stub_symbols_rank_below_runtime_values() {
        let builder = CursorTest::builder()
            .source(
                "package/__init__.pyi",
                "from typing import TypeVar\n_Alpha = TypeVar(\"_Alpha\")\n_Zeta = 1",
            )
            .source("main.py", "import package; package._<CURSOR>")
            .completion_test_builder()
            .filter(|completion| matches!(completion.name.as_str(), "_Alpha" | "_Zeta"));

        let test = builder.build();
        let completions = test
            .completions()
            .iter()
            .map(|completion| (completion.name.as_str(), completion.is_type_check_only))
            .collect::<Vec<_>>();

        assert_eq!(completions, [("_Zeta", false), ("_Alpha", true)]);
    }

    #[test]
    fn type_checking_import_includes_private_stub_symbols() {
        let builder = CursorTest::builder()
            .source(
                "package/__init__.pyi",
                "from typing import TypeAlias, TypeVar\n_Alias: TypeAlias = int\n_T = TypeVar(\"_T\")",
            )
            .source(
                "main.py",
                "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from package import _<CURSOR>",
            )
            .completion_test_builder();

        let test = builder.build();
        for name in ["_Alias", "_T"] {
            assert!(
                test.completions()
                    .iter()
                    .any(|completion| completion.name == name && completion.is_type_check_only),
                "Expected `{name}` to be available as a typing-only completion",
            );
        }
    }

    #[test]
    fn typing_only_project_builtins_not_suggested_implicitly() {
        let builder = CursorTest::builder()
            .source(
                "__builtins__.pyi",
                "from typing import TypeVar\n_typing_only = TypeVar(\"_typing_only\")\n_runtime: int",
            )
            .source("main.py", "_<CURSOR>")
            .completion_test_builder()
            .skip_auto_import();

        let test = builder.build();
        test.contains("_runtime").not_contains("_typing_only");
    }

    /// Unlike [`private_symbols_in_stub`], this test doesn't use a `.pyi` file so all of the names
    /// are visible.
    #[test]
    fn private_symbols_in_module() {
        let builder = CursorTest::builder()
            .source(
                "package/__init__.py",
                r#"\
from typing import TypeAlias, Literal, TypeVar, ParamSpec, TypeVarTuple, Protocol

public_name = 1
_private_name = 1
__mangled_name = 1
__dunder_name__ = 1

public_type_var = TypeVar("public_type_var")
_private_type_var = TypeVar("_private_type_var")
__mangled_type_var = TypeVar("__mangled_type_var")

public_param_spec = ParamSpec("public_param_spec")
_private_param_spec = ParamSpec("_private_param_spec")

public_type_var_tuple = TypeVarTuple("public_type_var_tuple")
_private_type_var_tuple = TypeVarTuple("_private_type_var_tuple")

public_explicit_type_alias: TypeAlias = Literal[1]
_private_explicit_type_alias: TypeAlias = Literal[1]

class PublicProtocol(Protocol):
    def method(self) -> None: ...

class _PrivateProtocol(Protocol):
    def method(self) -> None: ...
"#,
            )
            .source("main.py", "import package; package.<CURSOR>")
            .completion_test_builder();

        let test = builder.build();
        test.contains("public_name");
        test.contains("_private_name");
        test.contains("__mangled_name");
        test.contains("__dunder_name__");
        test.contains("public_type_var");
        test.contains("_private_type_var");
        test.contains("__mangled_type_var");
        test.contains("public_param_spec");
        test.contains("_private_param_spec");
        test.contains("public_type_var_tuple");
        test.contains("_private_type_var_tuple");
        test.contains("public_explicit_type_alias");
        test.contains("_private_explicit_type_alias");
        test.contains("PublicProtocol");
        test.contains("_PrivateProtocol");
    }

    #[test]
    fn one_function_prefix() {
        let builder = completion_test_builder(
            "\
def foo(): ...

f<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"foo()",
        );
    }

    #[test]
    fn one_function_not_prefix() {
        let builder = completion_test_builder(
            "\
def foo(): ...

g<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn one_function_blank() {
        let builder = completion_test_builder(
            "\
def foo(): ...

<CURSOR>
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"foo()");
    }

    #[test]
    fn nested_function_prefix() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo(): ...

f<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"foo()",
        );
    }

    #[test]
    fn nested_function_blank() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo(): ...

<CURSOR>
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"foo()");
    }

    #[test]
    fn nested_function_not_in_global_scope_prefix() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo(): ...
    f<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        foo()
        foofoo()
        ");
    }

    #[test]
    fn nested_function_not_in_global_scope_blank() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo(): ...
    <CURSOR>
",
        );

        // FIXME: Should include `foofoo`.
        //
        // `foofoo` isn't included at present (2025-05-22). The problem
        // here is that the AST for `def foo():` doesn't encompass the
        // trailing indentation. So when the cursor position is in that
        // trailing indentation, we can't (easily) get a handle to the
        // right scope. And even if we could, the AST expressions for
        // `def foo():` and `def foofoo(): ...` end at precisely the
        // same point. So there is no AST we can hold after the end of
        // `foofoo` but before the end of `foo`. So at the moment, it's
        // not totally clear how to get the right scope.
        //
        // If we didn't want to change the ranges on the AST nodes,
        // another approach here would be to get the inner most scope,
        // and explore its ancestors until we get to a level that
        // matches the current cursor's indentation. This seems fraught
        // however. It's not clear to me that we can always assume a
        // correspondence between scopes and indentation level.
        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"foo()");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_prefix1() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...
    f<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        foo()
        foofoo()
        ");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_prefix2() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...
    f<CURSOR>",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        foo()
        foofoo()
        ");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_prefix3() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...
    f<CURSOR>
def frob(): ...
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        foo()
        foofoo()
        frob()
        ");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_prefix4() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...
f<CURSOR>
def frob(): ...
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        foo()
        frob()
        ");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_prefix5() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...
        f<CURSOR>
def frob(): ...
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        foo()
        foofoo()
        foofoofoo()
        frob()
        ");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_blank1() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...
    <CURSOR>
",
        );

        // FIXME: Should include `foofoo` (but not `foofoofoo`).
        //
        // The tests below fail for the same reason that
        // `nested_function_not_in_global_scope_blank` fails: there is no
        // space in the AST ranges after the end of `foofoofoo` but before
        // the end of `foofoo`. So either the AST needs to be tweaked to
        // account for the indented whitespace, or some other technique
        // needs to be used to get the scope containing `foofoo` but not
        // `foofoofoo`.
        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"foo()");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_blank2() {
        let builder = completion_test_builder(
            " \
def foo():
    def foofoo():
        def foofoofoo(): ...
    <CURSOR>",
        );

        // FIXME: Should include `foofoo` (but not `foofoofoo`).
        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"foo()");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_blank3() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...
    <CURSOR>
def frob(): ...
            ",
        );

        // FIXME: Should include `foofoo` (but not `foofoofoo`).
        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        foo()
        frob()
        ");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_blank4() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...
    <CURSOR>

def frob(): ...
",
        );

        // FIXME: Should include `foofoo` (but not `foofoofoo`).
        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        foo()
        frob()
        ");
    }

    #[test]
    fn double_nested_function_not_in_global_scope_blank5() {
        let builder = completion_test_builder(
            "\
def foo():
    def foofoo():
        def foofoofoo(): ...

    <CURSOR>

def frob(): ...
",
        );

        // FIXME: Should include `foofoo` (but not `foofoofoo`).
        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        foo()
        frob()
        ");
    }

    /// Regression test for <https://github.com/astral-sh/ty/issues/1392>
    ///
    /// This test ensures completions work when the cursor is at the
    /// start of a zero-length token.
    #[test]
    fn completion_at_eof() {
        completion_test_builder("def f(msg: str):\n    msg.<CURSOR>")
            .build()
            .contains("upper")
            .contains("capitalize");

        completion_test_builder("def f(msg: str):\n    msg.u<CURSOR>")
            .build()
            .contains("upper")
            .not_contains("capitalize");
    }

    #[test]
    fn list_comprehension1() {
        let builder = completion_test_builder(
            "\
[<CURSOR> for bar in [1, 2, 3]]
",
        );

        // TODO: it would be good if `bar` was included here, but
        // the list comprehension is not yet valid and so we do not
        // detect this as a definition of `bar`.
        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn list_comprehension2() {
        let builder = completion_test_builder(
            "\
[f<CURSOR> for foo in [1, 2, 3]]
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"foo",
        );
    }

    #[test]
    fn list_comprehension_member() {
        completion_test_builder(
            "\
items: list[str] = []
[item.<CURSOR> for item in items]
",
        )
        .build()
        .contains("upper");
    }

    #[test]
    fn set_comprehension_member() {
        completion_test_builder(
            "\
items: list[str] = []
{item.<CURSOR> for item in items}
",
        )
        .build()
        .contains("upper");
    }

    #[test]
    fn generator_expression_member() {
        completion_test_builder(
            "\
items: list[str] = []
(item.<CURSOR> for item in items)
",
        )
        .build()
        .contains("upper");
    }

    #[test]
    fn lambda_prefix1() {
        let builder = completion_test_builder(
            "\
(lambda foo: (1 + f<CURSOR> + 2))(2)
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"foo",
        );
    }

    #[test]
    fn lambda_prefix2() {
        let builder = completion_test_builder(
            "\
(lambda foo: f<CURSOR> + 1)(2)
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"foo",
        );
    }

    #[test]
    fn lambda_prefix3() {
        let builder = completion_test_builder(
            "\
(lambda foo: (f<CURSOR> + 1))(2)
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"foo",
        );
    }

    #[test]
    fn lambda_prefix4() {
        let builder = completion_test_builder(
            "\
(lambda foo: 1 + f<CURSOR>)(2)
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"foo",
        );
    }

    #[test]
    fn lambda_blank1() {
        let builder = completion_test_builder(
            "\
(lambda foo: 1 + <CURSOR> + 2)(2)
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"foo");
    }

    #[test]
    fn lambda_blank2() {
        let builder = completion_test_builder(
            "\
(lambda foo: <CURSOR> + 1)(2)
",
        );

        // FIXME: Should include `foo`.
        //
        // This fails for similar reasons as above: the body of the
        // lambda doesn't include the position of <CURSOR> because
        // <CURSOR> is inside leading or trailing whitespace. (Even
        // when enclosed in parentheses. Specifically, parentheses
        // aren't part of the node's range unless it's relevant e.g.,
        // tuples.)
        //
        // The `lambda_blank1` test works because there are expressions
        // on either side of <CURSOR>.
        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn lambda_blank3() {
        let builder = completion_test_builder(
            "\
(lambda foo: (<CURSOR> + 1))(2)
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn lambda_blank4() {
        let builder = completion_test_builder(
            "\
(lambda foo: 1 + <CURSOR>)(2)
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"foo",
        );
    }

    #[test]
    fn class_prefix1() {
        let builder = completion_test_builder(
            "\
class Foo:
    bar = 1
    quux = b<CURSOR>
    frob = 3
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        bar
        frob
        ",
        );
    }

    #[test]
    fn class_prefix2() {
        let builder = completion_test_builder(
            "\
class Foo:
    bar = 1
    quux = b<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"bar",
        );
    }

    #[test]
    fn class_blank1() {
        let builder = completion_test_builder(
            "\
class Foo:
    bar = 1
    quux = <CURSOR>
    frob = 3
",
        );

        // FIXME: Should include `bar`, `quux` and `frob`.
        // (Unclear if `Foo` should be included, but a false
        // positive isn't the end of the world.)
        //
        // These don't work for similar reasons as other
        // tests above with the <CURSOR> inside of whitespace.
        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"Foo()");
    }

    #[test]
    fn class_blank2() {
        let builder = completion_test_builder(
            "\
class Foo:
    bar = 1
    quux = <CURSOR>
    frob = 3
",
        );

        // FIXME: Should include `bar`, `quux` and `frob`.
        // (Unclear if `Foo` should be included, but a false
        // positive isn't the end of the world.)
        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"Foo()");
    }

    #[test]
    fn class_super1() {
        let builder = completion_test_builder(
            "\
class Bar: ...

class Foo(<CURSOR>):
    bar = 1
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        Bar
        metaclass=
        ");
    }

    #[test]
    fn class_super2() {
        let builder = completion_test_builder(
            "\
class Foo(<CURSOR>):
    bar = 1

class Bar: ...
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        Bar
        metaclass=
        ");
    }

    #[test]
    fn class_super3() {
        let builder = completion_test_builder(
            "\
class Foo(<CURSOR>
    bar = 1

class Bar: ...
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        Bar
        metaclass=
        ");
    }

    #[test]
    fn class_super4() {
        let builder = completion_test_builder(
            "\
class Bar: ...

class Foo(<CURSOR>",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        Bar
        metaclass=
        ");
    }

    #[test]
    fn class_metaclass() {
        let builder = completion_test_builder(
            "\
class Foo(meta<CURSOR>",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("metaclass");
    }

    #[test]
    fn class_metaclass_set() {
        let builder = completion_test_builder(
            "\
class Foo(metaclass=x, meta<CURSOR>",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .not_contains("metaclass");
    }

    #[test]
    fn class_base_excludes_class_being_defined() {
        let builder = completion_test_builder(
            "\
class Foo(<CURSOR>
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .not_contains("Foo");
    }

    #[test]
    fn class_base_excludes_class_being_defined_with_typed_text() {
        let builder = completion_test_builder(
            "\
class Foo(Fo<CURSOR>
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .not_contains("Foo");
    }

    #[test]
    fn class_base_includes_prior_definition_with_same_name() {
        // When a class with the same name was previously defined,
        // the bases refer to the prior definition, so it should
        // still be offered as a completion.
        let builder = completion_test_builder(
            "\
class Foo: ...

class Foo(<CURSOR>
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("Foo");
    }

    #[test]
    fn class_base_already_specified() {
        let builder = completion_test_builder(
            "\
class Foo: ...
class Bar: ...

class Baz(Foo, <CURSOR>
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .not_contains("Foo")
            .contains("Bar");
    }

    #[test]
    fn class_multiple_bases_already_specified() {
        let builder = completion_test_builder(
            "\
class A: ...
class B: ...
class C: ...

class D(A, B, <CURSOR>
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .not_contains("A")
            .not_contains("B")
            .contains("C");
    }

    #[test]
    fn class_base_same_name_different_module() {
        // Even though `Foo` is already a base class, the auto-import suggestion
        // for `other.Foo` should still be shown since it's a different symbol.
        // Note: We need to type some characters (e.g., "Fo") to trigger auto-import
        // suggestions, as empty queries don't generate unimported completions.
        let builder = CursorTest::builder()
            .source(
                "other.py",
                "\
class Foo: ...
",
            )
            .source(
                "main.py",
                "\
class Foo: ...

class Bar(Foo, Fo<CURSOR>
",
            )
            .completion_test_builder()
            .skip_keywords()
            .skip_builtins();
        let test = builder.build();

        let foo_completions: Vec<_> = test
            .completions()
            .iter()
            .filter(|c| c.name == "Foo")
            .collect();

        // The local Foo should be filtered out (no import required)
        assert!(
            !foo_completions.iter().any(|c| c.import.is_none()),
            "Local `Foo` should be filtered out as it's already a base class"
        );

        // The auto-import Foo from `other` module should be present
        assert!(
            foo_completions.iter().any(|c| c.import.is_some()),
            "Auto-import `Foo` from other module should still be suggested"
        );
    }

    #[test]
    fn class_base_qualified_already_specified() {
        // When a qualified base class like `other.Foo` is already specified,
        // the auto-import suggestion for `Foo` from `other` should be filtered.
        let builder = CursorTest::builder()
            .source(
                "other.py",
                "\
class Foo: ...
",
            )
            .source(
                "main.py",
                "\
import other

class Bar(other.Foo, Fo<CURSOR>
",
            )
            .completion_test_builder()
            .skip_keywords()
            .skip_builtins();
        let test = builder.build();

        let foo_completions: Vec<_> = test
            .completions()
            .iter()
            .filter(|c| c.name == "Foo")
            .collect();

        // The auto-import Foo from `other` should be filtered since `other.Foo`
        // is already a base class.
        assert!(
            foo_completions.is_empty(),
            "Auto-import `Foo` from `other` should be filtered since `other.Foo` is already a base"
        );
    }

    #[test]
    fn class_base_qualified_attribute_not_filtered() {
        // TODO: This test documents a known limitation. When completing attributes
        // on an already-imported module (e.g., `other.F<CURSOR>`), we don't filter
        // out classes that are already base classes. This is because attribute
        // completions don't have `import` or `qualified` set, so we can't match
        // them against the existing base classes.
        //
        // This is a false negative (showing a duplicate that should be hidden),
        // not a false positive, so it's a minor UX issue rather than a bug.
        let builder = CursorTest::builder()
            .source(
                "other.py",
                "\
class Foo: ...
class Bar: ...
",
            )
            .source(
                "main.py",
                "\
import other

class MyClass(other.Foo, other.F<CURSOR>): pass
",
            )
            .completion_test_builder()
            .skip_keywords()
            .skip_builtins();
        let test = builder.build();

        let foo_completions: Vec<_> = test
            .completions()
            .iter()
            .filter(|c| c.name == "Foo")
            .collect();

        // Ideally this would be empty since `other.Foo` is already a base class,
        // but we don't currently filter attribute completions on imported modules.
        assert_eq!(
            foo_completions.len(),
            1,
            "Foo is not filtered out (known limitation)"
        );
    }

    #[test]
    fn class_metaclass_generic() {
        let builder = completion_test_builder(
            "\
class Foo[T](meta<CURSOR>",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("metaclass");
    }

    #[test]
    fn class_typed_dict_total() {
        let builder = completion_test_builder(
            "\
from typing import TypedDict

class Foo(TypedDict, tot<CURSOR>
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("total");
    }

    #[test]
    fn class_typed_dict_total_alias() {
        let builder = completion_test_builder(
            "\
from typing import TypedDict as TD

class Foo(TD, tot<CURSOR>
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("total");
    }

    #[test]
    fn class_typed_dict_total_set() {
        let builder = completion_test_builder(
            "\
from typing import TypedDict

class Foo(TypedDict, total=False, tot<CURSOR>
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .not_contains("total");
    }

    #[test]
    fn class_typed_dict_total_subclass() {
        let builder = completion_test_builder(
            "\
from typing import TypedDict

class Foo(TypedDict):
    x: int

class Bar(Foo, to<CURSOR>)
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("total");
    }

    #[test]
    fn class_typed_dict_total_pep695_generic() {
        let builder = completion_test_builder(
            "\
from typing import TypedDict

class Foo[T](TypedDict, to<CURSOR>)
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("total");
    }

    #[test]
    fn class_typed_dict_total_typevar_generic() {
        let builder = completion_test_builder(
            "\
from typing import Generic, TypeVar, TypedDict

T = TypeVar('T')

class Foo(TypedDict, Generic[T], to<CURSOR>)
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("total");
    }

    #[test]
    fn class_init1() {
        let builder = completion_test_builder(
            "\
class Quux:
    def __init__(self):
        self.foo = 1
        self.bar = 2
        self.baz = 3

quux = Quux()
quux.<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().type_signatures().build().snapshot(), @r#"
        bar :: int
        baz :: int
        dict(quux) :: postfix
        foo :: int
        if quux:
             :: postfix
        isinstance(quux, object) :: postfix
        list(quux) :: postfix
        match quux:
            case  :: postfix
        not quux :: postfix
        (quux) :: postfix
        print(quux) :: postfix
        raise quux :: postfix
        repr(quux) :: postfix
        return quux :: postfix
        set(quux) :: postfix
        str(quux) :: postfix
        tuple(quux) :: postfix
        type(quux) :: postfix
        while quux:
             :: postfix
        yield quux :: postfix
        __annotations__ :: dict[str, Any]
        __class__() :: type[Quux]
        __delattr__() :: bound method Quux.__delattr__(name: str, /)
        __dict__ :: dict[str, Any]
        __dir__() :: bound method Quux.__dir__() -> Iterable[str]
        __doc__ :: str | None
        __eq__() :: bound method Quux.__eq__(value: object, /) -> bool
        __format__() :: bound method Quux.__format__(format_spec: Literal[""], /) -> str
        __getattribute__() :: bound method Quux.__getattribute__(name: str, /) -> Any
        __getstate__() :: bound method Quux.__getstate__() -> object
        __hash__() :: bound method Quux.__hash__() -> int
        __init__() :: bound method Quux.__init__()
        __init_subclass__() :: bound method type[Quux].__init_subclass__()
        __module__ :: str
        __ne__() :: bound method Quux.__ne__(value: object, /) -> bool
        __new__() :: def __new__[Self](cls) -> Self
        __reduce__() :: bound method Quux.__reduce__() -> str | tuple[Any, ...]
        __reduce_ex__() :: bound method Quux.__reduce_ex__(protocol: SupportsIndex, /) -> str | tuple[Any, ...]
        __repr__() :: bound method Quux.__repr__() -> str
        __setattr__() :: bound method Quux.__setattr__(name: str, value: Any, /)
        __sizeof__() :: bound method Quux.__sizeof__() -> int
        __str__() :: bound method Quux.__str__() -> str
        __subclasshook__() :: bound method type[Quux].__subclasshook__(subclass: type, /) -> bool
        "#);
    }

    #[test]
    fn class_init2() {
        let builder = completion_test_builder(
            "\
class Quux:
    def __init__(self):
        self.foo = 1
        self.bar = 2
        self.baz = 3

quux = Quux()
quux.b<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().type_signatures().build().snapshot(), @"
        bar :: int
        baz :: int
        __getattribute__() :: bound method Quux.__getattribute__(name: str, /) -> Any
        __init_subclass__() :: bound method type[Quux].__init_subclass__()
        __subclasshook__() :: bound method type[Quux].__subclasshook__(subclass: type, /) -> bool
        ");
    }

    #[test]
    fn metaclass1() {
        let builder = completion_test_builder(
            "\
class Meta(type):
    @property
    def meta_attr(self) -> int:
        return 0

class C(metaclass=Meta): ...

C.<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().type_signatures().build().snapshot(), @r#"
        dict(C) :: postfix
        if C:
             :: postfix
        isinstance(C, object) :: postfix
        list(C) :: postfix
        match C:
            case  :: postfix
        meta_attr :: int
        mro() :: bound method <class 'C'>.mro() -> list[type]
        not C :: postfix
        (C) :: postfix
        print(C) :: postfix
        raise C :: postfix
        repr(C) :: postfix
        return C :: postfix
        set(C) :: postfix
        str(C) :: postfix
        tuple(C) :: postfix
        type(C) :: postfix
        while C:
             :: postfix
        yield C :: postfix
        __annotate__() :: (() -> dict[str, AnnotationForm]) | None
        __annotations__ :: dict[str, Any]
        __base__ :: type | None
        __bases__ :: tuple[type, ...]
        __basicsize__ :: int
        __call__() :: bound method <class 'C'>.__call__(...) -> Any
        __class__() :: <class 'Meta'>
        __delattr__() :: def __delattr__(self, name: str, /)
        __dict__ :: dict[str, Any]
        __dictoffset__ :: int
        __dir__() :: def __dir__(self) -> Iterable[str]
        __doc__ :: str | None
        __eq__() :: def __eq__(self, value: object, /) -> bool
        __flags__ :: int
        __format__() :: def __format__(self, format_spec: Literal[""], /) -> str
        __getattribute__() :: def __getattribute__(self, name: str, /) -> Any
        __getstate__() :: def __getstate__(self) -> object
        __hash__() :: def __hash__(self) -> int
        __init__() :: def __init__(self)
        __init_subclass__() :: bound method <class 'C'>.__init_subclass__()
        __instancecheck__() :: bound method <class 'C'>.__instancecheck__(instance: Any, /) -> bool
        __itemsize__ :: int
        __module__ :: str
        __mro__ :: tuple[type, ...]
        __name__ :: str
        __ne__() :: def __ne__(self, value: object, /) -> bool
        __new__() :: def __new__[Self](cls) -> Self
        __or__() :: bound method <class 'C'>.__or__(value: Any, /) -> UnionType | <class 'C'>
        __prepare__() :: bound method <class 'Meta'>.__prepare__(name: str, bases: tuple[type, ...], /, **kwds: Any) -> MutableMapping[str, object]
        __qualname__ :: str
        __reduce__() :: def __reduce__(self) -> str | tuple[Any, ...]
        __reduce_ex__() :: def __reduce_ex__(self, protocol: SupportsIndex, /) -> str | tuple[Any, ...]
        __repr__() :: def __repr__(self) -> str
        __ror__() :: bound method <class 'C'>.__ror__(value: Any, /) -> UnionType | <class 'C'>
        __setattr__() :: def __setattr__(self, name: str, value: Any, /)
        __sizeof__() :: def __sizeof__(self) -> int
        __str__() :: def __str__(self) -> str
        __subclasscheck__() :: bound method <class 'C'>.__subclasscheck__(subclass: type, /) -> bool
        __subclasses__() :: bound method <class 'C'>.__subclasses__[Element]() -> list[type[Element]]
        __subclasshook__() :: bound method <class 'C'>.__subclasshook__(subclass: type, /) -> bool
        __text_signature__ :: str | None
        __type_params__ :: tuple[TypeVar | ParamSpec | TypeVarTuple, ...]
        __weakrefoffset__ :: int
        "#);
    }

    #[test]
    fn metaclass2() {
        let builder = completion_test_builder(
            "\
class Meta(type):
    @property
    def meta_attr(self) -> int:
        return 0

class C(metaclass=Meta): ...

Meta.<CURSOR>
",
        );

        insta::with_settings!({
            // The formatting of some types are different depending on
            // whether we're in release mode or not. These differences
            // aren't really relevant for completion tests AFAIK, so
            // just redact them. ---AG
            filters => [(r"(?m)\s*__(annotations|new|annotate)__.+$", "")]},
            {
                assert_snapshot!(
                    builder.skip_keywords().skip_builtins().type_signatures().build().snapshot(), @r#"
                dict(Meta) :: postfix
                if Meta:
                     :: postfix
                isinstance(Meta, object) :: postfix
                list(Meta) :: postfix
                match Meta:
                    case  :: postfix
                meta_attr :: property
                mro() :: def mro(self) -> list[type]
                not Meta :: postfix
                (Meta) :: postfix
                print(Meta) :: postfix
                raise Meta :: postfix
                repr(Meta) :: postfix
                return Meta :: postfix
                set(Meta) :: postfix
                str(Meta) :: postfix
                tuple(Meta) :: postfix
                type(Meta) :: postfix
                while Meta:
                     :: postfix
                yield Meta :: postfix
                __base__ :: type | None
                __bases__ :: tuple[type, ...]
                __basicsize__ :: int
                __call__() :: def __call__(self, *args: Any, **kwds: Any) -> Any
                __class__() :: <class 'type'>
                __delattr__() :: def __delattr__(self, name: str, /)
                __dict__ :: MappingProxyType[str, Any]
                __dictoffset__ :: int
                __dir__() :: def __dir__(self) -> Iterable[str]
                __doc__ :: str | None
                __eq__() :: def __eq__(self, value: object, /) -> bool
                __flags__ :: int
                __format__() :: def __format__(self, format_spec: Literal[""], /) -> str
                __getattribute__() :: def __getattribute__(self, name: str, /) -> Any
                __getstate__() :: def __getstate__(self) -> object
                __hash__() :: def __hash__(self) -> int
                __init__() :: Overload[(self, o: object, /) -> None, (self, name: str, bases: tuple[type, ...], dict: _TypeNamespace, /, **kwds: Any) -> None]
                __init_subclass__() :: bound method <class 'Meta'>.__init_subclass__()
                __instancecheck__() :: def __instancecheck__(self, instance: Any, /) -> bool
                __itemsize__ :: int
                __module__ :: str
                __mro__ :: tuple[type, ...]
                __name__ :: str
                __ne__() :: def __ne__(self, value: object, /) -> bool
                __or__() :: def __or__[Self](self: Self, value: Any, /) -> UnionType | Self
                __prepare__() :: bound method <class 'Meta'>.__prepare__(name: str, bases: tuple[type, ...], /, **kwds: Any) -> MutableMapping[str, object]
                __qualname__ :: str
                __reduce__() :: def __reduce__(self) -> str | tuple[Any, ...]
                __reduce_ex__() :: def __reduce_ex__(self, protocol: SupportsIndex, /) -> str | tuple[Any, ...]
                __repr__() :: def __repr__(self) -> str
                __ror__() :: def __ror__[Self](self: Self, value: Any, /) -> UnionType | Self
                __setattr__() :: def __setattr__(self, name: str, value: Any, /)
                __sizeof__() :: def __sizeof__(self) -> int
                __str__() :: def __str__(self) -> str
                __subclasscheck__() :: def __subclasscheck__(self, subclass: type, /) -> bool
                __subclasses__() :: def __subclasses__[Element](self: type[Element]) -> list[type[Element]]
                __subclasshook__() :: bound method <class 'Meta'>.__subclasshook__(subclass: type, /) -> bool
                __text_signature__ :: str | None
                __type_params__ :: tuple[TypeVar | ParamSpec | TypeVarTuple, ...]
                __weakrefoffset__ :: int
                "#);
            }
        );
    }

    #[test]
    fn class_init3() {
        let builder = completion_test_builder(
            "\
class Quux:
    def __init__(self):
        self.foo = 1
        self.bar = 2
        self.<CURSOR>
        self.baz = 3
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        bar
        baz
        dict(self)
        foo
        if self:
                    
        isinstance(self, object)
        list(self)
        match self:
                    case 
        not self
        (self)
        print(self)
        raise self
        repr(self)
        return self
        set(self)
        str(self)
        tuple(self)
        type(self)
        while self:
                    
        yield self
        __annotations__
        __class__()
        __delattr__()
        __dict__
        __dir__()
        __doc__
        __eq__()
        __format__()
        __getattribute__()
        __getstate__()
        __hash__()
        __init__()
        __init_subclass__()
        __module__
        __ne__()
        __new__()
        __reduce__()
        __reduce_ex__()
        __repr__()
        __setattr__()
        __sizeof__()
        __str__()
        __subclasshook__()
        ");
    }

    #[test]
    fn class_attributes1() {
        let builder = completion_test_builder(
            "\
class Quux:
    some_attribute: int = 1

    def __init__(self):
        self.foo = 1
        self.bar = 2
        self.baz = 3

    def some_method(self) -> int:
        return 1

    @property
    def some_property(self) -> int:
        return 1

    @classmethod
    def some_class_method(self) -> int:
        return 1

    @staticmethod
    def some_static_method(self) -> int:
        return 1

Quux.<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().type_signatures().build().snapshot(), @r#"
        dict(Quux) :: postfix
        if Quux:
             :: postfix
        isinstance(Quux, object) :: postfix
        list(Quux) :: postfix
        match Quux:
            case  :: postfix
        mro() :: bound method <class 'Quux'>.mro() -> list[type]
        not Quux :: postfix
        (Quux) :: postfix
        print(Quux) :: postfix
        raise Quux :: postfix
        repr(Quux) :: postfix
        return Quux :: postfix
        set(Quux) :: postfix
        some_attribute :: int
        some_class_method() :: bound method <class 'Quux'>.some_class_method() -> int
        some_method() :: def some_method(self) -> int
        some_property :: property
        some_static_method() :: def some_static_method(self) -> int
        str(Quux) :: postfix
        tuple(Quux) :: postfix
        type(Quux) :: postfix
        while Quux:
             :: postfix
        yield Quux :: postfix
        __annotate__() :: (() -> dict[str, AnnotationForm]) | None
        __annotations__ :: dict[str, Any]
        __base__ :: type | None
        __bases__ :: tuple[type, ...]
        __basicsize__ :: int
        __call__() :: bound method <class 'Quux'>.__call__(...) -> Any
        __class__() :: <class 'type'>
        __delattr__() :: def __delattr__(self, name: str, /)
        __dict__ :: dict[str, Any]
        __dictoffset__ :: int
        __dir__() :: def __dir__(self) -> Iterable[str]
        __doc__ :: str | None
        __eq__() :: def __eq__(self, value: object, /) -> bool
        __flags__ :: int
        __format__() :: def __format__(self, format_spec: Literal[""], /) -> str
        __getattribute__() :: def __getattribute__(self, name: str, /) -> Any
        __getstate__() :: def __getstate__(self) -> object
        __hash__() :: def __hash__(self) -> int
        __init__() :: def __init__(self)
        __init_subclass__() :: bound method <class 'Quux'>.__init_subclass__()
        __instancecheck__() :: bound method <class 'Quux'>.__instancecheck__(instance: Any, /) -> bool
        __itemsize__ :: int
        __module__ :: str
        __mro__ :: tuple[type, ...]
        __name__ :: str
        __ne__() :: def __ne__(self, value: object, /) -> bool
        __new__() :: def __new__[Self](cls) -> Self
        __or__() :: bound method <class 'Quux'>.__or__(value: Any, /) -> UnionType | <class 'Quux'>
        __prepare__() :: bound method <class 'type'>.__prepare__(name: str, bases: tuple[type, ...], /, **kwds: Any) -> MutableMapping[str, object]
        __qualname__ :: str
        __reduce__() :: def __reduce__(self) -> str | tuple[Any, ...]
        __reduce_ex__() :: def __reduce_ex__(self, protocol: SupportsIndex, /) -> str | tuple[Any, ...]
        __repr__() :: def __repr__(self) -> str
        __ror__() :: bound method <class 'Quux'>.__ror__(value: Any, /) -> UnionType | <class 'Quux'>
        __setattr__() :: def __setattr__(self, name: str, value: Any, /)
        __sizeof__() :: def __sizeof__(self) -> int
        __str__() :: def __str__(self) -> str
        __subclasscheck__() :: bound method <class 'Quux'>.__subclasscheck__(subclass: type, /) -> bool
        __subclasses__() :: bound method <class 'Quux'>.__subclasses__[Element]() -> list[type[Element]]
        __subclasshook__() :: bound method <class 'Quux'>.__subclasshook__(subclass: type, /) -> bool
        __text_signature__ :: str | None
        __type_params__ :: tuple[TypeVar | ParamSpec | TypeVarTuple, ...]
        __weakrefoffset__ :: int
        "#);
    }

    #[test]
    fn enum_attributes() {
        let builder = completion_test_builder(
            "\
from enum import Enum

class Answer(Enum):
    NO = 0
    YES = 1

Answer.<CURSOR>
",
        );

        insta::with_settings!({
            // See above: filter out some members which contain @Todo types that are
            // rendered differently in release mode.
            filters => [(r"(?m)\s*__(call|reduce_ex|annotate|signature)__.+$", "")]},
            {
                assert_snapshot!(
                    builder.skip_keywords().skip_builtins().type_signatures().build().snapshot(), @"
                NO :: Literal[Answer.NO]
                YES :: Literal[Answer.YES]
                {item: item for item in Answer} :: postfix
                (item for item in Answer) :: postfix
                [item for item in Answer] :: postfix
                {item for item in Answer} :: postfix
                dict(Answer) :: postfix
                for index, item in enumerate(Answer):
                     :: postfix
                for item in Answer:
                     :: postfix
                for index, item in enumerate(Answer):
                     :: postfix
                if Answer:
                     :: postfix
                isinstance(Answer, object) :: postfix
                for item in Answer:
                     :: postfix
                for index, item in enumerate(Answer):
                     :: postfix
                len(Answer) :: postfix
                list(Answer) :: postfix
                match Answer:
                    case  :: postfix
                mro() :: bound method <class 'Answer'>.mro() -> list[type]
                name :: enum.property
                not Answer :: postfix
                (Answer) :: postfix
                print(Answer) :: postfix
                raise Answer :: postfix
                repr(Answer) :: postfix
                return Answer :: postfix
                set(Answer) :: postfix
                str(Answer) :: postfix
                tuple(Answer) :: postfix
                type(Answer) :: postfix
                value :: enum.property
                while Answer:
                     :: postfix
                yield Answer :: postfix
                __annotations__ :: dict[str, Any]
                __base__ :: type | None
                __bases__ :: tuple[type, ...]
                __basicsize__ :: int
                __bool__() :: bound method <class 'Answer'>.__bool__() -> Literal[True]
                __class__() :: <class 'EnumMeta'>
                __contains__() :: bound method <class 'Answer'>.__contains__(value: object) -> bool
                __copy__() :: def __copy__[Self](self) -> Self
                __deepcopy__() :: def __deepcopy__[Self](self, memo: Any) -> Self
                __delattr__() :: def __delattr__(self, name: str, /)
                __dict__ :: dict[str, Any]
                __dictoffset__ :: int
                __dir__() :: def __dir__(self) -> list[str]
                __doc__ :: str | None
                __eq__() :: def __eq__(self, value: object, /) -> bool
                __flags__ :: int
                __format__() :: def __format__(self, format_spec: str) -> str
                __getattribute__() :: def __getattribute__(self, name: str, /) -> Any
                __getitem__() :: bound method <class 'Answer'>.__getitem__(name: str) -> Answer
                __getstate__() :: def __getstate__(self) -> object
                __hash__() :: def __hash__(self) -> int
                __init__() :: def __init__(self)
                __init_subclass__() :: bound method <class 'Answer'>.__init_subclass__()
                __instancecheck__() :: bound method <class 'Answer'>.__instancecheck__(instance: Any, /) -> bool
                __itemsize__ :: int
                __iter__() :: bound method <class 'Answer'>.__iter__() -> Iterator[Answer]
                __len__() :: bound method <class 'Answer'>.__len__() -> int
                __members__ :: MappingProxyType[str, Answer]
                __module__ :: str
                __mro__ :: tuple[type, ...]
                __name__ :: str
                __ne__() :: def __ne__(self, value: object, /) -> bool
                __new__() :: def __new__[Self](cls, value: object) -> Self
                __or__() :: bound method <class 'Answer'>.__or__(value: Any, /) -> UnionType | <class 'Answer'>
                __order__ :: str
                __prepare__() :: bound method <class 'EnumMeta'>.__prepare__(cls: str, bases: tuple[type, ...], **kwds: Any) -> _EnumDict
                __qualname__ :: str
                __reduce__() :: def __reduce__(self) -> str | tuple[Any, ...]
                __repr__() :: def __repr__(self) -> str
                __reversed__() :: bound method <class 'Answer'>.__reversed__() -> Iterator[Answer]
                __ror__() :: bound method <class 'Answer'>.__ror__(value: Any, /) -> UnionType | <class 'Answer'>
                __setattr__() :: def __setattr__(self, name: str, value: Any, /)
                __sizeof__() :: def __sizeof__(self) -> int
                __str__() :: def __str__(self) -> str
                __subclasscheck__() :: bound method <class 'Answer'>.__subclasscheck__(subclass: type, /) -> bool
                __subclasses__() :: bound method <class 'Answer'>.__subclasses__[Element]() -> list[type[Element]]
                __subclasshook__() :: bound method <class 'Answer'>.__subclasshook__(subclass: type, /) -> bool
                __text_signature__ :: str | None
                __type_params__ :: tuple[TypeVar | ParamSpec | TypeVarTuple, ...]
                __weakrefoffset__ :: int
                _add_alias_() :: def _add_alias_(self, name: str)
                _add_value_alias_() :: def _add_value_alias_(self, value: Any)
                _generate_next_value_() :: def _generate_next_value_(name: str, start: int, count: int, last_values: list[Any]) -> Any
                _ignore_ :: str | list[str]
                _member_map_ :: dict[str, Enum]
                _member_names_ :: list[str]
                _missing_() :: bound method <class 'Answer'>._missing_(value: object) -> Any
                _name_ :: str
                _order_ :: str
                _value2member_map_ :: dict[Any, Enum]
                _value_ :: Any
                ");
            }
        );
    }

    #[test]
    fn namedtuple_methods() {
        let builder = completion_test_builder(
            "\
from typing import NamedTuple

class Quux(NamedTuple):
    x: int
    y: str

quux = Quux()
quux.<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().type_signatures().build().snapshot(), @r#"
        {item: item for item in quux} :: postfix
        (item for item in quux) :: postfix
        [item for item in quux] :: postfix
        {item for item in quux} :: postfix
        count() :: bound method Quux.count(value: Any, /) -> int
        dict(quux) :: postfix
        for index, item in enumerate(quux):
             :: postfix
        for item in quux:
             :: postfix
        for index, item in enumerate(quux):
             :: postfix
        if quux:
             :: postfix
        index() :: bound method Quux.index(value: Any, start: SupportsIndex = 0, stop: SupportsIndex = ..., /) -> int
        isinstance(quux, object) :: postfix
        for item in quux:
             :: postfix
        for index, item in enumerate(quux):
             :: postfix
        len(quux) :: postfix
        list(quux) :: postfix
        match quux:
            case  :: postfix
        not quux :: postfix
        (quux) :: postfix
        print(quux) :: postfix
        raise quux :: postfix
        repr(quux) :: postfix
        return quux :: postfix
        set(quux) :: postfix
        str(quux) :: postfix
        tuple(quux) :: postfix
        type(quux) :: postfix
        while quux:
             :: postfix
        x :: int
        y :: str
        yield quux :: postfix
        __add__() :: Overload[(value: tuple[int | str, ...], /) -> tuple[int | str, ...], [T](value: tuple[T, ...], /) -> tuple[int | str | T, ...]]
        __annotations__ :: dict[str, Any]
        __class__() :: type[Quux]
        __class_getitem__() :: bound method type[Quux].__class_getitem__(item: Any, /) -> GenericAlias
        __contains__() :: bound method Quux.__contains__(key: Overlapping[int | str], /) -> bool
        __delattr__() :: bound method Quux.__delattr__(name: str, /)
        __dict__ :: dict[str, Any]
        __dir__() :: bound method Quux.__dir__() -> Iterable[str]
        __doc__ :: str | None
        __eq__() :: bound method Quux.__eq__(value: object, /) -> bool
        __format__() :: bound method Quux.__format__(format_spec: Literal[""], /) -> str
        __ge__() :: bound method Quux.__ge__(value: tuple[int | str, ...], /) -> bool
        __getattribute__() :: bound method Quux.__getattribute__(name: str, /) -> Any
        __getitem__() :: Overload[(index: Literal[-2, 0], /) -> int, (index: Literal[-1, 1], /) -> str, (index: SupportsIndex, /) -> int | str, (index: slice[SupportsIndex | None, SupportsIndex | None, SupportsIndex | None], /) -> tuple[int | str, ...]]
        __getstate__() :: bound method Quux.__getstate__() -> object
        __gt__() :: bound method Quux.__gt__(value: tuple[int | str, ...], /) -> bool
        __hash__() :: bound method Quux.__hash__() -> int
        __init__() :: bound method Quux.__init__()
        __init_subclass__() :: bound method type[Quux].__init_subclass__()
        __iter__() :: bound method Quux.__iter__() -> Iterator[int | str]
        __le__() :: bound method Quux.__le__(value: tuple[int | str, ...], /) -> bool
        __len__() :: () -> Literal[2]
        __lt__() :: bound method Quux.__lt__(value: tuple[int | str, ...], /) -> bool
        __match_args__ :: tuple[str, ...]
        __module__ :: str
        __mul__() :: bound method Quux.__mul__(value: SupportsIndex, /) -> tuple[int | str, ...]
        __ne__() :: bound method Quux.__ne__(value: object, /) -> bool
        __new__() :: (x: int, y: str) -> Quux
        __orig_bases__ :: tuple[Any, ...]
        __reduce__() :: bound method Quux.__reduce__() -> str | tuple[Any, ...]
        __reduce_ex__() :: bound method Quux.__reduce_ex__(protocol: SupportsIndex, /) -> str | tuple[Any, ...]
        __replace__() :: bound method NamedTupleFallback.__replace__(**kwargs: Any) -> NamedTupleFallback
        __repr__() :: bound method Quux.__repr__() -> str
        __reversed__() :: bound method Quux.__reversed__() -> Iterator[int | str]
        __rmul__() :: bound method Quux.__rmul__(value: SupportsIndex, /) -> tuple[int | str, ...]
        __setattr__() :: bound method Quux.__setattr__(name: str, value: Any, /)
        __sizeof__() :: bound method Quux.__sizeof__() -> int
        __str__() :: bound method Quux.__str__() -> str
        __subclasshook__() :: bound method type[Quux].__subclasshook__(subclass: type, /) -> bool
        _asdict() :: bound method NamedTupleFallback._asdict() -> dict[str, Any]
        _field_defaults :: dict[str, Any]
        _fields :: tuple[str, ...]
        _make() :: bound method type[NamedTupleFallback]._make(iterable: Iterable[Any]) -> NamedTupleFallback
        _replace() :: bound method NamedTupleFallback._replace(**kwargs: Any) -> NamedTupleFallback
        "#);
    }

    #[test]
    fn call_prefix1() {
        let builder = completion_test_builder(
            "\
def bar(okay=None): ...

foo = 1

bar(o<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        okay=
        foo
        "
        );
    }

    #[test]
    fn call_keyword_argument_before_next_statement() {
        let builder = completion_test_builder(
            r#"
            print(<CURSOR>
            if True: pass
            "#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        end=
        file=
        flush=
        sep=
        "
        );
    }

    #[test]
    fn call_keyword_only_argument() {
        let builder = completion_test_builder(
            "\
def bar(*, okay): ...

foo = 1

bar(o<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        okay=
        foo
        "
        );
    }

    // Regression test for https://github.com/astral-sh/ty/issues/3803
    #[test]
    fn call_keyword_only_argument_between_variadic_parameters() {
        completion_test_builder(
            "\
def func(*args, special, **kw): ...

func(sp<CURSOR>
",
        )
        .skip_keywords()
        .skip_builtins()
        .skip_auto_import()
        .build()
        .contains("special");
    }

    #[test]
    fn call_keyword_only_argument_between_variadic_parameters_after_positional_argument() {
        completion_test_builder(
            "\
def func(arg1, *arg2, special, **kw): ...

func(sp<CURSOR>
",
        )
        .skip_keywords()
        .skip_builtins()
        .skip_auto_import()
        .build()
        .contains("special");
    }

    #[test]
    fn call_multiple_keyword_arguments() {
        let builder = completion_test_builder(
            "\
def foo(bar, baz, barbaz): ...

foo(b<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        bar=
        barbaz=
        baz=
        "
        );
    }

    #[test]
    fn call_keyword_argument_specialized_in_unmatched_overload() {
        let builder = completion_test_builder(
            r#"
from typing import Literal, overload

@overload
def select[T](key: Literal["number"], value: T, *, fallback: T | None = None) -> T: ...
@overload
def select(key: Literal["text"], value: str) -> str: ...
def select(key, value, *, fallback=None): return value

def use(value: str):
    select("text", value, <CURSOR>)
"#,
        );

        assert_snapshot!(
            builder.filter(|c| c.name == "fallback").type_signatures().build().snapshot(),
            @"fallback= :: str | None"
        );
    }

    #[test]
    fn call_multiple_keyword_arguments_some_set() {
        let builder = completion_test_builder(
            "\
def foo(bar, baz): ...

foo(bar=1, b<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"baz="
        );
    }

    /// basedpython: inside the brackets of a generic, its type parameters complete as keyword
    /// fields
    #[test]
    fn subscript_type_parameter_keyword_fields() {
        let snapshot = CursorTest::builder()
            .source(
                "main.by",
                "\
class A[Foo]

A[F<CURSOR>]
",
            )
            .completion_test_builder()
            .skip_keywords()
            .skip_builtins()
            .skip_auto_import()
            .build()
            .snapshot();

        assert_snapshot!(snapshot, @"Foo=");
    }

    /// a positional-only type parameter, a variadic one and one already named take no keyword
    #[test]
    fn subscript_type_parameter_keyword_fields_some_set() {
        let snapshot = CursorTest::builder()
            .source(
                "main.by",
                "\
class A[First, /, Second, Third, *Rest]

x: A[int, Third=str, <CURSOR>]
",
            )
            .completion_test_builder()
            .filter(|completion| {
                completion
                    .insert
                    .as_deref()
                    .is_some_and(|insert| insert.ends_with('='))
            })
            .build()
            .snapshot();

        assert_snapshot!(snapshot, @"Second=");
    }

    #[test]
    fn subscript_type_parameter_keyword_fields_of_a_type_alias_and_a_function() {
        let fields = |source: &str| {
            CursorTest::builder()
                .source("main.by", source)
                .completion_test_builder()
                .filter(|completion| {
                    completion
                        .insert
                        .as_deref()
                        .is_some_and(|insert| insert.ends_with('='))
                })
                .build()
                .snapshot()
        };

        assert_snapshot!(fields("type Pair[First, Second] = tuple[First, Second]\nx: Pair[<CURSOR>]\n"), @"
        First=
        Second=
        ");
        assert_snapshot!(fields("def f[T]() -> object:\n    return T\nf[<CURSOR>]()\n"), @"T=");
    }

    /// the value of a keyword field is a type, not another field
    #[test]
    fn subscript_type_parameter_keyword_field_value() {
        let snapshot = CursorTest::builder()
            .source(
                "main.by",
                "\
class A[Foo, Bar]

x: A[Foo=<CURSOR>]
",
            )
            .completion_test_builder()
            .filter(|completion| {
                completion
                    .insert
                    .as_deref()
                    .is_some_and(|insert| insert.ends_with('='))
            })
            .build()
            .snapshot();

        assert_snapshot!(snapshot, @"<No completions found after filtering out completions>");
    }

    /// a `.py` subscript has no keyword fields
    #[test]
    fn subscript_type_parameter_keyword_fields_in_python() {
        let snapshot = completion_test_builder(
            "\
class A[Foo]: ...

A[F<CURSOR>]
",
        )
        .filter(|completion| {
            completion
                .insert
                .as_deref()
                .is_some_and(|insert| insert.ends_with('='))
        })
        .build()
        .snapshot();

        assert_snapshot!(snapshot, @"<No completions found after filtering out completions>");
    }

    /// basedpython: the keyword fields completion offers at `<CURSOR>` in a `.by` file
    fn keyword_field_completions(source: &str) -> String {
        CursorTest::builder()
            .source("main.by", source)
            .completion_test_builder()
            .filter(|completion| {
                completion
                    .insert
                    .as_deref()
                    .is_some_and(|insert| insert.ends_with('='))
            })
            .build()
            .snapshot()
    }

    /// with a keyword-variadic pack every keyword is one of its fields, so none names a type
    /// parameter
    #[test]
    fn subscript_type_parameter_keyword_fields_with_a_keyword_pack() {
        assert_snapshot!(
            keyword_field_completions("class A[T, **Kw]\n\nx: A[<CURSOR>]\n"),
            @"<No completions found after filtering out completions>",
        );
    }

    /// inside a type argument the cursor is where that type's own parts are written
    #[test]
    fn subscript_type_parameter_keyword_fields_inside_a_type_argument() {
        assert_snapshot!(
            keyword_field_completions("class A[Foo]\n\nx: A[int | <CURSOR>]\n"),
            @"<No completions found after filtering out completions>",
        );
        assert_snapshot!(
            keyword_field_completions(
                "from typing import Literal\n\nclass A[Foo]\n\nx: A[Literal[\"a\", <CURSOR>]]\n",
            ),
            @"<No completions found after filtering out completions>",
        );
        assert_snapshot!(
            keyword_field_completions("class A[**Foo]\n\nx: A[[int, <CURSOR>]]\n"),
            @"<No completions found after filtering out completions>",
        );
    }

    /// `tuple[...]` is a special form, and a type decoration's decorator is metadata
    #[test]
    fn subscript_type_parameter_keyword_fields_of_special_subscripts() {
        assert_snapshot!(
            keyword_field_completions("x: tuple[<CURSOR>]\n"),
            @"<No completions found after filtering out completions>",
        );
        assert_snapshot!(
            keyword_field_completions("class Gen[T]\n\nx: @Gen in<CURSOR>\n"),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn call_arguments_multi_def() {
        let builder = completion_test_builder(
            "\
def abc(okay, x): ...
def bar(not_okay, y): ...
def baz(foobarbaz, z): ...

abc(o<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"okay="
        );
    }

    #[test]
    fn call_arguments_cursor_middle() {
        let builder = completion_test_builder(
            "\
def abc(okay, foo, bar, baz): ...

abc(okay=1, ba<CURSOR> baz=5
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"bar="
        );
    }

    #[test]
    fn call_positional_only_argument() {
        // If the parameter is positional only we don't
        // want to suggest it as specifying by name
        // is not valid.
        let builder = completion_test_builder(
            "\
def bar(okay, /): ...

foo = 1

bar(o<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"foo"
        );
    }

    #[test]
    fn call_positional_only_keyword_only_argument_mix() {
        // If the parameter is positional only we don't
        // want to suggest it as specifying by name
        // is not valid.
        let builder = completion_test_builder(
            "\
def bar(not_okay, no, /, okay, *, okay_abc, okay_okay): ...

foo = 1

bar(o<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        okay=
        okay_abc=
        okay_okay=
        foo
        "
        );
    }

    #[test]
    fn call_bare_paramspec_has_no_keyword_argument_completions() {
        let builder = completion_test_builder(
            "\
from typing import Callable, ParamSpec

P = ParamSpec(\"P\")
sentinel = 1

def takes(f: Callable[P, None]) -> None:
    f(<CURSOR>
",
        )
        .skip_keywords()
        .skip_builtins()
        .skip_auto_import();
        let completions = builder.build();

        completions.contains("sentinel");

        let keyword_argument_completions = completions
            .completions()
            .iter()
            .filter_map(|completion| {
                completion
                    .insert
                    .as_deref()
                    .filter(|insert| insert.ends_with('='))
            })
            .collect::<Vec<_>>();

        // Bare `ParamSpec` signatures are rendered as a synthetic parameter for
        // signature help, but they don't correspond to a valid keyword argument.
        assert!(
            keyword_argument_completions.is_empty(),
            "Unexpected keyword argument completions: {keyword_argument_completions:?}",
        );
    }

    #[test]
    fn call_blank1() {
        let builder = completion_test_builder(
            "\
def bar(okay=None): ...

foo = 1

bar(<CURSOR>
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        okay=
        bar()
        foo
        ");
    }

    #[test]
    fn call_attribute_argument_no_arg_completions() {
        let builder = completion_test_builder(
            "\
class A:
    class B:
        class C: ...

def f(aaaa): ...

f(A.B.<CURSOR>)
",
        );

        builder
            .skip_keywords()
            .skip_builtins()
            .build()
            .contains("C")
            .not_contains("aaaa");
    }

    #[test]
    fn duplicate1() {
        let builder = completion_test_builder(
            "\
def foo(): ...

class C:
    def foo(self): ...
    def bar(self):
        f<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        foo()
        self
        ");
    }

    #[test]
    fn instance_methods_are_not_regular_functions1() {
        let builder = completion_test_builder(
            "\
class C:
    def foo(self): ...

<CURSOR>
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"C()");
    }

    #[test]
    fn instance_methods_are_not_regular_functions2() {
        let builder = completion_test_builder(
            "\
class C:
    def foo(self): ...
    def bar(self):
        f<CURSOR>
",
        );

        // FIXME: Should NOT include `foo` here, since
        // that is only a method that can be called on
        // `self`.
        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
        foo()
        self
        ");
    }

    #[test]
    fn identifier_keyword_clash1() {
        let builder = completion_test_builder(
            "\
classy_variable_name = 1

class<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"
            classy_variable_name
            @dataclass
            class MyData:
                field: int
            ",
        );
    }

    #[test]
    fn identifier_keyword_clash2() {
        let builder = completion_test_builder(
            "\
some_symbol = 1

print(f\"{some<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"some_symbol",
        );
    }

    #[test]
    fn statically_unreachable_symbols() {
        let builder = completion_test_builder(
            "\
if 1 + 2 != 3:
    hidden_symbol = 1

hidden_<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn completions_inside_unreachable_sections() {
        let builder = completion_test_builder(
            "\
import sys

if sys.platform == \"not-my-current-platform\":
    only_available_in_this_branch = 1

    on<CURSOR>
",
        );

        // TODO: ideally, `only_available_in_this_branch` should be available here, but we
        // currently make no effort to provide a good IDE experience within sections that
        // are unreachable
        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    /// an unimported name is offered when the letters typed start where one of its words does,
    /// not when it merely contains them in order
    #[test]
    fn auto_import_matches_from_a_word_start() {
        let builder = completion_test_builder(
            "\
ret<CURSOR>
",
        );

        let test = builder.build();
        test.contains("return");
        assert!(
            test.completions()
                .iter()
                .filter(|completion| completion.module_name.is_some())
                .all(|completion| super::matches_from_a_word_start("ret", &completion.name)),
            "an import was offered for a name `ret` does not start a word of",
        );
        assert!(super::matches_from_a_word_start("rt", "reveal_type"));
        assert!(super::matches_from_a_word_start("ret", "NoReturn"));
        assert!(!super::matches_from_a_word_start("ret", "secrets"));
        assert!(!super::matches_from_a_word_start("ret", "urlretrieve"));
        // the last capital of a run of them starts the word it leads, and a letter after a digit
        // starts one
        assert!(super::matches_from_a_word_start("ser", "HTTPServer"));
        assert!(super::matches_from_a_word_start("http", "HTTPServer"));
        assert!(!super::matches_from_a_word_start("tps", "HTTPServer"));
        assert!(super::matches_from_a_word_start("sum", "md5sum"));
        assert!(super::matches_from_a_word_start("ser", "Base64Serializer"));
        assert!(!super::matches_from_a_word_start("um", "md5sum"));
    }

    #[test]
    fn star_import() {
        let builder = completion_test_builder(
            "\
from typing import *

Re<CURSOR>
",
        );

        // `ReadableBuffer` is a symbol in `typing`, but it is not re-exported, so the star import
        // does not bring it into scope: it is offered only as an import from `_typeshed`
        let test = builder.build();
        test.contains("Reversible");
        assert!(
            test.completions()
                .iter()
                .all(|completion| completion.name != "ReadableBuffer"
                    || completion
                        .module_name
                        .is_some_and(|module| module.as_str() == "_typeshed")),
            "Expected `ReadableBuffer` to be offered only as an import from `_typeshed`",
        );
    }

    #[test]
    fn attribute_access_empty_list() {
        let builder = completion_test_builder(
            "\
[].<CURSOR>
",
        );
        builder.build().contains("append");
    }

    #[test]
    fn attribute_access_empty_dict() {
        let builder = completion_test_builder(
            "\
{}.<CURSOR>
",
        );

        builder.build().contains("values").not_contains("add");
    }

    #[test]
    fn attribute_access_set() {
        let builder = completion_test_builder(
            "\
{1}.<CURSOR>
",
        );

        builder.build().contains("add").not_contains("values");
    }

    #[test]
    fn attribute_access_set_keyword_prefix() {
        // the `.isinstance` postfix template rewrites the set, which is not the builtin leaking in
        let builder = completion_test_builder(
            "\
{1}.is<CURSOR>
",
        )
        .filter(|c| c.detail.as_deref() != Some("postfix"));

        builder
            .build()
            .contains("isdisjoint")
            .not_contains("isinstance");
    }

    #[test]
    fn attribute_access_cursor_inside_existing_name() {
        // basedpython completes a method with its parentheses unless a `(` follows the name
        // the cursor is in
        for (expression, expected) in [
            ("service.client.<CURSOR>call()", "call()\nclose()"),
            ("service.client.ca<CURSOR>ll().upper()", "call"),
        ] {
            let source = format!(
                "
                class Client:
                    def call(self) -> str: ...
                    def close(self) -> None: ...

                class Service:
                    client: Client
                    cancel: int

                service = Service()
                {expression}
                ",
            );
            let builder = completion_test_builder(&source)
                .skip_auto_import()
                .skip_dunders()
                .skip_postfix_templates();

            let completions = builder.build();

            assert_eq!(completions.snapshot(), expected, "{expression}");
        }
    }

    #[test]
    fn attribute_access_cursor_before_following_dot() {
        for expression in [
            "service.client<CURSOR>.client_only",
            "service. <CURSOR>.client_only",
        ] {
            let source = format!(
                "
                class Client:
                    client_only: int

                class Service:
                    client: Client

                service = Service()
                {expression}
                ",
            );
            let builder = completion_test_builder(&source)
                .skip_auto_import()
                .skip_dunders()
                .skip_postfix_templates();

            let completions = builder.build();

            assert_eq!(completions.snapshot(), "client", "{expression}");
        }
    }

    #[test]
    fn attribute_parens() {
        let builder = completion_test_builder(
            "\
class A:
    x: str

a = A()
(a).<CURSOR>
",
        );

        builder.build().contains("x");
    }

    #[test]
    fn attribute_double_parens() {
        let builder = completion_test_builder(
            "\
class A:
    x: str

a = A()
((a)).<CURSOR>
",
        );

        builder.build().contains("x");
    }

    #[test]
    fn attribute_on_constructor_directly() {
        let builder = completion_test_builder(
            "\
class A:
    x: str

A().<CURSOR>
",
        );

        builder.build().contains("x");
    }

    #[test]
    fn attribute_not_on_integer() {
        let builder = completion_test_builder(
            "\
3.<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn attribute_on_integer() {
        let builder = completion_test_builder(
            "\
(3).<CURSOR>
",
        );

        builder.build().contains("bit_length");
    }

    #[test]
    fn no_completions_in_number_literal() {
        for source in [
            "def f():\n    a = 1<CURSOR>\n",
            "a = 1j<CURSOR>\n",
            "a = 0x1f<CURSOR>\n",
            "a = 1_000<CURSOR>\n",
            "a = 12<CURSOR>34\n",
            "a = 1.5<CURSOR>\n",
            "a = 1.<CURSOR>\n",
            // the tokenizer cannot read these yet
            "a = 0b<CURSOR>\n",
            "a = 0x<CURSOR>\n",
            // nor these, which it splits into a number and a name
            "a = 1e<CURSOR>\n",
            "a = 1.5e<CURSOR>\n",
            "a = 1if<CURSOR>\n",
            "a = f\"{1<CURSOR>}\"\n",
        ] {
            // a name for the `e` of `1e` and the `if` of `1if` to match, were they read as names
            let builder = completion_test_builder(&format!("else_ = 1\n{source}"));
            assert_eq!(
                builder.build().snapshot(),
                "<No completions found>",
                "{source:?}"
            );
        }
    }

    #[test]
    fn completions_after_number_literal_and_space() {
        for source in [
            "a = 1 <CURSOR>\n",
            "a = 1.5 <CURSOR>\n",
            "a = 1j <CURSOR>\n",
        ] {
            completion_test_builder(source).build().contains("if");
        }
    }

    #[test]
    fn completions_for_name_ending_in_digits() {
        completion_test_builder("x10 = 1\na = x1<CURSOR>\n")
            .build()
            .contains("x10");
    }

    #[test]
    fn attribute_on_float() {
        let builder = completion_test_builder(
            "\
3.14.<CURSOR>
",
        );

        builder.build().contains("conjugate");
    }

    #[test]
    fn nested_attribute_access1() {
        let builder = completion_test_builder(
            "\
class A:
    x: str

class B:
    a: A

b = B()
b.a.<CURSOR>
",
        );

        assert_snapshot!(builder.skip_dunders().build().snapshot(),
        @"
        dict(b.a)
        if b.a:
            
        isinstance(b.a, object)
        list(b.a)
        match b.a:
            case 
        not b.a
        (b.a)
        print(b.a)
        raise b.a
        repr(b.a)
        return b.a
        set(b.a)
        str(b.a)
        tuple(b.a)
        type(b.a)
        while b.a:
            
        x
        yield b.a
        ");
    }

    #[test]
    fn nested_attribute_access2() {
        let builder = completion_test_builder(
            "\
class B:
    c: int

class A:
    b: B

a = A()
([1] + [a.b.<CURSOR>] + [3]).pop()
",
        );

        builder
            .build()
            .contains("c")
            .not_contains("b")
            .not_contains("pop");
    }

    #[test]
    fn nested_attribute_access3() {
        let builder = completion_test_builder(
            "\
a = A()
([1] + [\"abc\".<CURSOR>] + [3]).pop()
",
        );

        builder
            .build()
            .contains("capitalize")
            .not_contains("append")
            .not_contains("pop");
    }

    #[test]
    fn nested_attribute_access4() {
        let builder = completion_test_builder(
            "\
class B:
    c: int

class A:
    b: B

def foo() -> A:
    return A()

foo().<CURSOR>
",
        );

        builder.build().contains("b").not_contains("c");
    }

    #[test]
    fn nested_attribute_access5() {
        let builder = completion_test_builder(
            "\
class B:
    c: int

class A:
    b: B

def foo() -> A:
    return A()

foo().b.<CURSOR>
",
        );

        builder.build().contains("c").not_contains("b");
    }

    #[test]
    fn betwixt_attribute_access1() {
        let builder = completion_test_builder(
            "\
class Foo:
    xyz: str

class Bar:
    foo: Foo

class Quux:
    bar: Bar

quux = Quux()
quux.<CURSOR>.foo.xyz
",
        );

        builder
            .build()
            .contains("bar")
            .not_contains("xyz")
            .not_contains("foo");
    }

    #[test]
    fn betwixt_attribute_access2() {
        let builder = completion_test_builder(
            "\
class Foo:
    xyz: str

class Bar:
    foo: Foo

class Quux:
    bar: Bar

quux = Quux()
quux.b<CURSOR>.foo.xyz
",
        );

        builder
            .build()
            .contains("bar")
            .not_contains("xyz")
            .not_contains("foo");
    }

    #[test]
    fn betwixt_attribute_access3() {
        let builder = completion_test_builder(
            "\
class Foo:
    xyz: str

class Bar:
    foo: Foo

class Quux:
    bar: Bar

quux = Quux()
<CURSOR>.foo.xyz
",
        );

        builder.build().contains("quux");
    }

    #[test]
    fn betwixt_attribute_access4() {
        let builder = completion_test_builder(
            "\
class Foo:
    xyz: str

class Bar:
    foo: Foo

class Quux:
    bar: Bar

quux = Quux()
q<CURSOR>.foo.xyz
",
        );

        builder.build().contains("quux");
    }

    #[test]
    fn ellipsis1() {
        let builder = completion_test_builder(
            "\
...<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn ellipsis2() {
        let builder = completion_test_builder(
            "\
....<CURSOR>
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"
        dict(...)
        if ...:
            
        isinstance(..., object)
        list(...)
        match ...:
            case 
        not ...
        (...)
        print(...)
        raise ...
        repr(...)
        return ...
        set(...)
        str(...)
        tuple(...)
        type(...)
        while ...:
            
        yield ...
        __annotations__
        __class__()
        __delattr__()
        __dict__
        __dir__()
        __doc__
        __eq__()
        __format__()
        __getattribute__()
        __getstate__()
        __hash__()
        __init__()
        __init_subclass__()
        __module__
        __ne__()
        __new__()
        __reduce__()
        __reduce_ex__()
        __repr__()
        __setattr__()
        __sizeof__()
        __str__()
        __subclasshook__()
        ");
    }

    #[test]
    fn ellipsis3() {
        let builder = completion_test_builder(
            "\
class Foo: ...<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn ordering() {
        let builder = completion_test_builder(
            "\
class A:
    foo: str
    _foo: str
    __foo__: str
    __foo: str
    FOO: str
    _FOO: str
    __FOO__: str
    __FOO: str

A.<CURSOR>
",
        );

        assert_snapshot!(
            builder.filter(|c| c.name.contains("FOO") || c.name.contains("foo")).build().snapshot(),
            @"
        FOO
        foo
        __FOO__
        __foo__
        _FOO
        __FOO
        __foo
        _foo
        ",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_function_identifier1() {
        let builder = completion_test_builder(
            "\
def m<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_function_identifier2() {
        let builder = completion_test_builder(
            "\
def m<CURSOR>(): pass
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn fscope_id_missing_function_identifier3() {
        let builder = completion_test_builder(
            "\
def m(): pass
<CURSOR>
",
        );

        assert_snapshot!(builder.skip_keywords().skip_builtins().build().snapshot(), @"m()");
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_class_identifier1() {
        let builder = completion_test_builder(
            "\
class M<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_type_alias1() {
        let builder = completion_test_builder(
            "\
Fo<CURSOR> = float
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"Fo()",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_import1() {
        let builder = completion_test_builder(
            "\
import fo<CURSOR>
",
        );

        // This snapshot would generate a big list of modules,
        // which is kind of annoying. So just assert that it
        // runs without panicking and produces some non-empty
        // output.
        assert!(
            !builder
                .skip_keywords()
                .skip_builtins()
                .build()
                .completions()
                .is_empty()
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_import2() {
        let builder = completion_test_builder(
            "\
import foo as ba<CURSOR>
",
        );

        // This snapshot would generate a big list of modules,
        // which is kind of annoying. So just assert that it
        // runs without panicking and produces some non-empty
        // output.
        //
        // ... some time passes ...
        //
        // Actually, this shouldn't offer any completions since
        // the context here is introducing a new name.
        assert!(
            builder
                .skip_keywords()
                .skip_builtins()
                .build()
                .completions()
                .is_empty()
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_from_import1() {
        let builder = completion_test_builder(
            "\
from fo<CURSOR> import wat
",
        );

        // This snapshot would generate a big list of modules,
        // which is kind of annoying. So just assert that it
        // runs without panicking and produces some non-empty
        // output.
        assert!(
            !builder
                .skip_keywords()
                .skip_builtins()
                .build()
                .completions()
                .is_empty()
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_from_import2() {
        let builder = completion_test_builder(
            "\
from foo import wa<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_from_import3() {
        let builder = completion_test_builder(
            "\
from foo import wat as ba<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_try_except1() {
        let builder = completion_test_builder(
            "\
try:
    pass
except Type<CURSOR>:
    pass
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/2401
    #[test]
    fn no_panic_incomplete_except_handler() {
        let builder = completion_test_builder(
            "\
try:
    print()
except <CURSOR># Trigger completion/hover here
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    // Ref: https://github.com/astral-sh/ty/issues/2401
    #[test]
    fn incomplete_except_handler_uses_enclosing_scope() {
        completion_test_builder(
            "\
def f():
    sentinel = 1
    try:
        print()
    except <CURSOR>as err:
        pass
",
        )
        .skip_keywords()
        .skip_builtins()
        .skip_auto_import()
        .build()
        .contains("sentinel");
    }

    // Ref: https://github.com/astral-sh/ty/issues/572
    #[test]
    fn scope_id_missing_global1() {
        let builder = completion_test_builder(
            "\
def _():
    global fo<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn string_dot_attr1() {
        let builder = completion_test_builder(
            r#"
foo = 1
bar = 2

class Foo:
    def method(self): ...

f = Foo()

# String, this is not an attribute access
"f.<CURSOR>
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_dot_attr2() {
        let builder = completion_test_builder(
            r#"
foo = 1
bar = 2

class Foo:
    def method(self): ...

f = Foo()

# F-string, this is an attribute access
f"{f.<CURSOR>
"#,
        );

        builder.build().contains("method");
    }

    #[test]
    fn string_dot_attr3() {
        let builder = completion_test_builder(
            r#"
foo = 1
bar = 2

class Foo:
    def method(self): ...

f = Foo()

# T-string, this is an attribute access
t"{f.<CURSOR>
"#,
        );

        builder.build().contains("method");
    }

    #[test]
    fn no_panic_for_attribute_table_that_contains_subscript() {
        let builder = completion_test_builder(
            r#"
class Point:
    def orthogonal_direction(self):
        self[0].is_zero

def test_point(p2: Point):
    p2.<CURSOR>
"#,
        );
        builder.build().contains("orthogonal_direction");
    }

    // https://github.com/astral-sh/ty/issues/3087
    #[test]
    fn no_panic_argument_completion_before_paren() {
        let builder = completion_test_builder(
            r#"
list[int]<CURSOR>()
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn from_import1() {
        let builder = completion_test_builder(
            "\
from sys import <CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import2() {
        let builder = completion_test_builder(
            "\
from sys import abiflags, <CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import3() {
        let builder = completion_test_builder(
            "\
from sys import <CURSOR>, abiflags
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import4() {
        let builder = completion_test_builder(
            "\
from sys import abiflags, \
    <CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import5() {
        let builder = completion_test_builder(
            "\
from sys import abiflags as foo, <CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import6() {
        let builder = completion_test_builder(
            "\
from sys import abiflags as foo, g<CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import7() {
        let builder = completion_test_builder(
            "\
from sys import abiflags as foo, \
    <CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import8() {
        let builder = completion_test_builder(
            "\
from sys import abiflags as foo, \
    g<CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import9() {
        let builder = completion_test_builder(
            "\
from sys import (
    abiflags,
    <CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import10() {
        let builder = completion_test_builder(
            "\
from sys import (
    abiflags,
    <CURSOR>
)
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn from_import11() {
        let builder = completion_test_builder(
            "\
from sys import (
    <CURSOR>
)
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn parenthesized_import_after_alias_completes_without_import_edit() {
        let builder = completion_test_builder(&dedent(
            "
            from datetime import (
                date as _date,
                timede<CURSOR>
            )
            ",
        ))
        .imports()
        .filter(|completion| completion.name == "timedelta");

        assert_snapshot!(builder.build().snapshot(), @"timedelta :: <no import edit>");
    }

    #[test]
    fn parenthesized_import_alias_on_next_line_does_not_complete_members() {
        let builder = completion_test_builder(&dedent(
            "
            from datetime import (
                date as
                timede<CURSOR>
            )
            ",
        ))
        .skip_auto_import();

        builder.build().not_contains("timedelta");
    }

    #[test]
    fn from_import_with_bare_annotation() {
        let builder = CursorTest::builder()
            .source("module.py", "declared: int\nvalue = 1")
            .source("main.py", "from module import val<CURSOR>")
            .completion_test_builder();

        builder.build().contains("value");
    }

    #[test]
    fn from_import_with_separate_annotation_and_assignment() {
        let builder = CursorTest::builder()
            .source("module.py", "value: int\nvalue = 1")
            .source("main.py", "from module import val<CURSOR>")
            .completion_test_builder();

        let test = builder.build();
        assert!(
            test.completions()
                .iter()
                .any(|completion| completion.name == "value" && !completion.is_type_check_only)
        );
    }

    #[test]
    fn from_import_with_type_checking_annotation() {
        let builder = CursorTest::builder()
            .source(
                "module.py",
                "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    value: int",
            )
            .source("main.py", "from module import val<CURSOR>")
            .completion_test_builder();

        let test = builder.build();
        assert!(
            test.completions()
                .iter()
                .any(|completion| completion.name == "value" && completion.is_type_check_only)
        );
    }

    #[test]
    fn from_import_unknown_in_module() {
        // `$` is a token the lexer cannot recognise. (`?` is no longer suitable
        // here: it is the basedpython optional/result marker, a real token.)
        let builder = completion_test_builder(
            "\
foo = 1
from $ import <CURSOR>
",
        );
        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn from_import_unknown_in_import_names1() {
        // `$` is a token the lexer cannot recognise. (`?` is no longer suitable
        // here: it is the basedpython optional/result marker, a real token.)
        let builder = completion_test_builder(
            "\
from sys import $, <CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    // pre-existing recovery regression: parser bails on multiple `??` tokens
    // before the cursor and the from-import AST never forms, so completions
    // fall back to module-level. tracked for re-enabling once the parser
    // recovers from sequential unknown tokens
    #[test]
    #[ignore = "pre-existing parser recovery gap on `??` tokens"]
    fn from_import_unknown_in_import_names2() {
        let builder = completion_test_builder(
            "\
from sys import ??, <CURSOR>
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    #[ignore = "pre-existing parser recovery gap on `??` tokens"]
    fn from_import_unknown_in_import_names3() {
        let builder = completion_test_builder(
            "\
from sys import ??, <CURSOR>, ??
",
        );
        builder.build().contains("getsizeof");
    }

    #[test]
    fn relative_from_import1() {
        CursorTest::builder()
            .source("package/__init__.py", "")
            .source(
                "package/foo.py",
                "\
Cheetah = 1
Lion = 2
Cougar = 3
",
            )
            .source("package/sub1/sub2/bar.py", "from ...foo import <CURSOR>")
            .completion_test_builder()
            .build()
            .contains("Cheetah");
    }

    #[test]
    fn relative_from_import2() {
        CursorTest::builder()
            .source("package/__init__.py", "")
            .source(
                "package/sub1/foo.py",
                "\
Cheetah = 1
Lion = 2
Cougar = 3
",
            )
            .source("package/sub1/sub2/bar.py", "from ..foo import <CURSOR>")
            .completion_test_builder()
            .build()
            .contains("Cheetah");
    }

    #[test]
    fn relative_from_import3() {
        CursorTest::builder()
            .source("package/__init__.py", "")
            .source(
                "package/sub1/sub2/foo.py",
                "\
Cheetah = 1
Lion = 2
Cougar = 3
",
            )
            .source("package/sub1/sub2/bar.py", "from .foo import <CURSOR>")
            .completion_test_builder()
            .build()
            .contains("Cheetah");
    }

    #[test]
    fn from_import_with_submodule1() {
        CursorTest::builder()
            .source("main.py", "from package import <CURSOR>")
            .source("package/__init__.py", "")
            .source("package/foo.py", "")
            .source("package/bar.pyi", "")
            .source("package/foo-bar.py", "")
            .source("package/data.txt", "")
            .source("package/sub/__init__.py", "")
            .source("package/not-a-submodule/__init__.py", "")
            .completion_test_builder()
            .build()
            .contains("foo")
            .contains("bar")
            .contains("sub")
            .not_contains("foo-bar")
            .not_contains("data")
            .not_contains("not-a-submodule");
    }

    #[test]
    fn from_import_with_vendored_submodule1() {
        let builder = completion_test_builder(
            "\
from http import <CURSOR>
",
        );
        builder.build().contains("client");
    }

    #[test]
    fn from_import_with_vendored_submodule2() {
        let builder = completion_test_builder(
            "\
from email import <CURSOR>
",
        );
        builder.build().contains("mime").not_contains("base");
    }

    #[test]
    fn import_submodule_not_attribute1() {
        let builder = completion_test_builder(
            "\
import importlib
importlib.<CURSOR>
",
        );
        builder.build().not_contains("resources");
    }

    #[test]
    fn import_submodule_not_attribute2() {
        let builder = completion_test_builder(
            "\
import importlib.resources
importlib.<CURSOR>
",
        );
        builder.build().contains("resources");
    }

    #[test]
    fn import_submodule_not_attribute3() {
        let builder = completion_test_builder(
            "\
import importlib
import importlib.resources
importlib.<CURSOR>
",
        );
        builder.build().contains("resources");
    }

    #[test]
    fn import_with_leading_character() {
        let builder = completion_test_builder(
            "\
import c<CURSOR>
",
        );
        builder.build().contains("collections");
    }

    #[test]
    fn import_without_leading_character() {
        // Omit the `__pycache__` directory from top-level import completions.
        CursorTest::builder()
            .source("main.py", "import <CURSOR>")
            .source("__pycache__/main.cpython-313.pyc", "")
            .completion_test_builder()
            .build()
            .contains("collections")
            .not_contains("__pycache__");
    }

    #[test]
    fn import_multiple_betwixt() {
        let builder = completion_test_builder(
            "\
import re, c<CURSOR>, sys
",
        );
        builder.build().contains("collections");
    }

    #[test]
    fn import_multiple_end1() {
        let builder = completion_test_builder(
            "\
import collections.abc, unico<CURSOR>
",
        );
        builder.build().contains("unicodedata");
    }

    #[test]
    fn import_multiple_end2() {
        let builder = completion_test_builder(
            "\
import collections.abc, urllib.parse, bu<CURSOR>
",
        );
        builder.build().contains("builtins");
    }

    #[test]
    fn import_with_aliases() {
        let builder = completion_test_builder(
            "\
import re as regexp, c<CURSOR>, sys as system
",
        );
        builder.build().contains("collections");
    }

    #[test]
    fn import_over_multiple_lines() {
        let builder = completion_test_builder(
            "\
import re as regexp, \\
    c<CURSOR>, \\
    sys as system
",
        );
        builder.build().contains("collections");
    }

    #[test]
    fn import_unknown_in_module() {
        // `$` is a token the lexer cannot recognise. (`?` is no longer suitable
        // here: it is the basedpython optional/result marker, a real token.)
        let builder = completion_test_builder(
            "\
import $, <CURSOR>
",
        );
        builder.build().contains("collections");
    }

    #[test]
    fn import_via_from_with_leading_character() {
        let builder = completion_test_builder(
            "\
from c<CURSOR>
",
        );
        builder.build().contains("collections");
    }

    #[test]
    fn import_via_from_without_leading_character() {
        let builder = completion_test_builder(
            "\
from <CURSOR>
",
        );
        builder.build().contains("collections");
    }

    #[test]
    fn import_statement_preserves_name_order_for_unrelated_third_party_module() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "import path<CURSOR>")
            .site_packages("patha.py", "")
            .completion_test_builder()
            .filter(|c| matches!(c.name.as_str(), "pathlib" | "patha"));

        assert_snapshot!(builder.build().snapshot(), @"
        patha
        pathlib
        ");
    }

    #[test]
    fn from_import_preserves_name_order_for_unrelated_namespace_package() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "from path<CURSOR>")
            .site_packages("patha/foo.py", "")
            .completion_test_builder()
            .filter(|c| matches!(c.name.as_str(), "pathlib" | "patha"));

        assert_snapshot!(builder.build().snapshot(), @"
        patha
        pathlib
        ");
    }

    #[test]
    fn import_statement_with_submodule_with_leading_character() {
        let builder = completion_test_builder(
            "\
import os.p<CURSOR>
",
        );
        builder.build().contains("path").not_contains("abspath");
    }

    #[test]
    fn import_statement_with_submodule_multiple() {
        let builder = completion_test_builder(
            "\
import re, os.p<CURSOR>, zlib
",
        );
        builder.build().contains("path").not_contains("abspath");
    }

    #[test]
    fn import_statement_with_submodule_without_leading_character() {
        let builder = completion_test_builder(
            "\
import os.<CURSOR>
",
        );
        builder.build().contains("path").not_contains("abspath");
    }

    #[test]
    fn import_via_from_with_submodule_with_leading_character() {
        let builder = completion_test_builder(
            "\
from os.p<CURSOR>
",
        );
        builder.build().contains("path").not_contains("abspath");
    }

    #[test]
    fn import_via_from_with_submodule_without_leading_character() {
        let builder = completion_test_builder(
            "\
from os.<CURSOR>
",
        );
        builder.build().contains("path").not_contains("abspath");
    }

    #[test]
    fn import_statement_skips_pycache() {
        // Import completions should omit `__pycache__` but keep similarly named namespace packages.
        CursorTest::builder()
            .with_site_packages()
            .source("main.py", "import trio.__py<CURSOR>")
            .site_packages("trio/__init__.py", "")
            .site_packages("trio/__pycache__/__init__.cpython-313.pyc", "")
            .site_packages("trio/__pycache__tools/reader.py", "")
            .completion_test_builder()
            .build()
            .contains("__pycache__tools")
            .not_contains("__pycache__");
    }

    #[test]
    fn auto_import_with_submodule() {
        CursorTest::builder()
            .source("main.py", "Abra<CURSOR>")
            .source("package/__init__.py", "AbraKadabra = 1")
            .completion_test_builder()
            .build()
            .contains("AbraKadabra");
    }

    #[test]
    fn auto_import_prefers_module_over_member_with_same_name() {
        // The dotted name in `__all__` gives `import pkg.mod` and
        // `from pkg.mod import pkg.mod` the same label. Rank the valid import first.
        let builder = CursorTest::builder()
            .source("main.py", "pkgmod<CURSOR>")
            .source("pkg/__init__.py", "")
            .source("pkg/mod.py", "import pkg.mod\n__all__ = ['pkg.mod']\n")
            .completion_test_builder();
        let test = builder.build();
        let first = test
            .completions()
            .iter()
            .find(|c| c.name == "pkg.mod")
            .unwrap();
        assert_eq!(first.qualified.as_deref(), Some("pkg.mod"));
    }

    #[test]
    fn auto_import_should_not_include_symbols_in_current_module() {
        let snapshot = CursorTest::builder()
            .source("main.py", "Kadabra = 1\nKad<CURSOR>")
            .source("package/__init__.py", "AbraKadabra = 1")
            .completion_test_builder()
            .type_signatures()
            .module_names()
            .filter(|c| c.name.contains("Kadabra"))
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"
        Kadabra :: Literal[1] :: <no import required>
        AbraKadabra :: Unavailable :: package
        ");
    }

    #[test]
    fn import_type_check_only_lowers_ranking() {
        let builder = CursorTest::builder()
            .source(
                "main.py",
                r#"
                import foo
                foo.A<CURSOR>
                "#,
            )
            .source(
                "foo/__init__.py",
                r#"
                from typing import type_check_only

                @type_check_only
                class Apple: pass

                class Banana: pass
                class Cat: pass
                class Azorubine: pass
                "#,
            )
            .completion_test_builder();

        let test = builder.build();
        let completions = test.completions();

        let [apple_pos, banana_pos, cat_pos, azo_pos, ann_pos] =
            ["Apple", "Banana", "Cat", "Azorubine", "__annotations__"].map(|name| {
                completions
                    .iter()
                    .position(|comp| comp.name == name)
                    .unwrap()
            });

        assert!(completions[apple_pos].is_type_check_only);
        assert!(apple_pos > banana_pos.max(cat_pos).max(azo_pos));
        assert!(ann_pos > apple_pos);
    }

    #[test]
    fn type_check_only_is_type_check_only() {
        // `@typing.type_check_only` is a function that's unavailable at runtime
        // and so should rank after runtime-available completions in `typing`.
        let builder = completion_test_builder("from typing import t<CURSOR>");
        let test = builder.build();
        let completions = test.completions();
        let type_check_only_pos = completions
            .iter()
            .position(|c| c.name == "type_check_only")
            .unwrap();
        let last_runtime_nonunderscore_pos = completions
            .iter()
            .rposition(|c| !c.name.starts_with('_') && !c.is_type_check_only)
            .unwrap();

        assert!(completions[type_check_only_pos].is_type_check_only);
        assert!(type_check_only_pos > last_runtime_nonunderscore_pos);
    }

    #[test]
    fn regression_test_issue_642() {
        // Regression test for https://github.com/astral-sh/ty/issues/642

        let test = completion_test_builder(
            r#"
            match 0:
                case 1 i<CURSOR>:
                    pass
            "#,
        );

        assert_snapshot!(
            test.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"<No completions found after filtering out completions>",
        );
    }

    #[test]
    fn completion_kind_recursive_type_alias() {
        let builder = completion_test_builder(
            r#"
            type T = T | None
            def f(rec: T):
                re<CURSOR>
            "#,
        );
        let test = builder.build();

        let completion = test.completions().iter().find(|c| c.name == "rec").unwrap();
        assert_eq!(completion.kind, Some(CompletionKind::Struct));
    }

    #[test]
    fn no_completions_in_comment() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
# zqzq<CURSOR>
",
        );

        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_string_double_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(\"zqzq<CURSOR>\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(\"Foo.zqzq<CURSOR>\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_string_incomplete_double_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(\"zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(\"Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_string_single_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print('zqzq<CURSOR>')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print('Foo.zqzq<CURSOR>')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_string_incomplete_single_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print('zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print('Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_string_double_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(\"\"\"zqzq<CURSOR>\"\"\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(\"\"\"Foo.zqzq<CURSOR>\"\"\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_string_incomplete_double_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(\"\"\"zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(\"\"\"Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_string_single_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print('''zqzq<CURSOR>''')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print('''Foo.zqzq<CURSOR>''')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_string_incomplete_single_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print('''zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print('''Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_fstring_double_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(f\"zqzq<CURSOR>\")
        ",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(f\"{Foo} and Foo.zqzq<CURSOR>\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn format_spec_clauses_carry_a_summary() {
        let test = completion_test_builder(
            "\
value = 1
print(f\"{value:<CURSOR>}\")
",
        );
        assert_snapshot!(test.type_signatures().build().snapshot(), @"
          :: space for a sign
        # :: base prefix
        % :: percentage
        + :: always signed
        , :: every 3 digits
        - :: negative only
        . :: precision
        0 :: zero padded
        < :: left
        = :: after the sign
        > :: right
        E :: scientific
        F :: fixed point
        G :: general
        X :: hexadecimal
        ^ :: centred
        b :: binary
        c :: character
        d :: decimal
        e :: scientific
        f :: fixed point
        g :: general
        n :: decimal
        o :: octal
        x :: hexadecimal
        _ :: every 3 or 4 digits
        ");
    }

    #[test]
    fn format_spec_offers_every_clause_when_empty() {
        let test = completion_test_builder(
            "\
value = 1.5
print(f\"{value:<CURSOR>}\")
",
        );
        assert_snapshot!(test.build().snapshot(), @"
         
        #
        %
        +
        ,
        -
        .
        0
        <
        =
        >
        E
        F
        G
        ^
        e
        f
        g
        n
        _
        ");
    }

    #[test]
    fn format_spec_offers_only_what_can_still_be_written() {
        let test = completion_test_builder(
            "\
value = 1.5
print(f\"{value:>10<CURSOR>}\")
",
        );
        assert_snapshot!(test.build().snapshot(), @"
        %
        ,
        .
        E
        F
        G
        e
        f
        g
        n
        _
        ");
    }

    #[test]
    fn format_spec_presentation_types_follow_the_value() {
        let test = completion_test_builder(
            "\
value = 1
print(f\"{value:.<CURSOR>}\")
",
        );
        assert_snapshot!(test.build().snapshot(), @"
        %
        E
        F
        G
        X
        b
        c
        d
        e
        f
        g
        n
        o
        x
        ");
    }

    #[test]
    fn format_spec_of_a_datetime_offers_strftime_directives() {
        let test = completion_test_builder(
            "\
import datetime
print(f\"{datetime.date.today():<CURSOR>}\")
",
        );
        assert_snapshot!(test.build().snapshot(), @"
        %%
        %A
        %B
        %C
        %D
        %F
        %G
        %H
        %I
        %M
        %R
        %S
        %T
        %U
        %V
        %W
        %X
        %Y
        %Z
        %a
        %b
        %c
        %d
        %e
        %f
        %g
        %h
        %j
        %k
        %l
        %m
        %n
        %p
        %r
        %s
        %t
        %u
        %w
        %x
        %y
        %z
        ");
    }

    #[test]
    fn a_field_nested_in_a_format_spec_completes_as_an_expression() {
        let test = completion_test_builder(
            "\
zqzqzq = 8
value = 1.5
print(f\"{value:>{zqzq<CURSOR>}}\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"zqzqzq",
        );
    }

    #[test]
    fn no_completions_in_fstring_incomplete_double_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(f\"zqzq<CURSOR>
        ",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(f\"{Foo} and Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_fstring_single_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(f'zqzq<CURSOR>')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(f'{Foo} and Foo.zqzq<CURSOR>')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_fstring_incomplete_single_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(f'zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(f'{Foo} and Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_fstring_double_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(f\"\"\"zqzq<CURSOR>\"\"\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(f\"\"\"{Foo} and Foo.zqzq<CURSOR>\"\"\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_fstring_incomplete_double_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(f\"\"\"zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(f\"\"\"{Foo} and Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_fstring_single_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(f'''zqzq<CURSOR>''')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(f'''{Foo} and Foo.zqzq<CURSOR>''')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_fstring_incomplete_single_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(f'''zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(f'''{Foo} and Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_tstring_double_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(t\"zqzq<CURSOR>\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(t\"{Foo} and Foo.zqzq<CURSOR>\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_tstring_incomplete_double_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(t\"zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(t\"{Foo} and Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_tstring_single_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(t'zqzq<CURSOR>')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(t'{Foo} and Foo.zqzq<CURSOR>')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_tstring_incomplete_single_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(t'zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(t'{Foo} and Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_tstring_double_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(t\"\"\"zqzq<CURSOR>\"\"\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(t\"\"\"{Foo} and Foo.zqzq<CURSOR>\"\"\")
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_tstring_incomplete_double_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(t\"\"\"zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(t\"\"\"{Foo} and Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_tstring_single_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(t'''zqzq<CURSOR>''')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(t'''{Foo} and Foo.zqzq<CURSOR>''')
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_tstring_incomplete_single_triple_quote() {
        let test = completion_test_builder(
            "\
zqzqzq = 1
print(t'''zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );

        let test = completion_test_builder(
            "\
class Foo:
    zqzqzq = 1
print(t'''{Foo} and Foo.zqzq<CURSOR>
",
        );
        assert_snapshot!(
            test.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_literal_completions_function_argument() {
        let builder = completion_test_builder(
            r#"
from typing import Literal

A = Literal["a", "b", "c"]

def func(a: A): ...

func("<CURSOR>")
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        a :: Literal["a"]
        b :: Literal["b"]
        c :: Literal["c"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_overloaded_function_argument() {
        let builder = completion_test_builder(
            r#"
from typing import Literal, overload

@overload
def func(mode: Literal["r"]) -> int: ...
@overload
def func(mode: Literal["w"]) -> str: ...
def func(mode: str) -> int | str: ...

func("<CURSOR>")
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        r :: Literal["r"]
        w :: Literal["w"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_follow_earlier_overload_arguments() {
        for (call, expected) in [
            (r#"func(0, "<CURSOR>")"#, "read"),
            (r#"func(1, "<CURSOR>")"#, "write"),
            (r#"func(1, "<CURSOR>"#, "write"),
            (r#"func(1, "<CURSOR>read")"#, "write"),
            (r#"func(2, "<CURSOR>")"#, "<No completions found>"),
            (r#"func(3, "<CURSOR>")"#, "read\nwrite"),
            (r#"func(key, "<CURSOR>")"#, "read\nwrite"),
        ] {
            let source = format!(
                r#"
from typing import Literal, overload

@overload
def func(key: Literal[0], mode: Literal["read"]) -> int: ...
@overload
def func(key: Literal[1], mode: Literal["write"]) -> str: ...
@overload
def func(key: Literal[2], mode: str) -> str: ...
def func(key: int, mode: str) -> int | str: ...

def example(key: Literal[0, 1]):
    {call}
"#
            );
            let builder = completion_test_builder(&source);
            assert_eq!(builder.build().snapshot(), expected, "{call}");
        }
    }

    #[test]
    fn string_literal_completions_overloaded_generic_function_argument() {
        let builder = completion_test_builder(
            r#"
from typing import Literal, overload

@overload
def func[T](value: T, mode: Literal["r"]) -> T: ...
@overload
def func[T](value: T, mode: Literal["w"]) -> T: ...
def func(value: object, mode: str) -> object: ...

func(1, "<CURSOR>")
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        r :: Literal["r"]
        w :: Literal["w"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_annotated_assignment() {
        let builder = completion_test_builder(
            r#"
from typing import Literal

value: Literal["apple", "banana"] = "app<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"apple :: Literal["apple"]"#,
        );
    }

    #[test]
    fn string_literal_completions_nested_expected_type() {
        let builder = completion_test_builder(
            r#"
from typing import Literal

type A = Literal["foo", "bar", "baz"]
xs: list[A] = ["<CURSOR>"]
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        bar :: Literal["bar"]
        baz :: Literal["baz"]
        foo :: Literal["foo"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_filter_non_string_literals() {
        let builder = completion_test_builder(
            r#"
from typing import Literal

Mixed = Literal["left", 1, "right"]

def consume(value: Mixed): ...

consume("<CURSOR>")
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        left :: Literal["left"]
        right :: Literal["right"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_dictionary_initializers() {
        let builder = completion_test_builder(
            r#"
d = {"b": 2, "a": 1, "b": 3}
d["read_only"]
d["<CURSOR>"]
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"
        a
        b
        ");
    }

    #[test]
    fn string_literal_completions_dictionary_alias() {
        let builder = completion_test_builder(
            r#"
d = {"old": 1}
alias = d
d = {"new": 2}
alias["<CURSOR>"]
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"old");
    }

    #[test]
    fn string_literal_completions_nested_dictionary_initializer() {
        let builder = completion_test_builder(
            r#"
d = {"outer": {"nested": 1}}
d["outer"]["<CURSOR>"]
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"nested");
    }

    #[test]
    fn string_literal_completions_dictionary_unpacking_overwrites_nested_keys() {
        let builder = completion_test_builder(
            r#"
d = {
    "outer": {"stale": 1},
    **{"outer": {"current": 2}},
}
d["outer"]["<CURSOR>"]
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"current");
    }

    #[test]
    fn string_literal_completions_dictionary_lookup_in_class_body() {
        let builder = completion_test_builder(
            r#"
d = {"current": 1}


class C:
    d["<CURSOR>"]


d = {"future": 2}
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"current");
    }

    #[test]
    fn string_literal_completions_implicit_class_attribute_shadows_dictionary() {
        let builder = completion_test_builder(
            r#"
__module__ = {"shadowed": 1}


class C:
    __module__["<CURSOR>"]
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn string_literal_completions_dictionary_reassigned_in_loop() {
        let builder = completion_test_builder(
            r#"
def f(flag: bool):
    d = {"initial": 1}
    while flag:
        d["<CURSOR>"]
        d = {"later": 2}
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"
        initial
        later
        ");
    }

    #[test]
    fn string_literal_completions_dictionary_incompatible_key_type() {
        let builder = completion_test_builder(
            r#"
original = {"invalid": 1}
d: dict[int, int] = original
d["<CURSOR>"]
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn string_literal_completions_dictionary_rejected_initializer() {
        let builder = completion_test_builder(
            r#"
d: dict[str, int] = {"invalid": "bad"}
d["<CURSOR>"]
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn string_literal_completions_reexported_dictionary_initializer() {
        let builder = CursorTest::builder()
            .source("pkg/origin.py", r#"d = {"old": 1}"#)
            .source(
                "pkg/values.py",
                r#"
from .origin import d

d = {"new": 2}
alias = d
"#,
            )
            .source("pkg/__init__.py", "from .values import *")
            .source(
                "main.py",
                r#"
from pkg import alias as config

config["<CURSOR>"]
"#,
            )
            .completion_test_builder()
            .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"new");
    }

    #[test]
    fn string_literal_completions_cyclic_dictionary_imports() {
        let builder = CursorTest::builder()
            .source("a.py", "from b import d")
            .source("b.py", "from a import d")
            .source(
                "main.py",
                r#"
from a import d

d["<CURSOR>"]
"#,
            )
            .completion_test_builder()
            .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn string_literal_completions_declared_keys_override_initializer() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict


class D(TypedDict):
    declared: int


d: D = {"invalid": 1}
d["<CURSOR>"]
"#,
        )
        .skip_auto_import();

        assert_snapshot!(builder.build().snapshot(), @"declared");
    }

    #[test]
    fn string_literal_completions_typed_dict_keys() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class TD(TypedDict):
    left: int
    right: str

td: TD = {"left": 1, "right": "x"}

td["<CURSOR>"]
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        left :: Literal["left"]
        right :: Literal["right"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_recursive_typed_dict_alias_keys() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class Item(TypedDict, total=False):
    field_number: int
    field_text: str

Tree = Item | list["Tree"]

def consume(value: Tree):
    value["<CURSOR>"]
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        field_number :: Literal["field_number"]
        field_text :: Literal["field_text"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_recursive_typed_dict_alias_keys_deletion() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class Item(TypedDict, total=False):
    field_number: int
    field_text: str

Tree = Item | list["Tree"]

def consume(value: Tree):
    del value["<CURSOR>"]
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        field_number :: Literal["field_number"]
        field_text :: Literal["field_text"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_typed_dict_literal_keys() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class Box(TypedDict):
    x: float
    y: float
    z: float

def take(box: Box): ...

take({"<CURSOR>": 1})
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        x :: Literal["x"]
        y :: Literal["y"]
        z :: Literal["z"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_in_incomplete_typed_dict_literal_key() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class Box(TypedDict):
    x: float
    y: float
    z: float

def take(box: Box): ...

take({"<CURSOR>"})
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        x :: Literal["x"]
        y :: Literal["y"]
        z :: Literal["z"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_in_incomplete_typed_dict_literal_key_combines_set_context() {
        let builder = completion_test_builder(
            r#"
from typing import Literal, TypedDict

class Box(TypedDict):
    x: float
    y: float
    z: float

def take(value: Box | set[Literal["item"]]): ...

take({"<CURSOR>"})
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        item :: Literal["item"]
        x :: Literal["x"]
        y :: Literal["y"]
        z :: Literal["z"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_typed_dict_constructor_mixed_literal_keys() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class Box(TypedDict):
    x: float
    y: float
    z: float

Box({"<CURSOR>": 1}, y=2)
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        x :: Literal["x"]
        y :: Literal["y"]
        z :: Literal["z"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_typed_dict_keys_assignment() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class TD(TypedDict):
    left: int
    right: str

td: TD = {"left": 1, "right": "x"}

td["<CURSOR>"] = 1
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        left :: Literal["left"]
        right :: Literal["right"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_typed_dict_keys_deletion() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class TD(TypedDict):
    left: int
    right: str

td: TD = {"left": 1, "right": "x"}

del td["<CURSOR>"]
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        left :: Literal["left"]
        right :: Literal["right"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_do_not_offer_typed_dict_keys_for_typed_dict_value_context() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class TD(TypedDict):
    left: int
    right: str

x: TD = "<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_literal_completions_typed_dict_union_keys() {
        let builder = completion_test_builder(
            r#"
from typing import TypedDict

class A(TypedDict):
    a: int
    both: int

class B(TypedDict):
    b: int
    both: str

x: A | B = {"both": 1}
x["<CURSOR>"]
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        a :: Literal["a"]
        b :: Literal["b"]
        both :: Literal["both"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_intersection_positive_union_semantics() {
        let builder = completion_test_builder(
            r#"
from typing import Literal
from ty_extensions import Intersection

x: Intersection[Literal["a", "b"], Literal["b", "c"]] = "<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"b :: Literal["b"]"#,
        );
    }

    #[test]
    fn string_literal_completions_intersection_excludes_negative_elements() {
        let builder = completion_test_builder(
            r#"
from typing import Literal
from ty_extensions import Intersection, Not

x: Intersection[Literal["a"], Not[Literal["b"]]] = "<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"a :: Literal["a"]"#,
        );
    }

    #[test]
    fn string_literal_completions_type_alias_recursion_safe() {
        let builder = completion_test_builder(
            r#"
from typing import Literal

type A = Literal["foo", "bar"]
type B = A
x: B = "<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        bar :: Literal["bar"]
        foo :: Literal["foo"]
        "#,
        );
    }

    #[test]
    fn string_literal_completions_single_quote_escaping() {
        let builder = completion_test_builder(
            r#"
from typing import Literal
x: Literal["can't", "won't"] = '<CURSOR>'
"#,
        );
        let builder = builder.skip_keywords().skip_builtins().skip_auto_import();
        let test = builder.build();
        let inserts = test
            .completions()
            .iter()
            .map(|completion| {
                completion
                    .insert
                    .as_deref()
                    .unwrap_or(completion.label())
                    .to_string()
            })
            .collect::<Vec<_>>();
        assert_eq!(inserts, vec![r"can\'t", r"won\'t"]);
    }

    #[test]
    fn string_literal_completions_double_quote_escaping() {
        let builder = completion_test_builder(
            r#"
from typing import Literal
x: Literal['say "hi"', 'say "bye"'] = "<CURSOR>"
"#,
        );
        let builder = builder.skip_keywords().skip_builtins().skip_auto_import();
        let test = builder.build();
        let inserts = test
            .completions()
            .iter()
            .map(|completion| {
                completion
                    .insert
                    .as_deref()
                    .unwrap_or(completion.label())
                    .to_string()
            })
            .collect::<Vec<_>>();
        assert_eq!(inserts, vec![r#"say \"bye\""#, r#"say \"hi\""#]);
    }

    #[test]
    fn string_literal_completions_backslash_escaping() {
        let builder = completion_test_builder(
            r#"
from typing import Literal
x: Literal["a\\b"] = "<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @r"a\\b",
        );
    }

    #[test]
    fn string_literal_completions_in_incomplete_string() {
        let builder = completion_test_builder(
            r#"
from typing import Literal
x: Literal["a"] = "a<CURSOR>
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @"a",
        );
    }

    #[test]
    fn string_field_writes_the_fstring_prefix_and_the_closing_brace() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {na<CURSOR>"
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.snapshot(),
            @"name}",
        );
        assert_snapshot!(
            test.apply("name"),
            @r#"
        name = "john"
        f"hello {name}"
        "#,
        );
    }

    #[test]
    fn string_field_leaves_a_brace_the_user_already_wrote() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {na<CURSOR>}"
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.apply("name"),
            @r#"
        name = "john"
        f"hello {name}"
        "#,
        );
    }

    #[test]
    fn string_field_completes_a_local() {
        let builder = completion_test_builder(
            r#"
def greet(who: str) -> str:
    return "hello {wh<CURSOR>"
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.apply("who"),
            @r#"
        def greet(who: str) -> str:
            return f"hello {who}"
        "#,
        );
    }

    #[test]
    fn string_field_prefixes_only_the_part_that_holds_it() {
        let builder = completion_test_builder(
            r#"
name = "john"
("hello " "there {na<CURSOR>")
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.apply("name"),
            @r#"
        name = "john"
        ("hello " f"there {name}")
        "#,
        );
    }

    #[test]
    fn string_field_keeps_a_raw_prefix() {
        let builder = completion_test_builder(
            r#"
name = "john"
r"hello {na<CURSOR>"
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.apply("name"),
            @r#"
        name = "john"
        fr"hello {name}"
        "#,
        );
    }

    #[test]
    fn string_field_replaces_the_rest_of_a_name_the_cursor_sits_inside() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {na<CURSOR>me}"
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.apply("name"),
            @r#"
        name = "john"
        f"hello {name}"
        "#,
        );
    }

    #[test]
    fn string_field_offers_a_second_field_beside_one_already_written() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {name} and {na<CURSOR>"
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.apply("name"),
            @r#"
        name = "john"
        f"hello {name} and {name}"
        "#,
        );
    }

    /// braces pair up into escapes from the left, so `{{{` opens a field after
    /// one escaped brace
    #[test]
    fn string_field_reads_an_odd_run_of_braces_as_opening_one() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {{{na<CURSOR>"
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.apply("name"),
            @r#"
        name = "john"
        f"hello {{{name}"
        "#,
        );
    }

    #[test]
    fn string_field_offers_nothing_without_a_brace() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello na<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_field_offers_nothing_for_a_closed_brace() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {name} na<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_field_offers_nothing_for_a_doubled_brace() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {{na<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_field_offers_nothing_for_something_that_is_not_a_name() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {name.up<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_field_offers_nothing_in_a_docstring() {
        let builder = completion_test_builder(
            r#"
name = "john"

def greet() -> None:
    """say hello to {na<CURSOR>"""
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    /// a string that merely opens a body is not a docstring, so a name in it
    /// completes like any other
    #[test]
    fn string_field_completes_in_a_call_that_opens_a_body() {
        let builder = completion_test_builder(
            r#"
name = "john"

def greet() -> None:
    print("hi {na<CURSOR>")
"#,
        );

        let builder = builder.skip_keywords().skip_builtins();
        let test = builder.build();
        assert_snapshot!(
            test.apply("name"),
            @r#"
        name = "john"

        def greet() -> None:
            print(f"hi {name}")
        "#,
        );
    }

    #[test]
    fn string_field_offers_nothing_in_a_case_pattern() {
        let builder = completion_test_builder(
            r#"
name = "john"

match name:
    case "hello {na<CURSOR>":
        pass
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    /// the string is still an ordinary string, so a brace in it must not cost
    /// the user the completions the string itself expects
    #[test]
    fn string_field_leaves_expected_literals_alone_when_nothing_matches() {
        let builder = completion_test_builder(
            r#"
from typing import Literal

def render(template: Literal["{zqa}", "{zqb}"]) -> None: ...

render("{zq<CURSOR>")
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @r#"
        {zqa}
        {zqb}
        "#,
        );
    }

    #[test]
    fn string_field_offers_nothing_in_a_format_template() {
        let builder = completion_test_builder(
            r#"
name = "john"
"hello {na<CURSOR>".format(name=name)
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_field_offers_nothing_in_a_bytes_literal() {
        let builder = completion_test_builder(
            r#"
name = "john"
b"hello {na<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_field_offers_nothing_in_a_unicode_prefixed_string() {
        let builder = completion_test_builder(
            r#"
name = "john"
u"hello {na<CURSOR>"
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn string_literal_completions_in_standalone_statement() {
        let builder = completion_test_builder(
            r#"
from collections.abc import Callable
from typing import Literal

def func(callback: Callable[[], Literal["yes", "no"]]) -> None: ...

x = y = func(lambda: "<CURSOR>")
"#,
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().type_signatures().build().snapshot(),
            @r#"
        no :: Literal["no"]
        yes :: Literal["yes"]
        "#,
        );
    }

    /// A django project whose `blog/views.py` carries the cursor.
    fn django_test_builder(views: &str) -> CompletionTestBuilder {
        CursorTest::builder()
            .source("blog/templates/blog/post.html", "<h1></h1>")
            .source("blog/templates/blog/list.html", "<ul></ul>")
            .source(
                "blog/urls.py",
                r#"
app_name = "blog"

class BookViewSet: ...

router = DefaultRouter()
router.register("books", BookViewSet, basename="book")

urlpatterns = [
    path("<int:pk>/", detail, name="detail"),
    path("", index, name="index"),
    path("<slug:slug>/<int:page>/", paged, name="paged"),
]
"#,
            )
            .source("blog/views.py", views)
            .completion_test_builder()
    }

    #[test]
    fn django_field_string_offers_the_models_fields() {
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    return Book.objects.order_by("<CURSOR>")
"#,
        )
        .completion_test_builder();

        assert_snapshot!(builder.build().snapshot(), @"
        author
        author_id
        id
        pk
        published
        title
        ");
    }

    #[test]
    fn django_field_string_offers_the_fields_of_the_model_a_path_reaches() {
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    return Book.objects.order_by("author__<CURSOR>")
"#,
        )
        .completion_test_builder();

        assert_snapshot!(builder.build().snapshot(), @"
        book
        id
        name
        pk
        ");
    }

    #[test]
    fn django_field_string_offers_a_reverse_relation_by_its_query_name() {
        // a lookup spans the relation `Book.author` declares by its query name, `book`, never by
        // the accessor `book_set`
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Author

def q():
    Author.objects.order_by("<CURSOR>")
"#,
        )
        .completion_test_builder();

        assert_snapshot!(builder.build().snapshot(), @"
        book
        id
        name
        pk
        ");
    }

    #[test]
    fn django_field_string_leaves_out_a_hidden_reverse_relation() {
        // a related name ending in `+` hides the relation: django adds no accessor for it and
        // `Options.get_fields()` leaves it out
        let mut builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from shop.models import Place

def q():
    Place.objects.order_by("<CURSOR>")
"#,
        );
        builder.source(
            "shop/models.py",
            r#"
from django.db import models

class Place(models.Model):
    name = models.CharField(max_length=100)

class Node(models.Model):
    place = models.ForeignKey(Place, on_delete=models.CASCADE, related_name="+")
"#,
        );

        assert_snapshot!(builder.completion_test_builder().build().snapshot(), @"
        id
        name
        pk
        ");
    }

    /// [`crate::goto_definition::test::django_lookup_builder`] with a manager that prefetches,
    /// and the models `Writer` and `Novel`, whose `author` is a relation to `Writer`
    fn django_prefetch_builder(queries: &str) -> CompletionTestBuilder {
        let mut builder = crate::goto_definition::test::django_lookup_builder(queries);
        builder
            .source(
                "shop/models.py",
                r#"
from django.db import models

class Writer(models.Model):
    name = models.CharField(max_length=100)

class Novel(models.Model):
    author = models.ForeignKey(Writer, on_delete=models.CASCADE)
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
                 \x20   def prefetch_related(self, *lookups: Any) -> QuerySet[_M, _M]: ...",
            );
        builder.completion_test_builder()
    }

    #[test]
    fn django_prefetch_string_offers_a_reverse_relation_by_its_accessor() {
        // `prefetch_related()` reads the attributes of the rows, so the relation `Novel.author`
        // declares is the accessor `novel_set`, never the query name `novel`
        let builder = django_prefetch_builder(
            r#"
from shop.models import Writer

def q():
    Writer.objects.prefetch_related("<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        id
        name
        novel_set
        pk
        ");
    }

    #[test]
    fn django_prefetch_string_offers_the_attributes_of_the_model_an_accessor_reaches() {
        let builder = django_prefetch_builder(
            r#"
from shop.models import Writer

def q():
    Writer.objects.prefetch_related("novel_set__<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        author
        author_id
        id
        pk
        ");
    }

    /// [`crate::goto_definition::test::django_lookup_builder`] with django's `Q`
    fn django_q_builder(queries: &str) -> CompletionTestBuilder {
        let mut builder = crate::goto_definition::test::django_lookup_builder(queries);
        builder.site_packages(
            "django/db/models/query_utils.pyi",
            "from typing import Any\n\
             \n\
             class Q:\n\
             \x20   def __init__(self, *args: Any, **kwargs: Any) -> None: ...",
        );
        builder.completion_test_builder()
    }

    #[test]
    fn django_field_keyword_offers_the_models_fields_as_keywords() {
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.filter(<CURSOR>)
"#,
        )
        .completion_test_builder()
        .filter(|completion| completion.kind == Some(CompletionKind::Field));

        assert_snapshot!(builder.build().snapshot(), @"
        author=
        author_id=
        id=
        pk=
        published=
        title=
        ");
    }

    #[test]
    fn django_field_keyword_ranks_above_the_other_names() {
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.filter(ti<CURSOR>)
"#,
        )
        .completion_test_builder();
        let test = builder.build();

        assert_eq!(test.completions()[0].name, "title");
        assert_snapshot!(test.apply("title"), @r#"
        from blog.models import Book

        def q():
            Book.objects.filter(title=)
        "#);
    }

    #[test]
    fn django_field_keyword_offers_the_fields_of_the_model_a_path_reaches() {
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.exclude(author__n<CURSOR>)
"#,
        )
        .completion_test_builder();
        let test = builder.build();

        assert_snapshot!(test.snapshot(), @"name=");
        assert_snapshot!(test.apply("name"), @r#"
        from blog.models import Book

        def q():
            Book.objects.exclude(author__name=)
        "#);
    }

    /// [`crate::goto_definition::test::django_lookup_registry_builder`], for completion
    fn django_lookup_names_builder(queries: &str) -> CompletionTestBuilder {
        crate::goto_definition::test::django_lookup_registry_builder(queries)
            .completion_test_builder()
    }

    #[test]
    fn django_field_keyword_offers_the_lookups_and_transforms_of_a_field() {
        let builder = django_lookup_names_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.filter(published__<CURSOR>)
"#,
        )
        .filter(|completion| completion.kind == Some(CompletionKind::Field));

        assert_snapshot!(builder.build().snapshot(), @"
        exact=
        icontains=
        year=
        ");
    }

    #[test]
    fn django_field_keyword_offers_the_lookups_of_a_transform_after_it() {
        // the transform `year` answers what it registers nothing under from its output field,
        // which is the field it is applied to
        let builder = django_lookup_names_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.filter(published__year__<CURSOR>)
"#,
        )
        .filter(|completion| completion.kind == Some(CompletionKind::Field));

        assert_snapshot!(builder.build().snapshot(), @"
        exact=
        icontains=
        year=
        ");
    }

    #[test]
    fn django_field_string_offers_the_transforms_of_a_field_alone() {
        // `order_by()` applies transforms to a field, and no lookup
        let builder = django_lookup_names_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.order_by("published__<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"year");
    }

    #[test]
    fn django_field_keyword_being_renamed_offers_the_fields_alone() {
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.filter(ti<CURSOR>tle="a")
"#,
        )
        .completion_test_builder();

        assert_snapshot!(builder.build().snapshot(), @"
        title
        author_id
        ");
    }

    #[test]
    fn django_field_keyword_leaves_out_a_keyword_the_call_already_gives() {
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.filter(title="a", <CURSOR>)
"#,
        )
        .completion_test_builder()
        .filter(|completion| completion.kind == Some(CompletionKind::Field));

        assert_snapshot!(builder.build().snapshot(), @"
        author=
        author_id=
        id=
        pk=
        published=
        ");
    }

    #[test]
    fn django_field_keyword_of_an_update_offers_what_it_can_set() {
        // django's `update()` knows no `pk`
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    Book.objects.update(<CURSOR>)
"#,
        )
        .completion_test_builder()
        .filter(|completion| completion.kind == Some(CompletionKind::Field));

        assert_snapshot!(builder.build().snapshot(), @"
        author=
        author_id=
        id=
        published=
        title=
        ");
    }

    #[test]
    fn django_field_keyword_of_a_q() {
        let builder = django_q_builder(
            r#"
from django.db.models.query_utils import Q
from blog.models import Book

def q():
    Book.objects.filter(Q(author__<CURSOR>))
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        book=
        id=
        name=
        pk=
        ");
    }

    #[test]
    fn django_field_keyword_offers_nothing_where_a_keyword_names_no_field() {
        // a `Q` given to a call that isn't a queryset method's is resolved by nothing
        let builder = django_q_builder(
            r#"
from django.db.models.query_utils import Q

def q():
    print(Q(ti<CURSOR>))
"#,
        )
        .filter(|completion| completion.kind == Some(CompletionKind::Field));

        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found after filtering out completions>"
        );
    }

    #[test]
    fn django_field_string_leaves_out_a_field_its_list_already_names() {
        let builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from blog.models import Book

def q():
    return Book.objects.order_by("title", "-<CURSOR>")
"#,
        )
        .completion_test_builder();

        assert_snapshot!(builder.build().snapshot(), @"
        author
        author_id
        id
        pk
        published
        ");
    }

    #[test]
    fn django_field_string_leaves_out_only_what_its_own_group_names() {
        // each `unique_together` group is checked on its own, so a field another group names
        // may still be named in this one
        let builder = crate::goto_definition::test::django_lookup_builder("")
            .with_django_settings()
            // django checks the options of a model `ModelBase` registers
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

class Shelf(models.Model):
    place = models.CharField(max_length=10)
    row = models.CharField(max_length=10)
    spot = models.CharField(max_length=10)

    class Meta:
        unique_together = [("place", "row"), ("spot", "<CURSOR>")]
"#,
            )
            .completion_test_builder();

        assert_snapshot!(builder.build().snapshot(), @"
        id
        place
        row
        ");
    }

    /// [`crate::goto_definition::test::django_lookup_builder`] with django's `Func`, `Lower`,
    /// `OuterRef` and `Exists`, and the runtime modules declaring `Func` and `Lower`, which say how
    /// their constructors hand on the strings they are given
    fn django_expressions_builder(queries: &str) -> CompletionTestBuilder {
        let mut builder = crate::goto_definition::test::django_lookup_builder(queries);
        builder
            .site_packages(
                "django/db/models/expressions.pyi",
                "from typing import Any\n\
                 \n\
                 class F:\n\
                 \x20   def __init__(self, name: str) -> None: ...\n\
                 \n\
                 class OuterRef(F): ...\n\
                 \n\
                 class Func:\n\
                 \x20   def __init__(self, *expressions: Any, output_field: Any = None, **extra: Any) -> None: ...\n\
                 \n\
                 class Exists:\n\
                 \x20   def __init__(self, queryset: Any, **kwargs: Any) -> None: ...",
            )
            .site_packages(
                "django/db/models/expressions.py",
                "class F:\n\
                 \x20   def __init__(self, name):\n\
                 \x20       self.name = name\n\
                 \n\
                 class Func:\n\
                 \x20   def __init__(self, *expressions, output_field=None, **extra):\n\
                 \x20       self.source_expressions = expressions",
            )
            .site_packages(
                "django/db/models/functions/__init__.pyi",
                "from django.db.models.functions.text import Lower as Lower",
            )
            .site_packages(
                "django/db/models/functions/text.pyi",
                "from django.db.models.expressions import Func\n\nclass Lower(Func): ...",
            )
            .site_packages(
                "django/db/models/functions/text.py",
                "from django.db.models.expressions import Func\n\nclass Lower(Func):\n\x20   pass",
            );
        builder.completion_test_builder()
    }

    #[test]
    fn django_field_string_offers_the_fields_a_database_function_reads() {
        let builder = django_expressions_builder(
            r#"
from django.db.models.functions import Lower
from blog.models import Book

def q():
    return Book.objects.order_by(Lower("<CURSOR>"))
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        author
        author_id
        id
        pk
        published
        title
        ");
    }

    #[test]
    fn django_field_string_offers_the_fields_of_the_query_an_outer_reference_reads() {
        let builder = django_expressions_builder(
            r#"
from django.db.models.expressions import Exists, OuterRef
from blog.models import Author, Book

def q():
    return Author.objects.filter(Exists(Book.objects.filter(title=OuterRef("<CURSOR>"))))
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        book
        id
        name
        pk
        ");
    }

    #[test]
    fn django_model_form_fields_leave_out_a_field_that_isnt_editable() {
        // `fields_for_model` refuses a model form naming a field that isn't editable
        let mut builder = crate::goto_definition::test::django_lookup_builder(
            r#"
from django import forms

from shop.models import Item

class ItemForm(forms.ModelForm):
    class Meta:
        model = Item
        fields = ["<CURSOR>"]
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
            // django's `Field.__init__` takes `editable` by name
            .site_packages(
                "django/db/models/fields/__init__.pyi",
                "from datetime import date\n\
                 from typing import Any, Generic, TypeVar\n\
                 \n\
                 _ST = TypeVar(\"_ST\")\n\
                 _GT = TypeVar(\"_GT\")\n\
                 \n\
                 class Field(Generic[_ST, _GT]):\n\
                 \x20   _pyi_private_set_type: Any\n\
                 \x20   _pyi_private_get_type: Any\n\
                 \x20   def __init__(self, *, editable: bool = True, **kwargs: Any) -> None: ...\n\
                 \n\
                 class CharField(Field[_ST, _GT]):\n\
                 \x20   _pyi_private_set_type: str\n\
                 \x20   _pyi_private_get_type: str\n\
                 \n\
                 class DateField(Field[_ST, _GT]):\n\
                 \x20   _pyi_private_set_type: date\n\
                 \x20   _pyi_private_get_type: date",
            )
            .source(
                "shop/models.py",
                r#"
from django.db import models

class Item(models.Model):
    title = models.CharField(max_length=200)
    slug = models.CharField(max_length=200, editable=False)
    published = models.DateField()
"#,
            );

        assert_snapshot!(builder.completion_test_builder().build().snapshot(), @"
        id
        published
        title
        ");
    }

    #[test]
    fn django_render_offers_the_projects_templates() {
        let builder = django_test_builder(
            r#"
def show(request):
    return render(request, "<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        blog/list.html
        blog/post.html
        ");
    }

    #[test]
    fn django_render_offers_templates_for_the_keyword_form_too() {
        let builder = django_test_builder(
            r#"
def show(request):
    return shortcuts.render(request, template_name="<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        blog/list.html
        blog/post.html
        ");
    }

    #[test]
    fn django_template_response_names_a_template_just_as_render_does() {
        let builder = django_test_builder(
            r#"
def show(request):
    return TemplateResponse(request, "<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        blog/list.html
        blog/post.html
        ");
    }

    #[test]
    fn django_a_view_classs_template_name_names_a_template() {
        let builder = django_test_builder(
            r#"
class PostDetail(DetailView):
    template_name = "<CURSOR>"
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        blog/list.html
        blog/post.html
        ");
    }

    #[test]
    fn django_a_template_name_outside_a_class_names_nothing() {
        let builder = django_test_builder(
            r#"
template_name = "<CURSOR>"
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    /// a statement of the settings module's top level offers the settings django gives a default
    /// that the module doesn't set yet, with what django defaults them to
    #[test]
    fn django_settings_module_offers_djangos_settings() {
        let builder = crate::tests::django_settings_test(&[(
            "project/settings.py",
            "ALLOWED_HOSTS = ['example.com']\n<CURSOR>\n",
        )])
        .completion_test_builder()
        .skip_keywords()
        .skip_builtins()
        .skip_auto_import()
        .type_signatures();
        let test = builder.build();

        assert_snapshot!(test.snapshot(), @"
        DEBUG :: django setting
        USE_TZ :: django setting
        ALLOWED_HOSTS :: list[str]
        ");
        let documentation = test
            .completions()
            .iter()
            .find(|completion| completion.name == "DEBUG")
            .and_then(|completion| completion.documentation.as_ref())
            .expect("django's default for `DEBUG`");
        assert_snapshot!(documentation.render(crate::MarkupKind::PlainText), @"django's default: `False` · the project's settings leave it at django's default");
    }

    /// the settings of split settings are written in a module the settings module star-imports
    #[test]
    fn django_settings_module_of_split_settings_offers_djangos_settings() {
        let builder = crate::tests::django_settings_test(&[
            ("project/base.py", "DEBUG = False\nUSE_<CURSOR>\n"),
            ("project/settings.py", "from .base import *\n"),
        ])
        .completion_test_builder()
        .skip_keywords()
        .skip_builtins()
        .skip_auto_import()
        .type_signatures();

        assert_snapshot!(builder.build().snapshot(), @"USE_TZ :: django setting");
    }

    /// a setting the settings module binds after the star import of a split settings module
    /// is the settings module's, whatever that module binds, where one it binds before the star
    /// import is the split module's
    #[test]
    fn django_settings_of_split_settings_the_settings_module_binds_later_are_not_offered() {
        let builder = crate::tests::django_settings_test(&[
            ("project/base.py", "S<CURSOR>\n"),
            (
                "project/settings.py",
                "USE_TZ = False\n\nfrom .base import *\n\nALLOWED_HOSTS = []\n",
            ),
        ])
        .completion_test_builder()
        .skip_keywords()
        .skip_builtins()
        .skip_auto_import()
        .type_signatures();

        let completions = builder.build();
        completions.contains("USE_TZ");
        completions.not_contains("ALLOWED_HOSTS");
    }

    /// a name written anywhere but as a global the settings module binds is no setting: in a
    /// function, in an expression, and in a module the settings module doesn't star-import
    #[test]
    fn django_settings_are_offered_only_where_a_global_of_the_settings_is_written() {
        for (path, source) in [
            ("project/settings.py", "def f():\n    USE_<CURSOR>\n"),
            ("project/settings.py", "DEBUG = USE_<CURSOR>\n"),
            ("project/other.py", "USE_<CURSOR>\n"),
        ] {
            let mut builder = crate::tests::django_settings_test(&[]);
            if path != "project/settings.py" {
                builder.source("project/settings.py", "DEBUG = True\n");
            }
            builder.source(path, source);
            let test = builder
                .completion_test_builder()
                .skip_keywords()
                .skip_builtins()
                .skip_auto_import();
            test.build().not_contains("USE_TZ");
        }
    }

    /// a middleware's path offers the submodules of the package before the cursor
    #[test]
    fn django_middleware_path_offers_submodules() {
        let builder = crate::tests::django_paths_test(&[(
            "project/settings.py",
            "MIDDLEWARE = ['django.middleware.<CURSOR>']\n",
        )])
        .completion_test_builder();
        let test = builder.build();

        assert_snapshot!(test.snapshot(), @"
        common
        security
        __annotate__
        __annotations__
        __class__
        __delattr__
        __dict__
        __dir__
        __doc__
        __eq__
        __file__
        __format__
        __getattr__
        __getattribute__
        __getstate__
        __hash__
        __init__
        __init_subclass__
        __loader__
        __module__
        __name__
        __ne__
        __new__
        __package__
        __path__
        __reduce__
        __reduce_ex__
        __repr__
        __setattr__
        __sizeof__
        __spec__
        __str__
        __subclasshook__
        ");
    }

    /// a middleware's path offers the members of the module before the cursor, which django
    /// imports the middleware from
    #[test]
    fn django_middleware_path_offers_module_members() {
        let builder = crate::tests::django_paths_test(&[(
            "project/settings.py",
            "MIDDLEWARE = ['django.middleware.security.Sec<CURSOR>']\n",
        )])
        .completion_test_builder();
        let test = builder.build();

        assert_snapshot!(test.snapshot(), @"
        SecurityMiddleware
        __spec__
        ");
    }

    /// the first segment of a path offers the modules python can import
    #[test]
    fn django_path_first_segment_offers_modules() {
        let builder = crate::tests::django_paths_test(&[(
            "project/settings.py",
            "WSGI_APPLICATION = 'proj<CURSOR>'\n",
        )])
        .completion_test_builder();
        let test = builder.build();

        test.contains("project");
    }

    /// `ROOT_URLCONF` names a module, so a module's members are not offered
    #[test]
    fn django_root_urlconf_path_offers_only_modules() {
        let builder = crate::tests::django_paths_test(&[
            ("project/settings.py", "ROOT_URLCONF = 'project.<CURSOR>'\n"),
            ("project/__init__.py", "VERSION = 1\n"),
            ("project/urls.py", "urlpatterns = []\n"),
        ])
        .completion_test_builder();
        let test = builder.build();

        assert_snapshot!(test.snapshot(), @"
        settings
        urls
        ");
    }

    /// an installed app's entry offers, of a module's members, the config classes django takes
    #[test]
    fn django_installed_app_path_offers_app_configs() {
        let builder = crate::tests::django_paths_test(&[
            ("project/settings.py", "INSTALLED_APPS = ['shop.apps.<CURSOR>']\n"),
            ("shop/__init__.py", ""),
            (
                "shop/apps.py",
                "from django.apps import AppConfig\n\nclass ShopConfig(AppConfig):\n    name = 'shop'\n\ndef helper(): ...\n",
            ),
        ])
        .completion_test_builder();
        let test = builder.build();

        assert_snapshot!(test.snapshot(), @"ShopConfig");
    }

    /// a string django doesn't import offers no paths
    #[test]
    fn django_path_of_a_setting_django_does_not_import() {
        let builder = crate::tests::django_paths_test(&[(
            "project/settings.py",
            "MY_MIDDLEWARE = ['django.middleware.<CURSOR>']\n",
        )])
        .completion_test_builder();
        let test = builder.build();

        test.not_contains("security");
    }

    #[test]
    fn django_reverse_offers_the_projects_url_names() {
        let builder = django_test_builder(
            r#"
def show(request):
    return reverse("<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        blog:api-root
        blog:book-detail
        blog:book-list
        blog:detail
        blog:index
        blog:paged
        ");
    }

    #[test]
    fn django_reverse_lazy_offers_url_names_too() {
        let builder = django_test_builder(
            r#"
url = urls.reverse_lazy("<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        blog:api-root
        blog:book-detail
        blog:book-list
        blog:detail
        blog:index
        blog:paged
        ");
    }

    #[test]
    fn django_redirect_offers_url_names() {
        let builder = django_test_builder(
            r#"
def show(request):
    return redirect("<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        blog:api-root
        blog:book-detail
        blog:book-list
        blog:detail
        blog:index
        blog:paged
        ");
    }

    #[test]
    fn django_redirect_offers_nothing_for_a_url_path() {
        // a redirect takes a path as readily as a route name, and a path is the
        // one thing a route name never is
        let builder = django_test_builder(
            r#"
def show(request):
    return redirect("/blog/<CURSOR>")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn django_a_string_in_no_recognised_position_offers_nothing() {
        let builder = django_test_builder(
            r#"
def show(request):
    return render(request, "blog/post.html", {"title": "<CURSOR>"})
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn django_the_wrong_argument_of_a_render_offers_nothing() {
        let builder = django_test_builder(
            r#"
def show(request):
    return render("<CURSOR>", "blog/post.html")
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn django_reverse_offers_the_arguments_the_route_takes() {
        let builder = django_test_builder(
            r#"
def show(request):
    return reverse("blog:paged", kwargs={"<CURSOR>"})
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"
        page
        slug
        ");
    }

    #[test]
    fn django_reverse_does_not_offer_an_argument_already_given() {
        let builder = django_test_builder(
            r#"
def show(request):
    return reverse("blog:paged", kwargs={"slug": "a", "<CURSOR>": 1})
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"page");
    }

    #[test]
    fn django_reverse_offers_no_argument_for_a_route_that_takes_none() {
        let builder = django_test_builder(
            r#"
def show(request):
    return reverse("blog:index", kwargs={"<CURSOR>"})
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn django_reverse_offers_no_argument_for_a_route_that_is_not_there() {
        let builder = django_test_builder(
            r#"
def show(request):
    return reverse("blog:missing", kwargs={"<CURSOR>"})
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn django_a_value_in_a_reverses_kwargs_names_no_argument() {
        let builder = django_test_builder(
            r#"
def show(request):
    return reverse("blog:paged", kwargs={"slug": "<CURSOR>"})
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn django_a_dict_that_is_not_a_reverses_kwargs_names_no_argument() {
        let builder = django_test_builder(
            r#"
def show(request):
    return reverse("blog:paged", query={"<CURSOR>"})
"#,
        );

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn typevar_with_upper_bound() {
        let builder = completion_test_builder(
            "\
def f[T: str](msg: T):
    msg.<CURSOR>
",
        );
        let test = builder.build();
        test.contains("upper");
        test.contains("capitalize");
    }

    #[test]
    fn typevar_bounded_by_another_type_parameter() {
        // a bound may name a type parameter that precedes it, and completions have to reach
        // through both hops to the type that parameter is itself bounded by
        let builder = completion_test_builder(
            "\
def f[T: str, R: T](msg: R):
    msg.<CURSOR>
",
        );
        let test = builder.build();
        test.contains("upper");
        test.contains("capitalize");
    }

    #[test]
    fn typevar_with_constraints() {
        // Test TypeVar with constraints
        let builder = completion_test_builder(
            "\
from typing import TypeVar

class A:
    only_on_a: int
    on_a_and_b: str

class B:
    only_on_b: float
    on_a_and_b: str

T = TypeVar('T', A, B)

def f(x: T):
    x.<CURSOR>
",
        );
        let test = builder.build();

        test.contains("on_a_and_b");
        test.not_contains("only_on_a");
        test.not_contains("only_on_b");
    }

    #[test]
    fn typevar_without_bounds_or_constraints() {
        let test = completion_test_builder(
            "\
def f[T](x: T):
    x.<CURSOR>
",
        );
        test.build().contains("__repr__");
    }

    #[test]
    fn no_completions_in_function_def_name() {
        let builder = completion_test_builder(
            "\
foo = 1

def f<CURSOR>
    ",
        );
        assert!(builder.build().completions().is_empty());
    }

    #[test]
    fn completions_in_function_def_empty_name() {
        let builder = completion_test_builder(
            "\
def <CURSOR>
        ",
        );
        assert!(builder.build().completions().is_empty());
    }

    #[test]
    fn no_completions_in_class_def_name() {
        let builder = completion_test_builder(
            "\
foo = 1

class f<CURSOR>
    ",
        );
        assert!(builder.build().completions().is_empty());
    }

    #[test]
    fn completions_in_class_def_empty_name() {
        let builder = completion_test_builder(
            "\
class <CURSOR>
        ",
        );
        assert!(builder.build().completions().is_empty());
    }

    #[test]
    fn no_completions_in_type_def_name() {
        let builder = completion_test_builder(
            "\
foo = 1

type f<CURSOR> = int
    ",
        );

        assert!(builder.build().completions().is_empty());
    }

    #[test]
    fn no_completions_in_maybe_type_def_name() {
        let builder = completion_test_builder(
            "\
foo = 1

type f<CURSOR>
       ",
        );
        assert!(builder.build().completions().is_empty());
    }

    #[test]
    fn completions_in_type_def_empty_name() {
        let builder = completion_test_builder(
            "\
type <CURSOR>
        ",
        );
        assert!(builder.build().completions().is_empty());
    }

    #[test]
    fn no_completions_in_import_alias() {
        let builder = completion_test_builder(
            "\
foo = 1
import collections as f<CURSOR>
    ",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_from_import_alias() {
        let builder = completion_test_builder(
            "\
foo = 1
from collections import defaultdict as f<CURSOR>
    ",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn typing_import_alias_on_next_line_suppresses_completions() {
        let builder = completion_test_builder(&ruff_python_trivia::textwrap::dedent(
            "
            from datetime import (
                date as
                timede<CURSOR>
            )
            ",
        ));

        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn import_missing_alias_suggests_as_with_leading_char() {
        let builder = completion_test_builder(
            "\
import collections a<CURSOR>
    ",
        );
        assert_snapshot!(builder.build().snapshot(), @"as");
    }

    #[test]
    fn import_missing_alias_suggests_as() {
        let builder = completion_test_builder(
            "\
import collections <CURSOR>
    ",
        );
        assert_snapshot!(builder.build().snapshot(), @"as");
    }

    #[test]
    fn import_dotted_module_missing_alias_suggests_as() {
        let builder = completion_test_builder(
            "\
import collections.abc a<CURSOR>
    ",
        );
        assert_snapshot!(builder.build().snapshot(), @"as");
    }

    #[test]
    fn import_multiple_modules_missing_alias_suggests_as() {
        let builder = completion_test_builder(
            "\
import collections.abc as c, typing a<CURSOR>
    ",
        );
        assert_snapshot!(builder.build().snapshot(), @"as");
    }

    #[test]
    fn from_import_missing_alias_suggests_as_with_leading_char() {
        let builder = completion_test_builder(
            "\
from collections.abc import Mapping a<CURSOR>
    ",
        );
        assert_snapshot!(builder.build().snapshot(), @"as");
    }

    #[test]
    fn from_import_missing_alias_suggests_as() {
        let builder = completion_test_builder(
            "\
from collections import defaultdict <CURSOR>
    ",
        );
        assert_snapshot!(builder.build().snapshot(), @"as");
    }

    #[test]
    fn from_import_parenthesized_missing_alias_suggests_as() {
        let builder = completion_test_builder(
            "\
from typing import (
    NamedTuple a<CURSOR>
)
    ",
        );
        assert_snapshot!(builder.build().snapshot(), @"as");
    }

    #[test]
    fn from_relative_import_missing_alias_suggests_as() {
        let builder = completion_test_builder(
            "\
from ...foo import bar a<CURSOR>
    ",
        );
        assert_snapshot!(builder.build().snapshot(), @"as");
    }

    #[test]
    fn no_completions_in_with_alias() {
        let builder = completion_test_builder(
            "\
foo = 1
with open('bar') as f<CURSOR>
    ",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn with_item_suggests_as() {
        for source in [
            "with open('bar') <CURSOR>",
            "with open('bar') a<CURSOR>",
            "with (open('bar')) <CURSOR>",
            "with (open('bar') <CURSOR>)",
            "with (\n    open('bar')  # comment\n    <CURSOR>\n)",
            "with open('bar') \\\n    <CURSOR>",
        ] {
            assert_eq!(completion_test_builder(source).build().snapshot(), "as");
        }
    }

    #[test]
    fn no_completions_in_except_alias() {
        let builder = completion_test_builder(
            "\
foo = 1
try:
    [][0]
except IndexError as f<CURSOR>
    ",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn except_handler_suggests_as() {
        for source in [
            "\
try:
    pass
except ValueError <CURSOR>",
            "\
try:
    pass
except ValueError a<CURSOR>",
            "\
try:
    pass
except (ValueError) <CURSOR>",
            "\
try:
    pass
except ValueError \\
    <CURSOR>",
        ] {
            assert_eq!(completion_test_builder(source).build().snapshot(), "as");
        }
    }

    #[test]
    fn no_completions_in_match_alias() {
        let builder = completion_test_builder(
            "\
foo = 1
status = 400
match status:
    case 400 as f<CURSOR>:
        return 'Bad request'
    ",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );

        // Also check that completions are suppressed
        // when nothing has been typed.
        let builder = completion_test_builder(
            "\
foo = 1
status = 400
match status:
    case 400 as <CURSOR>:
        return 'Bad request'
    ",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn match_pattern_suggests_keywords() {
        for (source, expected) in [
            (
                "\
match status:
    case 400 <CURSOR>",
                "as\nif",
            ),
            (
                "\
match status:
    case 400 a<CURSOR>",
                "as",
            ),
            (
                "\
match status:
    case 400 i<CURSOR>",
                "if",
            ),
            (
                "\
match status:
    case 400 <CURSOR> if guard",
                "as",
            ),
            (
                "\
match status:
    case (400) <CURSOR>",
                "as\nif",
            ),
            (
                "\
match status:
    case (400 <CURSOR>)",
                "as",
            ),
            (
                "\
match status:
    case ((400) <CURSOR>)",
                "as",
            ),
            (
                "\
match status:
    case (
        400  # comment
        <CURSOR>
    )",
                "as",
            ),
            (
                "\
match status:
    case 400 as value <CURSOR>",
                "if",
            ),
        ] {
            assert_eq!(completion_test_builder(source).build().snapshot(), expected);
        }
    }

    #[test]
    fn no_contextual_keywords_inside_parentheses() {
        for (source, unexpected) in [
            ("for (foo <CURSOR>) in items: pass", "in"),
            ("with ((open() <CURSOR>)): pass", "as"),
            (
                "try:\n    pass\nexcept (ValueError <CURSOR>) as error: pass",
                "as",
            ),
            ("match status:\n    case (400 <CURSOR>): pass", "if"),
            (
                "match status:\n    case (400 as value <CURSOR>): pass",
                "if",
            ),
        ] {
            let builder = completion_test_builder(source);
            assert!(
                builder
                    .build()
                    .completions()
                    .iter()
                    .all(|completion| completion.name != unexpected),
                "Expected completions for `{source}` to not include `{unexpected}`",
            );
        }
    }

    #[test]
    fn no_completions_in_empty_for_variable_binding() {
        let builder = completion_test_builder(
            "\
for <CURSOR>
",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_for_variable_binding() {
        let builder = completion_test_builder(
            "\
for foo<CURSOR>
",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn for_target_suggests_in() {
        for source in [
            "for foo <CURSOR>",
            "for foo i<CURSOR>",
            "for foo in<CURSOR>",
            "for (foo) <CURSOR>",
            "for foo \\\n    <CURSOR>",
        ] {
            assert_eq!(completion_test_builder(source).build().snapshot(), "in");
        }
    }

    #[test]
    fn comprehension_target_suggests_in() {
        for source in [
            "[x for x <CURSOR>]",
            "(x for x <CURSOR>)",
            "{x for x <CURSOR>}",
            "{x: x for x <CURSOR>}",
            "[x async for x <CURSOR>]",
        ] {
            assert_eq!(completion_test_builder(source).build().snapshot(), "in");
        }
    }

    #[test]
    fn no_completions_before_existing_contextual_keyword() {
        for source in [
            "for foo <CURSOR>in items: pass",
            "[foo for foo <CURSOR>in items]",
            "with open('bar') <CURSOR>as file: pass",
            "try:\n    pass\nexcept ValueError <CURSOR>as error: pass",
            "match status:\n    case 400 <CURSOR>as value: pass",
        ] {
            assert_eq!(
                completion_test_builder(source).build().snapshot(),
                "<No completions found>"
            );
        }
    }

    #[test]
    fn no_completions_in_for_tuple_variable_binding() {
        let builder = completion_test_builder(
            "\
for foo, bar<CURSOR>
",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_function_param() {
        let builder = completion_test_builder(
            "\
def foo(p<CURSOR>
",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_function_param_keyword() {
        let builder = completion_test_builder(
            "\
def foo(in<CURSOR>
",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_function_param_multi_keyword() {
        let builder = completion_test_builder(
            "\
def foo(param, in<CURSOR>
",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_function_param_multi_keyword_middle() {
        let builder = completion_test_builder(
            "\
def foo(param, in<CURSOR>, param_two
",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn no_completions_in_function_type_param() {
        let builder = completion_test_builder(
            "\
def foo[T<CURSOR>]
",
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found>",
        );
    }

    #[test]
    fn completions_in_function_type_param_bound() {
        completion_test_builder(
            "\
def foo[T: s<CURSOR>]
",
        )
        .build()
        .contains("str");
    }

    #[test]
    fn completions_in_function_param_type_annotation() {
        // Ensure that completions are no longer
        // suppressed when have left the name
        // definition block.
        completion_test_builder(
            "\
def foo(param: s<CURSOR>)
",
        )
        .build()
        .contains("str");
    }

    #[test]
    fn no_statement_keywords_in_if_condition() {
        completion_test_builder(
            "\
if a<CURSOR>:
    pass
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_while() {
        completion_test_builder(
            "\
while a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn iterable_only_keywords_in_for_statement_simple1() {
        completion_test_builder(
            "\
for x in a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .not_contains("raise")
        .not_contains("False");
    }

    #[test]
    fn iterable_only_keywords_in_for_statement_simple2() {
        completion_test_builder(
            "\
for x, y, _ in a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .not_contains("raise")
        .not_contains("False");
    }

    #[test]
    fn iterable_only_keywords_in_for_statement_simple3() {
        completion_test_builder(
            "\
for i, (x, y, z) in a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .not_contains("raise")
        .not_contains("False");
    }

    #[test]
    fn iterable_only_keywords_in_for_statement_complex() {
        completion_test_builder(
            "\
for i, (obj.x, (a[0], b['k']), _), *rest in a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .not_contains("raise")
        .not_contains("False");
    }

    #[test]
    fn no_statement_keywords_in_match_subject() {
        completion_test_builder(
            "\
match a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_match_case() {
        completion_test_builder(
            "\
match m:
    case a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_match_guard() {
        completion_test_builder(
            "\
match m:
    case foo if a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_assert() {
        completion_test_builder(
            "\
assert a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_raise() {
        completion_test_builder(
            "\
raise a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_return() {
        completion_test_builder(
            "\
return a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_assign() {
        completion_test_builder(
            "\
foo = a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_augassign() {
        completion_test_builder(
            "\
foo = 'bar'
foo += a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_annotated_assign() {
        completion_test_builder(
            "\
foo: str = a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_type_alias() {
        completion_test_builder(
            "\
type foo = a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_except_handler() {
        completion_test_builder(
            "\
try:
    a + 1
except a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_list_literal() {
        completion_test_builder(
            "\
[a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_tuple_literal() {
        completion_test_builder(
            "\
(a<CURSOR>,
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_set_literal() {
        completion_test_builder(
            "\
{a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_dict_literal() {
        completion_test_builder(
            "\
{a<CURSOR>: 1
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    // TODO: Suggesting False doesn't make much sense here.
    #[test]
    fn no_statement_keywords_in_with() {
        completion_test_builder(
            "\
with a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_lambda() {
        completion_test_builder(
            "\
lambda foo: a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_arguments() {
        completion_test_builder(
            "\
def foo(bar): ...
foo(a<CURSOR>)
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_keyword_arguments() {
        completion_test_builder(
            "\
def foo(*, bar): ...
foo(bar=a<CURSOR>)
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_starred_args_parameter_annotation() {
        completion_test_builder(
            "\
def foo(*args: a<CURSOR>): ...
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn no_statement_keywords_in_parameter_default() {
        completion_test_builder(
            "\
def foo(bar: str = a<CURSOR>): ...
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    // FIXME: Should not contain False as we're expecting an iterable
    // or a container.
    #[test]
    fn no_statement_keywords_in_if_x_in() {
        completion_test_builder(
            "\
if x in a<CURSOR>:
    pass
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("False")
        .not_contains("raise");
    }

    #[test]
    fn only_lambda_keyword_in_decorator_top_of_file() {
        completion_test_builder(
            "\
@a<CURSOR>
def func(): ...
",
        )
        .build()
        .contains("lambda")
        .not_contains("raise");
    }

    #[test]
    fn only_lambda_keyword_in_decorator() {
        completion_test_builder(
            "\
foo = 123

@a<CURSOR>
def func():
    ...
",
        )
        .build()
        .contains("lambda")
        .not_contains("await")
        .not_contains("raise")
        .not_contains("False");
    }

    #[test]
    fn decorator_without_class_or_function() {
        completion_test_builder(
            "\
from dataclasses import dataclass

@dataclass(froz<CURSOR>
",
        )
        .build()
        .contains("frozen");
    }

    #[test]
    fn decorator_args_do_not_suppress_keywords() {
        completion_test_builder(
            "\
from dataclasses import dataclass

@dataclass(frozen=Tr<CURSOR>
",
        )
        .build()
        .contains("True");
    }

    #[test]
    fn decorator_chained_call_args_do_not_suppress_keywords() {
        completion_test_builder(
            "\
  @decorator(foo=False)(bar=Tr<CURSOR>
  ",
        )
        .build()
        .contains("True");
    }

    /// The typed text a completion asks the client to match it against, or the
    /// text the client would match by default when it asks for nothing else.
    #[track_caller]
    fn client_match_text<'a>(test: &'a CompletionTest<'a>, name: &str) -> &'a str {
        let completion = test
            .completions()
            .iter()
            .find(|completion| completion.name == name)
            .unwrap_or_else(|| panic!("expected completions to include `{name}`"));
        completion.filter.as_deref().unwrap_or(completion.label())
    }

    /// `True`, `False` and `None` are the words a reader of another language
    /// writes in lower case, and ty finds them from that spelling. A client
    /// filters the list a second time, so each has to say what to match against
    /// or the client drops it right back out.
    #[test]
    fn lowercase_spelling_reaches_true_false_and_none() {
        for (typed, keyword) in [("tru", "True"), ("fals", "False"), ("non", "None")] {
            let builder = completion_test_builder(&format!("a = {typed}<CURSOR>\n"));
            let test = builder.build();
            assert_eq!(client_match_text(&test, keyword), typed);
        }
    }

    /// A name the typed text already reaches as written is left to the client's
    /// own matcher, whatever that matcher is.
    #[test]
    fn a_spelling_the_client_can_match_says_nothing_extra() {
        let builder = completion_test_builder("a = Fal<CURSOR>\n");
        let test = builder.build();
        assert_eq!(client_match_text(&test, "False"), "False");
    }

    /// The three keywords have this arrangement to themselves. Every other name
    /// is left to the client's own matching, so a client that drops a name
    /// written in another case goes on dropping it — the list a strict client
    /// shows is otherwise flooded with the weak matches it was built to hide.
    #[test]
    fn only_the_three_keywords_say_what_to_match() {
        let builder = completion_test_builder(
            "\
class Widget: ...

a = widg<CURSOR>
",
        );
        let test = builder.build();
        assert_eq!(client_match_text(&test, "Widget"), "Widget");
    }

    #[test]
    fn statement_keywords_in_if_body() {
        completion_test_builder(
            "\
foo = 123
if foo:
    a<CURSOR>
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .contains("raise")
        .contains("False");
    }

    #[test]
    fn iterable_only_in_list_comprehension() {
        completion_test_builder(
            "\
[x for x in a<CURSOR>]
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .not_contains("False")
        .not_contains("raise");
    }

    #[test]
    fn iterable_only_in_generator() {
        completion_test_builder(
            "\
(x for x in a<CURSOR>)
",
        )
        .build()
        .contains("lambda")
        .contains("await")
        .not_contains("False")
        .not_contains("raise");
    }

    #[test]
    fn favour_symbols_currently_imported() {
        let snapshot = CursorTest::builder()
            .source("main.py", "long_nameb = 1\nlong_name<CURSOR>")
            .source("foo.py", "def long_namea(): ...")
            .completion_test_builder()
            .type_signatures()
            .module_names()
            .filter(|c| c.name.contains("long_name"))
            .build()
            .snapshot();

        // Even though long_namea is alphabetically before long_nameb,
        // long_nameb is currently imported and should be preferred.
        assert_snapshot!(snapshot, @"
        long_nameb :: Literal[1] :: <no import required>
        long_namea() :: Unavailable :: foo
        ");
    }

    #[test]
    fn favour_imported_over_builtin() {
        let snapshot =
            completion_test_builder("from typing import Protocol\nclass Foo(P<CURSOR>: ...")
                .filter(|c| c.name.starts_with('P'))
                .skip_auto_import()
                .build()
                .snapshot();

        // Here we favour `Protocol` over the other completions
        // because `Protocol` has been imported, and the other completions are builtin.
        assert_snapshot!(snapshot, @"
        Protocol
        PendingDeprecationWarning
        PermissionError
        ProcessLookupError
        PythonFinalizationError
        ");
    }

    #[test]
    fn private_module_members_are_not_completed() {
        let snapshot = CursorTest::builder()
            .source(
                "helpers.by",
                "private type Zqzq = int\nprivate protocol Zqzq_reader: ...\ntype Zqzq_open = str\n",
            )
            .source("main.by", "import helpers\nhelpers.Zq<CURSOR>")
            .completion_test_builder()
            .filter(|c| c.name.starts_with("Zq"))
            .build()
            .snapshot();

        assert_snapshot!(snapshot, @"Zqzq_open");
    }

    /// The text a completion of `name` inserts, for the cases where it is
    /// several lines and a snapshot would lose its trailing indentation.
    #[track_caller]
    fn inserted_text(test: &CompletionTest<'_>, name: &str) -> String {
        let completion = test
            .completions()
            .iter()
            .find(|completion| completion.name == name)
            .unwrap_or_else(|| panic!("expected a completion named `{name}`"));
        completion
            .insert
            .as_deref()
            .unwrap_or_else(|| completion.label())
            .to_string()
    }

    /// basedpython: a `typing` member is available without an import, so it
    /// completes to the bare name. The import of the same member — from
    /// `typing`, from `typing_extensions`, or from the `collections.abc` that
    /// re-exports it — would only be a second spelling of that, so it is left
    /// out.
    #[test]
    fn basedpython_implicit_typing_name_completion() {
        let snapshot = CursorTest::builder()
            .source("main.by", "a: Mapping<CURSOR>")
            .completion_test_builder()
            .imports()
            .module_names()
            .filter(|c| c.name.starts_with("Mapping"))
            .build()
            .snapshot();

        assert_snapshot!(snapshot, @r"
        Mapping :: <no import required> :: <no import edit>
        MappingView :: <no import required> :: <no import edit>
        MappingProxyType :: types :: from types import MappingProxyType
        ");
    }

    /// The same names in a python file are ordinary `typing` members, and an
    /// import is the only way to reach them.
    #[test]
    fn implicit_typing_name_completion_is_basedpython_only() {
        let snapshot = completion_test_builder("a: Mapping<CURSOR>")
            .imports()
            .module_names()
            .filter(|c| c.name == "Mapping")
            .build()
            .snapshot();

        assert_snapshot!(snapshot, @"
        Mapping :: typing :: from typing import Mapping


        Mapping :: collections.abc :: from collections.abc import Mapping


        Mapping :: typing_extensions :: from typing_extensions import Mapping
        ");
    }

    /// basedpython: `Character` is a type and nothing else, so it is only
    /// offered where a type is being written.
    #[test]
    fn basedpython_implicit_character_completion() {
        let type_position = CursorTest::builder()
            .source("main.by", "a: Charact<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .snapshot();
        assert_snapshot!(type_position, @"Character");

        let value_position = CursorTest::builder()
            .source("main.by", "a = Charact<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .snapshot();
        assert_snapshot!(value_position, @"<No completions found>");
    }

    /// basedpython: the return-value markers are decorators, so they are the
    /// mirror image of `Character` — offered where a value is written, and
    /// nowhere in a type.
    #[test]
    fn basedpython_implicit_return_value_marker_completion() {
        let value_position = CursorTest::builder()
            .source("main.by", "a = ignorable_return_val<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .snapshot();
        assert_snapshot!(value_position, @"ignorable_return_value()");

        let type_position = CursorTest::builder()
            .source("main.by", "a: ignorable_return_val<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .snapshot();
        assert_snapshot!(type_position, @"<No completions found>");
    }

    /// basedpython: what a file binds under one of these names is what the name
    /// means there, so the implicit meaning is not offered beside it — the class
    /// declared here is the only `Mapping` on offer.
    #[test]
    fn basedpython_implicit_name_yields_to_a_binding() {
        let snapshot = CursorTest::builder()
            .source("main.by", "class Mapping: ...\n\na: Mapping<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .type_signatures()
            .filter(|c| c.name == "Mapping")
            .build()
            .snapshot();

        assert_snapshot!(snapshot, @"Mapping :: <class 'Mapping'>");
    }

    /// basedpython: `main` completes to the whole entry point, since a
    /// module-level `def main` is where the program starts.
    #[test]
    fn basedpython_main_completion() {
        let builder = CursorTest::builder()
            .source("main.by", "mai<CURSOR>")
            .completion_test_builder()
            .skip_auto_import();
        assert_eq!(inserted_text(&builder.build(), "main"), "def main():\n    ");
    }

    /// A client that takes snippets gets the cursor placed in the body.
    #[test]
    fn basedpython_main_completion_snippet() {
        let builder = CursorTest::builder()
            .source("main.by", "mai<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .snippets_support(true);
        assert_eq!(
            inserted_text(&builder.build(), "main"),
            "def main():\n    $0"
        );
    }

    /// the python class snippets, as the only completions kept
    fn python_class_snippets(file: &str, source: &str) -> CompletionTestBuilder {
        CursorTest::builder()
            .source(file, source)
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.kind == Some(CompletionKind::Snippet))
    }

    /// `text` with the line endings of a file that has none of its own: the platform's
    fn in_platform_line_endings(text: &str) -> String {
        text.replace('\n', ruff_source_file::LineEnding::default().as_str())
    }

    /// python: `enum` completes to a whole `Enum` class, and brings the import
    /// of both names it writes as one statement.
    #[test]
    fn python_enum_completion() {
        let builder = python_class_snippets("main.py", "enu<CURSOR>");
        assert_eq!(
            builder.build().apply("enum"),
            in_platform_line_endings(
                "from enum import Enum, auto\n\nclass MyEnum(Enum):\n    VALUE = auto()"
            )
        );
    }

    /// A name the file already imports from `enum` is not imported again: the
    /// other is added to the same statement.
    #[test]
    fn python_enum_completion_adds_to_an_import() {
        let builder = python_class_snippets("main.py", "from enum import Enum\n\nenu<CURSOR>");
        assert_eq!(
            builder.build().apply("enum"),
            "from enum import Enum, auto\n\nclass MyEnum(Enum):\n    VALUE = auto()"
        );
    }

    /// A file that imports the module writes the names through it, and needs no
    /// import.
    #[test]
    fn python_enum_completion_under_a_module_import() {
        let builder = python_class_snippets("main.py", "import enum\n\nenu<CURSOR>");
        assert_eq!(
            builder.build().apply("enum"),
            "import enum\n\nclass MyEnum(enum.Enum):\n    VALUE = enum.auto()"
        );
    }

    /// The indentation is the file's own.
    #[test]
    fn python_enum_completion_indents_as_the_file_does() {
        let builder =
            python_class_snippets("main.py", "import enum\n\nif True:\n  x = 1\nenu<CURSOR>");
        assert_eq!(
            inserted_text(&builder.build(), "enum"),
            "class MyEnum(enum.Enum):\n  VALUE = enum.auto()"
        );
    }

    /// python: `dataclass` completes to a decorated class, with its import.
    #[test]
    fn python_dataclass_completion() {
        let builder = python_class_snippets("main.py", "datacl<CURSOR>");
        assert_eq!(
            builder.build().apply("dataclass"),
            in_platform_line_endings(
                "from dataclasses import dataclass\n\n@dataclass\nclass MyData:\n    field: int"
            )
        );
    }

    /// python: `protocol` completes to a `Protocol` class, the caret in its body.
    #[test]
    fn python_protocol_completion() {
        let builder = python_class_snippets("main.py", "protoc<CURSOR>");
        assert_eq!(
            builder.build().apply("protocol"),
            in_platform_line_endings(
                "from typing import Protocol\n\nclass MyProtocol(Protocol):\n    "
            )
        );
    }

    /// The tab stops of each, for a client that takes snippets.
    #[test]
    fn python_class_snippets_with_tab_stops() {
        let enum_ = python_class_snippets("main.py", "enu<CURSOR>").snippets_support(true);
        assert_eq!(
            inserted_text(&enum_.build(), "enum"),
            in_platform_line_endings("class ${1:MyEnum}(Enum):\n    ${2:VALUE} = auto()$0")
        );
        let data = python_class_snippets("main.py", "datacl<CURSOR>").snippets_support(true);
        assert_eq!(
            inserted_text(&data.build(), "dataclass"),
            in_platform_line_endings("@dataclass\nclass ${1:MyData}:\n    ${2:field}: ${3:int}$0")
        );
        let protocol = python_class_snippets("main.py", "protoc<CURSOR>").snippets_support(true);
        assert_eq!(
            inserted_text(&protocol.build(), "protocol"),
            in_platform_line_endings("class ${1:MyProtocol}(Protocol):\n    $0")
        );
    }

    /// Only where a statement starts: `x = enu` is a name being written.
    #[test]
    fn python_enum_completion_only_at_statement_start() {
        python_class_snippets("main.py", "x = enu<CURSOR>")
            .build()
            .not_contains("enum");
    }

    /// A basedpython file has its own `enum class`, and a stub declares rather
    /// than defines.
    #[test]
    fn python_enum_completion_is_python_only() {
        for file in ["main.by", "main.byi", "main.pyi"] {
            python_class_snippets(file, "enu<CURSOR>")
                .build()
                .not_contains("enum");
        }
    }

    /// The entry point is a basedpython construct; python has its own idiom.
    #[test]
    fn main_completion_is_basedpython_only() {
        completion_test_builder("mai<CURSOR>")
            .skip_auto_import()
            .build()
            .not_contains("main");
    }

    /// Once the module has an entry point, `main` is a reference to it — an
    /// ordinary call, not the whole `def main(): …` the entry-point completion
    /// writes when there is none. It carries the parentheses every callable
    /// completion carries.
    #[test]
    fn basedpython_main_completion_skipped_when_defined() {
        let builder = CursorTest::builder()
            .source("main.by", "def main():\n    pass\nmai<CURSOR>")
            .completion_test_builder()
            .skip_auto_import();
        assert_eq!(inserted_text(&builder.build(), "main"), "main()");
    }

    /// Only a module-level `main` is the entry point.
    #[test]
    fn basedpython_main_completion_only_at_module_level() {
        CursorTest::builder()
            .source("main.by", "def f():\n    mai<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .not_contains("main");
    }

    /// The async entry point sits beside the sync one.
    #[test]
    fn basedpython_async_main_completion() {
        let builder = CursorTest::builder()
            .source("main.by", "mai<CURSOR>")
            .completion_test_builder()
            .skip_auto_import();
        assert_eq!(
            inserted_text(&builder.build(), "async main"),
            "async def main():\n    "
        );
    }

    #[test]
    fn basedpython_compound_keywords_at_module_level() {
        CursorTest::builder()
            .source("main.by", "<CURSOR>")
            .completion_test_builder()
            .build()
            .contains("data class")
            .contains("enum class")
            .contains("async def")
            .not_contains("class def")
            .not_contains("static def")
            .not_contains("async for");
    }

    #[test]
    fn basedpython_compound_keywords_in_class_body() {
        CursorTest::builder()
            .source("main.by", "class C:\n    stat<CURSOR>")
            .completion_test_builder()
            .build()
            .contains("static def")
            .contains("static var")
            .contains("static let");
        CursorTest::builder()
            .source("main.by", "class C:\n    clas<CURSOR>")
            .completion_test_builder()
            .build()
            .contains("class def");
        CursorTest::builder()
            .source("main.by", "class C:\n    ov<CURSOR>")
            .completion_test_builder()
            .build()
            .contains("override def");
    }

    /// The class and visibility modifiers read on a definition anywhere one is
    /// valid; the method modifiers only inside a class body.
    #[test]
    fn basedpython_compound_keywords_cover_the_modifiers() {
        let builder = CursorTest::builder()
            .source("main.by", "x = 1\n<CURSOR>")
            .completion_test_builder();
        let test = builder.build();
        let offered: Vec<&str> = test
            .completions()
            .iter()
            .filter(|c| c.name.contains(' '))
            .map(|c| c.name.as_str())
            .collect();
        for expected in [
            "final class",
            "abstract class",
            "open class",
            "sealed class",
            "data class",
            "frozen data class",
            "enum class",
            "private class",
            "public class",
            "private def",
            "public def",
            "private type",
            "public type",
            "async def",
        ] {
            assert!(
                offered.contains(&expected),
                "expected `{expected}` among {offered:?}"
            );
        }
        // a method modifier is not offered at module level
        for unexpected in ["class def", "static def", "static var", "late var"] {
            assert!(
                !offered.contains(&unexpected),
                "did not expect `{unexpected}` among {offered:?}"
            );
        }
    }

    /// a `decorator def` is declared at module level only, a block there included
    #[test]
    fn basedpython_decorator_def_keyword() {
        let offered = |file: &str, source: &str| {
            CursorTest::builder()
                .source(file, source)
                .completion_test_builder()
                .skip_auto_import()
                .build()
                .completions()
                .iter()
                .any(|completion| completion.name == "decorator def")
        };
        assert!(offered("main.by", "dec<CURSOR>"));
        assert!(offered("main.byi", "dec<CURSOR>"));
        assert!(offered("main.by", "if True:\n    dec<CURSOR>"));
        assert!(!offered("main.by", "class C:\n    dec<CURSOR>"));
        assert!(!offered("main.by", "def f():\n    dec<CURSOR>"));
        assert!(!offered("main.py", "dec<CURSOR>"));
    }

    #[test]
    fn basedpython_compound_keywords_in_async_function() {
        CursorTest::builder()
            .source("main.by", "async def f():\n    asyn<CURSOR>")
            .completion_test_builder()
            .build()
            .contains("async for")
            .contains("async with")
            .not_contains("class def");
    }

    #[test]
    fn compound_keywords_are_python_only_where_python_has_them() {
        completion_test_builder("<CURSOR>")
            .build()
            .contains("async def")
            .not_contains("data class")
            .not_contains("enum class");
    }

    /// A construct spelled with two keywords is only offered whole. After
    /// `async ` the plain `def` keyword completes the rest.
    #[test]
    fn compound_keywords_only_open_a_statement() {
        completion_test_builder("async <CURSOR>")
            .build()
            .not_contains("async def");
        completion_test_builder("x = <CURSOR>")
            .build()
            .not_contains("async def");
    }

    /// basedpython: a bare enum member resolves against the type the position
    /// expects, so the completion list there offers what that would accept.
    #[test]
    fn basedpython_context_sensitive_enum_members() {
        CursorTest::builder()
            .source(
                "main.by",
                "enum class Color:\n    case Red\n    case Green\n\na: Color = <CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .contains("Red")
            .contains("Green");
    }

    /// A `case` pattern is resolved against the subject the `match` is over.
    #[test]
    fn basedpython_context_sensitive_case_patterns() {
        CursorTest::builder()
            .source(
                "main.by",
                "enum class Color:\n    case Red\n    case Green\n\ndef f(c: Color):\n    match c:\n        case <CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .contains("Red")
            .contains("Green");
    }

    /// Nothing is offered where the expected type is not an enum.
    #[test]
    fn context_sensitive_members_need_an_enum() {
        CursorTest::builder()
            .source(
                "main.by",
                "enum class Color:\n    case Red\n\na: int = <CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .not_contains("Red");
    }

    /// basedpython: an extension's methods are reached through attribute
    /// access, but do not live on the class, so they have to be offered
    /// alongside the class's own members.
    #[test]
    fn basedpython_extension_completions() {
        let builder = CursorTest::builder()
            .source(
                "main.by",
                "extension list:\n    def second(self) -> int:\n        return 0\n\nxs = [1]\nxs.<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref() == Some("extension"));
        assert_snapshot!(builder.build().snapshot(), @"second()");
    }

    /// basedpython: `?.` looks its attribute up on the receiver without its `None`, so that is
    /// what it completes, as does a link of a chain, which the chain only reaches when the
    /// receiver is present
    #[test]
    fn basedpython_optional_chain_completions() {
        for source in [
            "def f(b: int?):\n    b?.<CURSOR>",
            "def f(b: int?):\n    b?.bit_<CURSOR>",
            "def f(b: int?):\n    x = b?.<CURSOR>",
            "def f(b: int??):\n    b?!.<CURSOR>",
            "class A:\n    b: int\n\ndef f(a: A?):\n    a?.b.<CURSOR>",
            "class A:\n    b: int\n\ndef f(a: A?):\n    x = a?.b.<CURSOR>",
        ] {
            CursorTest::builder()
                .source("main.by", source)
                .completion_test_builder()
                .skip_auto_import()
                .build()
                .contains("bit_length");
        }
    }

    /// a link of a chain is completed as the chain has it where every receiver is present, and
    /// that keeps a `None` the link's own declaration has
    #[test]
    fn basedpython_optional_chain_link_keeps_its_declared_none() {
        CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    b: int?\n\ndef f(a: A?):\n    a?.b.<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .not_contains("bit_length");
    }

    /// the present value of an unbounded `T` is `T` without `None`, which has the members of
    /// `object`, and a member of a member keeps going
    #[test]
    fn basedpython_optional_chain_through_a_type_variable() {
        CursorTest::builder()
            .source("main.by", "def f[T](t: T):\n    t?.<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .contains("__class__");
        CursorTest::builder()
            .source("main.by", "def f[T](t: T):\n    t?.__class__.<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .contains("__name__");
    }

    #[test]
    fn basedpython_optional_chain_extension_completions() {
        let builder = CursorTest::builder()
            .source(
                "main.by",
                "extension list:\n    def second(self) -> int:\n        return 0\n\ndef f(xs: list[int]?):\n    xs?.<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref() == Some("extension"));
        assert_snapshot!(builder.build().snapshot(), @"second()");
    }

    /// a postfix template rewrites the receiver it is written on, which would drop the `?`
    #[test]
    fn basedpython_optional_chain_offers_no_postfix_templates() {
        let builder = CursorTest::builder()
            .source("main.by", "def f(b: int?):\n    b?.<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref() == Some("postfix"));
        assert_snapshot!(
            builder.build().snapshot(),
            @"<No completions found after filtering out completions>"
        );
    }

    /// basedpython: an inline protocol's members. The type is structural, so it
    /// has no class of its own to walk — without its interface being consulted
    /// directly the list came back with nothing but postfix snippets.
    #[test]
    fn basedpython_inline_protocol_completions() {
        let builder = CursorTest::builder()
            .source(
                "main.by",
                "def f(x: protocol(a: int; def g(self) -> int)) -> int:\n    return x.<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| matches!(c.name.as_str(), "a" | "g"));
        assert_snapshot!(builder.build().snapshot(), @"
        a
        g()
        ");
    }

    /// basedpython: `extension` is a statement opener like any other. The
    /// single-word basedpython keywords were offered nowhere, because the only
    /// basedpython-aware keyword table held the *compound* forms and the list
    /// beside it is python's keywords verbatim.
    #[test]
    fn basedpython_single_word_statement_keywords() {
        for keyword in ["extension", "let", "var"] {
            CursorTest::builder()
                .source("main.by", "<CURSOR>")
                .completion_test_builder()
                .skip_auto_import()
                .build()
                .contains(keyword);
        }
    }

    /// An extension in an imported module applies too.
    #[test]
    fn basedpython_extension_completions_across_modules() {
        CursorTest::builder()
            .source(
                "helpers.by",
                "extension list:\n    def second(self) -> int:\n        return 0\n",
            )
            .source("main.by", "import helpers\nxs = [1]\nxs.sec<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .contains("second");
    }

    /// An extension in a module the file has not imported is offered too, along with the import
    /// that makes it applicable.
    #[test]
    fn unimported_extension_member() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"foo() :: helpers :: import helpers");
    }

    /// The import is of the module that declares the extension, in full.
    #[test]
    fn unimported_extension_member_in_a_submodule() {
        let builder = CursorTest::builder()
            .source("pkg/__init__.by", "")
            .source(
                "pkg/helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"foo() :: pkg.helpers :: import pkg.helpers");
    }

    /// Either form of import makes the extension applicable, so once the file has one the member
    /// is offered once, with no import.
    #[test]
    fn unimported_extension_member_needs_no_import_once_it_is_written() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n\nx = 1\n",
            )
            .source("main.by", "from helpers import x\n\n\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"foo() :: <no import required> :: <no import edit>");
    }

    /// Two modules that each declare the member are two offers.
    #[test]
    fn unimported_extension_member_of_two_modules() {
        let builder = CursorTest::builder()
            .source(
                "first.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source(
                "second.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"
        foo() :: first :: import first


        foo() :: second :: import second
        ");
    }

    /// An import that would leave two extensions supplying the member would make reading it an
    /// error.
    #[test]
    fn unimported_extension_member_that_would_be_ambiguous() {
        let builder = CursorTest::builder()
            .source("helpers.by", "extension str:\n    def foo(self) -> int:\n        return 1\nextension str:\n    def foo(self) -> int:\n        return 1\n")
            .source("main.by", "\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// An extension of another type has nothing for this receiver.
    #[test]
    fn unimported_extension_member_respects_the_receiver() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "[1].fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// A bound on the extended type's parameter is one the receiver has to satisfy.
    #[test]
    fn unimported_extension_member_respects_a_bound() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension list[Element: int]:\n    def total(self) -> int:\n        return 1\n",
            )
            .source("main.by", "def f(xs: list[int]):\n    xs.to<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "total");
        assert_snapshot!(builder.build().snapshot(), @"total() :: helpers :: import helpers");
    }

    /// `list[str]` is outside the bound.
    #[test]
    fn unimported_extension_member_outside_a_bound() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension list[Element: int]:\n    def total(self) -> int:\n        return 1\n",
            )
            .source("main.by", "def f(xs: list[str]):\n    xs.to<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "total");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// An extension never shadows a member the type declares, so importing one changes nothing
    /// about what `upper` is.
    #[test]
    fn unimported_extension_member_the_type_declares() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def upper(self) -> int:\n        return 1\n",
            )
            .source("main.by", "\"asdf\".upp<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "upper");
        assert_snapshot!(builder.build().snapshot(), @"upper() :: <no import required> :: <no import edit>");
    }

    /// A `private` member is not for another module to use.
    #[test]
    fn unimported_extension_member_that_is_private() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    private def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// A module's conformance gives the type what the protocol's extensions declare.
    #[test]
    fn unimported_extension_member_reached_through_a_conformance() {
        let builder = CursorTest::builder()
            .source("helpers.by", "protocol Show:\n    def show(self) -> str\n\nextension Show:\n    def shout(self) -> str:\n        return self.show()\n\nextension str(Show):\n    override def show(self) -> str:\n        return self\n")
            .source("main.by", "\"asdf\".sho<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "shout");
        assert_snapshot!(builder.build().snapshot(), @"shout() :: helpers :: import helpers");
    }

    /// That holds where the protocol's extension is already imported and only the conformance is
    /// missing.
    #[test]
    fn unimported_extension_conformance_to_an_imported_protocol() {
        let builder = CursorTest::builder()
            .source("shows.by", "protocol Show:\n    def show(self) -> str\n\nextension Show:\n    def shout(self) -> str:\n        return self.show()\n")
            .source("adapters.by", "from shows import Show\n\nextension str(Show):\n    override def show(self) -> str:\n        return self\n")
            .source("main.by", "from shows import Show\n\n\"asdf\".sho<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "shout");
        assert_snapshot!(builder.build().snapshot(), @"shout() :: adapters :: import adapters");
    }

    /// A `?.` reads the member off the receiver without its `None`.
    #[test]
    fn unimported_extension_member_through_an_optional_chain() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "def f(s: str?):\n    s?.fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"foo() :: helpers :: import helpers");
    }

    /// The checker applies an extension declared under a module-level `if`, so it is offered.
    #[test]
    fn unimported_extension_member_declared_conditionally() {
        let builder = CursorTest::builder()
            .source("helpers.by", "import sys\n\nif sys.version_info >= (3, 8):\n    extension str:\n        def foo(self) -> int:\n            return 1\n")
            .source("main.by", "\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"foo() :: helpers :: import helpers");
    }

    /// As with any auto-import, nothing is offered before a name is begun.
    #[test]
    fn unimported_extension_member_needs_a_name_to_be_begun() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "\"asdf\".<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// A python file has no use for an extension.
    #[test]
    fn unimported_extension_member_in_a_python_file() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.py", "\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// An import that would take over a name the file uses for something else is not one to add.
    #[test]
    fn unimported_extension_member_whose_import_would_rebind_a_name() {
        let builder = CursorTest::builder()
            .source(
                "text.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source(
                "main.by",
                "from email.mime import text\n\nprint(text.MIMEText)\n\"asdf\".fo<CURSOR>",
            )
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// A module named after a builtin would hide it from the whole file.
    #[test]
    fn unimported_extension_member_whose_import_would_hide_a_builtin() {
        let builder = CursorTest::builder()
            .source(
                "print.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "print(1)\n\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// A second import of a submodule binds the package the first one did.
    #[test]
    fn unimported_extension_member_beside_an_import_of_the_package() {
        let builder = CursorTest::builder()
            .source("pkg/__init__.by", "")
            .source("pkg/other.by", "x = 1\n")
            .source(
                "pkg/helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source(
                "main.by",
                "import pkg.other\n\nprint(pkg.other.x)\n\"asdf\".fo<CURSOR>",
            )
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"foo() :: pkg.helpers :: import pkg.helpers");
    }

    /// A name in scope that is a callable taking the receiver already answers the attribute.
    #[test]
    fn unimported_extension_member_a_receiver_callable_answers() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source(
                "main.by",
                "def f(foo: str.() -> int):\n    \"asdf\".fo<CURSOR>",
            )
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// An extension adds nothing that can be assigned.
    #[test]
    fn unimported_extension_member_as_an_assignment_target() {
        let builder = CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "class A: ...\n\nx = \"asdf\"\nx.fo<CURSOR> = 1")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "foo");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// Every kind of member is reached through an instance.
    #[test]
    fn unimported_extension_members_of_an_instance() {
        let builder = CursorTest::builder()
            .source("helpers.by", "extension str:\n    @property\n    def made_property(self) -> int:\n        return 1\n    class def made_class(cls) -> int:\n        return 1\n    static def made_static() -> int:\n        return 1\n    def made_method(self) -> int:\n        return 1\n")
            .source("main.by", "\"asdf\".made<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name.starts_with("made_"));
        assert_snapshot!(builder.build().snapshot(), @"
        made_class() :: helpers :: import helpers


        made_method() :: helpers :: import helpers


        made_property :: helpers :: import helpers


        made_static() :: helpers :: import helpers
        ");
    }

    /// A class object reaches those that take no instance.
    #[test]
    fn unimported_extension_members_of_a_class() {
        let builder = CursorTest::builder()
            .source("helpers.by", "extension str:\n    @property\n    def made_property(self) -> int:\n        return 1\n    class def made_class(cls) -> int:\n        return 1\n    static def made_static() -> int:\n        return 1\n    def made_method(self) -> int:\n        return 1\n")
            .source("main.by", "str.made<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name.starts_with("made_"));
        assert_snapshot!(builder.build().snapshot(), @"
        made_class() :: helpers :: import helpers


        made_static() :: helpers :: import helpers
        ");
    }

    /// The setting that turns auto-imports off turns these off too.
    #[test]
    fn unimported_extension_member_without_auto_import() {
        CursorTest::builder()
            .source(
                "helpers.by",
                "extension str:\n    def foo(self) -> int:\n        return 1\n",
            )
            .source("main.by", "\"asdf\".fo<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .not_contains("foo");
    }

    /// An extension only applies to the type it extends.
    #[test]
    fn basedpython_extension_completions_respect_the_receiver() {
        CursorTest::builder()
            .source(
                "main.by",
                "extension list:\n    def second(self) -> int:\n        return 0\n\ns = 'a'\ns.<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref() == Some("extension"))
            .build()
            .not_contains("second");
    }

    /// basedpython: a class body offers the superclass members it could
    /// override, each as the whole header it would be written with.
    #[test]
    fn basedpython_override_completions() {
        let builder = CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    def greet(self, name: str) -> str:\n        return name\n    def shared(self) -> int:\n        return 1\n\nclass B(A):\n    def shared(self) -> int:\n        return 2\n    gre<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref().is_some_and(|d| d.starts_with("override")));
        let test = builder.build();
        assert_snapshot!(
            test.snapshot(),
            @"
        override def greet(self, name: str) -> str:
            return super.greet(name)
        override def __getattribute__(self, name: str, /) -> Any:
            return super.__getattribute__(name)
        "
        );
    }

    /// the name of a `def` in a class body offers what the class could override,
    /// as the rest of the header, and writes `override` before the `def` in a
    /// basedpython file
    #[test]
    fn override_completions_at_a_def_name() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    def total(self, rate: float) -> float:\n        return rate\n\nclass B(A):\n    def to<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import();
        let test = test.build();
        let total = test
            .completions()
            .iter()
            .find(|completion| completion.name == "total")
            .expect("`total` is offered");
        assert_eq!(
            total.insert.as_deref(),
            Some("total(self, rate: float) -> float:\n    return super.total(rate)")
        );
        assert_eq!(
            total
                .additional_edits
                .iter()
                .map(|edit| edit.content())
                .collect::<Vec<_>>(),
            [Some("override def")]
        );
    }

    /// in python the header is all there is to write
    #[test]
    fn override_completions_at_a_def_name_in_python() {
        let test = completion_test_builder(
            "class A:\n    def total(self) -> int:\n        return 1\n\nclass B(A):\n    def to<CURSOR>",
        )
        .skip_auto_import();
        let test = test.build();
        let total = test
            .completions()
            .iter()
            .find(|completion| completion.name == "total")
            .expect("`total` is offered");
        assert_eq!(total.insert.as_deref(), Some("total(self) -> int:"));
        assert!(total.additional_edits.is_empty());
    }

    /// a `def` that already says `override` is not given a second one, and a
    /// `def` outside a class body is still a new name
    #[test]
    fn override_completions_at_a_def_name_already_override() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    def total(self) -> int:\n        return 1\n\nclass B(A):\n    override def to<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import();
        let test = test.build();
        let total = test
            .completions()
            .iter()
            .find(|completion| completion.name == "total")
            .expect("`total` is offered");
        assert!(total.additional_edits.is_empty());

        assert!(
            completion_test_builder("def to<CURSOR>")
                .build()
                .completions()
                .is_empty()
        );
    }

    /// a method that leaves out its return annotation is overridden without
    /// one: a basedpython `def` without one already says it returns `None`, and
    /// the completion writes what *Override Methods* writes. the body is a tab
    /// stop one level in from the header, where its user goes on writing
    #[test]
    fn override_completion_writes_no_return_it_does_not_inherit() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    def foo(self): ...\n    def bar(self): ...\n\n\nclass B(A):\n    def f<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .snippets_support(true);
        let test = test.build();
        let foo = test
            .completions()
            .iter()
            .find(|completion| completion.name == "foo")
            .expect("`foo` is offered");
        assert_eq!(foo.label(), "foo(self)");
        assert_eq!(
            foo.insert.as_deref(),
            Some("foo(self):\n    ${1:super.foo()}$0")
        );
    }

    /// the statement-start completion writes the whole declaration, modifiers
    /// and all: a class method's `class`, an async one's `async` and `await`
    #[test]
    fn override_completion_writes_the_modifiers() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    class def make(cls) -> int:\n        return 1\n    async def load(self) -> int:\n        return 1\n\nclass B(A):\n    ma<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref().is_some_and(|d| d.starts_with("override")));
        let test = test.build();
        assert_eq!(
            inserted_text(&test, "make"),
            "override class def make(cls) -> int:\n    return super.make()"
        );
    }

    /// at a `def`'s name the modifiers written before it are replaced by the
    /// ones the override needs, so a class method gets its `class` too
    #[test]
    fn override_name_completion_writes_the_modifiers() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    class def make(cls) -> int:\n        return 1\n\nclass B(A):\n    override def ma<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import();
        let test = test.build();
        assert_eq!(
            test.apply("make"),
            "class A:\n    class def make(cls) -> int:\n        return 1\n\nclass B(A):\n    override class def make(cls) -> int:\n    return super.make()"
        );
    }

    /// a type the file does not reach yet is imported with the override
    #[test]
    fn override_completion_imports_what_it_names() {
        let test = CursorTest::builder()
            .source(
                "shapes.by",
                "from pathlib import Path\n\nclass Shape:\n    def save(self, to: Path) -> Path:\n        return to\n",
            )
            .source(
                "main.by",
                "from shapes import Shape\n\nclass Square(Shape):\n    sa<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref().is_some_and(|d| d.starts_with("override")));
        let test = test.build();
        assert_snapshot!(test.apply("save"), @"
        from pathlib import Path

        from shapes import Shape

        class Square(Shape):
            override def save(self, to: Path) -> Path:
            return super.save(to)
        ");
    }

    /// the dunder completions kept: special methods, by their detail
    fn dunders_at(file: &str, source: &str) -> CompletionTest<'static> {
        let builder = CursorTest::builder()
            .source(file, source)
            .completion_test_builder()
            .skip_auto_import()
            .snippets_support(true)
            .filter(|c| c.detail.as_deref() == Some("special method"));
        // the builder owns the database the completions borrow from
        let builder: &'static CompletionTestBuilder = Box::leak(Box::new(builder));
        builder.build()
    }

    /// basedpython: a special method the class does not have is offered whole
    /// at the start of a statement, the caret left in its body; `typing`'s names
    /// need no import there, and `TracebackType` is imported
    #[test]
    fn dunder_completion_in_a_class_body() {
        let test = dunders_at("main.by", "class Resource:\n    __ex<CURSOR>");
        // `__ex` is a subsequence of `__aexit__` and `__index__` too, which rank below it
        assert_eq!(
            test.completions().first().map(Completion::label),
            Some(
                "def __exit__(self, exc_type: type[BaseException]?, exc_value: BaseException?, traceback: TracebackType?)"
            )
        );
        assert_snapshot!(test.apply("__exit__"), @"
        from types import TracebackType


        class Resource:
            def __exit__(self, exc_type: type[BaseException]?, exc_value: BaseException?, traceback: TracebackType?):
                $0
        ");
        assert_eq!(
            inserted_text(
                &dunders_at("main.by", "class Resource:\n    __ent<CURSOR>"),
                "__enter__"
            ),
            "def __enter__(self) -> Self:\n        $0"
        );
    }

    /// a type the class decides is a tab stop, before the caret goes to the body
    #[test]
    fn dunder_completion_tab_stops() {
        assert_eq!(
            inserted_text(
                &dunders_at("main.by", "class Bag:\n    __ite<CURSOR>"),
                "__iter__"
            ),
            "def __iter__(self) -> Iterator[${1:object}]:\n        $0"
        );
        // what a call returns is the class's to decide too
        assert_eq!(
            inserted_text(
                &dunders_at("main.by", "class Bag:\n    __cal<CURSOR>"),
                "__call__"
            ),
            "def __call__(self) -> ${1:object}:\n        $0"
        );
    }

    /// at a `def`'s name the rest of the declaration is written, and an async
    /// one brings its `async`
    #[test]
    fn dunder_completion_at_a_def_name() {
        let test = dunders_at("main.by", "class Resource:\n    def __aex<CURSOR>");
        let aexit = test
            .completions()
            .iter()
            .find(|completion| completion.name == "__aexit__")
            .expect("`__aexit__` is offered");
        assert!(
            aexit
                .insert
                .as_deref()
                .is_some_and(|insert| insert.starts_with("__aexit__(self, "))
        );
        assert_eq!(
            aexit
                .additional_edits
                .iter()
                .filter_map(|edit| edit.content())
                .filter(|content| *content == "async ")
                .count(),
            1
        );
    }

    /// python imports what basedpython has without an import, `Self` from
    /// `typing` from 3.11
    #[test]
    fn dunder_completion_in_python_imports_its_names() {
        let test = dunders_at("main.py", "class Resource:\n    __ent<CURSOR>");
        assert_snapshot!(test.apply("__enter__"), @"
        from typing import Self


        class Resource:
            def __enter__(self) -> Self:
                $0
        ");
    }

    /// python writes `T | None` where basedpython writes `T?`, and says that a
    /// method returns nothing where basedpython leaves it out
    #[test]
    fn dunder_completion_spells_none_for_the_file() {
        assert_eq!(
            inserted_text(
                &dunders_at("main.py", "class Resource:\n    __ex<CURSOR>"),
                "__exit__"
            ),
            "def __exit__(self, exc_type: type[BaseException] | None, exc_value: BaseException | None, traceback: TracebackType | None) -> None:\n        $0"
        );
        assert_eq!(
            inserted_text(
                &dunders_at("main.by", "class Field:\n    __ge<CURSOR>"),
                "__get__"
            ),
            "def __get__(self, instance: object, owner: type? = None) -> ${1:object}:\n        $0"
        );
    }

    /// a stub has no body to go on writing, so the declaration is written whole
    #[test]
    fn dunder_completion_in_a_stub() {
        assert_eq!(
            inserted_text(
                &dunders_at("main.byi", "class Bag:\n    __seti<CURSOR>"),
                "__setitem__"
            ),
            "def __setitem__(self, key: ${1:int}, value: ${2:object})$0"
        );
        assert_eq!(
            inserted_text(
                &dunders_at("main.pyi", "class Bag:\n    __seti<CURSOR>"),
                "__setitem__"
            ),
            "def __setitem__(self, key: ${1:int}, value: ${2:object}) -> None: ...$0"
        );
    }

    /// the body is one level in from the line the header is written on, however
    /// deep the class is and whatever it is indented with
    #[test]
    fn dunder_completion_in_a_nested_class() {
        assert_eq!(
            inserted_text(
                &dunders_at(
                    "main.by",
                    "class Outer:\n\tclass Inner:\n\t\tdef __le<CURSOR>"
                ),
                "__len__"
            ),
            "__len__(self) -> int:\n\t\t\t$0"
        );
    }

    /// a client that indents each new line as the line the completion is
    /// accepted on gets the body one level in from that line
    #[test]
    fn dunder_completion_indentation_for_a_client_that_adjusts_it() {
        let builder = CursorTest::builder()
            .source("main.by", "class Resource:\n    __ex<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .adjusts_indentation(true)
            .filter(|c| c.name == "__exit__");
        assert_eq!(
            inserted_text(&builder.build(), "__exit__"),
            "def __exit__(self, exc_type: type[BaseException]?, exc_value: BaseException?, traceback: TracebackType?):\n    "
        );
    }

    /// a special method the class has, from itself or anything it inherits,
    /// `object` included, is not offered as a new one: overriding it is an
    /// override
    #[test]
    fn dunder_completion_skips_what_the_class_has() {
        assert!(
            dunders_at(
                "main.by",
                "class Base:\n    def __len__(self) -> int:\n        return 0\n\nclass Sub(Base):\n    __le<CURSOR>"
            )
            .completions()
            .iter()
            .all(|completion| completion.name != "__len__")
        );
        assert!(
            dunders_at("main.by", "class A:\n    __ha<CURSOR>")
                .completions()
                .iter()
                .all(|completion| completion.name != "__hash__")
        );
    }

    /// nothing on a line not yet begun, and nothing outside a class body
    #[test]
    fn dunder_completion_waits_for_a_name_in_a_class_body() {
        assert!(
            dunders_at("main.by", "class A:\n    <CURSOR>")
                .completions()
                .is_empty()
        );
        assert!(
            dunders_at("main.by", "__ex<CURSOR>")
                .completions()
                .is_empty()
        );
    }

    /// A member the class already defines is not one it can add.
    #[test]
    fn basedpython_override_completions_skip_defined_members() {
        CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    def shared(self) -> int:\n        return 1\n\nclass B(A):\n    def shared(self) -> int:\n        return 2\n    sha<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref().is_some_and(|d| d.starts_with("override")))
            .build()
            .not_contains("shared");
    }

    /// nothing is offered on a line not yet begun: every class could override
    /// `object`'s members, and listing them on every empty line would bury the
    /// rest. once a name is begun they are offered, as kotlin offers `equals`.
    #[test]
    fn basedpython_override_completions_wait_for_a_name() {
        let builder = CursorTest::builder()
            .source("main.by", "class A:\n    <CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| {
                c.detail
                    .as_deref()
                    .is_some_and(|d| d.starts_with("override"))
            });
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");

        let typed = CursorTest::builder()
            .source("main.by", "class A:\n    __eq<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.name == "__eq__" && c.detail.as_deref() == Some("override object"));
        assert_snapshot!(typed.build().snapshot(), @"
        override def __eq__(self, value: object, /) -> bool:
            return super.__eq__(value)
        ");
    }

    #[test]
    fn override_completions_are_basedpython_only() {
        completion_test_builder(
            "class A:\n    def greet(self) -> str:\n        return \"\"\n\nclass B(A):\n    gre<CURSOR>",
        )
        .skip_auto_import()
        .filter(|c| c.detail.as_deref().is_some_and(|d| d.starts_with("override")))
        .build()
        .not_contains("greet");
    }

    /// basedpython: the label is the header `override` and all.
    #[test]
    fn basedpython_override_completion_label() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "class A:\n    def greet(self, name: str) -> str:\n        return name\n\nclass B(A):\n    gre<CURSOR>",
            )
            .completion_test_builder()
            .skip_auto_import()
            .filter(|c| c.detail.as_deref().is_some_and(|d| d.starts_with("override")));
        let test = test.build();
        let greet = test
            .completions()
            .iter()
            .find(|c| c.name == "greet")
            .expect("`greet` is offered");
        assert_eq!(greet.label(), "override def greet(self, name: str) -> str");
    }

    /// basedpython: a type is written with words python has no keyword for.
    #[test]
    fn basedpython_type_keywords() {
        CursorTest::builder()
            .source("main.by", "a: <CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .contains("literal")
            .contains("dynamic")
            .contains("some")
            .contains("protocol")
            .contains("typeof")
            .contains("not")
            .contains("None");

        // and after the arrow of a return type
        CursorTest::builder()
            .source("main.by", "def f() -> <CURSOR>: ...")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .contains("literal");

        // and once the word has been started
        CursorTest::builder()
            .source("main.by", "a: lit<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .build()
            .contains("literal");
    }

    /// A type is not an expression, so the statement keywords do not read
    /// there.
    #[test]
    fn type_expression_excludes_statement_keywords() {
        completion_test_builder("a: <CURSOR>")
            .skip_auto_import()
            .build()
            .contains("None")
            .not_contains("class")
            .not_contains("while")
            .not_contains("return")
            .not_contains("async def");
    }

    /// The type keywords are basedpython's; a `.py` annotation keeps python's.
    #[test]
    fn type_keywords_are_basedpython_only() {
        completion_test_builder("a: <CURSOR>")
            .skip_auto_import()
            .build()
            .not_contains("literal")
            .not_contains("dynamic")
            .not_contains("typeof");
    }

    /// A type parameter is a name being bound, so nothing was offered there
    /// before — but a modifier may precede the name.
    #[test]
    fn basedpython_type_param_modifiers() {
        CursorTest::builder()
            .source("main.by", "class C[<CURSOR>]: ...")
            .completion_test_builder()
            .build()
            .contains("out")
            .contains("in")
            .contains("in out")
            .contains("overlapping")
            .contains("reified");
    }

    /// After the first parameter, the modifiers open the next one.
    #[test]
    fn basedpython_type_param_modifiers_after_a_comma() {
        CursorTest::builder()
            .source("main.by", "class C[T, <CURSOR>]: ...")
            .completion_test_builder()
            .build()
            .contains("out");
    }

    /// Only `out` can follow `in`, completing the two-word invariant marker.
    #[test]
    fn basedpython_type_param_modifiers_after_in() {
        let snapshot = CursorTest::builder()
            .source("main.by", "class C[in <CURSOR>]: ...")
            .completion_test_builder()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"out");
    }

    /// Once the name is being written, the modifiers are behind the cursor.
    #[test]
    fn basedpython_type_param_modifiers_stop_at_the_name() {
        CursorTest::builder()
            .source("main.by", "class C[out T<CURSOR>]: ...")
            .completion_test_builder()
            .build()
            .not_contains("out");
    }

    #[test]
    fn type_param_modifiers_are_basedpython_only() {
        completion_test_builder("class C[<CURSOR>]: ...")
            .build()
            .not_contains("out");
    }

    /// basedpython: `.print` is a postfix rewrite, so it replaces the
    /// expression it is written on rather than reading as an attribute.
    #[test]
    fn basedpython_postfix_print() {
        let builder = CursorTest::builder()
            .source("main.by", "x = 1\nx.<CURSOR>")
            .completion_test_builder()
            .filter(|c| c.name == "print");
        let test = builder.build();
        assert_snapshot!(test.snapshot(), @"print(x)");

        let completion = test
            .completions()
            .first()
            .expect("expected a `print` completion");
        // the replaced span covers the expression as well as the attribute, so
        // the client is told what that whole span reads as
        assert_eq!(completion.filter.as_deref(), Some("x.print"));
        assert_eq!(
            completion.replace,
            Some(TextRange::new(TextSize::new(6), TextSize::new(8)))
        );
    }

    #[test]
    fn basedpython_postfix_print_on_a_chain() {
        let snapshot = CursorTest::builder()
            .source("main.by", "x = 'a'\nx.upper().<CURSOR>")
            .completion_test_builder()
            .filter(|c| c.name == "print")
            .build()
            .snapshot();

        assert_snapshot!(snapshot, @"print(x.upper())");
    }

    /// A type expression has no use for a value-level rewrite.
    #[test]
    fn basedpython_postfix_not_in_a_type_expression() {
        CursorTest::builder()
            .source("main.by", "import os\nasync def f(x: os.<CURSOR>): ...")
            .completion_test_builder()
            .build()
            .not_contains("print")
            .not_contains("await");
    }

    /// The python-valid postfixes are offered in a `.py` file too; only the
    /// ones that spell basedpython syntax are held back.
    #[test]
    fn postfix_in_python() {
        completion_test_builder("x = [1]\nx.<CURSOR>")
            .build()
            .contains("print")
            .contains("if")
            .contains("for")
            .not_contains("let")
            .not_contains("var")
            .not_contains("await");
    }

    /// Every template, written on a whole statement so the statement-shaped
    /// ones are offered as well.
    ///
    /// The expansions carry trailing indentation an inline snapshot would
    /// trim, so the shapes are asserted one at a time below and this only
    /// pins down which templates appear.
    #[test]
    fn basedpython_postfix_templates() {
        let builder = CursorTest::builder()
            .source("main.by", "x = [1]\nx.<CURSOR>")
            .completion_test_builder()
            .filter(|c| c.detail.as_deref() == Some("postfix"));
        let test = builder.build();
        let mut names: Vec<&str> = test
            .completions()
            .iter()
            .map(|completion| completion.name.as_str())
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "compd",
                "compg",
                "compl",
                "comps",
                "dict",
                "enum",
                "for",
                "fore",
                "if",
                "isinstance",
                "iter",
                "itere",
                "len",
                "let",
                "list",
                "match",
                "not",
                "par",
                "print",
                "raise",
                "repr",
                "return",
                "set",
                "str",
                "tuple",
                "type",
                "var",
                "while",
                "yield",
            ]
        );
        // listed by its name, as an editor lists a template, not by what it writes
        assert!(
            test.completions()
                .iter()
                .all(|completion| completion.label() == completion.name.as_str())
        );

        assert_eq!(inserted_text(&test, "not"), "not x");
        assert_eq!(inserted_text(&test, "type"), "type(x)");
        assert_eq!(inserted_text(&test, "repr"), "repr(x)");
        assert_eq!(inserted_text(&test, "list"), "list(x)");
        assert_eq!(inserted_text(&test, "par"), "(x)");
        assert_eq!(inserted_text(&test, "return"), "return x");
        assert_eq!(inserted_text(&test, "raise"), "raise x");
        assert_eq!(inserted_text(&test, "if"), "if x:\n    ");
        assert_eq!(inserted_text(&test, "let"), "let name = x");
        assert_eq!(inserted_text(&test, "var"), "var name = x");
        assert_eq!(inserted_text(&test, "for"), "for item in x:\n    ");
        assert_eq!(inserted_text(&test, "match"), "match x:\n    case ");
        assert_eq!(inserted_text(&test, "len"), "len(x)");
        assert_eq!(inserted_text(&test, "isinstance"), "isinstance(x, object)");
        assert_eq!(inserted_text(&test, "compl"), "[item for item in x]");
        assert_eq!(inserted_text(&test, "compd"), "{item: item for item in x}");
        assert_eq!(inserted_text(&test, "while"), "while x:\n    ");
        assert_eq!(inserted_text(&test, "yield"), "yield x");
        assert_eq!(
            inserted_text(&test, "fore"),
            "for index, item in enumerate(x):\n    "
        );
    }

    /// what smart completion offers at the cursor of `source`, by name in the order offered, or
    /// `none` where the position expects no type
    fn smart(source: &str) -> String {
        let test = CursorTest::builder().source("main.py", source).build();
        let file = test.program_file(test.cursor.file);
        let env = ty_python_semantic::ProgramEnvironment::from_file(file);
        match super::smart_completion(
            &test.db,
            &env,
            &CompletionSettings::default(),
            CompletionCapabilities::default(),
            file,
            test.cursor.offset,
        ) {
            None => "none".to_string(),
            Some(completions) => completions
                .iter()
                .map(|completion| completion.name.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    const SHAPES: &str = "\
class Shape: ...
class Circle(Shape): ...
class Label: ...

def make_shape() -> Shape:
    return Circle()

def draw(shape: Shape, label: Label) -> None: ...

circle = Circle()
label = Label()
count = 3
";

    /// smart completion keeps what fits the type the position expects: a value of it, and a
    /// class or function whose call makes one
    #[test]
    fn smart_completion_offers_what_fits_an_argument() {
        assert_eq!(
            smart(&format!("{SHAPES}draw(<CURSOR>)")),
            "Circle Shape circle make_shape"
        );
        // the second argument expects a label
        assert_eq!(
            smart(&format!("{SHAPES}draw(circle, <CURSOR>)")),
            "Label label"
        );
        assert_eq!(
            smart(&format!("{SHAPES}draw(label=<CURSOR>)")),
            "Label label"
        );
    }

    #[test]
    fn smart_completion_offers_what_fits_a_declaration_or_a_return() {
        // the name being declared is among the names of its scope, as any completion has it
        assert_eq!(
            smart(&format!("{SHAPES}x: Shape = <CURSOR>")),
            "Circle Shape circle make_shape x"
        );
        // `f` returns a label too, called again
        assert_eq!(
            smart(&format!("{SHAPES}def f() -> Label:\n    return <CURSOR>")),
            "Label f label"
        );
        // what is typed narrows it further, as it does any completion
        assert_eq!(
            smart(&format!("{SHAPES}x: Shape = ci<CURSOR>")),
            "Circle circle"
        );
    }

    /// the innermost position decides: an argument of a call in a declared value expects the
    /// parameter's type, not the declaration's
    #[test]
    fn smart_completion_reads_the_innermost_position() {
        assert_eq!(
            smart(&format!("{SHAPES}x: int = len(<CURSOR>)")),
            smart(&format!("{SHAPES}len(<CURSOR>)"))
        );
        assert_ne!(smart(&format!("{SHAPES}x: int = len(<CURSOR>)")), "count");
    }

    #[test]
    fn smart_completion_has_nothing_to_go_on_without_an_expected_type() {
        assert_eq!(smart(&format!("{SHAPES}x = <CURSOR>")), "none");
        assert_eq!(
            smart(&format!("{SHAPES}def f():\n    return <CURSOR>")),
            "none"
        );
        assert_eq!(
            smart(&format!("{SHAPES}def g(x): ...\ng(<CURSOR>)")),
            "none"
        );
    }

    /// a template is offered only for an expression it can be used on, when the expression's
    /// type says: a loop for what can be iterated, `len` for what has a length, `with` for a
    /// context manager, and a test for `None` for what may be `None`
    #[test]
    fn postfix_templates_follow_the_expression_type() {
        let offered = |source: &str| {
            let builder = CursorTest::builder()
                .source("main.py", source)
                .completion_test_builder()
                .filter(|c| c.detail.as_deref() == Some("postfix"));
            let test = builder.build();
            let mut names: Vec<String> = test
                .completions()
                .iter()
                .map(|completion| completion.name.to_string())
                .filter(|name| {
                    ["for", "len", "with", "ifn", "ifnn", "print"].contains(&name.as_str())
                })
                .collect();
            names.sort_unstable();
            names.join(" ")
        };
        assert_eq!(offered("x = 1\nx.<CURSOR>"), "print");
        assert_eq!(offered("x = 'ab'\nx.<CURSOR>"), "for len print");
        assert_eq!(
            offered("def f(x: int | None):\n    x.<CURSOR>"),
            "ifn ifnn print"
        );
        assert_eq!(
            offered("import threading\ndef f(x: threading.Lock):\n    x.<CURSOR>"),
            "print with"
        );
        // a type that says nothing is offered everything
        assert_eq!(
            offered("from typing import Any\ndef f(x: Any):\n    x.<CURSOR>"),
            "for ifn ifnn len print with"
        );
    }

    /// A statement-shaped rewrite continues onto a line of its own, indented
    /// one level past the statement it replaces.
    #[test]
    fn basedpython_postfix_statement_indentation() {
        let builder = CursorTest::builder()
            .source(
                "main.by",
                "def f(x: list[int]):\n    if x:\n        x.<CURSOR>",
            )
            .completion_test_builder()
            .filter(|c| c.name == "for");
        assert_eq!(
            inserted_text(&builder.build(), "for"),
            "for item in x:\n            "
        );
    }

    /// the templates can be switched off; `.await`, which is syntax, stays
    #[test]
    fn basedpython_postfix_templates_switched_off() {
        CursorTest::builder()
            .source("main.by", "def f(x: list[int]):\n    x.<CURSOR>")
            .completion_test_builder()
            .skip_postfix_templates()
            .build()
            .not_contains("for")
            .not_contains("print")
            .contains("append");
        CursorTest::builder()
            .source(
                "main.by",
                "from collections.abc import Coroutine\nasync def f(c: Coroutine[None, None, int]):\n    c.<CURSOR>",
            )
            .completion_test_builder()
            .skip_postfix_templates()
            .build()
            .contains("await")
            .not_contains("print");
    }

    /// a client that indents each new line as the line the completion is
    /// accepted on gets the new line indented one level past that line, and
    /// adds the statement's own indentation itself
    #[test]
    fn basedpython_postfix_statement_indentation_for_a_client_that_adjusts_it() {
        let builder = CursorTest::builder()
            .source(
                "main.by",
                "def f(x: list[int]):\n    if x:\n        x.<CURSOR>",
            )
            .completion_test_builder()
            .adjusts_indentation(true)
            .filter(|c| c.name == "for");
        assert_eq!(
            inserted_text(&builder.build(), "for"),
            "for item in x:\n    "
        );
    }

    /// A statement-shaped rewrite has no statement to replace when the
    /// expression is only part of one.
    #[test]
    fn basedpython_postfix_statement_shapes_need_a_statement() {
        CursorTest::builder()
            .source("main.by", "x = [1]\nprint(x.<CURSOR>)")
            .completion_test_builder()
            .build()
            .contains("print")
            .contains("list")
            .not_contains("for")
            .not_contains("return")
            .not_contains("let");
    }

    /// A client that takes snippets gets tab stops for the name to bind and
    /// the suite to write.
    #[test]
    fn basedpython_postfix_snippets() {
        let builder = CursorTest::builder()
            .source("main.by", "x = [1]\nx.<CURSOR>")
            .completion_test_builder()
            .snippets_support(true);
        let test = builder.build();
        assert_eq!(inserted_text(&test, "let"), "let ${1:name} = x$0");
        assert_eq!(inserted_text(&test, "for"), "for ${1:item} in x:\n    $0");
        // an expression-shaped rewrite has nowhere for the cursor to go, so it
        // stays plain text and needs no escaping
        assert_eq!(inserted_text(&test, "print"), "print(x)");
    }

    /// An expression spliced into a snippet reads as itself, whatever
    /// punctuation it contains.
    #[test]
    fn basedpython_postfix_snippets_escape_the_expression() {
        let builder = CursorTest::builder()
            .source("main.by", "x = {'$a': 1}\nx['$a'].<CURSOR>")
            .completion_test_builder()
            .snippets_support(true)
            .filter(|c| c.name == "let");
        assert_eq!(
            inserted_text(&builder.build(), "let"),
            "let ${1:name} = x['\\$a']$0"
        );
    }

    /// A receiver that is not a bare name still gets the rewrite.
    #[test]
    fn basedpython_postfix_on_computed_receivers() {
        let builder = CursorTest::builder()
            .source("main.by", "a = 1\nb = 2\n(a + b).<CURSOR>")
            .completion_test_builder()
            .filter(|c| c.name == "print");
        assert_eq!(inserted_text(&builder.build(), "print"), "print(a + b)");

        let builder = CursorTest::builder()
            .source(
                "main.by",
                "def f(x: int) -> list[int]: ...\nf(1)[0].<CURSOR>",
            )
            .completion_test_builder()
            .filter(|c| c.name == "print");
        assert_eq!(inserted_text(&builder.build(), "print"), "print(f(1)[0])");
    }

    /// basedpython: `.await` is real syntax, so it completes as a word.
    #[test]
    fn basedpython_postfix_await() {
        CursorTest::builder()
            .source(
                "main.by",
                "async def g() -> int: ...\nasync def f():\n    g().<CURSOR>",
            )
            .completion_test_builder()
            .build()
            .contains("await");
    }

    #[test]
    fn basedpython_postfix_await_needs_an_async_function() {
        CursorTest::builder()
            .source(
                "main.by",
                "async def g() -> int: ...\ndef f():\n    g().<CURSOR>",
            )
            .completion_test_builder()
            .build()
            .not_contains("await");
    }

    /// `await` is only worth offering on something an `await` would accept.
    #[test]
    fn basedpython_postfix_await_needs_an_awaitable() {
        CursorTest::builder()
            .source("main.by", "async def f(x: int):\n    x.<CURSOR>")
            .completion_test_builder()
            .build()
            .not_contains("await");
    }

    #[test]
    fn from_import_i_suggests_import() {
        let builder = completion_test_builder("from typing i<CURSOR>");
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_import_suggests_import() {
        let builder = completion_test_builder("from typing import<CURSOR>");
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_importt_suggests_nothing() {
        let builder = completion_test_builder("from typing importt<CURSOR>");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn from_import_space_suggests_import() {
        let builder = completion_test_builder("from typing <CURSOR>");
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_no_space_not_suggests_import() {
        let builder = completion_test_builder("from typing<CURSOR>");
        assert_snapshot!(builder.build().snapshot(), @"
        typing
        typing_extensions
        ");
    }

    #[test]
    fn from_import_two_imports_suggests_import() {
        let builder = completion_test_builder(
            "from collections.abc import Sequence
            from typing i<CURSOR>",
        );
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_random_name_suggests_nothing() {
        let builder = completion_test_builder("from typing aa<CURSOR>");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    #[test]
    fn from_import_dotted_name_suggests_import() {
        let builder = completion_test_builder("from collections.abc i<CURSOR>");
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_relative_import_suggests_import() {
        let builder = CursorTest::builder()
            .source("main.py", "from .foo i<CURSOR>")
            .source("foo.py", "")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_dotted_name_relative_import_suggests_import() {
        let builder = CursorTest::builder()
            .source("main.py", "from .foo.bar i<CURSOR>")
            .source("foo/bar.py", "")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_nested_dotted_name_relative_import_suggests_import() {
        let builder = CursorTest::builder()
            .source("src/main.py", "from ..foo i<CURSOR>")
            .source("foo.py", "")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_nested_very_dotted_name_relative_import_suggests_import() {
        let builder = CursorTest::builder()
            // N.B. the `...` tokenizes as `TokenKind::Ellipsis`
            .source("src/main.py", "from ...foo i<CURSOR>")
            .source("foo.py", "")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_only_dot() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo.py", "")
            .source(
                "package/sub1/sub2/bar.py",
                "
import_zqzqzq = 1
from .<CURSOR>
",
            )
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"
        import
        bar
        ");
    }

    #[test]
    fn from_import_only_dot_incomplete() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo.py", "")
            .source(
                "package/sub1/sub2/bar.py",
                "
import_zqzqzq = 1
from .imp<CURSOR>
",
            )
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"import");
    }

    #[test]
    fn from_import_incomplete() {
        let builder = completion_test_builder(
            "from collections.abc i

             ZQZQZQ = 1
             ZQ<CURSOR>",
        );
        assert_snapshot!(builder.build().snapshot(), @"ZQZQZQ");
    }

    #[test]
    fn relative_import_module_after_dots1() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo.py", "")
            .source("package/sub1/sub2/bar.py", "from ...<CURSOR>")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"
        import
        foo
        sub1
        ");
    }

    #[test]
    fn relative_import_module_after_dots2() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo/__init__.py", "")
            .source("package/foo/bar.py", "")
            .source("package/foo/baz.py", "")
            .source("package/sub1/sub2/bar.py", "from ...foo.<CURSOR>")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"
        bar
        baz
        ");
    }

    #[test]
    fn relative_import_module_after_dots3() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo.py", "")
            .source("package/sub1/sub2/bar.py", "from.<CURSOR>")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"
        import
        bar
        ");
    }

    #[test]
    fn relative_import_module_after_dots4() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo.py", "")
            .source("package/sub1/bar.py", "from ..<CURSOR>")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"
        import
        foo
        sub1
        ");
    }

    #[test]
    fn relative_import_module_after_typing1() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo.py", "")
            .source("package/sub1/sub2/bar.py", "from ...fo<CURSOR>")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"foo");
    }

    #[test]
    fn relative_import_module_after_typing2() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo/__init__.py", "")
            .source("package/foo/bar.py", "")
            .source("package/foo/baz.py", "")
            .source("package/sub1/sub2/bar.py", "from ...foo.ba<CURSOR>")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"
        bar
        baz
        ");
    }

    #[test]
    fn relative_import_module_after_typing3() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/foo.py", "")
            .source("package/imposition.py", "")
            .source("package/sub1/sub2/bar.py", "from ...im<CURSOR>")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"
        import
        imposition
        ");
    }

    #[test]
    fn relative_import_module_after_typing4() {
        let builder = CursorTest::builder()
            .source("package/__init__.py", "")
            .source("package/sub1/__init__.py", "")
            .source("package/sub1/foo.py", "")
            .source("package/sub1/imposition.py", "")
            .source("package/sub1/bar.py", "from ..sub1.<CURSOR>")
            .completion_test_builder();
        assert_snapshot!(builder.build().snapshot(), @"
        bar
        foo
        imposition
        ");
    }

    #[test]
    fn bundled_typing_extensions_module_completion() {
        let builder = completion_test_builder("from typing<CURSOR>").module_names();
        let completions = builder.build();
        assert!(completions.completions().iter().any(|completion| {
            completion.name == "typing_extensions" && completion.is_type_check_only
        }));
        assert_snapshot!(completions.snapshot(), @"
        typing :: <no import required>
        typing_extensions :: <no import required>
        ");
    }

    #[test]
    fn bundled_ty_extensions_module_completion() {
        let builder = completion_test_builder("from ty_ex<CURSOR>")
            .module_names()
            .filter(|completion| completion.name == "ty_extensions");
        let completions = builder.build();
        assert!(
            completions
                .completions()
                .iter()
                .all(|completion| completion.is_type_check_only)
        );
        assert_snapshot!(completions.snapshot(), @"ty_extensions :: <no import required>");
    }

    #[test]
    fn bundled_typeshed_module_completion() {
        let builder = completion_test_builder("from _type<CURSOR>")
            .module_names()
            .filter(|completion| completion.name == "_typeshed");
        let completions = builder.build();
        assert!(
            completions
                .completions()
                .iter()
                .all(|completion| completion.is_type_check_only)
        );
        assert_snapshot!(completions.snapshot(), @"_typeshed :: <no import required>");
    }

    #[test]
    fn runtime_ty_extensions_auto_import_is_not_type_check_only() {
        let builder = CursorTest::builder()
            .source("ty_extensions.py", "static_assert = 1")
            .source("main.py", "static_ass<CURSOR>")
            .completion_test_builder()
            .module_names()
            .filter(|completion| completion.name == "static_assert");
        let completions = builder.build();
        assert!(
            completions
                .completions()
                .iter()
                .all(|completion| !completion.is_type_check_only)
        );
        assert_snapshot!(completions.snapshot(), @"static_assert :: ty_extensions");
    }

    #[test]
    fn ty_extensions_pydantic_auto_import_generates_import_edit() {
        let builder = completion_test_builder("LaxDa<CURSOR>")
            .module_names()
            .imports()
            .filter(|completion| completion.name == "LaxDate");
        assert_snapshot!(builder.build().snapshot(), @"LaxDate :: ty_extensions.pydantic :: from ty_extensions.pydantic import LaxDate");
    }

    #[test]
    fn ty_extensions_auto_import_is_type_check_only_in_stub() {
        let builder = CursorTest::builder()
            .source("main.pyi", "static_ass<CURSOR>")
            .completion_test_builder()
            .module_names()
            .filter(|completion| completion.name == "static_assert");
        let completions = builder.build();
        assert!(
            completions
                .completions()
                .iter()
                .all(|completion| completion.is_type_check_only)
        );
        assert_snapshot!(completions.snapshot(), @"static_assert() :: ty_extensions");
    }

    /// `basedpython_extensions` is the `basedpython-extensions` distribution, which nothing here
    /// installs, and the bundled core that declares the same names is never offered
    #[test]
    fn basedpython_extensions_auto_import_needs_the_distribution() {
        for file in ["main.py", "main.by"] {
            let builder = CursorTest::builder()
                .source(file, "LiteralRan<CURSOR>")
                .completion_test_builder()
                .module_names()
                .filter(|completion| completion.name == "LiteralRange");
            assert!(builder.build().completions().is_empty(), "{file}");
        }
    }

    #[test]
    fn installed_basedpython_extensions_auto_import_is_not_type_check_only() {
        let builder = CursorTest::builder()
            .source("basedpython_extensions/__init__.py", "LiteralRange = 1")
            .source("main.py", "LiteralRan<CURSOR>")
            .completion_test_builder()
            .module_names()
            .filter(|completion| completion.name == "LiteralRange");
        let completions = builder.build();
        assert!(
            completions
                .completions()
                .iter()
                .all(|completion| !completion.is_type_check_only)
        );
        assert_snapshot!(completions.snapshot(), @"LiteralRange :: basedpython_extensions");
    }

    #[test]
    fn typeshed_auto_import_is_type_check_only_in_stub() {
        let builder = CursorTest::builder()
            .source("main.pyi", "TypedDictFall<CURSOR>")
            .completion_test_builder()
            .module_names()
            .filter(|completion| completion.name == "TypedDictFallback");
        let completions = builder.build();
        assert!(
            completions
                .completions()
                .iter()
                .all(|completion| completion.is_type_check_only)
        );
        assert_snapshot!(completions.snapshot(), @"TypedDictFallback() :: _typeshed._type_checker_internals");
    }

    #[test]
    fn runtime_typing_extensions_module_completion() {
        let builder = CursorTest::builder()
            .source("typing_extensions.py", "deprecated = 1")
            .source("foo.py", "from typing<CURSOR>")
            .completion_test_builder()
            .module_names();
        assert_snapshot!(builder.build().snapshot(), @"
        typing :: <no import required>
        typing_extensions :: <no import required>
        ");
    }

    #[test]
    fn runtime_typing_extensions_auto_import_is_not_type_check_only() {
        let builder = CursorTest::builder()
            .source("typing_extensions.py", "deprecated = 1")
            .source("foo.py", "deprecated<CURSOR>")
            .completion_test_builder()
            .module_names();
        let completions = builder.build();
        assert!(
            completions.completions().iter().any(|completion| {
                completion.module_name.map(ModuleName::as_str) == Some("typing_extensions")
                    && !completion.is_type_check_only
            }),
            "runtime `typing_extensions` should not be downranked",
        );
        assert_snapshot!(completions.snapshot(), @"
        deprecated() :: typing_extensions
        deprecated() :: warnings
        ");
    }

    #[test]
    fn typing_extensions_module_completion_is_type_check_only_in_stub() {
        let builder = CursorTest::builder()
            .source("foo.pyi", "from typing<CURSOR>")
            .completion_test_builder()
            .module_names();
        let completions = builder.build();
        assert!(completions.completions().iter().any(|completion| {
            completion.name == "typing_extensions" && completion.is_type_check_only
        }));
        assert_snapshot!(completions.snapshot(), @"
        typing :: <no import required>
        typing_extensions :: <no import required>
        ");
    }

    #[test]
    fn typing_extensions_auto_import_is_type_check_only_in_stub() {
        let builder = CursorTest::builder()
            .source("foo.pyi", "deprecated<CURSOR>")
            .completion_test_builder()
            .module_names();
        let completions = builder.build();
        assert!(completions.completions().iter().any(|completion| {
            completion.module_name.map(ModuleName::as_str) == Some("typing_extensions")
                && completion.is_type_check_only
        }));
        assert_snapshot!(completions.snapshot(), @"
        deprecated() :: typing_extensions
        deprecated() :: warnings
        ");
    }

    /// A project depending on `requests` alone, in an environment where
    /// `charset_normalizer` came along for the ride.
    const DECLARED_AND_TRANSITIVE: &str = r#"
[project]
name = "mine"
dependencies = ["requests"]
"#;

    fn with_a_transitive_dependency(source: &str) -> CompletionTestBuilder {
        CursorTest::builder()
            .with_site_packages()
            .source("pyproject.toml", DECLARED_AND_TRANSITIVE)
            .source("main.py", source)
            .site_packages("requests/__init__.py", "def get(): ...")
            .site_packages(
                "requests-2.32.5.dist-info/RECORD",
                "requests/__init__.py,sha256=a,1\n",
            )
            .site_packages(
                "charset_normalizer/__init__.py",
                "def detect(): ...\nCHARSET_MARKER = 1\n",
            )
            .site_packages(
                "charset_normalizer-3.4.4.dist-info/RECORD",
                "charset_normalizer/__init__.py,sha256=a,1\n",
            )
            .completion_test_builder()
    }

    #[test]
    fn import_omits_a_transitive_dependency() {
        let builder = with_a_transitive_dependency("import <CURSOR>")
            .filter(|c| matches!(c.name.as_str(), "requests" | "charset_normalizer"));
        assert_snapshot!(builder.build().snapshot(), @"requests");
    }

    #[test]
    fn import_offers_a_transitive_dependency_the_query_names() {
        let builder = with_a_transitive_dependency("import charset_no<CURSOR>")
            .filter(|c| matches!(c.name.as_str(), "requests" | "charset_normalizer"));
        assert_snapshot!(builder.build().snapshot(), @"charset_normalizer");
    }

    #[test]
    fn from_import_still_offers_a_transitive_dependency_its_members() {
        let builder = with_a_transitive_dependency("from charset_normalizer import <CURSOR>")
            .filter(|c| c.name.starts_with("detect") || c.name.starts_with("CHARSET"));
        assert_snapshot!(builder.build().snapshot(), @"
        CHARSET_MARKER
        detect
        ");
    }

    #[test]
    fn auto_import_omits_a_transitive_dependency() {
        let builder = with_a_transitive_dependency("CHARSET_MARK<CURSOR>")
            .module_names()
            .filter(|c| c.name == "CHARSET_MARKER");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    /// The control for [`auto_import_omits_a_transitive_dependency`]: the same
    /// setup finds a symbol of the declared dependency, so the test above is
    /// about the filter rather than about auto-import not running.
    #[test]
    fn auto_import_offers_a_declared_dependency() {
        let builder = with_a_transitive_dependency("ge<CURSOR>")
            .module_names()
            .filter(|c| {
                c.name == "get" && c.module_name.map(ModuleName::as_str) == Some("requests")
            });
        assert_snapshot!(builder.build().snapshot(), @"get() :: requests");
    }

    /// The same project, where `requests` has stubs of its own in `types-requests`,
    /// which the project does not declare.
    fn with_undeclared_stubs(source: &str) -> CompletionTestBuilder {
        CursorTest::builder()
            .with_site_packages()
            .source("pyproject.toml", DECLARED_AND_TRANSITIVE)
            .source("main.py", source)
            .site_packages("requests/__init__.py", "def get(): ...")
            .site_packages(
                "requests-2.32.5.dist-info/RECORD",
                "requests/__init__.py,sha256=a,1\n",
            )
            .site_packages(
                "requests-stubs/__init__.pyi",
                "def get() -> None: ...\nSTUBBED_MARKER: int\n",
            )
            .site_packages(
                "types_requests-2.32.4.dist-info/RECORD",
                "requests-stubs/__init__.pyi,sha256=b,2\n",
            )
            .completion_test_builder()
    }

    #[test]
    fn import_offers_a_declared_dependency_resolved_through_undeclared_stubs() {
        let builder = with_undeclared_stubs("import <CURSOR>").filter(|c| c.name == "requests");
        assert_snapshot!(builder.build().snapshot(), @"requests");
    }

    #[test]
    fn auto_import_offers_a_declared_dependency_resolved_through_undeclared_stubs() {
        let builder = with_undeclared_stubs("STUBBED_MARK<CURSOR>")
            .module_names()
            .filter(|c| c.name == "STUBBED_MARKER");
        assert_snapshot!(builder.build().snapshot(), @"STUBBED_MARKER :: requests");
    }

    #[test]
    fn everything_is_offered_without_a_manifest() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "import <CURSOR>")
            .site_packages("charset_normalizer/__init__.py", "def detect(): ...")
            .site_packages(
                "charset_normalizer-3.4.4.dist-info/RECORD",
                "charset_normalizer/__init__.py,sha256=a,1\n",
            )
            .completion_test_builder()
            .filter(|c| c.name == "charset_normalizer");
        assert_snapshot!(builder.build().snapshot(), @"charset_normalizer");
    }

    #[test]
    fn auto_import_prefers_typing_over_third_party_reexport() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "Concaten<CURSOR>")
            .site_packages(
                "thirdparty/__init__.py",
                r#"
from typing import Concatenate as Concatenate
"#,
            )
            .completion_test_builder()
            .module_names()
            .filter(|c| {
                c.name == "Concatenate"
                    && matches!(
                        c.module_name.map(ModuleName::as_str),
                        Some("typing" | "thirdparty")
                    )
            });
        assert_snapshot!(builder.build().snapshot(), @"
        Concatenate :: typing
        Concatenate :: thirdparty
        ");
    }

    #[test]
    fn auto_import_prefers_collections_over_third_party_reexport() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "ChainM<CURSOR>")
            .site_packages(
                "thirdparty/__init__.py",
                r#"
from collections import ChainMap as ChainMap
"#,
            )
            .completion_test_builder()
            .module_names()
            .filter(|c| {
                c.name == "ChainMap"
                    && matches!(
                        c.module_name.map(ModuleName::as_str),
                        Some("collections" | "thirdparty")
                    )
            });
        assert_snapshot!(builder.build().snapshot(), @"
        ChainMap() :: collections
        ChainMap() :: thirdparty
        ");
    }

    #[test]
    fn auto_import_deprioritizes_deprecated_over_stdlib_special() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "no_type_check_dec<CURSOR>")
            .site_packages(
                "thirdparty/__init__.py",
                r#"
def no_type_check_decorator():
    pass
"#,
            )
            .completion_test_builder()
            .module_names()
            .filter(|c| {
                c.name == "no_type_check_decorator"
                    && matches!(
                        c.module_name.map(ModuleName::as_str),
                        Some("typing" | "thirdparty")
                    )
            });
        assert_snapshot!(builder.build().snapshot(), @"
        no_type_check_decorator() :: thirdparty
        no_type_check_decorator() :: typing
        ");
    }

    #[test]
    fn auto_import_prefers_std_lib_symbol_over_third_party_symbol_with_same_name() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "getpid<CURSOR>")
            .site_packages(
                "thirdparty/__init__.py",
                r#"
from os import getpid as getpid
"#,
            )
            .completion_test_builder()
            .module_names()
            .filter(|c| {
                c.name == "getpid"
                    && matches!(
                        c.module_name.map(ModuleName::as_str),
                        Some("os" | "thirdparty")
                    )
            });
        assert_snapshot!(builder.build().snapshot(), @"
        getpid() :: os
        getpid() :: thirdparty
        ");
    }

    #[test]
    fn auto_import_preserves_name_order_for_unrelated_third_party_symbol() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "av<CURSOR>")
            .site_packages("thirdparty/__init__.py", "aardvark = 1")
            .completion_test_builder()
            .module_names()
            .filter(|c| {
                matches!(
                    (c.name.as_str(), c.module_name.map(ModuleName::as_str)),
                    ("argv", Some("sys")) | ("aardvark", Some("thirdparty"))
                )
            });
        assert_snapshot!(builder.build().snapshot(), @"
        aardvark :: thirdparty
        argv :: sys
        ");
    }

    #[test]
    fn auto_import_match_quality_ranks_prefix_before_substring() {
        let builder = CursorTest::builder()
            .source("main.py", "prefix<CURSOR>")
            .source(
                "matching.py",
                r#"
def a_prefix():
    pass

def prefix_name():
    pass
"#,
            )
            .completion_test_builder()
            .module_names()
            .filter(|c| matches!(c.name.as_str(), "a_prefix" | "prefix_name"));

        assert_snapshot!(builder.build().snapshot(), @"
        prefix_name() :: matching
        a_prefix() :: matching
        ");
    }

    #[test]
    fn reexport_simple_import_noauto() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
import foo
foo.ZQ<CURSOR>
"#,
            )
            .source("foo.py", r#"from bar import ZQZQ"#)
            .source("bar.py", r#"ZQZQ = 1"#)
            .completion_test_builder()
            .module_names()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"ZQZQ :: <no import required>");
    }

    #[test]
    fn reexport_simple_import_auto() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
ZQ<CURSOR>
"#,
            )
            .source("foo.py", r#"from bar import ZQZQ"#)
            .source("bar.py", r#"ZQZQ = 1"#)
            .completion_test_builder()
            .module_names()
            .build()
            .snapshot();
        // We're specifically looking for `ZQZQ` in `bar`
        // here but *not* in `foo`. Namely, in `foo`,
        // `ZQZQ` is a "regular" import that is not by
        // convention considered a re-export.
        assert_snapshot!(snapshot, @"ZQZQ :: bar");
    }

    #[test]
    fn reexport_redundant_convention_import_noauto() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
import foo
foo.ZQ<CURSOR>
"#,
            )
            .source("foo.py", r#"from bar import ZQZQ as ZQZQ"#)
            .source("bar.py", r#"ZQZQ = 1"#)
            .completion_test_builder()
            .module_names()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"ZQZQ :: <no import required>");
    }

    #[test]
    fn reexport_redundant_convention_import_auto() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
ZQ<CURSOR>
"#,
            )
            .source("foo.py", r#"from bar import ZQZQ as ZQZQ"#)
            .source("bar.py", r#"ZQZQ = 1"#)
            .completion_test_builder()
            .module_names()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"
        ZQZQ :: bar
        ZQZQ :: foo
        ");
    }

    #[test]
    fn auto_import_respects_all() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
ZQ<CURSOR>
"#,
            )
            .source(
                "bar.py",
                r#"
                ZQZQ1 = 1
                ZQZQ2 = 1
                __all__ = ['ZQZQ1']
            "#,
            )
            .completion_test_builder()
            .module_names()
            .build()
            .snapshot();
        // We specifically do not want `ZQZQ2` here, since
        // it is not part of `__all__`.
        assert_snapshot!(snapshot, @"ZQZQ1 :: bar");
    }

    // This test confirms current behavior (as of 2025-12-04), but
    // it's not consistent with auto-import. That is, it doesn't
    // strictly respect `__all__` on `bar`, but perhaps it should.
    //
    // See: https://github.com/astral-sh/ty/issues/1757
    #[test]
    fn object_attr_ignores_all() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
import bar
bar.ZQ<CURSOR>
"#,
            )
            .source(
                "bar.py",
                r#"
                ZQZQ1 = 1
                ZQZQ2 = 1
                __all__ = ['ZQZQ1']
            "#,
            )
            .completion_test_builder()
            .module_names()
            .build()
            .snapshot();
        // We specifically do not want `ZQZQ2` here, since
        // it is not part of `__all__`.
        assert_snapshot!(snapshot, @"
        ZQZQ1 :: <no import required>
        ZQZQ2 :: <no import required>
        ");
    }

    #[test]
    fn auto_import_ignores_modules_with_leading_underscore() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
Quitter<CURSOR>
"#,
            )
            .completion_test_builder()
            .module_names()
            .build()
            .snapshot();
        // There is a `Quitter` in `_sitebuiltins` in the standard
        // library. But this is skipped by auto-import because it's
        // 1) not first party and 2) starts with an `_`.
        assert_snapshot!(snapshot, @"<No completions found>");
    }

    #[test]
    fn auto_import_includes_modules_with_leading_underscore_in_first_party() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
ZQ<CURSOR>
"#,
            )
            .source(
                "bar.py",
                r#"
                ZQZQ1 = 1
            "#,
            )
            .source(
                "_foo.py",
                r#"
                ZQZQ1 = 1
            "#,
            )
            .completion_test_builder()
            .module_names()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"
        ZQZQ1 :: _foo
        ZQZQ1 :: bar
        ");
    }

    #[test]
    fn auto_import_includes_stdlib_modules_as_suggestions() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
multiprocess<CURSOR>
"#,
            )
            .completion_test_builder()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"
        multiprocessing
        multiprocessing.connection
        multiprocessing.context
        multiprocessing.dummy
        multiprocessing.dummy.connection
        multiprocessing.forkserver
        multiprocessing.heap
        multiprocessing.managers
        multiprocessing.pool
        multiprocessing.popen_fork
        multiprocessing.popen_forkserver
        multiprocessing.popen_spawn_posix
        multiprocessing.popen_spawn_win32
        multiprocessing.process
        multiprocessing.queues
        multiprocessing.reduction
        multiprocessing.resource_sharer
        multiprocessing.resource_tracker
        multiprocessing.shared_memory
        multiprocessing.sharedctypes
        multiprocessing.spawn
        multiprocessing.synchronize
        multiprocessing.util
        ");
    }

    #[test]
    fn auto_import_includes_first_party_modules_as_suggestions() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
zqzqzq<CURSOR>
"#,
            )
            .source("zqzqzqzqzq.py", "")
            .completion_test_builder()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"zqzqzqzqzq");
    }

    #[test]
    fn auto_import_includes_sub_modules_as_suggestions() {
        let snapshot = CursorTest::builder()
            .source(
                "main.py",
                r#"
collabc<CURSOR>
"#,
            )
            .completion_test_builder()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"collections.abc");
    }

    #[test]
    fn auto_import_namespace_descendants() {
        let builder = CursorTest::builder()
            .source("main.py", "NamespaceSymbol<CURSOR>")
            .source("acme/reports.py", "class NamespaceSymbolLocal: ...")
            .completion_test_builder()
            .skip_builtins()
            .imports()
            .module_names();

        assert_snapshot!(builder.build().snapshot(), @"NamespaceSymbolLocal() :: acme.reports :: from acme.reports import NamespaceSymbolLocal");
    }

    #[test]
    fn auto_import_namespace_descendant_but_not_namespace_package() {
        // TODO: We should in fact suggest the namespace package itself (not just its descendants);
        // this was merely a scope cut in the original delivery of namespace package support.

        let builder = CursorTest::builder()
            .source("main.py", "acme<CURSOR>")
            .source("acme/reports.py", "")
            .completion_test_builder();

        let completions = builder.build();
        completions.not_contains("acme").contains("acme.reports");
    }

    #[test]
    fn import_statement_completes_split_namespace_children() {
        let builder = CursorTest::builder()
            .with_site_packages()
            .source("main.py", "from acme import <CURSOR>")
            .source("acme/reports.py", "")
            .site_packages("acme/widgets.py", "")
            .completion_test_builder()
            .skip_builtins()
            .imports()
            .module_names()
            .skip_auto_import()
            .skip_dunders();

        assert_snapshot!(builder.build().snapshot(), @"
        reports :: <no import required> :: <no import edit>
        widgets :: <no import required> :: <no import edit>
        ");
    }

    #[test]
    fn import_completion_triggers_desperate_module_resolution() {
        let builder = CursorTest::builder()
            .source("scripts/main.py", "from package import <CURSOR>")
            .source("scripts/package/__init__.py", "")
            .source("scripts/package/child.py", "")
            .completion_test_builder()
            .skip_auto_import();
        builder.build().contains("child");
    }

    #[test]
    fn local_function_variable_with_return() {
        let builder = completion_test_builder(
            "\
variable_global = 1
def foo():
    variable_local = 1
    variable_<CURSOR>
    return
",
        );
        assert_snapshot!(
            builder.skip_auto_import().build().snapshot(),
            @"
        variable_global
        variable_local
        ",
        );
    }

    #[test]
    fn complete_function_parentheses() {
        let builder = completion_test_builder(
            "\
def callable(x):
    pass

call<CURSOR>
",
        );
        assert_snapshot!(
            &builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .snippets_support(true)
                .build()
                .snapshot(),
            @"callable($0)",
        );
    }

    /// a call that takes nothing has nothing to type between its parentheses, so the caret goes
    /// after them. one whose parameters are all optional still leaves the caret inside: what goes
    /// there is up to the caller
    #[test]
    fn complete_function_parentheses_without_arguments() {
        let snapshot = |source: &str| {
            completion_test_builder(source)
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .snippets_support(true)
                .build()
                .snapshot()
        };
        assert_snapshot!(
            snapshot(
                "\
def callable():
    pass

call<CURSOR>
"
            ),
            @"callable()",
        );
        assert_snapshot!(
            snapshot(
                "\
class Cart:
    def total(self) -> int:
        return 0

Cart().tot<CURSOR>
"
            ),
            @"total()",
        );
        assert_snapshot!(
            snapshot(
                "\
def callable(x=1):
    pass

call<CURSOR>
"
            ),
            @"callable($0)",
        );
    }

    #[test]
    fn complete_function_parentheses_existing_parenthesis() {
        let builder = completion_test_builder(
            "\
def callable():
    pass

call<CURSOR>(
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .build()
                .snapshot(),
            @"callable",
        );
    }

    #[test]
    fn complete_function_parentheses_from_import() {
        let builder = completion_test_builder("from sys import get<CURSOR>");
        assert_snapshot!(
            builder
                .complete_function_parentheses()
                .filter(|completion| {
                    completion.name == "getsizeof"
                        && completion.kind == Some(CompletionKind::Function)
                })
                .build()
                .snapshot(),
            @"getsizeof",
        );
    }

    #[test]
    fn complete_class_parentheses() {
        let builder = completion_test_builder(
            "\
class CallableType: ...

value = Call<CURSOR>
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .build()
                .snapshot(),
            @"CallableType()",
        );
    }

    /// basedpython turns callable parentheses on by default, and a class
    /// constructor is a callable — see `CompletionSettings::default`.
    #[test]
    fn complete_class_parentheses_enabled_by_default() {
        let builder = completion_test_builder(
            "\
class CallableType: ...

value = Call<CURSOR>
",
        );
        assert_snapshot!(
            builder.skip_auto_import().skip_builtins().build().snapshot(),
            @"CallableType()",
        );
    }

    #[test]
    fn complete_class_parentheses_enum_subclass_of_subclass() {
        let builder = completion_test_builder(
            "\
from enum import Enum

class Base(Enum):
    pass

class Mid(Base):
    pass

class Foo(Mid):
    C = 'C'

value = Fo<CURSOR>
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .complete_function_parentheses()
                .filter(|completion| completion.name == "Foo")
                .build()
                .snapshot(),
            @"Foo",
        );
    }

    #[test]
    fn complete_class_parentheses_str_enum() {
        let builder = completion_test_builder(
            "\
from enum import StrEnum

class Foo(StrEnum):
    A = 'A'

value = Fo<CURSOR>
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .complete_function_parentheses()
                .filter(|completion| completion.name == "Foo")
                .build()
                .snapshot(),
            @"Foo",
        );
    }

    #[test]
    fn empty_enums_complete_with_parentheses() {
        let builder = completion_test_builder(
            "
            from enum import Enum

            class PaletteBase(Enum):
                pass

            PaletteFactory = Enum('PaletteFactory', [])
            PaletteMembers = Enum('PaletteMembers', 'RED')

            value = Palette<CURSOR>
            ",
        )
        .skip_auto_import()
        .skip_builtins()
        .complete_function_parentheses();

        assert_snapshot!(builder.build().snapshot(), @"
        PaletteBase()
        PaletteFactory()
        PaletteMembers
        ");
    }

    #[test]
    fn complete_function_parentheses_type_expression() {
        let builder = completion_test_builder(
            "\
class CallableType: ...

value: Call<CURSOR>
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .build()
                .snapshot(),
            @"CallableType",
        );
    }

    #[test]
    fn complete_function_parentheses_function_in_annotation_metadata() {
        let builder = completion_test_builder(
            "\
from typing import Annotated

def validator(): ...

value: Annotated[int, vali<CURSOR>]
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .build()
                .snapshot(),
            @"validator()",
        );
    }

    #[test]
    fn complete_function_parentheses_pep_613_type_alias() {
        let builder = completion_test_builder(
            "\
from typing import TypeAlias

class CallableType: ...

MyAlias: TypeAlias = Call<CURSOR>
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .build()
                .snapshot(),
            @"CallableType",
        );
    }

    #[test]
    fn complete_function_parentheses_except_handler() {
        let builder = completion_test_builder(
            "\
try:
    pass
except Value<CURSOR>:
    pass
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .complete_function_parentheses()
                .filter(|completion| completion.name == "ValueError")
                .build()
                .snapshot(),
            @"ValueError",
        );
    }

    #[test]
    fn complete_function_parentheses_except_handler_factory() {
        let builder = completion_test_builder(
            "\
def exception_factory() -> type[Exception]:
    return ValueError

try:
    pass
except exception_f<CURSOR>:
    pass
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .build()
                .snapshot(),
            @"exception_factory()",
        );
    }

    #[test]
    fn complete_function_parentheses_decorator_name() {
        let builder = completion_test_builder(
            "\
def decorator(func): ...

@decor<CURSOR>
def decorated(): ...
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .build()
                .snapshot(),
            @"
        decorated
        decorator
        ",
        );
    }

    #[test]
    fn complete_function_parentheses_class_base() {
        let builder = completion_test_builder(
            "\
class Parent: ...

class Derived(Par<CURSOR>
",
        );
        assert_snapshot!(
            builder
                .skip_auto_import()
                .skip_builtins()
                .complete_function_parentheses()
                .build()
                .snapshot(),
            @"
        Parent
        ",
        );
    }

    #[test]
    fn nested_scopes_with_return() {
        let builder = completion_test_builder(
            "\
variable_1 = 1
def fun1():
    variable_2 = 1
    def fun2():
        variable_3 = 1
        def fun3():
            variable_4 = 1
            variable_<CURSOR>
            return
        return
    return
",
        );
        assert_snapshot!(
            builder.skip_auto_import().build().snapshot(),
            @"
        variable_1
        variable_2
        variable_3
        variable_4
        ",
        );
    }

    #[test]
    fn multiple_declarations_global_scope1() {
        let builder = completion_test_builder(
            "\
zqzqzq: int = 1
zqzqzq: str = 'foo'
zqzq<CURSOR>
",
        );
        // The type for `zqzqzq` *should* be `str`, but we consider all
        // reachable declarations and bindings, which means we get a
        // union of `int` and `str` here even though the `int` binding
        // isn't live at the cursor position.
        assert_snapshot!(
            builder.skip_auto_import().type_signatures().build().snapshot(),
            @"zqzqzq :: int | str",
        );
    }

    #[test]
    fn multiple_declarations_global_scope2() {
        let builder = completion_test_builder(
            "\
zqzqzq: int = 1
zqzq<CURSOR>
zqzqzq: str = 'foo'
",
        );
        // The type for `zqzqzq` *should* be `int`, but we consider all
        // reachable declarations and bindings, which means we get a
        // union of `int` and `str` here even though the `str` binding
        // doesn't exist at the cursor position.
        assert_snapshot!(
            builder.skip_auto_import().type_signatures().build().snapshot(),
            @"zqzqzq :: int | str",
        );
    }

    #[test]
    fn multiple_declarations_function_scope1() {
        let builder = completion_test_builder(
            "\
def foo():
    zqzqzq: int = 1
    zqzqzq: str = 'foo'
    zqzq<CURSOR>
    return
",
        );
        // The type for `zqzqzq` *should* be `str`, but we consider all
        // reachable declarations and bindings, which means we get a
        // union of `int` and `str` here even though the `int` binding
        // isn't live at the cursor position.
        assert_snapshot!(
            builder.skip_auto_import().type_signatures().build().snapshot(),
            @"zqzqzq :: int | str",
        );
    }

    #[test]
    fn multiple_declarations_function_scope2() {
        let builder = completion_test_builder(
            "\
def foo():
    zqzqzq: int = 1
    zqzq<CURSOR>
    zqzqzq: str = 'foo'
    return
",
        );
        // The type for `zqzqzq` *should* be `int`, but we consider all
        // reachable declarations and bindings, which means we get a
        // union of `int` and `str` here even though the `str` binding
        // doesn't exist at the cursor position.
        assert_snapshot!(
            builder.skip_auto_import().type_signatures().build().snapshot(),
            @"zqzqzq :: int | str",
        );
    }

    #[test]
    fn multiple_declarations_function_parameter() {
        let builder = completion_test_builder(
            "\
from pathlib import Path
def f(zqzqzq: str):
    zqzqzq: Path = Path(zqzqzq)
    zqzq<CURSOR>
    return
",
        );
        // The type for `zqzqzq` *should* be `Path`, but we consider all
        // reachable declarations and bindings, which means we get a
        // union of `str` and `Path` here even though the `str` binding
        // isn't live at the cursor position.
        assert_snapshot!(
            builder.skip_auto_import().type_signatures().build().snapshot(),
            @"zqzqzq :: str | Path",
        );
    }

    #[test]
    fn auto_import_prioritizes_reusing_import_from_statements() {
        let builder = completion_test_builder(
            "\
import typing
from typing import Callable
TypedDi<CURSOR>
",
        )
        .imports()
        .filter(|completion| matches!(completion.name.as_str(), "TypedDict" | "is_typeddict"));
        assert_snapshot!(
            builder.build().snapshot(),
            @"
        TypedDict :: , TypedDict
        is_typeddict() :: , is_typeddict
        TypedDict :: 
        from typing_extensions import TypedDict

        is_typeddict() :: 
        from typing_extensions import is_typeddict
        ",
        );
    }

    #[test]
    fn auto_import_omits_directly_imported_symbol() {
        let builder = CursorTest::builder()
            .source("main.py", "from package import Thing\nThi<CURSOR>\n")
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"Thing() :: <no import required> :: <no import edit>",
        );
    }

    #[test]
    fn auto_import_omits_wildcard_imported_symbol() {
        let builder = CursorTest::builder()
            .source("main.py", "from package import *\nThi<CURSOR>\n")
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"Thing() :: <no import required> :: <no import edit>",
        );
    }

    #[test]
    fn auto_import_omits_directly_imported_symbol_in_nested_scope() {
        let builder = CursorTest::builder()
            .source(
                "main.py",
                "\
def f():
    from package import Thing
    Thi<CURSOR>
",
            )
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"Thing() :: <no import required> :: <no import edit>",
        );
    }

    #[test]
    fn auto_import_omits_imported_symbol_from_parent_scope() {
        let builder = CursorTest::builder()
            .source(
                "main.py",
                "\
from package import Thing

def f():
    Thi<CURSOR>
",
            )
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"Thing() :: <no import required> :: <no import edit>",
        );
    }

    /// `dt` is a common alias of `datetime`, so `dt.` offers what the module has even though
    /// nothing has imported it. Accepting one of these writes the import that binds `dt`.
    #[test]
    fn common_alias_offers_the_modules_members() {
        let builder = completion_test_builder(
            "\
dt.timed<CURSOR>
",
        )
        .module_names()
        .imports();
        assert_snapshot!(
            builder.build().snapshot(),
            @"timedelta() :: datetime :: import datetime as dt",
        );
    }

    /// The alias itself completes too, as the module it names.
    #[test]
    fn common_alias_completes_as_a_name() {
        let builder = completion_test_builder(
            "\
d<CURSOR>
",
        )
        .module_names()
        .imports()
        .filter(|c| c.name == "dt");
        assert_snapshot!(
            builder.build().snapshot(),
            @"dt :: datetime :: import datetime as dt",
        );
    }

    /// A name the file already binds means what the file says it means, so nothing is offered
    /// for the module it happens to be an alias of.
    #[test]
    fn common_alias_yields_to_a_binding() {
        let builder = completion_test_builder(
            "\
dt = 1
dt.timed<CURSOR>
",
        )
        .module_names()
        .imports();
        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    /// Nor is the alias offered as a name to import when the scope already carries it.
    #[test]
    fn common_alias_is_not_offered_over_a_binding() {
        let builder = completion_test_builder(
            "\
dt = 1
d<CURSOR>
",
        )
        .module_names()
        .imports()
        .filter(|c| c.name == "dt");
        assert_snapshot!(
            builder.build().snapshot(),
            @"dt :: <no import required> :: <no import edit>",
        );
    }

    /// Once the file writes the import, `dt` resolves on its own and the members come with no
    /// import attached.
    #[test]
    fn common_alias_adds_no_import_once_it_is_written() {
        let builder = completion_test_builder(
            "\
import datetime as dt

dt.timed<CURSOR>
",
        )
        .module_names()
        .imports();
        assert_snapshot!(
            builder.build().snapshot(),
            @"timedelta() :: <no import required> :: <no import edit>",
        );
    }

    /// An alias of a module the project does not have is not offered at all.
    #[test]
    fn common_alias_of_a_missing_module_is_not_offered() {
        let builder = completion_test_builder(
            "\
np.ara<CURSOR>
",
        )
        .module_names()
        .imports();
        assert_snapshot!(builder.build().snapshot(), @"<No completions found>");
    }

    /// A project spells aliases of its own under `[tool.ty.editor]`.
    #[test]
    fn configured_common_alias_offers_the_modules_members() {
        let builder = CursorTest::builder()
            .options(common_aliases([("bo", "bureau")]))
            .source("main.py", "bo.dep<CURSOR>")
            .source("bureau/__init__.py", "def deposit(): ...\n")
            .completion_test_builder()
            .module_names()
            .imports();
        assert_snapshot!(
            builder.build().snapshot(),
            @"deposit() :: bureau :: import bureau as bo",
        );
    }

    /// A configured alias replaces the one ty knows by that name.
    #[test]
    fn configured_common_alias_replaces_a_known_one() {
        let builder = CursorTest::builder()
            .options(common_aliases([("dt", "bureau")]))
            .source("main.py", "dt.<CURSOR>")
            .source("bureau/__init__.py", "def deposit(): ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| matches!(c.name.as_str(), "deposit" | "timedelta"));
        assert_snapshot!(
            builder.build().snapshot(),
            @"deposit() :: bureau :: import bureau as dt",
        );
    }

    /// A file that never imported `Asdf` still means the `Asdf` an import would bind, so the
    /// class's members are offered, and accepting one writes that import.
    #[test]
    fn unimported_name_offers_its_members() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = \"Asdf\"\n")
            .source("main.py", "Asdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"name :: mod :: from mod import Asdf");
    }

    /// The same goes for a module the file has not imported.
    #[test]
    fn unimported_module_offers_its_members() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = \"Asdf\"\n")
            .source("main.py", "mod.As<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Asdf");
        assert_snapshot!(builder.build().snapshot(), @"Asdf() :: mod :: import mod");
    }

    /// Every step of a longer chain is followed the same way.
    #[test]
    fn unimported_module_offers_the_members_of_its_members() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = \"Asdf\"\n")
            .source("main.py", "mod.Asdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"name :: mod :: import mod");
    }

    /// A name the file already binds means what the file says it means, whatever else could be
    /// imported under that name.
    #[test]
    fn unimported_name_yields_to_a_binding() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = \"Asdf\"\n")
            .source("main.py", "Asdf = 1\nAsdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// Once the file writes the import, the members come with no import attached.
    #[test]
    fn unimported_name_adds_no_import_once_it_is_written() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = \"Asdf\"\n")
            .source("main.py", "from mod import Asdf\n\nAsdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"name :: <no import required> :: <no import edit>");
    }

    /// A chain that starts from anything but a name has no name for an import to bind.
    #[test]
    fn unimported_call_offers_nothing() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = \"Asdf\"\n")
            .source("main.py", "Asdf().na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// A binding whose type is unknown infers exactly as an unbound name does, so it is the
    /// scope, not the type, that has to say the name is already taken.
    #[test]
    fn unimported_name_yields_to_a_binding_of_unknown_type() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = \"Asdf\"\n")
            .source(
                "main.py",
                "import broken\n\nAsdf = broken.thing\nAsdf.na<CURSOR>",
            )
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// The class the same file writes in basedpython answers the same way, which is what makes
    /// the two `private` cases below a test of `private` rather than of the language.
    #[test]
    fn unimported_basedpython_name_offers_its_members() {
        let builder = CursorTest::builder()
            .source("mod.by", "class Asdf:\n    class name = \"Asdf\"\n")
            .source("main.by", "Asdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"name :: mod :: from mod import Asdf");
    }

    /// A `private` symbol is the module's implementation, and auto-import already refuses to
    /// name one, so there is nothing here for a chain to start from either.
    #[test]
    fn unimported_private_name_offers_nothing() {
        let builder = CursorTest::builder()
            .source("mod.by", "private class Asdf:\n    class name = \"Asdf\"\n")
            .source("main.by", "Asdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// Reaching the same symbol as a step of a chain goes around auto-import's own filter, so the
    /// walk has to refuse it again at every step.
    #[test]
    fn unimported_module_hides_its_private_members() {
        let builder = CursorTest::builder()
            .source("mod.by", "private class Asdf:\n    class name = \"Asdf\"\n")
            .source("main.by", "mod.Asdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// A module is imported from its package, because `import pkg.sub` binds `pkg` and the file
    /// wrote `sub`.
    #[test]
    fn unimported_submodule_is_imported_from_its_package() {
        let builder = CursorTest::builder()
            .source("pkg/__init__.py", "")
            .source("pkg/sub.py", "class Asdf: ...\n")
            .source("main.py", "sub.As<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Asdf");
        assert_snapshot!(builder.build().snapshot(), @"Asdf() :: pkg.sub :: from pkg import sub");
    }

    /// A submodule reached part-way along a chain is followed too, though nothing has imported it
    /// and it is therefore not a member of its package yet.
    #[test]
    fn unimported_package_follows_a_submodule_step() {
        let builder = CursorTest::builder()
            .source("pkg/__init__.py", "")
            .source("pkg/sub.py", "class Asdf: ...\n")
            .source("main.py", "pkg.sub.As<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Asdf");
        assert_snapshot!(builder.build().snapshot(), @"Asdf() :: pkg :: import pkg");
    }

    /// A file that already imports the module still gets the symbol offered. Reusing that import
    /// would answer with `mod.Asdf`, which is not the name the file wrote, so the `from` import is
    /// asked for outright.
    #[test]
    fn unimported_name_is_offered_beside_an_import_of_its_module() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = \"Asdf\"\n")
            .source("main.py", "import mod\n\nAsdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"name :: mod :: from mod import Asdf");
    }

    /// Two modules exporting a name of their own are two different offers, each carrying its own
    /// import.
    #[test]
    fn unimported_name_is_offered_once_per_module_that_has_one() {
        let builder = CursorTest::builder()
            .source("a.py", "class Asdf:\n    name = 1\n")
            .source("b.py", "class Asdf:\n    name = 2\n")
            .source("main.py", "Asdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"
        name :: a :: from a import Asdf


        name :: b :: from b import Asdf
        ");
    }

    /// Re-exports are not. `typing`, `typing_extensions` and `collections.abc` all export the one
    /// `Mapping`, and a copy of its members under each would differ only by an import edit the
    /// list does not show.
    #[test]
    fn unimported_reexports_offer_one_copy_of_the_members() {
        let builder = CursorTest::builder()
            .source("main.py", "Mapping.ge<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "get");
        assert_snapshot!(builder.build().snapshot(), @"get() :: collections.abc :: from collections.abc import Mapping");
    }

    /// Nothing is offered for a bare `mod.`, on the same bargain auto-import strikes in a scope: a
    /// query that matches everything would answer with every member of every symbol named `mod`.
    #[test]
    fn unimported_name_needs_a_query_to_match() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf: ...\n")
            .source("main.py", "mod.<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.import.is_some());
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// A root that is only there while type checking makes the members reached through it the
    /// same, however ordinary they are: the import is the type-check-only part.
    #[test]
    fn unimported_type_check_only_root_marks_its_members() {
        let builder = CursorTest::builder()
            .source(
                "mod.pyi",
                "from typing import type_check_only\n\n@type_check_only\nclass Asdf:\n    name = 1\n",
            )
            .source("main.py", "Asdf.na<CURSOR>")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        let test = builder.build();
        assert!(
            test.completions()
                .iter()
                .all(|completion| completion.is_type_check_only)
        );
        assert_snapshot!(test.snapshot(), @"name :: mod :: from mod import Asdf");
    }

    /// Turning auto-import off turns these off, since an import is all they are.
    #[test]
    fn unimported_name_is_not_offered_without_auto_import() {
        let builder = CursorTest::builder()
            .source("mod.py", "class Asdf:\n    name = 1\n")
            .source("main.py", "Asdf.na<CURSOR>")
            .completion_test_builder()
            .skip_auto_import()
            .module_names()
            .imports()
            .filter(|c| c.name == "name");
        assert_snapshot!(builder.build().snapshot(), @"<No completions found after filtering out completions>");
    }

    /// Options configuring just the common aliases.
    fn common_aliases<const N: usize>(aliases: [(&str, &str); N]) -> Options {
        Options {
            editor: Some(EditorOptions {
                common_aliases: Some(
                    aliases
                        .into_iter()
                        .map(|(alias, module)| (alias.to_string(), module.to_string()))
                        .collect(),
                ),
            }),
            ..Options::default()
        }
    }

    #[test]
    fn auto_import_omits_conditionally_imported_symbol_available_in_all_branches() {
        let builder = CursorTest::builder()
            .source(
                "main.py",
                "\
if condition:
    from package import Thing
else:
    from package import Thing

Thi<CURSOR>
",
            )
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"Thing() :: <no import required> :: <no import edit>",
        );
    }

    #[test]
    fn auto_import_omits_conditionally_imported_symbol_available_in_some_branches() {
        let builder = CursorTest::builder()
            .source(
                "main.py",
                "\
if condition:
    from package import Thing

Thi<CURSOR>
",
            )
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"Thing() :: <no import required> :: <no import edit>",
        );
    }

    #[test]
    fn auto_import_preserves_suggestion_for_import_after_cursor() {
        let builder = CursorTest::builder()
            .source("main.py", "Thi<CURSOR>\nfrom package import Thing\n")
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"
        Thing() :: <no import required> :: <no import edit>
        Thing() :: package :: from package import Thing
        ",
        );
    }

    #[test]
    fn auto_import_preserves_qualified_suggestion_for_same_named_import() {
        let builder = CursorTest::builder()
            .source("main.py", "from other import Thing\nThi<CURSOR>\n")
            .source("other/__init__.py", "class Thing: ...\n")
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"
        Thing() :: <no import required> :: <no import edit>
        package.Thing() :: package :: import package
        ",
        );
    }

    #[test]
    fn auto_import_preserves_qualified_suggestion_for_shadowed_import() {
        let builder = CursorTest::builder()
            .source(
                "main.py",
                "\
from package import Thing

def f():
    Thing = 1
    Thi<CURSOR>
",
            )
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing");
        assert_snapshot!(
            builder.build().snapshot(),
            @"
        Thing :: <no import required> :: <no import edit>
        package.Thing() :: package :: import package
        ",
        );
    }

    #[test]
    fn auto_import_does_not_use_enclosing_class_scope() {
        let builder = CursorTest::builder()
            .source(
                "main.py",
                "\
class C:
    from package import Thing

    def f(self):
        Thi<CURSOR>
",
            )
            .source("package/__init__.py", "class Thing: ...\n")
            .completion_test_builder()
            .module_names()
            .imports()
            .filter(|c| c.name == "Thing" && c.import.is_some());
        assert_snapshot!(
            builder.build().snapshot(),
            @"Thing() :: package :: from package import Thing",
        );
    }

    /// Tests that `xs = ["..."]; xs[0].<CURSOR>` gets completions
    /// appropriate for `str`.
    #[test]
    fn dynamic_type_list_no_type_annotation() {
        let builder = completion_test_builder(
            r#"
my_list = ["foo"]
my_list[0].remove<CURSOR>
"#,
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"
        removeprefix()
        removesuffix()
        ",
        );
    }

    /// Tests that when we have `Any | T` that we offer
    /// completions for `T`.
    #[test]
    fn dynamic_type_with_type_annotation() {
        let builder = completion_test_builder(
            r#"
from typing import Any

def f(x: Any | str):
    x.remove<CURSOR>
"#,
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"
        removeprefix()
        removesuffix()
        ",
        );
    }

    /// Tests that when we have `(U & Any) | T` that we offer
    /// completions for `T`.
    #[test]
    fn dynamic_type_with_intersection_type_annotation() {
        let builder = completion_test_builder(
            r#"
from typing import Any
from ty_extensions import Intersection

def f(x: Intersection[int, Any] | str):
    x.remove<CURSOR>
"#,
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"
        removeprefix()
        removesuffix()
        ",
        );
    }

    /// Tests that an unsafe union offers the members of *every* materialization,
    /// where a plain `int | str` union would only offer the ones they share.
    #[test]
    fn unsafe_union_type_annotation() {
        let builder = completion_test_builder(
            r#"
from _basedpython_extensions import UnsafeUnion

def f(x: UnsafeUnion[int, str]):
    x.is<CURSOR>
"#,
        );
        assert_snapshot!(
            builder.build().snapshot(),
            @"
        is_integer()
        isalnum()
        isalpha()
        isascii()
        isdecimal()
        isdigit()
        isidentifier()
        isinstance(x, object)
        islower()
        isnumeric()
        isprintable()
        isspace()
        istitle()
        isupper()
        list(x)
        raise x
        splitlines()
        __annotations__
        __contains__()
        __init_subclass__()
        ",
        );
    }

    #[test]
    fn dunder_file_completion() {
        let builder = completion_test_builder("__fil<CURSOR>");

        // __file__ should be `str` when accessed within a module, not `str | None`
        assert_snapshot!(
            builder.skip_keywords().skip_auto_import().type_signatures().build().snapshot(),
            @"__file__ :: str",
        );
    }

    #[test]
    fn dunder_file_attribute_completion_non_namespace_package() {
        let builder = CursorTest::builder()
            .source("module.py", "")
            .source("main.py", "import module; module.__file<CURSOR>")
            .completion_test_builder();

        // __file__ should be `str` when accessed as an attribute on a non-namespace-package module,
        // not `str | None`
        assert_snapshot!(
            builder.skip_keywords().skip_auto_import().type_signatures().build().snapshot(),
            @"__file__ :: str",
        );
    }

    #[test]
    fn dunder_file_attribute_completion_namespace_package() {
        let builder = CursorTest::builder()
            .source("namespace_package/foo.py", "")
            .source(
                "main.py",
                "import namespace_package; namespace_package.__file<CURSOR>",
            )
            .completion_test_builder();

        // __file__ should be `None` when accessed as an attribute on a namespace-package module,
        // not `str | None`
        assert_snapshot!(
            builder.skip_keywords().skip_auto_import().type_signatures().build().snapshot(),
            @"__file__ :: None",
        );
    }

    #[test]
    fn no_duplicate_keyword_arg() {
        let builder = completion_test_builder(
            r#"
import re
re.match('', '', fla<CURSOR>
"#,
        );
        assert_snapshot!(
            builder.skip_auto_import().skip_builtins().build().snapshot(),
            @"flags=",
        );
    }

    #[test]
    fn call_keyword_argument_at_value() {
        let builder = completion_test_builder(
            "\
def bar(y_true,y_pred): ...

y_true = 1
y_pred = 2

bar(y_true=y<CURSOR>
",
        );

        assert_snapshot!(
            builder.skip_keywords().skip_builtins().skip_auto_import().build().snapshot(),
            @r###"
        y_pred
        y_true
        "###
        );
    }

    // Ideally, we should favour completions that are definitely raisable
    // here. However, doing so would require `exception_ty` to fall back to
    // token matching when AST-matching fails, making the function significantly
    // more complex. At the time of writing, this trade-off was not
    // considered worthwhile.
    //
    // Note that this only applies to bare raise/raise-from statements with no
    // characters typed after it. It does not apply to `raise A<CURSOR>`.
    #[test]
    fn empty_raise_statement() {
        let builder = completion_test_builder(
            r#"
raise <CURSOR>
"#,
        );
        assert_snapshot!(
            builder.skip_auto_import().skip_builtins().build().snapshot(),
            @"
        and
        as
        assert
        async
        await
        break
        case
        class
        continue
        def
        del
        elif
        else
        except
        finally
        for
        from
        global
        if
        import
        in
        is
        lambda
        match
        nonlocal
        not
        or
        pass
        raise
        return
        try
        while
        with
        yield
        ",
        );
    }

    /// a pytest whose core plugins declare `tmp_path` and `monkeypatch`
    fn pytest_completion_builder() -> SitePackagesCursorTestBuilder {
        let mut builder = CursorTest::builder().with_site_packages();
        builder
            .site_packages("_pytest/__init__.py", "")
            .site_packages(
                "_pytest/config/__init__.py",
                r#"
                default_plugins = ("tmpdir", "monkeypatch")
                builtin_plugins = {*default_plugins}
                "#,
            )
            .site_packages("_pytest/mark/__init__.pyi", "")
            .site_packages(
                "_pytest/mark/structures.pyi",
                r#"
                class MarkDecorator:
                    def __call__(self, *args: object, **kwargs: object) -> object: ...

                class _ParametrizeMarkDecorator(MarkDecorator): ...

                class MarkGenerator:
                    parametrize: _ParametrizeMarkDecorator
                    usefixtures: MarkDecorator
                "#,
            )
            .site_packages(
                "_pytest/fixtures.pyi",
                r#"
                from typing import Any, Callable

                def fixture(
                    function: Callable[..., Any] | None = ...,
                    *,
                    name: str | None = ...,
                ) -> Any: ...

                class FixtureRequest:
                    def getfixturevalue(self, argname: str) -> Any: ...
                "#,
            )
            .site_packages(
                "_pytest/tmpdir.py",
                r#"
                from pathlib import Path

                from _pytest.fixtures import fixture

                @fixture
                def tmp_path() -> Path:
                    """a temporary directory, unique to the test"""
                    ...
                "#,
            )
            .site_packages(
                "_pytest/monkeypatch.py",
                r#"
                from collections.abc import Iterator

                from _pytest.fixtures import fixture

                class MonkeyPatch: ...

                @fixture
                def monkeypatch() -> Iterator[MonkeyPatch]:
                    yield MonkeyPatch()
                "#,
            )
            .site_packages(
                "pytest/__init__.pyi",
                r#"
                from _pytest.fixtures import fixture as fixture
                from _pytest.mark.structures import MarkGenerator

                mark: MarkGenerator
                "#,
            )
            .source(
                "conftest.py",
                r#"
                import pytest

                @pytest.fixture
                def database() -> str:
                    return "sqlite"
                "#,
            );
        builder
    }

    /// after `pytest.mark.` the markers pytest registers stand for the marks it makes: its own, the
    /// configuration's and those of a `conftest.py`
    #[test]
    fn mark_offers_the_registered_markers() {
        let snapshot = crate::pytest_markers::marker_test_builder()
            .source(
                "test_example.py",
                r#"
                import pytest

                @pytest.mark.<CURSOR>
                def test_query(): ...
                "#,
            )
            .completion_test_builder()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"
        network
        skip
        slow
        dict(pytest.mark)
        isinstance(pytest.mark, object)
        list(pytest.mark)
        not pytest.mark
        (pytest.mark)
        print(pytest.mark)
        repr(pytest.mark)
        set(pytest.mark)
        str(pytest.mark)
        tuple(pytest.mark)
        type(pytest.mark)
        __annotations__
        __class__
        __delattr__
        __dict__
        __dir__
        __doc__
        __eq__
        __format__
        __getattr__
        __getattribute__
        __getstate__
        __hash__
        __init__
        __init_subclass__
        __module__
        __ne__
        __new__
        __reduce__
        __reduce_ex__
        __repr__
        __setattr__
        __sizeof__
        __str__
        __subclasshook__
        ");
    }

    /// `from pytest import mark` makes the same marks
    #[test]
    fn mark_imported_by_name_offers_the_registered_markers() {
        let snapshot = crate::pytest_markers::marker_test_builder()
            .source(
                "test_example.py",
                r#"
                from pytest import mark

                @mark.sl<CURSOR>
                def test_query(): ...
                "#,
            )
            .completion_test_builder()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"
        slow
        __init_subclass__
        __subclasshook__
        ");
    }

    /// the markers are offered alongside the other attributes of `pytest.mark`, the ones its class
    /// declares for pytest's own markers left out for them
    #[test]
    fn mark_offers_the_markers_alongside_the_attributes() {
        let builder = crate::pytest_markers::marker_test_builder_declaring(
            "skip: MarkDecorator\n                ",
        )
        .source(
            "test_example.py",
            r#"
            import pytest

            pytest.mark.<CURSOR>
            "#,
        )
        .completion_test_builder();
        let test = builder.build();
        let names: Vec<&str> = test
            .completions()
            .iter()
            .map(|completion| completion.name.as_str())
            .collect();
        assert_eq!(
            names.iter().filter(|name| **name == "skip").count(),
            1,
            "{names:?}"
        );
        assert!(names.contains(&"__getattr__"), "{names:?}");
        assert!(names.contains(&"network"), "{names:?}");
    }

    /// a marker only a `conftest.py` of another directory registers is not offered: a run of the
    /// module does not load it
    #[test]
    fn mark_leaves_out_a_marker_another_directory_registers() {
        let snapshot = crate::pytest_markers::marker_test_builder()
            .source(
                "other/conftest.py",
                r#"
                def pytest_configure(config):
                    config.addinivalue_line("markers", "elsewhere: registered in another directory")
                "#,
            )
            .source(
                "test_example.py",
                r#"
                import pytest

                @pytest.mark.<CURSOR>
                def test_query(): ...
                "#,
            )
            .completion_test_builder()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"
        network
        skip
        slow
        dict(pytest.mark)
        isinstance(pytest.mark, object)
        list(pytest.mark)
        not pytest.mark
        (pytest.mark)
        print(pytest.mark)
        repr(pytest.mark)
        set(pytest.mark)
        str(pytest.mark)
        tuple(pytest.mark)
        type(pytest.mark)
        __annotations__
        __class__
        __delattr__
        __dict__
        __dir__
        __doc__
        __eq__
        __format__
        __getattr__
        __getattribute__
        __getstate__
        __hash__
        __init__
        __init_subclass__
        __module__
        __ne__
        __new__
        __reduce__
        __reduce_ex__
        __repr__
        __setattr__
        __sizeof__
        __str__
        __subclasshook__
        ");
    }

    /// a marker's completion carries what its registration says of it
    #[test]
    fn mark_completion_carries_the_registration() {
        let builder = crate::pytest_markers::marker_test_builder()
            .source(
                "test_example.py",
                r#"
                import pytest

                @pytest.mark.netw<CURSOR>
                def test_query(): ...
                "#,
            )
            .completion_test_builder();
        let test = builder.build();
        let [completion] = test.completions() else {
            panic!("expected one completion, got {:?}", test.completions());
        };
        assert_eq!(
            completion.detail.as_deref(),
            Some("network(host): tests that reach the network")
        );
        let documentation = completion
            .documentation
            .as_ref()
            .expect("the description of `network`");
        assert_snapshot!(documentation.render(crate::MarkupKind::PlainText), @"tests that reach the network");
    }

    fn pytest_completions(source: &str) -> String {
        pytest_completion_builder()
            .source("test_example.py", source)
            .completion_test_builder()
            .type_signatures()
            .build()
            .snapshot()
    }

    #[test]
    fn fixture_parameter_offers_every_fixture_the_test_sees() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.fixture
            def cache() -> int:
                return 1

            def test_query(<CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        cache :: int
        database :: str
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        ");
    }

    #[test]
    fn fixture_parameter_matches_what_is_typed() {
        let snapshot = pytest_completions(
            r#"
            def test_query(tm<CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"tmp_path :: Path");
    }

    #[test]
    fn fixture_parameter_carries_the_fixture_docstring() {
        let builder = pytest_completion_builder()
            .source("test_example.py", "def test_query(tmp_<CURSOR>): ...")
            .completion_test_builder();
        let test = builder.build();
        let [completion] = test.completions() else {
            panic!("expected one completion, got {:?}", test.completions());
        };
        let documentation = completion
            .documentation
            .as_ref()
            .expect("a docstring for `tmp_path`");
        assert_snapshot!(documentation.render(crate::MarkupKind::PlainText), @"a temporary directory, unique to the test");
    }

    /// a fixture of a nearer scope shadows a farther one of the same name, so its type is the one
    /// a parameter is given
    #[test]
    fn fixture_parameter_offers_the_nearest_fixture_of_a_name() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.fixture
            def tmp_path() -> bytes:
                return b""

            def test_query(tmp<CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"tmp_path :: bytes");
    }

    /// a value typed `Any` may hold a fixture of any name, so the fixtures found keep no type, but
    /// it offers no name of its own: only fixtures that exist are offered
    #[test]
    fn fixture_parameter_offers_no_name_of_a_value_typed_any() {
        let snapshot = pytest_completions(
            r#"
            import json

            data = json.loads("{}")

            def test_query(<CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        database :: Unavailable
        monkeypatch :: Unavailable
        request :: FixtureRequest
        tmp_path :: Unavailable
        ");
    }

    /// what is being typed is not a complete `def` yet
    #[test]
    fn fixture_parameter_of_an_unfinished_def() {
        for source in [
            "def test_query(<CURSOR>",
            "def test_query(tmp_<CURSOR>",
            "def test_query(database,<CURSOR>",
            "def test_query(database, tmp_<CURSOR>\n\nx = 1",
        ] {
            let snapshot = pytest_completions(source);
            assert!(
                snapshot.lines().any(|line| line == "tmp_path :: Path"),
                "in `{source}`: {snapshot}"
            );
        }
    }

    /// a parameter on a line of its own, the way a long signature is written
    #[test]
    fn fixture_parameter_on_a_line_of_its_own() {
        for source in [
            "def test_query(\n    <CURSOR>\n): ...",
            "def test_query(\n    database,\n    <CURSOR>\n): ...",
            "def test_query(  # the fixtures\n    <CURSOR>\n): ...",
            "def test_query(\n    database,  # the database\n    <CURSOR>\n): ...",
        ] {
            let snapshot = pytest_completions(source);
            assert!(
                snapshot.lines().any(|line| line == "tmp_path :: Path"),
                "in `{source}`: {snapshot}"
            );
        }
    }

    /// a `/` before the parameter, or in a default after it, leaves it one pytest fills
    #[test]
    fn fixture_parameter_around_a_slash() {
        for source in [
            "def test_query(database, /, <CURSOR>): ...",
            "def test_query(<CURSOR>, x=1 / 2): ...",
        ] {
            let snapshot = pytest_completions(source);
            assert!(
                snapshot.lines().any(|line| line == "tmp_path :: Path"),
                "in `{source}`: {snapshot}"
            );
        }
    }

    #[test]
    fn fixture_parameter_leaves_out_names_already_taken() {
        let snapshot = pytest_completions(
            r#"
            def test_query(database, <CURSOR>, tmp_path): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        ");
    }

    #[test]
    fn fixture_parameter_after_a_bare_star() {
        let snapshot = pytest_completions(
            r#"
            def test_query(*, <CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        database :: str
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        ");
    }

    /// a fixture asking for its own name asks for the one it overrides, which here there is none of
    #[test]
    fn fixture_parameter_of_a_fixture() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.fixture
            def database(<CURSOR>) -> str:
                return "sqlite"

            def test_query(database): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        database :: str
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        ");
    }

    #[test]
    fn fixture_parameter_of_a_test_method_skips_the_receiver() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            class TestQuery:
                @pytest.fixture
                def connection(self) -> list[int]:
                    return []

                def test_query(<CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"<No completions found>");
    }

    #[test]
    fn fixture_parameter_of_a_test_method_sees_the_class_fixtures() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            class TestQuery:
                @pytest.fixture
                def connection(self) -> list[int]:
                    return []

                def test_query(self, <CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        connection :: list[int]
        database :: str
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        ");
    }

    /// pytest drops the first name a test method's signature gives, a keyword-only one too, which
    /// here is `database`
    #[test]
    fn fixture_parameter_of_a_test_method_after_a_bare_star() {
        let snapshot = pytest_completions(
            r#"
            class TestQuery:
                def test_query(*, database, <CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        ");
    }

    /// a fixture asking for its own name is given the one it overrides, and a fixture only the
    /// module declares overrides none
    #[test]
    fn fixture_parameter_of_a_fixture_leaves_out_its_own_name() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.fixture
            def cache(<CURSOR>) -> int:
                return 1

            def test_query(cache): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        database :: str
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        ");
    }

    /// a name a `parametrize` mark passes the test directly is offered with the type of its
    /// values rather than looked up among the fixtures
    #[test]
    fn fixture_parameter_offers_a_name_parametrized_directly() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.parametrize("database", ["sqlite"])
            def test_query(<CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @r#"
        database :: Literal["sqlite"]
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        "#);
    }

    /// a value written as a display or a call is offered with the type a binding of it has
    #[test]
    fn fixture_parameter_offers_a_parametrized_display_or_call() {
        let snapshot = pytest_completions(
            r#"
            from decimal import Decimal
            import pytest

            @pytest.mark.parametrize("rows, amount", [([1], Decimal("1"))])
            def test_query(<CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        amount :: Decimal
        database :: str
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        rows :: list[int]
        tmp_path :: Path
        ");
    }

    /// pytest fills no parameter of a function it does not call, nor one with a default, nor the
    /// variadic ones
    #[test]
    fn fixture_parameter_only_where_pytest_fills_it() {
        for source in [
            "def helper(<CURSOR>): ...",
            "def test_query(tmp<CURSOR>=None): ...",
            "def test_query(database, tmp<CURSOR>=None): ...",
            "def test_query(*tmp<CURSOR>): ...",
            "def test_query(**tmp<CURSOR>): ...",
            "def test_query(**kwargs, <CURSOR>): ...",
            "def test_query(x=lambda tmp<CURSOR>: 1): ...",
            "def test_query(database, <CURSOR>/): ...",
            "def test_query(database, <CURSOR>, /): ...",
            "def test_query(tmp<CURSOR>, /): ...",
        ] {
            assert_eq!(
                pytest_completions(source),
                "<No completions found>",
                "in `{source}`"
            );
        }
    }

    #[test]
    fn fixture_parameter_in_an_annotation_is_an_expression() {
        let builder = pytest_completion_builder()
            .source(
                "test_example.py",
                "def test_query(database: st<CURSOR>): ...",
            )
            .completion_test_builder();
        let test = builder.build();
        test.contains("str").not_contains("database");
    }

    #[test]
    fn fixture_name_in_usefixtures() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.usefixtures("data<CURSOR>")
            def test_query(): ...
            "#,
        );
        assert_snapshot!(snapshot, @"database :: str");
    }

    #[test]
    fn fixture_name_in_usefixtures_replaces_what_is_typed() {
        let builder = pytest_completion_builder()
            .source(
                "test_example.py",
                r#"
import pytest

@pytest.mark.usefixtures("data<CURSOR>")
def test_query(): ...
"#,
            )
            .completion_test_builder();
        let test = builder.build();
        assert_snapshot!(test.apply("database"), @r#"

        import pytest

        @pytest.mark.usefixtures("database")
        def test_query(): ...
        "#);
    }

    #[test]
    fn fixture_name_in_getfixturevalue() {
        let snapshot = pytest_completions(
            r#"
            def test_query(request):
                request.getfixturevalue("<CURSOR>")
            "#,
        );
        assert_snapshot!(snapshot, @"
        database :: str
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        ");
    }

    #[test]
    fn fixture_name_in_indirect_parametrize() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.parametrize("value, data<CURSOR>", [(1, 2)], indirect=True)
            def test_query(value, database): ...
            "#,
        );
        assert_snapshot!(snapshot, @"database :: str");
    }

    /// of the names `indirect` lists, only those are passed to fixtures
    #[test]
    fn fixture_name_in_parametrize_indirect_by_name() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.parametrize(["value", "<CURSOR>"], [(1, 2)], indirect=["database"])
            def test_query(value, database): ...
            "#,
        );
        assert_snapshot!(snapshot, @"database :: str");
    }

    /// a name a `parametrize` mark passes to the test itself is one of its parameters, rather than
    /// a fixture's
    #[test]
    fn parameter_name_in_direct_parametrize() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.parametrize("data<CURSOR>", [1])
            def test_query(database): ...
            "#,
        );
        assert_snapshot!(snapshot, @"database :: Unavailable");
    }

    /// pytest refuses to parametrize `request`, and a name another `parametrize` mark of the test
    /// passes too
    #[test]
    fn parameter_name_in_direct_parametrize_leaves_out_what_pytest_refuses() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.parametrize("<CURSOR>", [1])
            @pytest.mark.parametrize("taken", [2])
            def test_query(request, taken, free): ...
            "#,
        );
        assert_snapshot!(snapshot, @"free :: Unavailable");
    }

    /// a name a mark passes that no parameter could be named is not offered as one
    #[test]
    fn fixture_parameter_leaves_out_a_parametrized_name_that_is_no_identifier() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.parametrize("a b, class, 1x", [(1, 2, 3)])
            def test_query(<CURSOR>): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        database :: str
        monkeypatch :: MonkeyPatch
        request :: FixtureRequest
        tmp_path :: Path
        ");
    }

    /// a parameter the mark's other names give, or one with a default, which pytest refuses to
    /// parametrize, is not offered
    #[test]
    fn parameter_name_in_direct_parametrize_leaves_out_the_other_names() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.parametrize("value, <CURSOR>", [(1, 2)])
            def test_query(value, other, defaulted=1): ...
            "#,
        );
        assert_snapshot!(snapshot, @"other :: Unavailable");
    }

    /// a name the mark already gives is not offered again
    #[test]
    fn fixture_name_in_usefixtures_leaves_out_the_mark_names() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.fixture
            def cache() -> int:
                return 1

            @pytest.mark.usefixtures("cache", "<CURSOR>")
            @pytest.mark.usefixtures("monkeypatch")
            def test_query(): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        database :: str
        monkeypatch :: MonkeyPatch
        tmp_path :: Path
        ");
    }

    /// a class's mark asks for a name for each test the class collects, and one `parametrize`
    /// passes one of them directly is still asked for by the other
    #[test]
    fn fixture_name_in_a_class_mark() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.usefixtures("data<CURSOR>")
            class TestQuery:
                @pytest.mark.parametrize("database", ["sqlite"])
                def test_one(self, database): ...

                def test_two(self): ...
            "#,
        );
        assert_snapshot!(snapshot, @"database :: str");
    }

    #[test]
    fn fixture_name_in_a_class_mark_every_test_parametrizes() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.mark.usefixtures("data<CURSOR>")
            class TestQuery:
                @pytest.mark.parametrize("database", ["sqlite"])
                def test_one(self, database): ...

                @pytest.mark.parametrize("database", ["sqlite"])
                def test_two(self, database): ...
            "#,
        );
        assert_snapshot!(snapshot, @"<No completions found>");
    }

    /// pytest fails a name `indirect` passes to a fixture the test does not use, so only the
    /// fixtures it asks for, and those they ask for in turn, are offered
    #[test]
    fn fixture_name_in_indirect_parametrize_is_one_the_test_uses() {
        let snapshot = pytest_completions(
            r#"
            import pytest

            @pytest.fixture
            def cache(tmp_path) -> int:
                return 1

            @pytest.mark.parametrize("<CURSOR>", [1], indirect=True)
            def test_query(cache): ...
            "#,
        );
        assert_snapshot!(snapshot, @"
        cache :: int
        tmp_path :: Path
        ");
    }

    /// a name the mark already gives is not offered again
    #[test]
    fn fixture_name_in_indirect_parametrize_leaves_out_the_other_names() {
        for (source, expected) in [
            (
                r#"
                import pytest

                @pytest.mark.parametrize("database, <CURSOR>", [(1, 2)], indirect=True)
                def test_query(database, tmp_path): ...
                "#,
                "tmp_path :: Path",
            ),
            (
                r#"
                import pytest

                @pytest.mark.parametrize("database,<CURSOR> tmp_path", [(1, 2)], indirect=True)
                def test_query(database, tmp_path, monkeypatch): ...
                "#,
                "monkeypatch :: MonkeyPatch",
            ),
            (
                r#"
                import pytest

                @pytest.mark.parametrize(["database", "<CURSOR>"], [(1, 2)], indirect=True)
                def test_query(database, tmp_path): ...
                "#,
                "tmp_path :: Path",
            ),
        ] {
            assert_eq!(pytest_completions(source), expected, "in `{source}`");
        }
    }

    /// pytest makes `request` itself, so a project without pytest has none
    #[test]
    fn fixture_parameter_without_pytest() {
        let snapshot = CursorTest::builder()
            .source("test_example.py", "def test_query(<CURSOR>): ...")
            .completion_test_builder()
            .type_signatures()
            .build()
            .snapshot();
        assert_snapshot!(snapshot, @"<No completions found>");
    }

    #[test]
    fn fixture_name_not_in_another_string() {
        let snapshot = pytest_completions(
            r#"
            def test_query(request):
                print("data<CURSOR>")
            "#,
        );
        assert_snapshot!(snapshot, @"<No completions found>");
    }

    /// A way to create a simple single-file (named `main.py`) completion test
    /// builder.
    ///
    /// Use cases that require multiple files with a `<CURSOR>` marker
    /// in a file other than `main.py` can use `CursorTest::builder()`
    /// and then `CursorTestBuilder::completion_test_builder()`.
    fn completion_test_builder(source: &str) -> CompletionTestBuilder {
        CursorTest::builder()
            .source("main.py", source)
            .completion_test_builder()
    }

    /// A builder for executing a completion test.
    ///
    /// This mostly owns the responsibility for generating snapshots
    /// of completions from a cursor position in source code. Most of
    /// the options involve some kind of filtering or adjustment to
    /// apply to the snapshots, depending on what one wants to test.
    #[expect(clippy::struct_excessive_bools)] // free the bools!
    struct CompletionTestBuilder {
        cursor_test: CursorTest,
        settings: CompletionSettings,
        skip_builtins: bool,
        skip_keywords: bool,
        skip_dunders: bool,
        type_signatures: bool,
        imports: bool,
        module_names: bool,
        // This doesn't seem like a "very complex" type to me... ---AG
        #[expect(clippy::type_complexity)]
        predicate: Option<Box<dyn Fn(&Completion) -> bool>>,
        capabilities: CompletionCapabilities,
    }

    impl CompletionTestBuilder {
        /// Returns completions based on this configuration.
        fn build(&self) -> CompletionTest<'_> {
            let env = &self
                .cursor_test
                .program_environment(self.cursor_test.cursor.file);
            let original = completion(
                &self.cursor_test.db,
                env,
                &self.settings,
                self.capabilities,
                self.cursor_test.program_file(self.cursor_test.cursor.file),
                self.cursor_test.cursor.offset,
            );
            let filtered = original
                .iter()
                .filter(|c| !self.skip_builtins || !c.builtin)
                .filter(|c| !self.skip_keywords || c.kind != Some(CompletionKind::Keyword))
                .filter(|c| !self.skip_dunders || !is_dunder(&c.name))
                .filter(|c| {
                    self.predicate
                        .as_ref()
                        .map(|predicate| predicate(c))
                        .unwrap_or(true)
                })
                .cloned()
                .collect();
            CompletionTest {
                db: self.db(),
                cursor: &self.cursor_test.cursor,
                original,
                filtered,
                type_signatures: self.type_signatures,
                imports: self.imports,
                module_names: self.module_names,
            }
        }

        /// Returns the underlying test DB.
        fn db(&self) -> &ty_project::TestDb {
            &self.cursor_test.db
        }

        /// When set, symbols that aren't in scope but available
        /// in the environment will NOT be included.
        ///
        /// Auto-import is enabled by default. So one must opt into
        /// skipping them with this method if one wants to test
        /// completions without auto-import enabled.
        ///
        /// It's somewhat common to want to skip auto-import
        /// completions because they can otherwise inflate the
        /// snapshot size quite a bit and obscure what is actually
        /// being tested.
        fn skip_auto_import(mut self) -> CompletionTestBuilder {
            self.settings.auto_import = false;
            self
        }

        fn skip_postfix_templates(mut self) -> CompletionTestBuilder {
            self.settings.postfix_templates = false;
            self
        }

        /// When set, completions insert parentheses for callable items.
        fn complete_function_parentheses(mut self) -> CompletionTestBuilder {
            self.settings.complete_function_parentheses = true;
            self
        }

        /// When set, completions may make use of snippets in the insertion text
        /// (e.g. `$0`).
        fn snippets_support(mut self, supported: bool) -> CompletionTestBuilder {
            self.capabilities = self.capabilities.snippets(supported);
            self
        }

        fn adjusts_indentation(mut self, adjusts: bool) -> CompletionTestBuilder {
            self.capabilities = self.capabilities.adjusts_indentation(adjusts);
            self
        }

        /// When set, builtins from completions are skipped. This is
        /// useful in tests to reduce noise for scope based completions.
        ///
        /// Not enabled by default.
        fn skip_builtins(mut self) -> CompletionTestBuilder {
            self.skip_builtins = true;
            self
        }

        /// When set, keywords from completions are skipped. This
        /// is useful in tests to reduce noise for scope based
        /// completions.
        ///
        /// Not enabled by default.
        ///
        /// Note that, at time of writing (2025-11-11), keywords are
        /// *also* considered builtins. So `skip_builtins()` will also
        /// skip keywords. But this may not always be true. And one
        /// might want to skip keywords but *not* builtins.
        fn skip_keywords(mut self) -> CompletionTestBuilder {
            self.skip_keywords = true;
            self
        }

        /// When set, dunder completions are skipped.
        /// This is useful to reduce noise for snapshot tests
        /// when filtering on methods and attributes.
        ///
        /// Not enabled by default.
        fn skip_dunders(mut self) -> CompletionTestBuilder {
            self.skip_dunders = true;
            self
        }

        /// When set, type signatures of each completion item are
        /// included in the snapshot. This is useful when one wants
        /// to specifically test types, but it usually best to leave
        /// off as it can add lots of noise.
        ///
        /// Not enabled by default.
        fn type_signatures(mut self) -> CompletionTestBuilder {
            self.type_signatures = true;
            self
        }

        /// When set, include the import associated with the
        /// completion.
        ///
        /// Not enabled by default.
        fn imports(mut self) -> CompletionTestBuilder {
            self.imports = true;
            self
        }

        /// When set, the module name for each symbol is included
        /// in the snapshot (if available).
        fn module_names(mut self) -> CompletionTestBuilder {
            self.module_names = true;
            self
        }

        /// Apply arbitrary filtering to completions.
        fn filter(
            mut self,
            predicate: impl Fn(&Completion) -> bool + 'static,
        ) -> CompletionTestBuilder {
            self.predicate = Some(Box::new(predicate));
            self
        }
    }

    struct CompletionTest<'db> {
        db: &'db ty_project::TestDb,
        /// the file the completions were requested in, and where in it
        cursor: &'db crate::tests::Cursor,
        /// The original completions returned before any additional
        /// test-specific filtering. We keep this around in order to
        /// slightly modify the test snapshot generated. This
        /// lets us differentiate between "absolutely no completions
        /// were returned" and "completions were returned, but you
        /// filtered them out."
        original: Vec<Completion<'db>>,
        /// The completions that the test should act upon. These are
        /// filtered by things like `skip_builtins`.
        filtered: Vec<Completion<'db>>,
        /// Whether type signatures should be included in the snapshot
        /// generated by `CompletionTest::snapshot`.
        type_signatures: bool,
        /// Whether to show the import that will be inserted when this
        /// completion is selected.
        imports: bool,
        /// Whether module names should be included in the snapshot
        /// generated by `CompletionTest::snapshot`.
        module_names: bool,
    }

    impl<'db> CompletionTest<'db> {
        fn snapshot(&self) -> String {
            let db = self.db;
            if self.original.is_empty() {
                return "<No completions found>".to_string();
            } else if self.filtered.is_empty() {
                // It'd be nice to include the actual number of
                // completions filtered out, but in practice, the
                // number is environment dependent. For example, on
                // Windows, there are 231 builtins, but on Unix, there
                // are 230. So we just leave out the number I guess.
                // ---AG
                return "<No completions found after filtering out completions>".to_string();
            }
            let env = self.db.program_environment();
            self.filtered
                .iter()
                .map(|c| {
                    let mut snapshot = c.insert.as_deref().unwrap_or(c.label()).to_string();
                    if self.type_signatures {
                        let ty =
                            c.ty.map(|ty| ty.display(db, &env).to_string())
                                .or_else(|| c.detail.as_ref().map(ToString::to_string))
                                .unwrap_or_else(|| "Unavailable".to_string());
                        snapshot = format!("{snapshot} :: {ty}");
                    }
                    if self.module_names {
                        let module_name = c
                            .module_name
                            .map(ModuleName::as_str)
                            .unwrap_or("<no import required>");
                        snapshot = format!("{snapshot} :: {module_name}");
                    }
                    if self.imports {
                        if let Some(ref edit) = c.import {
                            if let Some(import) = edit.content() {
                                snapshot = format!("{snapshot} :: {import}");
                            } else {
                                snapshot = format!("{snapshot} :: <import deletion>");
                            }
                        } else {
                            snapshot = format!("{snapshot} :: <no import edit>");
                        }
                    }
                    snapshot
                })
                .collect::<Vec<String>>()
                .join("\n")
        }

        /// the document as it reads once the named completion is taken
        ///
        /// every edit the completion carries is applied, so this is what the
        /// user would be left looking at
        #[track_caller]
        fn apply(&self, name: &str) -> String {
            let completion = self
                .filtered
                .iter()
                .find(|completion| completion.name == name)
                .unwrap_or_else(|| panic!("Expected completions to include `{name}`"));
            let replace = completion.replace.unwrap_or_else(|| {
                panic!("`{name}` says nothing about what it replaces, so it cannot be applied")
            });
            let inserted = completion.insert.as_deref().unwrap_or(completion.label());

            let mut edits = vec![(replace, inserted.to_string())];
            for edit in completion
                .import
                .iter()
                .chain(completion.additional_edits.iter())
            {
                edits.push((
                    edit.range(),
                    edit.content().map(ToString::to_string).unwrap_or_default(),
                ));
            }
            // applying from the back keeps every range pointing at the text it
            // was computed against
            edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start()));

            let mut source = self.cursor.source.as_str().to_string();
            for (range, text) in edits {
                source.replace_range(
                    range.start().to_usize()..range.end().to_usize(),
                    text.as_str(),
                );
            }
            source
        }

        #[track_caller]
        fn contains(&self, expected: &str) -> &CompletionTest<'db> {
            assert!(
                self.filtered
                    .iter()
                    .any(|completion| completion.name == expected),
                "Expected completions to include `{expected}`"
            );
            self
        }

        #[track_caller]
        fn not_contains(&self, unexpected: &str) -> &CompletionTest<'db> {
            assert!(
                self.filtered
                    .iter()
                    .all(|completion| completion.name != unexpected),
                "Expected completions to not include `{unexpected}`",
            );
            self
        }

        /// Returns the underlying completions if the convenience assertions
        /// aren't sufficiently expressive.
        fn completions(&self) -> &[Completion<'db>] {
            &self.filtered
        }
    }

    impl CursorTestBuilder {
        fn completion_test_builder(&self) -> CompletionTestBuilder {
            CompletionTestBuilder {
                cursor_test: self.build(),
                // N.B. We very much want to use the default settings
                // here, so that our test environment matches the
                // production environment. If a default changes, the
                // tests should be fixed to accommodate that change
                // as well. ---AG
                settings: CompletionSettings::default(),
                capabilities: CompletionCapabilities::default(),
                skip_builtins: false,
                skip_keywords: false,
                skip_dunders: false,
                type_signatures: false,
                imports: false,
                module_names: false,
                predicate: None,
            }
        }
    }

    impl SitePackagesCursorTestBuilder {
        fn completion_test_builder(&self) -> CompletionTestBuilder {
            CompletionTestBuilder {
                cursor_test: self.build(),
                // Keep defaults aligned with production completion settings.
                settings: CompletionSettings::default(),
                capabilities: CompletionCapabilities::default(),
                skip_builtins: false,
                skip_keywords: false,
                skip_dunders: false,
                type_signatures: false,
                imports: false,
                module_names: false,
                predicate: None,
            }
        }
    }

    fn tokenize(src: &str) -> Tokens {
        let parsed = ruff_python_parser::parse(src, ParseOptions::from(Mode::Module))
            .expect("valid Python source for token stream");
        parsed.tokens().clone()
    }
}
