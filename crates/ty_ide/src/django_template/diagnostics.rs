//! what a django template gets wrong
//!
//! a template is compiled and rendered rather than type-checked, so the errors
//! worth reporting are the ones those two steps raise: a tag django cannot parse,
//! a name django cannot reverse, a file django cannot load. every check here is
//! one of those, and each says which of the project indexes it reads.
//!
//! the one rule the whole module is written around is that **a diagnostic must
//! never fire on correct code**. an index that cannot answer authoritatively —
//! because the settings module wasn't found, or because something it named
//! couldn't be worked out — silences every check that reads it, rather than
//! reporting against a partial answer. [`project::settings_are_authoritative`]
//! and [`project::routes_are_authoritative`] are where that is decided.

use compact_str::{CompactString, ToCompactString};
use ruff_db::diagnostic::{Annotation, Diagnostic, DiagnosticId, Span};
use ruff_db::files::File;
use ruff_db::system::SystemPathBuf;
use ruff_diagnostics::{Edit, Fix};
use ruff_source_file::OneIndexed;
use ruff_text_size::{TextRange, TextSize};
use rustc_hash::FxHashSet;
use ty_project::Db;
use ty_python_semantic::UNUSED_IGNORE_COMMENT;
use ty_python_semantic::django_template::INVALID_TEMPLATE_EXPRESSION;
use ty_python_semantic::django_template::INVALID_TEMPLATE_FILTER_ARGUMENTS;
use ty_python_semantic::django_template::{
    DUPLICATE_TEMPLATE_BLOCK, INVALID_ROUTE_ARGUMENTS, INVALID_TEMPLATE_TAG_ARGUMENTS,
    MISPLACED_TEMPLATE_TAG, TEMPLATE_MEMBER_ALTERS_DATA, TEMPLATE_MEMBER_NEEDS_ARGUMENTS,
    UNCLOSED_TEMPLATE_BLOCK, UNKNOWN_TEMPLATE_BLOCK, UNKNOWN_TEMPLATE_FILTER,
    UNKNOWN_TEMPLATE_LIBRARY, UNKNOWN_TEMPLATE_TAG, UNLOADED_TEMPLATE_LIBRARY,
    UNMATCHED_TEMPLATE_CLOSE, UNRESOLVED_ROUTE, UNRESOLVED_STATIC_FILE, UNRESOLVED_TEMPLATE,
};
use ty_python_semantic::lint::{LintId, LintMetadata};
use ty_python_semantic::types::ide_support::{
    TemplateLookup, callable_needs_arguments, template_lookup,
};

use crate::code_action::{FileEdit, QuickFix};

use super::TEMPLATE_DIRECTORY;
use super::compile::{self, Compiled, Refusal, Refused};
use super::completion::{load_edit_for, loaded_libraries};
use super::definitions;
use super::index::{END_TAG_PREFIX, TemplateIndex};
use super::lexer::{Construct, ConstructKind, Token, TokenKind, string_contents};
use super::project::{self, Parameter, RegistrationKind, UrlName};
use super::resolve;
use super::uses::URL_TAG;
use super::{ancestors, builtins, templates, url_tree};
use ty_python_semantic::ProgramEnvironment;

/// the tag that names a static file
const STATIC_TAG: &str = "static";

/// what everything a template says is checked against
///
/// the indexes are read once here rather than once per check, since every one of
/// them is a project-wide query.
struct Checker<'a> {
    db: &'a dyn Db,
    file: File,
    index: &'a TemplateIndex,
    source: &'a str,
    /// the libraries this template has, its own `{% load %}`s and the ones the
    /// settings load into every template
    loaded: FxHashSet<CompactString>,
    /// whether the library index answers for the whole project
    ///
    /// a template that loads a library nothing here knows, or one not read in
    /// full, is a template whose tags and filters cannot be enumerated, whatever
    /// the project-wide index says, so this is per template rather than per project.
    libraries_known: bool,
    /// whether the settings index answers for the whole project
    ///
    /// every check reads something the settings decide, so nothing at all is
    /// decided about this file without them
    settings_known: bool,
    /// what django's compiler, read here, makes of the file, where it reads it
    compiled: Option<Compiled>,
    suppressions: Suppressions,
    /// the rules whose check reached a conclusion for this file
    ///
    /// see [`Checker::decides`]
    decided: Vec<LintId>,
    found: Vec<Diagnostic>,
}

/// every rule a template can report
///
/// a blanket `{# ty: ignore #}` covers all of them at once, so it is only ever
/// unused when every one of them was decided.
const TEMPLATE_LINTS: &[&LintMetadata] = &[
    &UNCLOSED_TEMPLATE_BLOCK,
    &UNMATCHED_TEMPLATE_CLOSE,
    &UNKNOWN_TEMPLATE_LIBRARY,
    &UNKNOWN_TEMPLATE_TAG,
    &UNKNOWN_TEMPLATE_FILTER,
    &UNLOADED_TEMPLATE_LIBRARY,
    &UNRESOLVED_TEMPLATE,
    &UNRESOLVED_STATIC_FILE,
    &UNRESOLVED_ROUTE,
    &INVALID_ROUTE_ARGUMENTS,
    &UNKNOWN_TEMPLATE_BLOCK,
    &TEMPLATE_MEMBER_NEEDS_ARGUMENTS,
    &TEMPLATE_MEMBER_ALTERS_DATA,
    &DUPLICATE_TEMPLATE_BLOCK,
    &MISPLACED_TEMPLATE_TAG,
    &INVALID_TEMPLATE_TAG_ARGUMENTS,
    &INVALID_TEMPLATE_FILTER_ARGUMENTS,
    &INVALID_TEMPLATE_EXPRESSION,
];

/// the rules [`Checker::refused`] reports under, beside the ones older checks decide
const COMPILE_LINTS: &[&LintMetadata] = &[
    &DUPLICATE_TEMPLATE_BLOCK,
    &MISPLACED_TEMPLATE_TAG,
    &INVALID_TEMPLATE_TAG_ARGUMENTS,
    &INVALID_TEMPLATE_FILTER_ARGUMENTS,
    &INVALID_TEMPLATE_EXPRESSION,
];

/// everything wrong with `file`, read as a django template
pub(crate) fn diagnostics(
    db: &dyn Db,
    file: File,
    index: &TemplateIndex,
    source: &str,
) -> Vec<Diagnostic> {
    let project = db.project();
    let loaded = loaded_libraries(db, index);

    let settings_known = project::apps_and_engines_are_authoritative(db, project);
    let libraries = project::tag_libraries(db, project);
    let libraries_known = settings_known
        && index.loads().iter().all(|load| {
            libraries
                .iter()
                .any(|library| library.name == load.library)
        })
        // a library that isn't read in full may register any name
        && libraries
            .iter()
            .filter(|library| loaded.contains(&library.name))
            .all(|library| definitions::definitions(db, library.file).is_some());

    let mut checker = Checker {
        db,
        file,
        index,
        source,
        loaded,
        libraries_known,
        settings_known,
        compiled: None,
        suppressions: Suppressions::of(index, source),
        decided: Vec::new(),
        found: Vec::new(),
    };

    checker.compiled = checker.compile();
    checker.unclosed_blocks();
    checker.unmatched_closes();
    checker.unknown_libraries();
    checker.unknown_names();
    checker.unresolved_templates();
    checker.unresolved_static_files();
    checker.routes();
    checker.unknown_blocks();
    checker.members_needing_arguments();
    checker.refused();
    // last, since it answers for what every check above did or did not silence
    checker.unused_suppressions();

    checker.found.sort_by_key(|diagnostic| {
        diagnostic
            .primary_span()
            .and_then(|span| span.range())
            .map(TextRange::start)
            .unwrap_or_default()
    });
    checker.found
}

impl Checker<'_> {
    /// report `lint` over `range`, unless it is turned off or suppressed
    ///
    /// the returned diagnostic is the one just recorded, so that a caller with a
    /// fix or a hint to add can go on building it.
    fn report(
        &mut self,
        lint: &'static LintMetadata,
        range: TextRange,
        message: impl std::fmt::Display,
    ) -> Option<&mut Diagnostic> {
        let severity = self
            .db
            .rule_selection(self.file)
            .severity(LintId::of(lint))?;

        let line = line_of(self.source, range.start());
        if self.suppressions.silences(lint, line) {
            return None;
        }

        let mut diagnostic = Diagnostic::new(DiagnosticId::Lint(lint.name()), severity, message);
        diagnostic.annotate(Annotation::primary(Span::from(self.file).with_range(range)));

        self.found.push(diagnostic);
        self.found.last_mut()
    }

    /// record that the check for each of `lints` reached a conclusion
    ///
    /// this is what an unused suppression is answered from. a check that bailed —
    /// because the settings, the tag libraries or the url tree could not be read —
    /// has decided nothing about the file, and a comment silencing its rule is
    /// doing a job the moment those can be read, so it is not one to call unused.
    fn decides(&mut self, lints: &[&'static LintMetadata]) {
        if !self.settings_known {
            return;
        }

        self.decided.extend(lints.iter().copied().map(LintId::of));
    }

    fn text(&self, range: TextRange) -> &str {
        &self.source[range]
    }

    // ---- 1. a block tag that is never closed -------------------------------

    /// django raises `TemplateSyntaxError: Unclosed tag` for one of these
    ///
    /// only a tag *known* to open a block is reported. a tag the index took to
    /// open one because the file happens to hold a matching `{% end… %}`
    /// elsewhere is a guess, and a guess is not something to report.
    fn unclosed_blocks(&mut self) {
        // what django compiles is the file only where the settings say how it is
        // loaded: an engine's own loaders may hand django other text
        if !self.settings_known {
            return;
        }
        self.decides(&[&UNCLOSED_TEMPLATE_BLOCK]);
        // the compiler's refusals say which blocks django finds unclosed
        if self.compiled_whole() {
            return;
        }

        let unclosed: Vec<_> = self
            .index
            .spans()
            .iter()
            .filter(|block| !block.closed && opens_a_block(self.db, &block.name))
            .map(|block| (block.name.clone(), block.end_tag.clone(), block.open_range))
            .collect();

        for (name, end_tag, range) in unclosed {
            if let Some(diagnostic) = self.report(
                &UNCLOSED_TEMPLATE_BLOCK,
                range,
                format_args!("unclosed `{name}`"),
            ) {
                diagnostic.help(format_args!("close it with `{{% {end_tag} %}}`"));
            }
        }
    }

    // ---- 2. a closing tag that closes nothing ------------------------------

    /// django raises `TemplateSyntaxError: Invalid block tag` for one of these
    ///
    /// as above, only a name django itself would have been waiting for counts: a
    /// `{% endmodal %}` belonging to a project's own block tag is left alone,
    /// since nothing here knows whether `{% modal %}` opens a block at all.
    fn unmatched_closes(&mut self) {
        if !self.settings_known {
            return;
        }
        self.decides(&[&UNMATCHED_TEMPLATE_CLOSE]);
        if self.compiled_whole() {
            return;
        }

        let strays: Vec<_> = self
            .index
            .strays()
            .iter()
            .filter(|stray| closes_a_block(self.db, &stray.name))
            .map(|stray| (stray.name.clone(), stray.range))
            .collect();

        for (name, range) in strays {
            let opening = name
                .strip_prefix(END_TAG_PREFIX)
                .unwrap_or(&name)
                .to_compact_string();
            if let Some(diagnostic) = self.report(
                &UNMATCHED_TEMPLATE_CLOSE,
                range,
                format_args!("`{name}` closes nothing"),
            ) {
                diagnostic.help(format_args!("nothing above it opens a `{{% {opening} %}}`"));
            }
        }
    }

    // ---- 3. a `{% load %}` of a library that is not there -------------------

    fn unknown_libraries(&mut self) {
        if !project::apps_and_engines_are_authoritative(self.db, self.db.project()) {
            return;
        }
        self.decides(&[&UNKNOWN_TEMPLATE_LIBRARY]);

        let unknown: Vec<_> = self
            .index
            .loads()
            .iter()
            .filter(|load| {
                !project::tag_libraries(self.db, self.db.project())
                    .iter()
                    .any(|library| library.name == load.library)
            })
            .map(|load| (load.library.clone(), load.range))
            .collect();

        for (library, range) in unknown {
            self.report(
                &UNKNOWN_TEMPLATE_LIBRARY,
                range,
                format_args!("no tag library named `{library}`"),
            );
        }
    }

    // ---- 4, 5, 6. a tag or filter that is unknown or not loaded -------------

    fn unknown_names(&mut self) {
        if self.compiled_whole() {
            // the compiler's refusals say which names django doesn't know
            self.decides(&[
                &UNKNOWN_TEMPLATE_TAG,
                &UNKNOWN_TEMPLATE_FILTER,
                &UNLOADED_TEMPLATE_LIBRARY,
            ]);
            return;
        }
        if !self.libraries_known {
            return;
        }
        self.decides(&[
            &UNKNOWN_TEMPLATE_TAG,
            &UNKNOWN_TEMPLATE_FILTER,
            &UNLOADED_TEMPLATE_LIBRARY,
        ]);

        let mut checked: Vec<(bool, CompactString, TextRange)> = Vec::new();

        for construct in self.index.lexed().constructs() {
            if construct.kind == ConstructKind::Comment {
                continue;
            }

            if let Some(range) = construct.name.filter(|_| self.tag_is_checkable(construct)) {
                checked.push((false, self.text(range).to_compact_string(), range));
            }

            checked.extend(
                self.index
                    .lexed()
                    .construct_tokens(construct)
                    .iter()
                    .filter(|token| token.kind == TokenKind::FilterName)
                    .map(|token| {
                        (
                            true,
                            self.text(token.range).to_compact_string(),
                            token.range,
                        )
                    }),
            );
        }

        for (filter, name, range) in checked {
            match self.provider(&name, filter) {
                Provider::Loaded => {}
                Provider::NotLoaded(library) => self.unloaded(&name, filter, &library, range),
                Provider::Unknown => self.unknown(&name, filter, range),
            }
        }
    }

    fn unknown(&mut self, name: &str, filter: bool, range: TextRange) {
        let lint = if filter {
            &UNKNOWN_TEMPLATE_FILTER
        } else {
            &UNKNOWN_TEMPLATE_TAG
        };
        let kind = if filter { "filter" } else { "tag" };
        self.report(
            lint,
            range,
            format_args!("no template {kind} named `{name}`"),
        );
    }

    /// report a tag or filter whose library the template hasn't loaded, with the
    /// `{% load %}` it needs as a fix
    fn unloaded(&mut self, name: &str, filter: bool, library: &str, range: TextRange) {
        let edit = load_edit_for(self.index, &self.loaded, Some(library))
            .map(|edit| Fix::safe_edit(Edit::insertion(edit.text, edit.range.start())));
        let kind = if filter { "filter" } else { "tag" };

        if let Some(diagnostic) = self.report(
            &UNLOADED_TEMPLATE_LIBRARY,
            range,
            format_args!("{kind} `{name}` needs `{{% load {library} %}}`"),
        ) {
            diagnostic.help(format_args!("add `{{% load {library} %}}`"));
            diagnostic.set_optional_fix(edit);
        }
    }

    /// whether a tag name is one this can decide anything about
    ///
    /// a tag that closed a block is a closing tag, and a closing tag is named by
    /// the tag it closes rather than registered under a name of its own. a branch
    /// is the same — `{% empty %}` is parsed by `{% for %}`, not registered — and
    /// since a project's own block tag parses branches nothing here can enumerate,
    /// every tag written directly inside one is left alone.
    fn tag_is_checkable(&self, construct: &Construct) -> bool {
        let Some(range) = construct.name else {
            return false;
        };
        let name = self.text(range);

        // a closing tag is named after the tag it closes rather than registered
        // under a name of its own, so it is never one to look up
        if name.starts_with(END_TAG_PREFIX) || BRANCH_TAGS.contains(&name) {
            return false;
        }

        // the block the tag is written in, if any, decides whether its branches
        // are knowable
        self.index
            .open_blocks_at(construct.range.start())
            .first()
            .is_none_or(|block| builtins::tag(&block.name).is_some())
    }

    /// where a tag or filter comes from, as far as this template is concerned
    fn provider(&self, name: &str, filter: bool) -> Provider {
        // what django provides is the installed django's to say where it can be
        // read, and the builtin table's only where it cannot
        if let Some(provided) = builtins::provided_by_django(self.db, name, filter) {
            return match provided.library() {
                None => Provider::Loaded,
                Some(library) if self.loaded.contains(&library.to_compact_string()) => {
                    Provider::Loaded
                }
                Some(library) => Provider::NotLoaded(library.to_compact_string()),
            };
        }

        let registrations = project::registrations(self.db, self.db.project());
        let mut unloaded = None;
        for registration in registrations.iter().filter(|registration| {
            registration.name == name && (registration.kind == RegistrationKind::Filter) == filter
        }) {
            if self.loaded.contains(&registration.library) {
                return Provider::Loaded;
            }
            unloaded.get_or_insert_with(|| registration.library.clone());
        }

        match unloaded {
            Some(library) => Provider::NotLoaded(library),
            None => Provider::Unknown,
        }
    }

    // ---- 7. a template that is not there -----------------------------------

    fn unresolved_templates(&mut self) {
        if !project::settings_are_authoritative(self.db, self.db.project()) {
            return;
        }
        self.decides(&[&UNRESOLVED_TEMPLATE]);

        let missing: Vec<_> = self
            .index
            .extends()
            .into_iter()
            .chain(self.index.includes())
            .filter(|reference| project::resolve_template(self.db, &reference.name).is_none())
            .map(|reference| (reference.name.clone(), reference.range))
            .collect();

        for (name, range) in missing {
            if let Some(diagnostic) = self.report(
                &UNRESOLVED_TEMPLATE,
                range,
                format_args!("no template named `{name}`"),
            ) {
                diagnostic.help(format_args!("create `{name}`"));
            }
        }
    }

    // ---- 8. a static file that is not there --------------------------------

    fn unresolved_static_files(&mut self) {
        if !project::static_directories_are_authoritative(self.db, self.db.project()) {
            return;
        }
        self.decides(&[&UNRESOLVED_STATIC_FILE]);

        let files = project::static_files(self.db, self.db.project());
        let named: Vec<_> = self
            .named_by(STATIC_TAG)
            .into_iter()
            .filter(|(name, _)| {
                if files.iter().any(|file| file.name == *name) {
                    return false;
                }

                // a name whose directory holds nothing at all is one this project
                // builds rather than commits, and a source tree cannot answer for
                // a file that isn't in it yet
                let Some((directory, _)) = name.rsplit_once('/') else {
                    return false;
                };
                files.iter().any(|file| {
                    file.name
                        .rsplit_once('/')
                        .is_some_and(|(candidate, _)| candidate == directory)
                })
            })
            .collect();

        for (name, range) in named {
            self.report(
                &UNRESOLVED_STATIC_FILE,
                range,
                format_args!("no static file named `{name}`"),
            );
        }
    }

    // ---- 9, 10. a route that cannot be reversed ----------------------------

    fn routes(&mut self) {
        if !project::routes_are_authoritative(self.db, self.db.project()) {
            return;
        }
        self.decides(&[&UNRESOLVED_ROUTE, &INVALID_ROUTE_ARGUMENTS]);

        let mut unresolved = Vec::new();
        let mut invalid = Vec::new();

        for construct in self.index.lexed().constructs() {
            if construct.name.map(|range| self.text(range)) != Some(URL_TAG) {
                continue;
            }

            let arguments = self.arguments(construct);
            let Some((name, range)) = arguments.first().and_then(|argument| {
                let literal = argument.literal()?;
                Some((
                    self.string_value(literal)?,
                    string_contents(self.source, literal.range),
                ))
            }) else {
                continue;
            };

            let candidates: Vec<&UrlName> = project::url_names(self.db, self.db.project())
                .iter()
                .filter(|url| url.name == name)
                .collect();

            if candidates.is_empty() {
                // a name is missing only where `reverse()` would be told it is: the
                // routes walked here leave out a namespace whose routes are built as
                // django runs, the admin's among them
                if url_tree::url_roots(self.db, self.db.project())
                    .and_then(|roots| url_tree::routes_named(roots, name))
                    .is_some_and(|routes| routes.is_empty())
                {
                    unresolved.push((name.to_compact_string(), range));
                }
                continue;
            }

            if let Some(complaint) = self.mismatch(&candidates, &arguments[1..]) {
                invalid.push((name.to_compact_string(), complaint, construct.range));
            }
        }

        for (name, range) in unresolved {
            self.report(
                &UNRESOLVED_ROUTE,
                range,
                format_args!("no route named `{name}`"),
            );
        }
        for (name, complaint, range) in invalid {
            self.report(
                &INVALID_ROUTE_ARGUMENTS,
                range,
                format_args!("`{name}` {complaint}"),
            );
        }
    }

    /// why none of `candidates` takes `arguments`, when none of them does
    ///
    /// a route whose whole pattern isn't known takes anything, since what it
    /// takes is exactly what is unknown.
    fn mismatch(&self, candidates: &[&UrlName], arguments: &[Argument]) -> Option<String> {
        let mut complaint = None;

        for candidate in candidates {
            let parameters = candidate.parameters()?;

            match self.accepts(&parameters, arguments) {
                Ok(()) => return None,
                // the first candidate's complaint is the one reported: with one
                // route of the name, which is the usual case, it is the only one
                Err(reason) => complaint.get_or_insert(reason),
            };
        }

        complaint
    }

    /// whether a route taking `parameters` accepts `arguments`
    fn accepts(&self, parameters: &[Parameter], arguments: &[Argument]) -> Result<(), String> {
        let (keyword, positional): (Vec<&Argument>, Vec<&Argument>) = arguments
            .iter()
            .partition(|argument| argument.name.is_some());

        if !keyword.is_empty() && !positional.is_empty() {
            return Err("cannot take positional and keyword arguments at once".to_string());
        }

        if keyword.is_empty() {
            if positional.len() != parameters.len() {
                return Err(format!(
                    "takes {} argument{}, not {}",
                    parameters.len(),
                    if parameters.len() == 1 { "" } else { "s" },
                    positional.len()
                ));
            }

            for (parameter, argument) in parameters.iter().zip(positional) {
                self.converts(parameter, argument)?;
            }
            return Ok(());
        }

        for argument in &keyword {
            let name = argument.name.as_ref().expect("a keyword argument");
            let Some(parameter) = parameters
                .iter()
                .find(|parameter| parameter.name == *name.0)
            else {
                return Err(format!("takes no argument named `{}`", name.0));
            };
            self.converts(parameter, argument)?;
        }

        if let Some(missing) = parameters.iter().find(|parameter| {
            !keyword.iter().any(|argument| {
                argument
                    .name
                    .as_ref()
                    .is_some_and(|(name, _)| *name == parameter.name)
            })
        }) {
            return Err(format!("needs an argument named `{}`", missing.name));
        }

        Ok(())
    }

    /// whether a literal argument is one the parameter's converter would match
    ///
    /// only a literal is answered for: a variable's value is not known here, and
    /// django would only find out at render time either.
    fn converts(&self, parameter: &Parameter, argument: &Argument) -> Result<(), String> {
        let Some(token) = argument.literal() else {
            return Ok(());
        };
        let Some(converter) = parameter.converter else {
            return Ok(());
        };
        let value = match token.kind {
            TokenKind::String => self.string_value(token).unwrap_or_default(),
            TokenKind::Number => self.text(token.range),
            _ => return Ok(()),
        };

        if converter.matches(value) {
            return Ok(());
        }

        Err(format!(
            "takes `{}` through `{}`, which `{value}` is not",
            parameter.name,
            converter.name()
        ))
    }

    // ---- 11. a block no ancestor declares ----------------------------------

    fn unknown_blocks(&mut self) {
        if self.index.extends().is_none() {
            // a template that overrides nothing has no block that could be
            // unknown, which is a conclusion rather than a bail-out
            self.decides(&[&UNKNOWN_TEMPLATE_BLOCK]);
            return;
        }

        let chain = ancestors(self.db, self.file, self.index);
        // a chain that stops before a template with no parent of its own is one
        // whose blocks have not all been seen
        let complete = chain
            .last()
            .is_some_and(|(_, ancestor)| ancestor.extends().is_none());
        if !complete {
            return;
        }
        self.decides(&[&UNKNOWN_TEMPLATE_BLOCK]);

        let declared: FxHashSet<CompactString> = chain
            .iter()
            .flat_map(|(_, ancestor)| ancestor.blocks())
            .map(|block| block.name.clone())
            .collect();

        let unknown: Vec<_> = self
            .index
            .blocks()
            .iter()
            .filter(|block| !declared.contains(&block.name))
            .filter(|block| self.is_top_level(block.name_range))
            .map(|block| (block.name.clone(), block.name_range))
            .collect();

        for (name, range) in unknown {
            if let Some(diagnostic) = self.report(
                &UNKNOWN_TEMPLATE_BLOCK,
                range,
                format_args!("no ancestor template declares `{name}`"),
            ) {
                diagnostic.help("the block is never rendered");
            }
        }
    }

    /// whether `offset` is outside every `{% block %}` and `{% partialdef %}`
    ///
    /// a block nested inside one is rendered as part of it, so it overrides
    /// nothing and needs nothing above it to override.
    fn is_top_level(&self, range: TextRange) -> bool {
        !self.index.spans().iter().any(|span| {
            matches!(span.name.as_str(), "block" | "partialdef")
                && span.body_range.contains(range.start())
        })
    }

    // ---- 12. a lookup landing on a member django will not call -------------

    /// the two ways a `{{ }}` lookup can land on a method and render nothing:
    /// django refuses to call it, or django tries and cannot
    ///
    /// both are read off the same walk because both end the path — once a
    /// segment renders nothing, the segments after it have nothing to resolve
    /// against — and because they are checked in django's own order: it consults
    /// `alters_data` before it attempts the call, so a write method that also
    /// needs arguments is refused rather than uncallable.
    fn members_needing_arguments(&mut self) {
        let env = &ProgramEnvironment::from_file(self.db.program_file(self.file));
        self.decides(&[
            &TEMPLATE_MEMBER_NEEDS_ARGUMENTS,
            &TEMPLATE_MEMBER_ALTERS_DATA,
        ]);

        let mut found = Vec::new();
        let mut refused = Vec::new();

        for construct in self.index.lexed().constructs() {
            if construct.kind != ConstructKind::Variable {
                continue;
            }

            for path in self.paths(construct) {
                let segments: Vec<&str> = path.iter().map(|token| self.text(token.range)).collect();

                for length in 1..segments.len() {
                    let Some(ty) = resolve::path_type(
                        self.db,
                        env,
                        self.file,
                        self.index,
                        self.source,
                        construct.range.start(),
                        &segments[..length],
                    ) else {
                        break;
                    };
                    let name = segments[length];
                    let Some(member) = resolve::uncalled_member_type(self.db, env, ty, name) else {
                        break;
                    };

                    if template_lookup(self.db, env, ty, name, member) == TemplateLookup::Refuses {
                        refused.push((name.to_compact_string(), path[length].range));
                        break;
                    }

                    if callable_needs_arguments(self.db, env, member) {
                        found.push((name.to_compact_string(), path[length].range));
                        break;
                    }
                }
            }
        }

        for (name, range) in found {
            if let Some(diagnostic) = self.report(
                &TEMPLATE_MEMBER_NEEDS_ARGUMENTS,
                range,
                format_args!("`{name}` needs arguments"),
            ) {
                diagnostic.help("django renders nothing for a member it cannot call");
            }
        }

        for (name, range) in refused {
            if let Some(diagnostic) = self.report(
                &TEMPLATE_MEMBER_ALTERS_DATA,
                range,
                format_args!("django will not call `{name}` from a template"),
            ) {
                diagnostic.help("`alters_data` marks it, so django renders nothing instead");
            }
        }
    }

    // ---- 13. a template django refuses to compile --------------------------

    /// django raises `TemplateSyntaxError` for each of these when it loads the
    /// template, whatever it is rendered with
    ///
    /// only a template django's own engine compiles is read: one in a directory
    /// the settings say an engine loads from, in a project whose every engine is
    /// django's. a file under a directory called `templates` that no engine is
    /// seen to search may be another engine's, or no template at all
    fn refused(&mut self) {
        // once the settings are read these rules have their answer: a template
        // django isn't seen to compile, or one whose libraries can't be read, is
        // one they say nothing in
        self.decides(COMPILE_LINTS);

        let Some(compiled) = self.compiled.take() else {
            return;
        };

        for refused in &compiled.refused {
            if compiled.whole
                && let Some((name, filter)) = unknown_name(refused)
            {
                match self.provider(name, filter) {
                    Provider::NotLoaded(library) => {
                        self.unloaded(name, filter, &library, refused.range);
                    }
                    Provider::Loaded | Provider::Unknown => {
                        self.unknown(name, filter, refused.range);
                    }
                }
                continue;
            }
            if let Some(lint) = self.rule_of(refused, compiled.whole)
                && let Some(diagnostic) = self.report(lint, refused.range, refused.why.message())
                && let Some(help) = refused.why.help()
            {
                diagnostic.help(help);
            }
        }
    }

    /// what django's compiler makes of the file, where django compiles it and
    /// the tags and filters every template starts with can be read
    fn compile(&self) -> Option<Compiled> {
        let project = self.db.project();
        if !self.settings_known || !project::django_is_authoritative(self.db, project) {
            return None;
        }
        let compiles = self
            .file
            .path(self.db)
            .as_system_path()
            .is_some_and(|path| {
                templates::compiled_directories(self.db, project).is_some_and(|directories| {
                    directories.iter().any(|root| path.starts_with(root))
                })
            });
        if !compiles {
            return None;
        }
        compile::compile(self.db, project, self.source)
    }

    /// whether the compiler read the file to its end, which makes its reading
    /// the one the older checks defer to
    fn compiled_whole(&self) -> bool {
        self.compiled
            .as_ref()
            .is_some_and(|compiled| compiled.whole)
    }

    /// the rule a refusal is reported under, or `None` where an older check
    /// reports the same thing, which it does only where the compiler didn't read
    /// the template to its end
    fn rule_of(&self, refused: &Refused, whole: bool) -> Option<&'static LintMetadata> {
        Some(match &refused.why {
            // where the file isn't read to its end, an unknown filter is the
            // older check's
            Refusal::UnknownFilter(_) => return None,
            Refusal::UnknownLibrary(_) => {
                // a name the index reads as a load is the older check's
                if self
                    .index
                    .loads()
                    .iter()
                    .any(|load| load.range == refused.range)
                {
                    return None;
                }
                &UNKNOWN_TEMPLATE_LIBRARY
            }
            Refusal::EndNames { .. } => &UNMATCHED_TEMPLATE_CLOSE,
            Refusal::Duplicate { .. } => &DUPLICATE_TEMPLATE_BLOCK,
            Refusal::ExtendsNotFirst | Refusal::ExtendsTwice | Refusal::ExtendsNested => {
                &MISPLACED_TEMPLATE_TAG
            }
            Refusal::Arguments { .. } | Refusal::LibraryArguments(_) => {
                &INVALID_TEMPLATE_TAG_ARGUMENTS
            }
            Refusal::FilterArguments { .. } => &INVALID_TEMPLATE_FILTER_ARGUMENTS,
            Refusal::Expression(_) => &INVALID_TEMPLATE_EXPRESSION,
            Refusal::Unexpected { command, .. } => {
                if command.starts_with(END_TAG_PREFIX) {
                    let reported = !whole
                        && closes_a_block(self.db, command)
                        && self
                            .index
                            .strays()
                            .iter()
                            .any(|stray| stray.range == refused.range);
                    if reported {
                        return None;
                    }
                    &UNMATCHED_TEMPLATE_CLOSE
                } else if BRANCH_TAGS.contains(&command.as_str()) {
                    &MISPLACED_TEMPLATE_TAG
                } else {
                    // a tag nothing registers is `unknown-template-tag`'s
                    return None;
                }
            }
            Refusal::Unclosed { .. } => {
                let reported = !whole
                    && self.index.spans().iter().any(|block| {
                        block.open_range == refused.range
                            && !block.closed
                            && opens_a_block(self.db, &block.name)
                    });
                if reported {
                    return None;
                }
                &UNCLOSED_TEMPLATE_BLOCK
            }
        })
    }

    // ---- 14. a suppression comment that silenced nothing --------------------

    /// a `{# ty: ignore #}` that turned out to be doing nothing
    ///
    /// this is `unused-ignore-comment` as a python file reports it — a comment
    /// that silenced nothing is a comment whose removal changes nothing, and
    /// leaving it there hides the day the rule starts firing again. the semantics
    /// are the python ones down to a rule that configuration has turned off: the
    /// check never runs, so the comment never silences anything, so it is unused.
    ///
    /// what a template adds is that a check can decline to answer at all — see
    /// [`Checker::decides`] — and a rule that was never decided is left alone.
    fn unused_suppressions(&mut self) {
        let Some(severity) = self
            .db
            .rule_selection(self.file)
            .severity(LintId::of(&UNUSED_IGNORE_COMMENT))
        else {
            return;
        };

        // the checks are all done with it, and reporting needs to mark codes used
        // as it goes
        let mut suppressions = std::mem::take(&mut self.suppressions);

        let blanket_answerable = TEMPLATE_LINTS
            .iter()
            .all(|lint| self.decided.contains(&LintId::of(lint)));

        // one candidate per code rather than per comment, so that a code can
        // silence a sibling's report the way it does in a python file
        let mut candidates = Vec::new();
        for (entry, suppression) in suppressions.entries.iter().enumerate() {
            if suppression.rules.is_empty() {
                if !suppression.used && blanket_answerable {
                    candidates.push(Reported { entry, code: None });
                }
                continue;
            }

            candidates.extend(
                suppression
                    .rules
                    .iter()
                    .enumerate()
                    .filter(|(_, rule)| !rule.used && self.answers_for(&rule.name))
                    .map(|(code, _)| Reported {
                        entry,
                        code: Some(code),
                    }),
            );
        }

        // a comment naming `unused-ignore-comment` silences these, and the code
        // being reported cannot silence itself
        let mut reported = Vec::new();
        for candidate in candidates {
            let line = suppressions.entries[candidate.entry].line;
            match suppressions.unused_silencer(line, candidate) {
                Some(silencer) => suppressions.mark_used(silencer),
                None => reported.push(candidate),
            }
        }

        // a code that went on to silence one of these is no longer unused
        reported.retain(|candidate| !suppressions.is_used(*candidate));

        // a comment every one of whose codes went unused is reported whole, since
        // the whole comment is then what there is to take out
        let whole_comments: Vec<usize> = suppressions
            .entries
            .iter()
            .enumerate()
            .filter(|(entry, suppression)| {
                !suppression.rules.is_empty()
                    && reported
                        .iter()
                        .filter(|candidate| candidate.entry == *entry)
                        .count()
                        == suppression.rules.len()
            })
            .map(|(entry, _)| entry)
            .collect();
        reported.retain(|candidate| {
            !whole_comments.contains(&candidate.entry) || candidate.code == Some(0)
        });

        for candidate in &reported {
            let suppression = &suppressions.entries[candidate.entry];
            let whole = whole_comments.contains(&candidate.entry);

            let (range, message) = match candidate.code.filter(|_| !whole) {
                Some(code) => (
                    suppression.rules[code].range,
                    format!(
                        "unused `ty: ignore` directive: `{}`",
                        suppression.rules[code].name
                    ),
                ),
                None if suppression.rules.is_empty() => (
                    suppression.range,
                    "unused blanket `ty: ignore` directive".to_string(),
                ),
                None => (
                    suppression.range,
                    "unused `ty: ignore` directive".to_string(),
                ),
            };

            let mut diagnostic = Diagnostic::new(
                DiagnosticId::Lint(UNUSED_IGNORE_COMMENT.name()),
                severity,
                message,
            );
            diagnostic.annotate(Annotation::primary(Span::from(self.file).with_range(range)));
            diagnostic.help("remove the unused suppression");
            diagnostic.set_fix(match candidate.code.filter(|_| !whole) {
                Some(code) => remove_code_fix(self.source, suppression, code),
                None => remove_comment_fix(self.source, suppression),
            });
            self.found.push(diagnostic);
        }
    }

    /// whether an unused suppression naming `rule` is one to report
    ///
    /// a code naming a rule no template check produces — a python one, or a
    /// misspelling — is left alone: nothing here has looked for it, so nothing
    /// here can say it went unused.
    fn answers_for(&self, rule: &str) -> bool {
        if rule == &*UNUSED_IGNORE_COMMENT.name() {
            return true;
        }

        TEMPLATE_LINTS
            .iter()
            .filter(|lint| rule == &*lint.name())
            .any(|lint| self.decided.contains(&LintId::of(lint)))
    }

    // ---- reading a construct's arguments -----------------------------------

    /// the first argument of every `{% tag %}` of this name that writes a string
    fn named_by(&self, tag: &str) -> Vec<(CompactString, TextRange)> {
        self.index
            .lexed()
            .constructs()
            .iter()
            .filter(|construct| construct.name.map(|range| self.text(range)) == Some(tag))
            .filter_map(|construct| {
                let literal = *self.arguments(construct).first()?.literal()?;
                Some((
                    self.string_value(&literal)?.to_compact_string(),
                    string_contents(self.source, literal.range),
                ))
            })
            .collect()
    }

    /// a tag's arguments, its name and its trailing `as …` dropped
    fn arguments(&self, construct: &Construct) -> Vec<Argument> {
        let tokens = self.index.lexed().inner_tokens(construct);
        let start = usize::from(
            tokens
                .first()
                .is_some_and(|token| token.kind == TokenKind::TagName),
        );

        let mut arguments = Vec::new();
        let mut index = start;

        while let Some(token) = tokens.get(index) {
            match token.kind {
                // everything after an `as` names the tag's result, not its input
                TokenKind::Keyword if self.text(token.range) == "as" => break,
                TokenKind::KeywordArgument => {
                    // the name, then the `=`, then the value
                    let value = tokens.get(index + 2).copied();
                    arguments.push(Argument {
                        name: Some((self.text(token.range).to_compact_string(), token.range)),
                        value,
                    });
                    index = end_of_value(self.source, tokens, index + 2);
                }
                TokenKind::String
                | TokenKind::Number
                | TokenKind::Variable
                | TokenKind::BuiltinConstant => {
                    arguments.push(Argument {
                        name: None,
                        value: Some(*token),
                    });
                    index = end_of_value(self.source, tokens, index);
                }
                _ => index += 1,
            }
        }

        arguments
    }

    /// every dotted path written in a construct, as its tokens
    fn paths(&self, construct: &Construct) -> Vec<Vec<Token>> {
        let tokens = self.index.lexed().inner_tokens(construct);
        let mut paths: Vec<Vec<Token>> = Vec::new();

        for (index, token) in tokens.iter().enumerate() {
            match token.kind {
                TokenKind::Variable => paths.push(vec![*token]),
                TokenKind::Attribute => {
                    // an attribute belongs to the path before it only if a `.`
                    // joins the two
                    let joined = tokens
                        .get(index - 1)
                        .is_some_and(|previous| self.text(previous.range) == ".");
                    if let Some(path) = paths.last_mut().filter(|_| joined) {
                        path.push(*token);
                    }
                }
                _ => {}
            }
        }

        paths
    }

    /// the contents of a string literal token
    fn string_value(&self, token: &Token) -> Option<&str> {
        (token.kind == TokenKind::String)
            .then(|| self.text(string_contents(self.source, token.range)))
    }
}

/// the quick fixes offered for a template diagnostic at `range`
///
/// the suppression is always offered — every rule has to be silenceable — and a
/// reference to a template that isn't there is offered the one action that fixes
/// it, since the template roots are known and so the destination is too.
pub(crate) fn code_actions(
    db: &dyn Db,
    file: File,
    index: &TemplateIndex,
    source: &str,
    range: TextRange,
    lint: LintId,
) -> Vec<QuickFix> {
    let mut actions = Vec::new();

    if lint == LintId::of(&UNRESOLVED_TEMPLATE)
        && let Some(destination) = missing_template(db, file, index, source, range)
    {
        actions.push(QuickFix {
            title: format!("Create `{}`", &source[range]),
            edits: Vec::new(),
            preferred: true,
            create: Some(destination),
            add_dependency: None,
            unambiguous_import: false,
        });
    }

    actions.push(QuickFix {
        title: format!("Ignore '{}' for this line", lint.name()),
        edits: vec![FileEdit {
            file,
            edit: Edit::insertion(
                format!(" {{# ty: ignore[{}] #}}", lint.name()),
                line_end(source, range.start()),
            ),
        }],
        preferred: false,
        create: None,
        add_dependency: None,
        unambiguous_import: false,
    });

    actions
}

/// where the template a reference at `range` names ought to go
///
/// the app whose template writes the reference is the app the new template
/// belongs to, so it goes in that app's own `templates` directory — beside the
/// file that wanted it, under the name it wanted.
fn missing_template(
    db: &dyn Db,
    file: File,
    index: &TemplateIndex,
    source: &str,
    range: TextRange,
) -> Option<SystemPathBuf> {
    let name = index
        .extends()
        .into_iter()
        .chain(index.includes())
        .find(|reference| reference.range == range)?;

    let _ = source;
    let root = file
        .path(db)
        .as_system_path()?
        .ancestors()
        .find(|ancestor| ancestor.file_name() == Some(TEMPLATE_DIRECTORY))?;

    Some(root.join(name.name.as_str()))
}

/// the end of the line `offset` is on, its terminator excluded
fn line_end(source: &str, offset: TextSize) -> TextSize {
    let offset = usize::from(offset);
    let end = source[offset..]
        .find('\n')
        .map_or(source.len(), |index| offset + index);
    let end = if source[..end].ends_with('\r') {
        end - 1
    } else {
        end
    };

    TextSize::try_from(end).unwrap_or_default()
}

/// where a template can get a tag or a filter from
enum Provider {
    /// this template has it
    Loaded,
    /// the project has it, in a library this template hasn't loaded
    NotLoaded(CompactString),
    /// nothing the project can reach registers it
    Unknown,
}

/// one argument written in a tag
struct Argument {
    /// the `name=` a keyword argument is written with
    name: Option<(CompactString, TextRange)>,
    /// the first token of the argument's value
    value: Option<Token>,
}

impl Argument {
    /// the argument's value, when it is written out rather than computed
    fn literal(&self) -> Option<&Token> {
        self.value
            .as_ref()
            .filter(|token| matches!(token.kind, TokenKind::String | TokenKind::Number))
    }
}

/// the index just past the value beginning at `index`
///
/// a value is a dotted path with any number of filters applied to it, and each
/// filter may take an argument of its own — all of it one argument as far as the
/// tag is concerned.
fn end_of_value(source: &str, tokens: &[Token], index: usize) -> usize {
    let mut index = index + 1;

    while let (Some(joiner), Some(_)) = (tokens.get(index), tokens.get(index + 1)) {
        if joiner.kind != TokenKind::Operator || !matches!(&source[joiner.range], "." | "|" | ":") {
            break;
        }
        index += 2;
    }

    index
}

/// the names a builtin tag parses as part of its own block rather than
/// registering
///
/// `{% empty %}` is not a tag django could look up; it is a word `{% for %}`
/// reads. the union over every builtin is used rather than the enclosing block's
/// own list, so that a branch written under the wrong tag is left to django to
/// complain about rather than reported as a tag that doesn't exist.
const BRANCH_TAGS: &[&str] = &["elif", "else", "empty", "plural"];

/// the tag or filter a refusal says nothing loaded registers, and whether it is
/// a filter
fn unknown_name(refused: &Refused) -> Option<(&str, bool)> {
    match &refused.why {
        Refusal::UnknownFilter(name) => Some((name, true)),
        Refusal::Unexpected { command, .. }
            if !command.starts_with(END_TAG_PREFIX) && !BRANCH_TAGS.contains(&command.as_str()) =>
        {
            Some((command, false))
        }
        _ => None,
    }
}

/// whether `name` is a tag django knows opens a block
fn opens_a_block(db: &dyn Db, name: &str) -> bool {
    builtins::tag(name).is_some_and(|tag| tag.closed_by.is_some())
        || project::registrations(db, db.project())
            .iter()
            .any(|registration| {
                registration.name == name
                    && registration.kind == RegistrationKind::Tag { block: true }
            })
}

/// whether `name` is a tag django knows closes a block
fn closes_a_block(db: &dyn Db, name: &str) -> bool {
    name.strip_prefix(END_TAG_PREFIX)
        .is_some_and(|opening| opens_a_block(db, opening))
}

/// the `{# ty: ignore #}` comments a template writes
///
/// a template has no `# type: ignore` to borrow, and its comment syntax is the
/// natural place to put one: `{# ty: ignore #}` silences every diagnostic on its
/// line, `{# ty: ignore[unknown-template-tag] #}` only the rules it names, and a
/// comment written on a line of its own covers the line below it as well — which
/// is what a tag occupying its whole line needs.
#[derive(Debug, Default)]
struct Suppressions {
    entries: Vec<Suppression>,
}

#[derive(Debug)]
struct Suppression {
    /// the line the comment is on
    line: OneIndexed,
    /// whether the comment stands alone, and so covers the line below it too
    alone: bool,
    /// the whole comment, `{#` and `#}` included
    range: TextRange,
    /// the rules it names, or nothing for a blanket one
    rules: Vec<Rule>,
    /// whether a blanket comment silenced anything
    ///
    /// a comment naming rules answers for each of them separately, so this stays
    /// false there.
    used: bool,
}

/// one rule code written inside a suppression comment
#[derive(Debug)]
struct Rule {
    name: CompactString,
    /// the range of the code itself, brackets and commas excluded
    range: TextRange,
    /// whether this code silenced a diagnostic
    used: bool,
}

/// what a suppression comment is written with
const SUPPRESSION_PREFIX: &str = "ty: ignore";

impl Suppressions {
    fn of(index: &TemplateIndex, source: &str) -> Self {
        let mut entries = Vec::new();

        for construct in index.lexed().constructs() {
            if construct.kind != ConstructKind::Comment {
                continue;
            }

            let comment = &source[construct.range];
            let body = comment
                .trim_start_matches("{#")
                .trim_end_matches("#}")
                .trim();
            let Some(rules) = body.strip_prefix(SUPPRESSION_PREFIX) else {
                continue;
            };
            let rules = match rules.trim() {
                "" => Vec::new(),
                rules => {
                    if !rules.starts_with('[') || !rules.ends_with(']') {
                        continue;
                    }
                    // the codes are read off the comment rather than off the
                    // trimmed body, so that each one keeps the range it was
                    // written at — which is what a diagnostic about a single
                    // code has to point at
                    let (Some(open), Some(close)) = (comment.find('['), comment.rfind(']')) else {
                        continue;
                    };
                    codes(comment, open, close, construct.range.start())
                }
            };

            let line_start = source[..usize::from(construct.range.start())]
                .rfind('\n')
                .map_or(0, |index| index + 1);
            let line_end = source[usize::from(construct.range.end())..]
                .find('\n')
                .map_or(source.len(), |index| {
                    usize::from(construct.range.end()) + index
                });

            let alone = source[line_start..usize::from(construct.range.start())]
                .trim()
                .is_empty()
                && source[usize::from(construct.range.end())..line_end]
                    .trim()
                    .is_empty();

            entries.push(Suppression {
                line: line_of(source, construct.range.start()),
                alone,
                range: construct.range,
                rules,
                used: false,
            });
        }

        Self { entries }
    }

    /// whether a comment silences `lint` on `line`, counting every one that does
    /// as used
    ///
    /// every covering comment is counted rather than only the innermost: with two
    /// of them silencing the same rule on the same line there is no saying which
    /// one the writer meant to keep, and calling either unused would be a guess.
    fn silences(&mut self, lint: &'static LintMetadata, line: OneIndexed) -> bool {
        let mut silenced = false;

        for suppression in &mut self.entries {
            if !suppression.covers(line) {
                continue;
            }

            if suppression.rules.is_empty() {
                suppression.used = true;
                silenced = true;
                continue;
            }

            for rule in &mut suppression.rules {
                if rule.name.as_str() == &*lint.name() {
                    rule.used = true;
                    silenced = true;
                }
            }
        }

        silenced
    }

    /// the code that would silence an `unused-ignore-comment` reported on `line`
    ///
    /// only a code counts, never a blanket comment: a blanket `{# ty: ignore #}`
    /// silencing its own unused report would silence every one of these. `naming`
    /// is the code being reported, which cannot silence itself.
    fn unused_silencer(&self, line: OneIndexed, reported: Reported) -> Option<Reported> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, suppression)| suppression.covers(line))
            .flat_map(|(entry, suppression)| {
                suppression
                    .rules
                    .iter()
                    .enumerate()
                    .map(move |(code, rule)| {
                        (
                            Reported {
                                entry,
                                code: Some(code),
                            },
                            rule,
                        )
                    })
            })
            .find(|(candidate, rule)| {
                rule.name.as_str() == &*UNUSED_IGNORE_COMMENT.name() && *candidate != reported
            })
            .map(|(candidate, _)| candidate)
    }

    /// whether the code `reported` names was counted used
    fn is_used(&self, reported: Reported) -> bool {
        let suppression = &self.entries[reported.entry];
        match reported.code {
            Some(code) => suppression.rules[code].used,
            None => suppression.used,
        }
    }

    fn mark_used(&mut self, reported: Reported) {
        let suppression = &mut self.entries[reported.entry];
        match reported.code {
            Some(code) => suppression.rules[code].used = true,
            None => suppression.used = true,
        }
    }
}

impl Suppression {
    /// whether this comment applies to `line`
    fn covers(&self, line: OneIndexed) -> bool {
        self.line == line || (self.alone && self.line.saturating_add(1) == line)
    }
}

/// what an `unused-ignore-comment` diagnostic is about: a whole comment, or one
/// code inside it
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Reported {
    entry: usize,
    code: Option<usize>,
}

/// the codes written between `open` and `close` in `comment`, which starts at
/// `start` in the source
fn codes(comment: &str, open: usize, close: usize, start: TextSize) -> Vec<Rule> {
    let mut rules = Vec::new();
    let mut offset = open + 1;

    for piece in comment[open + 1..close].split(',') {
        let leading = piece.len() - piece.trim_start().len();
        let name = piece.trim();

        if !name.is_empty()
            && let Ok(at) = TextSize::try_from(offset + leading)
        {
            rules.push(Rule {
                name: name.to_compact_string(),
                range: TextRange::at(start + at, TextSize::of(name)),
                used: false,
            });
        }

        offset += piece.len() + 1;
    }

    rules
}

/// take a whole suppression comment out
///
/// a comment with nothing else on its line takes the line with it, so that
/// removing it doesn't leave a blank one behind.
fn remove_comment_fix(source: &str, suppression: &Suppression) -> Fix {
    let start = usize::from(suppression.range.start());
    let end = usize::from(suppression.range.end());

    let (start, end) = if suppression.alone {
        let start = source[..start].rfind('\n').map_or(0, |index| index + 1);
        let end = source[end..]
            .find('\n')
            .map_or(source.len(), |index| end + index + 1);
        (start, end)
    } else {
        // the whitespace that separated the comment from what precedes it goes
        // with it, so that no trailing space is left behind
        (source[..start].trim_end().len(), end)
    };

    Fix::safe_edit(Edit::range_deletion(range_of(start, end)))
}

/// take one code out of a suppression comment, with the comma that separated it
fn remove_code_fix(source: &str, suppression: &Suppression, code: usize) -> Fix {
    let range = suppression.rules[code].range;
    let limit = usize::from(suppression.range.end());
    let start = usize::from(range.start());
    let mut end = usize::from(range.end());

    let trailing = source[end..limit]
        .find(|character: char| !character.is_whitespace())
        .unwrap_or(0);
    if source[end + trailing..].starts_with(',') {
        // the comma and the space after it go with the code, so that the codes
        // left behind read as they were written
        end += trailing + 1;
        end += source[end..limit]
            .find(|character: char| !character.is_whitespace())
            .unwrap_or(0);
        return Fix::safe_edit(Edit::range_deletion(range_of(start, end)));
    }

    // the last code carries the comma before it instead
    let kept = source[..start].trim_end();
    let start = kept.strip_suffix(',').map_or(start, |before| {
        before
            .trim_end_matches(|character: char| character.is_whitespace())
            .len()
    });

    Fix::safe_edit(Edit::range_deletion(range_of(start, end)))
}

/// the range from `start` to `end`, which are byte offsets into a source
fn range_of(start: usize, end: usize) -> TextRange {
    let start = TextSize::try_from(start).unwrap_or_default();
    let end = TextSize::try_from(end).unwrap_or_default();

    TextRange::new(start.min(end), end)
}

/// the one-indexed line `offset` is on
fn line_of(source: &str, offset: TextSize) -> OneIndexed {
    OneIndexed::from_zero_indexed(source[..usize::from(offset)].matches('\n').count())
}

#[cfg(test)]
mod tests {
    use ruff_text_size::Ranged;

    use ty_python_semantic::lint::Level;

    use crate::django_template::tests::{DJANGO_BUILTINS, JINJA_DIRECTORY, TemplateTest};

    /// a whole django project: a settings module the convention finds, an app
    /// with a tag library, models, a view, a url tree and a base template
    ///
    /// django is installed beside it rather than in it, since that is what makes
    /// `{% load static %}` and `{% load humanize %}` resolve — and what makes the
    /// indexes authoritative, which every check below depends on.
    fn project(template: &str) -> TemplateTest {
        project_with_rules(template, &[])
    }

    /// the same project, with some rules set to a level of their own
    fn project_with_rules(template: &str, rules: &[(&str, Level)]) -> TemplateTest {
        TemplateTest::with_rules(
            &[
                (
                    "manage.py",
                    "
                    import os

                    os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')
                    ",
                ),
                ("project/__init__.py", ""),
                (
                    "project/settings.py",
                    "
                    INSTALLED_APPS = ['django.contrib.humanize', 'blog']

                    TEMPLATES = [{'BACKEND': 'django.template.backends.django.DjangoTemplates', 'DIRS': [], 'APP_DIRS': True, 'OPTIONS': {}}]

                    ROOT_URLCONF = 'project.urls'
                    ",
                ),
                (
                    "project/urls.py",
                    "
                    from django.urls import include, path

                    urlpatterns = [path('blog/', include('blog.urls'))]
                    ",
                ),
                ("blog/__init__.py", ""),
                (
                    "blog/models.py",
                    "
                    from django.db.models import Model


                    class Book:
                        pk: int
                        title: str

                        def summary(self) -> str:
                            return self.title

                        def excerpt(self, length: int) -> str:
                            return self.title[:length]

                        def save(self) -> None:
                            return None


                    class Page(Model):
                        number: int

                        # a name of django's own, overridden. django's own
                        # `AltersData` copies the mark onto an override
                        def delete(self) -> None:
                            return None

                        # a name django marks on a queryset but not on a model
                        def update(self) -> str:
                            return ''
                    ",
                ),
                (
                    "blog/views.py",
                    "
                    from blog.models import Book, Page


                    def post(request):
                        return render(request, 'blog/post.html', {'book': Book(), 'page': Page()})
                    ",
                ),
                (
                    "blog/urls.py",
                    "
                    from django.urls import path, re_path

                    def index(request): ...
                    def detail(request, pk): ...
                    def paged(request, slug, page): ...
                    def titled(request, title): ...
                    def keyed(request, key): ...
                    def edit(request, rest): ...
                    def archive(request, year): ...

                    app_name = 'blog'

                    urlpatterns = [
                        path('', index, name='index'),
                        path('<int:pk>/', detail, name='detail'),
                        path('<slug:slug>/<int:page>/', paged, name='paged'),
                        path('<str:title>/', titled, name='titled'),
                        path('<uuid:key>/', keyed, name='keyed'),
                        path('<path:rest>/edit/', edit, name='edit'),
                        re_path(r'^archive/(?P<year>[0-9]{4})/$', archive, name='archive'),
                    ]
                    ",
                ),
                ("blog/templatetags/__init__.py", ""),
                (
                    "blog/templatetags/blog_extras.py",
                    "
                    from django import template

                    register = template.Library()

                    @register.filter
                    def shout(value):
                        return value

                    @register.simple_tag
                    def badge():
                        return ''

                    @register.simple_block_tag
                    def box(content):
                        return content
                    ",
                ),
                (
                    "blog/templates/blog/base.html",
                    "{% block content %}{% endblock %}{% block footer %}{% endblock %}",
                ),
                ("blog/static/blog/site.css", "body {}"),
                ("blog/templates/blog/post.html", template),
            ],
            &[
                ("django/__init__.py", ""),
                (
                    "django/urls/__init__.py",
                    "from django.urls.conf import include, path, re_path",
                ),
                (
                    "django/urls/conf.py",
                    "
                    def path(route, view, kwargs=None, name=None): ...
                    def re_path(route, view, kwargs=None, name=None): ...
                    def include(arg, namespace=None): ...
                    ",
                ),
                ("django/db/__init__.py", ""),
                (
                    "django/db/models/__init__.py",
                    "from django.db.models.base import Model",
                ),
                (
                    "django/db/models/utils.py",
                    "
                    class AltersData:
                        def __init_subclass__(cls, **kwargs) -> None: ...
                    ",
                ),
                (
                    "django/db/models/base.py",
                    "
                    from django.db.models.utils import AltersData


                    class Model(AltersData):
                        pk: int

                        def save(self) -> None: ...

                        def delete(self) -> None: ...

                        def refresh_from_db(self) -> None: ...
                    ",
                ),
                ("django/templatetags/__init__.py", ""),
                (
                    "django/templatetags/static.py",
                    "
                    from django.template import Library

                    register = Library()

                    @register.simple_tag
                    def static(path):
                        return path
                    ",
                ),
                ("django/contrib/__init__.py", ""),
                ("django/contrib/humanize/__init__.py", ""),
                ("django/contrib/humanize/templatetags/__init__.py", ""),
                (
                    "django/contrib/humanize/templatetags/humanize.py",
                    "
                    from django.template import Library

                    register = Library()

                    @register.filter
                    def intcomma(value):
                        return value
                    ",
                ),
            ],
            rules,
        )
    }

    /// the project's templates with nothing wrong with them
    #[test]
    fn a_correct_template_reports_nothing() {
        let test = project(
            "{% extends 'blog/base.html' %}\n\
             {% load blog_extras static %}\n\
             {% block content %}\n\
             <img src=\"{% static 'blog/site.css' %}\">\n\
             <a href=\"{% url 'blog:detail' pk=book.pk %}\">{{ book.title|shout|upper }}</a>\n\
             {% for word in book.summary %}{{ word }}{% empty %}none{% endfor %}\n\
             {% if book %}{{ book.summary }}{% else %}?{% endif %}\n\
             {% endblock %}\n",
        );

        assert_eq!(test.diagnostics(), Vec::<String>::new());
    }

    #[test]
    fn an_unclosed_block_tag_is_reported() {
        assert_eq!(
            project("{% if book %}\n<p>hi</p>\n").diagnostics(),
            ["unclosed-template-block Error: unclosed `if` [{% if book %}]"]
        );
    }

    #[test]
    fn a_closed_block_tag_is_not_reported() {
        assert!(
            project("{% if book %}<p>hi</p>{% endif %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn an_unclosed_block_tag_of_the_projects_own_is_reported() {
        assert_eq!(
            project("{% load blog_extras %}\n{% box %}a{% endbox %}\n{% box %}b\n").diagnostics(),
            ["unclosed-template-block Error: unclosed `box` [{% box %}]"]
        );
    }

    #[test]
    fn a_tag_nothing_says_opens_a_block_is_not_reported_unclosed() {
        // `{% modal %}` is nobody's registered block tag; that this file pairs one
        // of them with an `{% endmodal %}` is not enough to call the other wrong.
        // that the tag isn't registered at all is a different complaint
        assert_eq!(
            project("{% modal %}a{% endmodal %}\n{% modal %}b\n").diagnostics(),
            [
                "unknown-template-tag Error: no template tag named `modal` [modal]",
                "unknown-template-tag Error: no template tag named `modal` [modal]",
            ]
        );
    }

    #[test]
    fn a_closing_tag_that_closes_nothing_is_reported() {
        assert_eq!(
            project("{% for book in books %}a{% endwith %}{% endfor %}\n").diagnostics(),
            ["unmatched-template-close Error: `endwith` closes nothing [{% endwith %}]"]
        );
    }

    #[test]
    fn a_closing_tag_that_closes_something_is_not_reported() {
        assert!(
            project("{% for book in books %}a{% endfor %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_closing_tag_of_an_unknown_block_tag_is_not_reported() {
        assert!(project("{% endmodal %}\n").diagnostics().is_empty());
    }

    #[test]
    fn a_load_of_a_library_that_is_not_there_is_reported() {
        assert_eq!(
            project("{% load blog_xtras %}\n").diagnostics(),
            ["unknown-template-library Error: no tag library named `blog_xtras` [blog_xtras]"]
        );
    }

    #[test]
    fn a_load_of_a_library_that_is_there_is_not_reported() {
        assert!(
            project("{% load blog_extras static humanize %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_tag_nothing_registers_is_reported() {
        assert_eq!(
            project("{% iff book %}\n").diagnostics(),
            ["unknown-template-tag Error: no template tag named `iff` [iff]"]
        );
    }

    #[test]
    fn a_branch_of_a_builtin_block_is_not_reported_as_a_tag() {
        assert!(
            project(
                "{% if book %}a{% else %}b{% endif %}{% for x in y %}a{% empty %}b{% endfor %}"
            )
            .diagnostics()
            .is_empty()
        );
    }

    #[test]
    fn a_tag_written_inside_a_block_tag_nobody_knows_is_not_reported() {
        // whatever `{% modal %}` parses between its own tags is `{% modal %}`'s
        // business, and nothing here can enumerate it — only the opening tag,
        // which is written outside any such block, is answered for
        assert_eq!(
            project("{% modal %}{% modal_header %}{% endmodal %}").diagnostics(),
            ["unknown-template-tag Error: no template tag named `modal` [modal]"]
        );
    }

    #[test]
    fn a_filter_nothing_registers_is_reported() {
        assert_eq!(
            project("{{ book.title|uppercase }}\n").diagnostics(),
            ["unknown-template-filter Error: no template filter named `uppercase` [uppercase]"]
        );
    }

    #[test]
    fn a_builtin_filter_is_not_reported() {
        assert!(
            project("{{ book.title|upper|default:'x' }}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_tag_whose_library_is_not_loaded_is_reported() {
        assert_eq!(
            project("{% static 'blog/site.css' %}\n").diagnostics(),
            ["unloaded-template-library Error: tag `static` needs `{% load static %}` [static]"]
        );
    }

    #[test]
    fn a_filter_whose_library_is_not_loaded_is_reported() {
        assert_eq!(
            project("{{ book.title|shout }}\n").diagnostics(),
            [
                "unloaded-template-library Error: filter `shout` needs `{% load blog_extras %}` \
                 [shout]"
            ]
        );
    }

    #[test]
    fn an_unloaded_library_carries_the_load_it_needs_as_a_fix() {
        let test = project("{% extends 'blog/base.html' %}\n{{ book.title|shout }}\n");
        let diagnostics = crate::django_template::django_template_diagnostics(&test.db, test.file);

        let fix = diagnostics[0].fix().expect("a fix");
        let edit = fix.edits().first().expect("an edit");

        assert_eq!(edit.content(), Some("\n{% load blog_extras %}"));
        assert_eq!(
            u32::from(edit.start()),
            30,
            "the load goes below the `{{% extends %}}`, which has to stay first"
        );
    }

    #[test]
    fn a_loaded_library_is_not_reported() {
        assert!(
            project(
                "{% load blog_extras static %}{% static 'blog/site.css' %}{{ book.title|shout }}"
            )
            .diagnostics()
            .is_empty()
        );
    }

    #[test]
    fn a_library_the_settings_load_into_every_template_needs_no_load() {
        // this is the same template as above with the `{% load %}` taken away, and
        // it is correct because `OPTIONS['builtins']` says so
        let test = TemplateTest::with_site_packages(
            &[
                (
                    "manage.py",
                    "
                    import os

                    os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')
                    ",
                ),
                ("project/__init__.py", ""),
                (
                    "project/settings.py",
                    "
                    INSTALLED_APPS = []

                    TEMPLATES = [
                        {
                            'BACKEND': 'django.template.backends.django.DjangoTemplates',
                            'APP_DIRS': True,
                            'OPTIONS': {'builtins': ['django.templatetags.static']},
                        }
                    ]
                    ",
                ),
                ("blog/__init__.py", ""),
                (
                    "blog/templates/blog/post.html",
                    "{% static 'blog/site.css' %}",
                ),
            ],
            &[
                ("django/__init__.py", ""),
                ("django/templatetags/__init__.py", ""),
                (
                    "django/templatetags/static.py",
                    "
                    register = Library()

                    @register.simple_tag
                    def static(path):
                        return path
                    ",
                ),
            ],
        );

        assert!(test.diagnostics().is_empty());
    }

    #[test]
    fn an_extends_of_a_template_that_is_not_there_is_reported() {
        assert_eq!(
            project("{% extends 'blog/bass.html' %}\n").diagnostics(),
            ["unresolved-template Error: no template named `blog/bass.html` [blog/bass.html]"]
        );
    }

    #[test]
    fn an_include_of_a_template_that_is_not_there_is_reported() {
        assert_eq!(
            project("{% include 'blog/card.html' %}\n").diagnostics(),
            ["unresolved-template Error: no template named `blog/card.html` [blog/card.html]"]
        );
    }

    #[test]
    fn a_reference_to_a_template_that_is_there_is_not_reported() {
        assert!(
            project("{% extends 'blog/base.html' %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_static_file_that_is_not_there_is_reported() {
        assert_eq!(
            project("{% load static %}{% static 'blog/sight.css' %}\n").diagnostics(),
            [
                "unresolved-static-file Warning: no static file named `blog/sight.css` \
                 [blog/sight.css]"
            ]
        );
    }

    #[test]
    fn a_static_file_that_is_there_is_not_reported() {
        assert!(
            project("{% load static %}{% static 'blog/site.css' %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_static_file_in_a_directory_the_source_tree_has_nothing_in_is_not_reported() {
        // `bundles/` is what a build writes into `static/`, and a source tree
        // cannot answer for a file that isn't in it yet
        assert!(
            project("{% load static %}{% static 'bundles/app.js' %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_url_naming_a_route_that_is_not_there_is_reported() {
        assert_eq!(
            project("{% url 'blog:missing' %}\n").diagnostics(),
            ["unresolved-route Error: no route named `blog:missing` [blog:missing]"]
        );
    }

    #[test]
    fn a_url_naming_a_route_that_is_there_is_not_reported() {
        assert!(
            project("{% url 'blog:index' %}{% url 'blog:detail' 1 %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_url_missing_an_argument_is_reported() {
        assert_eq!(
            project("{% url 'blog:detail' %}\n").diagnostics(),
            [
                "invalid-route-arguments Error: `blog:detail` takes 1 argument, not 0 \
                 [{% url 'blog:detail' %}]"
            ]
        );
    }

    #[test]
    fn a_url_with_an_argument_the_route_does_not_name_is_reported() {
        assert_eq!(
            project("{% url 'blog:detail' slug='x' %}\n").diagnostics(),
            [
                "invalid-route-arguments Error: `blog:detail` takes no argument named `slug` \
                 [{% url 'blog:detail' slug='x' %}]"
            ]
        );
    }

    #[test]
    fn a_url_whose_literal_the_converter_would_reject_is_reported() {
        assert_eq!(
            project("{% url 'blog:detail' pk='abc' %}\n").diagnostics(),
            [
                "invalid-route-arguments Error: `blog:detail` takes `pk` through `int`, which \
                 `abc` is not [{% url 'blog:detail' pk='abc' %}]"
            ]
        );
    }

    #[test]
    fn a_url_whose_arguments_the_route_takes_is_not_reported() {
        assert!(
            project(
                "{% url 'blog:detail' pk=1 %}{% url 'blog:paged' slug='a' page=2 %}\
                 {% url 'blog:paged' 'a' 2 %}{% url 'blog:detail' book.pk %}\n"
            )
            .diagnostics()
            .is_empty()
        );
    }

    /// the message every converter gives a literal it would refuse
    ///
    /// django's converters are regexes, and `reverse()` raises `NoReverseMatch`
    /// for an argument that does not match one, so each of these is wrong before
    /// the template is ever rendered.
    #[test]
    fn a_literal_no_converter_would_match_is_reported() {
        let rejected = [
            (
                "blog:detail",
                "pk='abc'",
                "`pk` through `int`, which `abc` is not",
            ),
            (
                "blog:detail",
                "pk='-1'",
                "`pk` through `int`, which `-1` is not",
            ),
            (
                "blog:titled",
                "title='a/b'",
                "`title` through `str`, which `a/b` is not",
            ),
            (
                "blog:paged",
                "slug='a b' page=2",
                "`slug` through `slug`, which `a b` is not",
            ),
            (
                "blog:keyed",
                "key='nope'",
                "`key` through `uuid`, which `nope` is not",
            ),
            (
                "blog:keyed",
                "key='123E4567-E89B-12D3-A456-426614174000'",
                "`key` through `uuid`, which `123E4567-E89B-12D3-A456-426614174000` is not",
            ),
            (
                "blog:edit",
                "rest=''",
                "`rest` through `path`, which `` is not",
            ),
        ];

        for (route, arguments, complaint) in rejected {
            let template = format!("{{% url '{route}' {arguments} %}}\n");
            assert_eq!(
                project(&template).diagnostics(),
                [format!(
                    "invalid-route-arguments Error: `{route}` takes {complaint} \
                     [{}]",
                    template.trim_end()
                )],
                "{template}"
            );
        }
    }

    /// the same converters given a literal they do match
    #[test]
    fn a_literal_its_converter_matches_is_not_reported() {
        let accepted = [
            ("blog:detail", "pk=12"),
            ("blog:detail", "pk='12'"),
            ("blog:titled", "title='a b'"),
            ("blog:paged", "slug='a-b_1' page=2"),
            ("blog:keyed", "key='123e4567-e89b-12d3-a456-426614174000'"),
            ("blog:edit", "rest='a/b/c'"),
        ];

        for (route, arguments) in accepted {
            let template = format!("{{% url '{route}' {arguments} %}}\n");
            assert_eq!(
                project(&template).diagnostics(),
                Vec::<String>::new(),
                "{template}"
            );
        }
    }

    #[test]
    fn a_literal_written_against_a_regex_group_is_not_reported() {
        // a `re_path()` names its arguments but puts them through a pattern
        // rather than a converter, so there is nothing here to hold one against
        assert!(
            project("{% url 'blog:archive' year='not a year' %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_variable_argument_of_an_unknown_type_is_not_reported() {
        assert!(
            project("{% url 'blog:detail' pk=whatever %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_variable_argument_of_a_type_the_converter_takes_is_not_reported() {
        assert!(
            project("{% url 'blog:detail' pk=book.pk %}{% url 'blog:detail' book.pk %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_variable_argument_of_a_type_the_converter_would_not_take_is_not_reported() {
        // django stringifies before it matches, so a `str` may still be all
        // digits — a type alone is never enough to call an argument wrong
        assert!(
            project("{% url 'blog:detail' pk=book.title %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_block_no_ancestor_declares_is_reported() {
        assert_eq!(
            project("{% extends 'blog/base.html' %}{% block sidebar %}a{% endblock %}\n")
                .diagnostics(),
            ["unknown-template-block Warning: no ancestor template declares `sidebar` [sidebar]"]
        );
    }

    #[test]
    fn a_block_an_ancestor_declares_is_not_reported() {
        assert!(
            project("{% extends 'blog/base.html' %}{% block content %}a{% endblock %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_block_nested_inside_an_overriding_one_is_not_reported() {
        // django renders it as part of the block around it, so nothing above has
        // to declare it
        assert!(
            project(
                "{% extends 'blog/base.html' %}\
                 {% block content %}{% block inner %}a{% endblock %}{% endblock %}\n"
            )
            .diagnostics()
            .is_empty()
        );
    }

    #[test]
    fn a_block_in_a_template_that_extends_nothing_is_not_reported() {
        assert!(
            project("{% block anything %}a{% endblock %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_member_that_needs_arguments_is_reported() {
        assert_eq!(
            project("{{ book.excerpt }}\n").diagnostics(),
            ["template-member-needs-arguments Warning: `excerpt` needs arguments [excerpt]"]
        );
    }

    #[test]
    fn a_member_that_needs_no_arguments_is_not_reported() {
        assert!(
            project("{{ book.summary }}{{ book.title }}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_member_django_refuses_to_call_is_reported() {
        assert_eq!(
            project("{{ page.save }}\n").diagnostics(),
            [
                "template-member-alters-data Warning: django will not call `save` from a template [save]"
            ]
        );
    }

    #[test]
    fn an_override_of_a_member_django_refuses_to_call_is_reported() {
        assert_eq!(
            project("{{ page.delete }}\n").diagnostics(),
            [
                "template-member-alters-data Warning: django will not call `delete` from a template [delete]"
            ]
        );
    }

    #[test]
    fn a_member_of_the_projects_own_class_is_not_reported() {
        assert!(project("{{ book.save }}\n").diagnostics().is_empty());
    }

    #[test]
    fn a_model_method_django_has_no_equivalent_of_is_not_reported() {
        assert!(project("{{ page.update }}\n").diagnostics().is_empty());
    }

    #[test]
    fn a_model_member_django_calls_is_not_reported() {
        assert!(
            project("{{ page.number }}{{ page.refresh_from_db }}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_path_continuing_through_a_refused_member_is_reported_once() {
        assert_eq!(
            project("{{ page.save.anything }}\n").diagnostics(),
            [
                "template-member-alters-data Warning: django will not call `save` from a template [save]"
            ]
        );
    }

    #[test]
    fn a_suppression_on_the_same_line_silences_the_line() {
        assert!(
            project("{% iff book %} {# ty: ignore #}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_suppression_on_its_own_line_silences_the_line_below_it() {
        assert!(
            project("{# ty: ignore #}\n{% iff book %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_suppression_naming_rules_silences_only_those() {
        assert_eq!(
            project("{# ty: ignore[unknown-template-filter] #}\n{% iff book %}\n").diagnostics(),
            [
                "unused-ignore-comment Warning: unused `ty: ignore` directive [{# ty: ignore[unknown-template-filter] #}]",
                "unknown-template-tag Error: no template tag named `iff` [iff]"
            ],
            "a rule the comment doesn't name is still reported, and the one it does name went unused"
        );
        assert!(
            project("{# ty: ignore[unknown-template-tag] #}\n{% iff book %}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_suppression_with_something_beside_it_covers_only_its_own_line() {
        assert_eq!(
            project("a {# ty: ignore #}\n{% iff book %}\n").diagnostics(),
            [
                "unused-ignore-comment Warning: unused blanket `ty: ignore` directive [{# ty: ignore #}]",
                "unknown-template-tag Error: no template tag named `iff` [iff]"
            ]
        );
    }

    #[test]
    fn a_suppression_that_silences_nothing_is_reported() {
        assert_eq!(
            project("{# ty: ignore[unknown-template-tag] #}\n<p>hello</p>\n").diagnostics(),
            [
                "unused-ignore-comment Warning: unused `ty: ignore` directive [{# ty: ignore[unknown-template-tag] #}]"
            ]
        );
    }

    #[test]
    fn a_blanket_suppression_that_silences_nothing_is_reported() {
        assert_eq!(
            project("{# ty: ignore #}\n<p>hello</p>\n").diagnostics(),
            [
                "unused-ignore-comment Warning: unused blanket `ty: ignore` directive [{# ty: ignore #}]"
            ]
        );
    }

    #[test]
    fn a_suppression_that_silences_something_is_not_reported() {
        assert!(
            project("{% iff book %} {# ty: ignore[unknown-template-tag] #}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn only_the_codes_of_a_suppression_that_went_unused_are_reported() {
        assert_eq!(
            project("{% iff book %} {# ty: ignore[unknown-template-tag, unresolved-route] #}\n")
                .diagnostics(),
            [
                "unused-ignore-comment Warning: unused `ty: ignore` directive: `unresolved-route` [unresolved-route]"
            ],
            "the code that did the silencing is left alone"
        );
    }

    #[test]
    fn a_suppression_naming_a_rule_no_template_check_produces_is_left_alone() {
        // nothing here looked for `division-by-zero`, so nothing here can say the
        // comment went unused
        assert!(
            project("{# ty: ignore[division-by-zero] #}\n<p>hello</p>\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn an_unused_suppression_is_itself_suppressible() {
        assert!(
            project(
                "<p>hello</p> {# ty: ignore[unknown-template-tag] #} {# ty: ignore[unused-ignore-comment] #}\n"
            )
            .diagnostics()
            .is_empty()
        );
    }

    #[test]
    fn a_suppression_for_the_unused_rule_cannot_silence_its_own_report() {
        assert_eq!(
            project("<p>hello</p> {# ty: ignore[unused-ignore-comment] #}\n").diagnostics(),
            [
                "unused-ignore-comment Warning: unused `ty: ignore` directive [{# ty: ignore[unused-ignore-comment] #}]"
            ]
        );
    }

    #[test]
    fn a_blanket_suppression_does_not_silence_its_own_unused_report() {
        assert_eq!(
            project("<p>hello</p> {# ty: ignore #}\n").diagnostics(),
            [
                "unused-ignore-comment Warning: unused blanket `ty: ignore` directive [{# ty: ignore #}]"
            ]
        );
    }

    /// the template as every reported fix would leave it
    fn fixed(template: &str) -> String {
        let test = project(template);
        let source = ruff_db::source::source_text(&test.db, test.file);
        let mut fixed = source.to_string();

        let diagnostics = crate::django_template::django_template_diagnostics(&test.db, test.file);
        let mut edits: Vec<_> = diagnostics
            .iter()
            .filter_map(ruff_db::diagnostic::Diagnostic::fix)
            .flat_map(ruff_diagnostics::Fix::edits)
            .collect();
        // back to front, so that an earlier edit's offsets still hold
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.start()));

        for edit in edits {
            fixed.replace_range(
                usize::from(edit.start())..usize::from(edit.end()),
                edit.content().unwrap_or_default(),
            );
        }

        fixed
    }

    #[test]
    fn the_fix_takes_out_what_went_unused() {
        assert_eq!(
            fixed("{# ty: ignore[unknown-template-tag] #}\n<p>hello</p>\n"),
            "<p>hello</p>\n",
            "a comment with nothing else on its line takes the line with it"
        );
        assert_eq!(fixed("<p>hello</p> {# ty: ignore #}\n"), "<p>hello</p>\n");
        assert_eq!(
            fixed("{{ x|nope }} {# ty: ignore[unresolved-route, unknown-template-filter] #}\n"),
            "{{ x|nope }} {# ty: ignore[unknown-template-filter] #}\n",
            "only the code that went unused, and the comma after it"
        );
        assert_eq!(
            fixed("{{ x|nope }} {# ty: ignore[unknown-template-filter, unresolved-route] #}\n"),
            "{{ x|nope }} {# ty: ignore[unknown-template-filter] #}\n",
            "the last code carries the comma before it instead"
        );
    }

    #[test]
    fn a_code_beside_the_unused_rule_silences_the_whole_comment() {
        // what a python file does for `# ty: ignore[division-by-zero,
        // unused-ignore-comment]`: the second code silences the first's report,
        // and is used up doing it
        assert!(
            project("<p>hello</p> {# ty: ignore[unknown-template-tag, unused-ignore-comment] #}\n")
                .diagnostics()
                .is_empty()
        );
    }

    #[test]
    fn a_suppression_for_a_rule_configuration_turned_off_is_reported() {
        // the same as a python file: the check never runs, so the comment never
        // silences anything, so it is unused. see the `ty: ignore` suppression
        // tests under `crates/ty_python_semantic/resources/mdtest/suppressions`
        let test = project_with_rules(
            "{% iff book %} {# ty: ignore[unknown-template-tag] #}\n",
            &[("unknown-template-tag", Level::Ignore)],
        );

        assert_eq!(
            test.diagnostics(),
            [
                "unused-ignore-comment Warning: unused `ty: ignore` directive [{# ty: ignore[unknown-template-tag] #}]"
            ]
        );
    }

    #[test]
    fn nothing_is_reported_where_the_unused_rule_is_turned_off() {
        let test = project_with_rules(
            "<p>hello</p> {# ty: ignore[unknown-template-tag] #}\n",
            &[("unused-ignore-comment", Level::Ignore)],
        );

        assert!(test.diagnostics().is_empty());
    }

    #[test]
    fn a_suppression_is_not_reported_unused_where_a_check_could_not_answer() {
        // no `manage.py`, so no check decided anything about this file — see
        // `a_project_whose_settings_cannot_be_read_reports_nothing_it_would_have_to_guess`
        let test = TemplateTest::new(&[
            ("blog/__init__.py", ""),
            (
                "blog/templates/blog/post.html",
                "{# ty: ignore[unknown-template-tag] #}\n{# ty: ignore #}\n",
            ),
        ]);

        assert!(test.diagnostics().is_empty());
    }

    #[test]
    fn a_project_whose_settings_cannot_be_read_reports_nothing_it_would_have_to_guess() {
        // no `manage.py`, so no `INSTALLED_APPS` — and without those there is no
        // saying what a tag library, a template or a static file even is
        let test = TemplateTest::new(&[
            ("blog/__init__.py", ""),
            (
                "blog/templates/blog/post.html",
                "{% load nope %}{% extends 'blog/nope.html' %}{% iff x %}{{ x|nope }}\n",
            ),
        ]);

        assert!(test.diagnostics().is_empty());
    }

    #[test]
    fn a_template_an_engines_own_loaders_serve_is_not_paired() {
        // the loader may rewrite the file before django compiles it, so the text
        // here says nothing about which blocks django finds open or closed
        let test = TemplateTest::with_site_packages(
            &[
                (
                    "manage.py",
                    "
                    import os

                    os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')
                    ",
                ),
                ("project/__init__.py", ""),
                (
                    "project/settings.py",
                    "
                    INSTALLED_APPS = ['blog']

                    TEMPLATES = [{'BACKEND': 'django.template.backends.django.DjangoTemplates', 'OPTIONS': {'loaders': ['project.loaders.Loader']}}]
                    ",
                ),
                ("blog/__init__.py", ""),
                (
                    "blog/templates/blog/post.html",
                    "{% block a %}{% endblock z %}{% endwith %}{% if x %}\n",
                ),
            ],
            &[("django/__init__.py", "")],
        );

        assert!(test.diagnostics().is_empty());
    }

    #[test]
    fn a_template_of_a_project_whose_settings_cannot_be_read_is_not_paired() {
        // no `manage.py`, so nothing says how a template is loaded
        let test = TemplateTest::with_site_packages(
            &[
                ("blog/__init__.py", ""),
                ("blog/templates/blog/post.html", "{% endwith %}{% if x %}\n"),
            ],
            &[("django/__init__.py", "")],
        );

        assert!(test.diagnostics().is_empty());
    }

    #[test]
    fn a_project_whose_url_tree_cannot_be_walked_reports_no_route() {
        // `ROOT_URLCONF` names a module nothing can reach, so every name it holds
        // is a name that would be reported missing
        let test = TemplateTest::new(&[
            (
                "manage.py",
                "
                import os

                os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')
                ",
            ),
            ("project/__init__.py", ""),
            (
                "project/settings.py",
                "
                INSTALLED_APPS = ['blog']

                TEMPLATES = [{'BACKEND': 'django.template.backends.django.DjangoTemplates', 'APP_DIRS': True}]

                ROOT_URLCONF = 'project.urls'
                ",
            ),
            (
                "project/urls.py",
                "
                from django.urls import include, path

                urlpatterns = [path('blog/', include('nowhere.urls'))]
                ",
            ),
            ("blog/__init__.py", ""),
            ("blog/templates/blog/post.html", "{% url 'anything' %}\n"),
        ]);

        assert!(test.diagnostics().is_empty());
    }

    /// a project whose django can be read all the way down to its implicit
    /// builtins
    ///
    /// what that django registers is deliberately not what the builtin table
    /// says — see [`DJANGO_BUILTINS`] — which is the whole point: the table is a
    /// fallback for a django nothing can read, not a claim about this one.
    fn with_djangos_own_builtins(template: &str) -> TemplateTest {
        TemplateTest::with_site_packages(
            &[
                (
                    "manage.py",
                    "
                    import os

                    os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')
                    ",
                ),
                ("project/__init__.py", ""),
                (
                    "project/settings.py",
                    "
                    INSTALLED_APPS = ['app']

                    TEMPLATES = [{'BACKEND': 'django.template.backends.django.DjangoTemplates', 'DIRS': [], 'APP_DIRS': True, 'OPTIONS': {}}]
                    ",
                ),
                ("app/__init__.py", ""),
                ("app/templates/app/page.html", template),
            ],
            DJANGO_BUILTINS,
        )
    }

    #[test]
    fn a_tag_this_django_registers_that_the_table_never_heard_of_is_not_reported() {
        assert_eq!(
            with_djangos_own_builtins("{% squish %}{{ x|shorten:2 }}").diagnostics(),
            Vec::<String>::new(),
            "django registers them, so they are there whatever the table knows"
        );
    }

    #[test]
    fn a_name_the_table_has_that_this_django_does_not_register_is_reported() {
        assert_eq!(
            with_djangos_own_builtins("{% lorem %}").diagnostics(),
            ["unknown-template-tag Error: no template tag named `lorem` [{% lorem %}]"]
        );
        assert_eq!(
            with_djangos_own_builtins("{{ x|slugify }}").diagnostics(),
            ["unknown-template-filter Error: no template filter named `slugify` [slugify]"]
        );
    }

    #[test]
    fn the_table_answers_in_full_where_django_cannot_be_read() {
        // this project's mock django stops at `django.templatetags`, so nothing of
        // what django itself registers was read and the table is all there is
        assert_eq!(
            project("{% lorem %}{{ book.title|slugify }}").diagnostics(),
            Vec::<String>::new()
        );
    }

    // ---- a template django refuses to compile ---------------------------------

    /// a django that registers its tags and filters the way the real one does,
    /// for the checks that read each of them from where it is registered
    const COMPILING_DJANGO: &[(&str, &str)] = &[
        ("django/__init__.py", ""),
        (
            "django/template/__init__.py",
            "from django.template.library import Library",
        ),
        ("django/template/library.py", "class Library: ..."),
        (
            "django/template/defaulttags.py",
            "
            from django.template.library import Library

            register = Library()

            class TemplateTagNode:
                mapping = {'openblock': '{%', 'closeblock': '%}'}

            @register.tag
            def autoescape(parser, token): ...

            @register.tag
            def comment(parser, token): ...

            @register.tag
            def cycle(parser, token): ...

            @register.tag('filter')
            def do_filter(parser, token): ...

            @register.tag
            def firstof(parser, token): ...

            @register.tag('for')
            def do_for(parser, token): ...

            @register.tag('if')
            def do_if(parser, token): ...

            @register.tag
            def ifchanged(parser, token): ...

            @register.tag
            def load(parser, token): ...

            @register.tag
            def lorem(parser, token): ...

            @register.tag
            def now(parser, token): ...

            @register.tag(name='partialdef')
            def partialdef_func(parser, token): ...

            @register.tag
            def regroup(parser, token): ...

            @register.tag
            def resetcycle(parser, token): ...

            @register.tag
            def templatetag(parser, token): ...

            @register.tag
            def url(parser, token): ...

            @register.tag
            def verbatim(parser, token): ...

            @register.tag
            def widthratio(parser, token): ...

            @register.tag('with')
            def do_with(parser, token): ...
            ",
        ),
        (
            "django/template/defaultfilters.py",
            "
            from django.template.library import Library

            register = Library()

            def stringfilter(func): ...

            @register.filter(is_safe=True)
            @stringfilter
            def upper(value): ...

            @register.filter(is_safe=False)
            def default(value, arg): ...

            @register.filter(is_safe=True)
            def floatformat(text, arg=-1): ...

            @register.filter('escape')
            @stringfilter
            def escape_filter(value): ...
            ",
        ),
        (
            "django/template/loader_tags.py",
            "
            from django.template.library import Library

            register = Library()

            @register.tag('block')
            def do_block(parser, token): ...

            @register.tag('extends')
            def do_extends(parser, token): ...

            @register.tag('include')
            def do_include(parser, token): ...
            ",
        ),
        ("django/templatetags/__init__.py", ""),
        (
            "django/templatetags/i18n.py",
            "
            from django.template.library import Library

            register = Library()

            @register.tag('get_current_language')
            def do_get_current_language(parser, token): ...

            @register.tag('translate')
            @register.tag('trans')
            def do_translate(parser, token): ...

            @register.tag('blocktranslate')
            @register.tag('blocktrans')
            def do_block_translate(parser, token): ...

            @register.tag
            def language(parser, token): ...
            ",
        ),
        (
            "django/templatetags/static.py",
            "
            from django.template.library import Library

            register = Library()

            @register.tag('static')
            def do_static(parser, token): ...
            ",
        ),
        (
            "django/templatetags/l10n.py",
            "
            from django.template.library import Library

            register = Library()

            @register.tag('localize')
            def localize_tag(parser, token): ...
            ",
        ),
        (
            "django/templatetags/tz.py",
            "
            from django.template.library import Library

            register = Library()

            @register.tag('localtime')
            def localtime_tag(parser, token): ...

            @register.tag('timezone')
            def timezone_tag(parser, token): ...

            @register.tag('get_current_timezone')
            def get_current_timezone_tag(parser, token): ...
            ",
        ),
        (
            "django/templatetags/cache.py",
            "
            from django.template.library import Library

            register = Library()

            @register.tag('cache')
            def do_cache(parser, token): ...
            ",
        ),
    ];

    const DJANGO_ENGINE: &str = "
        INSTALLED_APPS = ['shop']

        TEMPLATES = [{
            'BACKEND': 'django.template.backends.django.DjangoTemplates',
            'DIRS': [],
            'APP_DIRS': True,
            'OPTIONS': {},
        }]
        ";

    /// a project whose one engine is django's, and `template` in the app it loads from
    fn compiled(template: &str) -> TemplateTest {
        compiled_at(DJANGO_ENGINE, "shop/templates/shop/page.html", template)
    }

    fn compiled_at(settings: &str, path: &str, template: &str) -> TemplateTest {
        compiled_among(settings, &[], &[], path, template)
    }

    /// [`compiled_at`], with `sources` beside the project's own modules and `installed` beside
    /// django
    fn compiled_among(
        settings: &str,
        sources: &[(&str, &str)],
        installed: &[(&str, &str)],
        path: &str,
        template: &str,
    ) -> TemplateTest {
        let mut project = vec![
            (
                "manage.py",
                "
                    import os

                    os.environ.setdefault('DJANGO_SETTINGS_MODULE', 'project.settings')
                    ",
            ),
            ("project/__init__.py", ""),
            ("project/settings.py", settings),
            ("shop/__init__.py", ""),
            ("shop/templatetags/__init__.py", ""),
            (
                "shop/templatetags/shop_tags.py",
                "
                    from django import template

                    register = template.Library()

                    @register.filter
                    def price(value, currency='eur'): ...

                    @register.filter
                    def plain(value): ...

                    @register.filter('wrapped')
                    @cached
                    def wrapped(value): ...

                    @register.tag
                    def swallow(parser, token): ...
                    ",
            ),
            (
                "shop/templatetags/cards.py",
                "
                    from django import template

                    register = template.Library()

                    @register.simple_tag
                    def greet(name, punctuation='!'): ...

                    @register.simple_tag(takes_context=True)
                    def badge(context, label, *labels, size=1, **options): ...

                    @register.simple_tag
                    def stamp(*, ink): ...

                    @register.inclusion_tag('shop/base.html')
                    def card(title): ...

                    @register.simple_block_tag
                    def panel(content, title): ...

                    @register.simple_tag(name='cached')
                    @cached
                    def cached_greet(name): ...

                    @register.simple_tag(takes_context=True)
                    def broken(label): ...
                    ",
            ),
            (
                "shop/templatetags/odd.py",
                "
                    from django import template

                    register = template.Library()

                    for name in ['a', 'b']:
                        register.filter(name, lambda value: value)
                    ",
            ),
            (
                "shop/templatetags/twice.py",
                "
                    from django import template

                    def echo(value): ...

                    other = template.Library()
                    other.filter('elsewhere', echo)

                    register = template.Library()
                    register.filter('first', echo)

                    register = template.Library()
                    register.filter('second', echo)
                    ",
            ),
            (
                "shop/templatetags/replaced.py",
                "
                    from django import template

                    register = template.Library()

                    def shout(value): ...

                    def pair(value, arg): ...

                    register.filter('dup', pair)
                    register.filter('dup', shout)

                    register.filter('later', shout)

                    def register_later():
                        register.filter('later', pair)

                    register.filter('maybe', shout)
                    DEBUG = True
                    DEBUG and register.filter('maybe', pair)

                    @register.simple_tag(name='swap')
                    def swap_first(a): ...

                    @register.inclusion_tag('shop/card.html', name='swap')
                    def swap_last(): ...

                    def compile_any(parser, token): ...

                    register.tag('recompiled', compile_any)

                    @register.simple_tag(name='recompiled')
                    def recompiled_last(): ...

                    @register.simple_block_tag(name='unboxed')
                    def unboxed_first(content): ...

                    @register.simple_tag(name='unboxed')
                    def unboxed_last(): ...

                    @register.simple_tag(name='later_tag')
                    def later_tag_first(): ...

                    def register_tag_later():
                        @register.simple_tag(name='later_tag')
                        def later_tag_last(a): ...
                    ",
            ),
            (
                "shop/templatetags/aliased.py",
                "
                    from django import template

                    def pair(value, arg): ...

                    register = template.Library()
                    lib = register

                    @lib.filter
                    def shout(value): ...

                    lib.filter('pair', pair)
                    ",
            ),
            (
                "shop/templatetags/made_as.py",
                "
                    from django import template

                    def loud(value): ...

                    lib = template.Library()
                    register = lib
                    register.filter('loud', loud)
                    lib.filter('louder', loud)
                    ",
            ),
            (
                "shop/templatetags/rebound.py",
                "
                    from django import template

                    def shout(value): ...

                    register = template.Library()
                    lib = register
                    lib.filter('shout', shout)
                    lib = template.Library()
                    ",
            ),
            (
                "shop/templatetags/too_soon.py",
                "
                    from django import template

                    def shout(value): ...

                    lib = template.Library()
                    register.filter('shout', shout)
                    register = lib
                    ",
            ),
            (
                "shop/templatetags/set_up.py",
                "
                    from django import template

                    def shout(value): ...

                    def set_up():
                        register.filter('later', shout)

                    register = template.Library()
                    set_up()
                    ",
            ),
            (
                "shop/templatetags/named.py",
                "
                    from django import template

                    register = template.Library()

                    def loud(value): ...

                    register.filter(loud.__name__, loud)
                    register.filter('unkept')
                    ",
            ),
            (
                "shop/templatetags/calls.py",
                "
                    from django import template

                    register = template.Library()

                    def shout(value): ...

                    def pair(value, arg): ...

                    def do_called(parser, token): ...

                    def greet(name): ...

                    def boxed(content): ...

                    def card(title): ...

                    register.filter('shout', shout)
                    register.filter(pair)
                    register.filter(name='kw', filter_func=shout)
                    register.filter('lam', lambda value, arg=1: value)
                    register.filter_function(greet)
                    register.tag('called', do_called)
                    register.simple_tag(greet, name='hi')
                    register.simple_tag(name='later')(greet)
                    register.inclusion_tag('shop/base.html')(card)
                    register.simple_block_tag(boxed, name='boxx')
                    register.simple_block_tag(end_name='stop')(boxed)
                    ",
            ),
            (
                "shop/templates/shop/base.html",
                "{% block a %}{% endblock %}",
            ),
        ];
        project.extend_from_slice(sources);
        project.push((path, template));
        let mut django = COMPILING_DJANGO.to_vec();
        django.extend_from_slice(installed);
        TemplateTest::with_site_packages(&project, &django)
    }

    #[test]
    fn an_endblock_naming_another_block_is_reported() {
        assert_eq!(
            compiled("{% block a %}x{% endblock b %}").diagnostics(),
            [
                "unmatched-template-close Error: this closes nothing: the block open here is `a` \
                 [{% endblock b %}]"
            ]
        );
    }

    #[test]
    fn an_endblock_naming_its_own_block_is_not_reported() {
        assert_eq!(
            compiled("{% block a %}x{% endblock a %}{% block b %}y{% endblock %}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_block_name_used_twice_is_reported() {
        assert_eq!(
            compiled("{% block a %}x{% endblock %}{% block a %}y{% endblock %}").diagnostics(),
            ["duplicate-template-block Error: block `a` is defined more than once [{% block a %}]"]
        );
        // a block inside another is the template's all the same
        assert_eq!(
            compiled(
                "{% block b %}{% block a %}{% block b %}{% endblock %}{% endblock %}{% endblock %}"
            )
            .diagnostics(),
            ["duplicate-template-block Error: block `b` is defined more than once [{% block b %}]"]
        );
    }

    #[test]
    fn a_block_without_one_name_is_reported() {
        assert_eq!(
            compiled("{% block %}x{% endblock %}{% block a b %}y{% endblock %}").diagnostics(),
            [
                "invalid-template-tag-arguments Error: `block` takes one argument, its name \
                 [{% block %}]",
                "invalid-template-tag-arguments Error: `block` takes one argument, its name \
                 [{% block a b %}]",
            ]
        );
    }

    #[test]
    fn an_extends_after_another_tag_is_reported() {
        assert_eq!(
            compiled("{% load i18n %}{% extends 'shop/base.html' %}").diagnostics(),
            [
                "misplaced-template-tag Error: `extends` must be the first tag of the template \
                 [{% extends 'shop/base.html' %}]"
            ]
        );
        assert_eq!(
            compiled("{{ title }}{% extends 'shop/base.html' %}").diagnostics(),
            [
                "misplaced-template-tag Error: `extends` must be the first tag of the template \
                 [{% extends 'shop/base.html' %}]"
            ]
        );
    }

    #[test]
    fn an_extends_after_text_and_a_comment_is_not_reported() {
        assert_eq!(
            compiled(
                "<!-- top -->{# note #}\n{% extends 'shop/base.html' %}{% block a %}{% endblock %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_second_extends_and_one_inside_a_tag_are_reported() {
        assert_eq!(
            compiled("{% extends 'shop/base.html' %}{% extends 'shop/base.html' %}").diagnostics(),
            [
                "misplaced-template-tag Error: a template can have only one `extends` \
                 [{% extends 'shop/base.html' %}]"
            ]
        );
        assert_eq!(
            compiled("{% block a %}{% extends 'shop/base.html' %}{% endblock %}").diagnostics(),
            [
                "misplaced-template-tag Error: `extends` cannot be inside another tag \
                 [{% extends 'shop/base.html' %}]"
            ]
        );
    }

    #[test]
    fn an_extends_without_one_template_is_reported() {
        assert_eq!(
            compiled("{% extends %}").diagnostics(),
            [
                "invalid-template-tag-arguments Error: `extends` takes one argument, the \
                 template to extend [{% extends %}]"
            ]
        );
    }

    #[test]
    fn a_template_of_another_engine_is_not_compiled() {
        let jinja = "
            INSTALLED_APPS = ['shop']

            TEMPLATES = [{
                'BACKEND': 'django.template.backends.jinja2.Jinja2',
                'DIRS': [],
                'APP_DIRS': True,
            }]
            ";
        assert_eq!(
            compiled_at(
                jinja,
                "shop/jinja2/shop/page.html",
                "{% block a %}x{% endblock b %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
        assert_eq!(
            compiled_at(
                jinja,
                "shop/templates/shop/page.html",
                "{% block a %}x{% endblock b %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_template_no_engine_is_seen_to_load_is_not_compiled() {
        // `notes` is no installed app, so nothing says django loads what is under it
        assert_eq!(
            compiled_at(
                DJANGO_ENGINE,
                "notes/templates/notes/page.html",
                "{% block a %}x{% endblock b %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    /// a jinja template: correct code to django's `Jinja2`, and two errors to `DjangoTemplates`
    const JINJA_TEMPLATE: &str = "{% set total = 3 %}{{ total }}";

    #[test]
    fn a_template_a_jinja2_engine_loads_is_not_checked() {
        let settings = &format!(
            "
            INSTALLED_APPS = ['shop']

            TEMPLATES = [
                {{
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'APP_DIRS': True,
                }},
                {{
                    'BACKEND': 'django.template.backends.jinja2.Jinja2',
                    'DIRS': ['{JINJA_DIRECTORY}'],
                }},
            ]
            "
        );
        assert_eq!(
            compiled_at(settings, "jinja/page.html", JINJA_TEMPLATE).diagnostics(),
            Vec::<String>::new()
        );
        // the app's `templates` directory is the django engine's alone
        assert_eq!(
            compiled_at(settings, "shop/templates/shop/page.html", JINJA_TEMPLATE).diagnostics(),
            ["unknown-template-tag Error: no template tag named `set` [set]"]
        );
    }

    #[test]
    fn a_block_is_not_checked_against_a_jinja_template_the_parent_name_finds() {
        // django looks `shop/base.html` up among its own engine's templates, the app's, and the
        // jinja one of that name that the jinja engine's directory puts first is not among them
        let settings = &format!(
            "
            INSTALLED_APPS = ['shop']

            TEMPLATES = [
                {{
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'APP_DIRS': True,
                }},
                {{
                    'BACKEND': 'django.template.backends.jinja2.Jinja2',
                    'DIRS': ['{JINJA_DIRECTORY}'],
                }},
            ]
            "
        );
        assert_eq!(
            compiled_among(
                settings,
                &[
                    (
                        "shop/templates/shop/base.html",
                        "{% block content %}{% endblock %}"
                    ),
                    ("jinja/shop/base.html", "{% block other %}{% endblock %}"),
                ],
                &[],
                "shop/templates/shop/page.html",
                "{% extends 'shop/base.html' %}{% block content %}x{% endblock %}",
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_template_in_a_directory_both_engines_load_from_is_not_checked() {
        let settings = "
            INSTALLED_APPS = ['shop']

            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': ['/src/shared'],
                    'APP_DIRS': True,
                },
                {
                    'BACKEND': 'django.template.backends.jinja2.Jinja2',
                    'DIRS': ['/src/shared'],
                },
            ]
            ";
        assert_eq!(
            compiled_at(settings, "shared/page.html", JINJA_TEMPLATE).diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_backend_of_the_projects_renders_as_the_django_class_it_changes_nothing_of() {
        let settings = |backend: &str| {
            format!(
                "
                INSTALLED_APPS = ['shop']

                TEMPLATES = [
                    {{'BACKEND': 'project.backends.{backend}', 'APP_DIRS': True}},
                    {{'BACKEND': 'django.template.backends.jinja2.Jinja2', 'DIRS': ['{JINJA_DIRECTORY}']}},
                ]
                "
            )
        };
        let backends = "
            from django.template.backends.django import DjangoTemplates

            class ProjectTemplates(DjangoTemplates):
                label = 'project'

            class WrappedTemplates(DjangoTemplates):
                def get_template(self, template_name):
                    return super().get_template(template_name)
            ";
        let checked = |backend: &str| {
            let mut test = compiled_at(
                &settings(backend),
                "shop/templates/shop/page.html",
                JINJA_TEMPLATE,
            );
            test.rewrite("project/backends.py", backends);
            test.diagnostics()
        };

        assert_eq!(
            checked("ProjectTemplates"),
            ["unknown-template-tag Error: no template tag named `set` [set]"]
        );
        // a backend that loads a template its own way may load any of them, jinja's among them
        assert_eq!(checked("WrappedTemplates"), Vec::<String>::new());
    }

    #[test]
    fn a_template_is_not_checked_where_the_engines_cannot_be_read() {
        // the `deepcopy` of an engine is not read, and the copy may load any template
        let settings = "
            from copy import deepcopy

            INSTALLED_APPS = ['shop']

            base = {'BACKEND': 'django.template.backends.jinja2.Jinja2'}
            jinja = deepcopy(base)
            jinja.update(DIRS=['/src/jinja'])

            TEMPLATES = [
                jinja,
                {'BACKEND': 'django.template.backends.django.DjangoTemplates', 'APP_DIRS': True},
            ]
            ";
        assert_eq!(
            compiled_at(settings, "shop/templates/shop/page.html", JINJA_TEMPLATE).diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_template_is_checked_where_every_engine_is_djangos_whatever_their_directories() {
        // a directory out of the environment is not read, so where the engine loads from is not
        // known, but no engine of another language is there to load the file instead. django's
        // own compile isn't run where a directory can't be named, and the tag is reported by name
        let settings = |directory: &str| {
            format!(
                "
                import os

                BASE_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

                INSTALLED_APPS = ['shop']

                TEMPLATES = [
                    {{
                        'BACKEND': 'django.template.backends.django.DjangoTemplates',
                        'DIRS': [{directory}],
                        'APP_DIRS': True,
                    }},
                ]
                "
            )
        };
        assert_eq!(
            compiled_at(
                &settings("os.environ['TEMPLATE_ROOT']"),
                "templates/page.html",
                JINJA_TEMPLATE
            )
            .diagnostics(),
            ["unknown-template-tag Error: no template tag named `set` [set]"]
        );
        // a directory joined the `os.path` way is read, and holds the file
        assert_eq!(
            compiled_at(
                &settings("os.path.join(BASE_DIR, 'templates')"),
                "templates/page.html",
                JINJA_TEMPLATE
            )
            .diagnostics(),
            ["unknown-template-tag Error: no template tag named `set` [{% set total = 3 %}]"]
        );
    }

    #[test]
    fn a_template_no_engine_is_seen_to_load_beside_a_jinja2_engine_is_not_checked() {
        // where the django engine's directory is not read, and the jinja one's doesn't hold the
        // file, nothing says django loads it rather than nothing does. where it is read and
        // doesn't hold the file either, no engine loads it
        for directory in [
            "os.environ['TEMPLATE_ROOT']",
            "os.path.join(BASE_DIR, 'templates', 'django')",
        ] {
            let settings = format!(
                "
                import os

                BASE_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

                INSTALLED_APPS = ['shop']

                TEMPLATES = [
                    {{
                        'BACKEND': 'django.template.backends.django.DjangoTemplates',
                        'DIRS': [{directory}],
                    }},
                    {{'BACKEND': 'django.template.backends.jinja2.Jinja2', 'DIRS': ['/src/jinja']}},
                ]
                "
            );
            assert_eq!(
                compiled_at(&settings, "templates/page.html", JINJA_TEMPLATE).diagnostics(),
                Vec::<String>::new(),
                "{directory}"
            );
        }
    }

    #[test]
    fn a_template_is_not_checked_where_a_jinja2_engine_loads_from_a_directory_nothing_reads() {
        let settings = |directory: &str| {
            format!(
                "
                import os

                BASE_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

                INSTALLED_APPS = ['shop']

                TEMPLATES = [
                    {{'BACKEND': 'django.template.backends.jinja2.Jinja2', 'DIRS': [{directory}]}},
                    {{'BACKEND': 'django.template.backends.django.DjangoTemplates', 'APP_DIRS': True}},
                ]
                "
            )
        };
        // a directory out of the environment may be any, the app's among them
        let unread = settings("os.environ['JINJA_ROOT']");
        assert_eq!(
            compiled_at(&unread, "templates/page.html", JINJA_TEMPLATE).diagnostics(),
            Vec::<String>::new()
        );
        assert_eq!(
            compiled_at(&unread, "shop/templates/shop/page.html", JINJA_TEMPLATE).diagnostics(),
            Vec::<String>::new()
        );
        // one joined the `os.path` way is read: jinja loads `templates`, and the app's
        // `templates` is django's alone. beside a jinja engine django's own compile isn't run,
        // and the tag is reported by its name
        let joined = settings("os.path.join(BASE_DIR, 'templates')");
        assert_eq!(
            compiled_at(&joined, "templates/page.html", JINJA_TEMPLATE).diagnostics(),
            Vec::<String>::new()
        );
        assert_eq!(
            compiled_at(&joined, "shop/templates/shop/page.html", JINJA_TEMPLATE).diagnostics(),
            ["unknown-template-tag Error: no template tag named `set` [set]"]
        );
    }

    /// the engine every test of a setting bound more than once runs: django's own, loading the
    /// apps' `templates` directories
    const APP_DIRS_ENGINE: &str = "TEMPLATES = [{'BACKEND': 'django.template.backends.django.DjangoTemplates', 'APP_DIRS': True}]";

    /// what django reports in [`JINJA_TEMPLATE`] once it compiles it
    const SET_REPORTED: &str =
        "unknown-template-tag Error: no template tag named `set` [{% set total = 3 %}]";

    #[test]
    fn a_setting_assigned_twice_holds_what_was_assigned_last() {
        for apps in [
            "INSTALLED_APPS = ['shop']\nINSTALLED_APPS = ['shop']",
            "INSTALLED_APPS = ['nothing']\nINSTALLED_APPS = ['shop']",
        ] {
            let settings = format!("{apps}\n{APP_DIRS_ENGINE}\n");
            assert_eq!(
                compiled_at(&settings, "shop/templates/shop/page.html", JINJA_TEMPLATE)
                    .diagnostics(),
                [SET_REPORTED],
                "{apps}"
            );
        }
    }

    #[test]
    fn engines_assigned_twice_are_the_ones_assigned_last() {
        let jinja =
            "TEMPLATES = [{'BACKEND': 'django.template.backends.jinja2.Jinja2', 'APP_DIRS': True}]";
        let settings = format!("INSTALLED_APPS = ['shop']\n{jinja}\n{APP_DIRS_ENGINE}\n");
        assert_eq!(
            compiled_at(&settings, "shop/templates/shop/page.html", JINJA_TEMPLATE).diagnostics(),
            [SET_REPORTED]
        );
    }

    #[test]
    fn engines_that_each_name_builtins_are_read_in_full() {
        let settings = "
            INSTALLED_APPS = ['shop']

            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'NAME': 'first',
                    'APP_DIRS': True,
                    'OPTIONS': {'builtins': ['shop.templatetags.shop_tags']},
                },
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'NAME': 'second',
                    'OPTIONS': {'builtins': ['shop.templatetags.shop_tags']},
                },
            ]
            ";
        assert_eq!(
            compiled_at(settings, "shop/templates/shop/page.html", JINJA_TEMPLATE).diagnostics(),
            [SET_REPORTED]
        );
    }

    #[test]
    fn a_settings_module_reads_what_it_star_imports() {
        // the module `DJANGO_SETTINGS_MODULE` names takes `BASE_DIR` and the apps from its base
        let base = "
            from pathlib import Path

            BASE_DIR = Path(__file__).resolve().parent.parent

            INSTALLED_APPS = ['shop']
            ";
        let settings = "
            from project.base import *

            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [BASE_DIR / 'templates'],
                    'APP_DIRS': True,
                },
            ]
            ";
        assert_eq!(
            compiled_among(
                settings,
                &[("project/base.py", base)],
                &[],
                "shop/templates/shop/page.html",
                JINJA_TEMPLATE
            )
            .diagnostics(),
            [SET_REPORTED]
        );
    }

    #[test]
    fn a_template_only_a_star_imported_base_renders_as_django_s_is_not_checked() {
        // the module django runs under replaces the base's engines with jinja's, which loads from
        // the apps' `jinja2` directories, so the app's `templates` are no engine's of its. run
        // under the base, which binds engines of its own, django would compile the template, but
        // with the apps and libraries of the base, which are not the ones read
        let base = format!("INSTALLED_APPS = ['shop']\n{APP_DIRS_ENGINE}\n");
        let settings = "from project.base import *\n\
                        TEMPLATES = [{'BACKEND': 'django.template.backends.jinja2.Jinja2', \
                        'APP_DIRS': True}]\n";
        assert_eq!(
            compiled_among(
                settings,
                &[("project/base.py", &base)],
                &[],
                "shop/templates/shop/page.html",
                JINJA_TEMPLATE,
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_directory_joined_the_os_path_way_is_one_a_template_name_is_looked_up_in() {
        // the form `startproject` wrote before django 3.1
        let settings = "
            import os

            BASE_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

            INSTALLED_APPS = ['shop']

            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [os.path.join(BASE_DIR, 'templates')],
                    'APP_DIRS': True,
                },
            ]
            ";
        assert_eq!(
            compiled_among(
                settings,
                &[("templates/base.html", "")],
                &[],
                "shop/templates/shop/page.html",
                "{% include 'base.html' %}{% include 'gone.html' %}",
            )
            .diagnostics(),
            ["unresolved-template Error: no template named `gone.html` [gone.html]"]
        );
    }

    #[test]
    fn a_directory_that_cannot_be_told_costs_only_what_is_looked_up_in_it() {
        // which directory `ROOT` is depends on the environment django is run in: a template of
        // that name may be in it, and a static file may be in the other, but the tags are told
        let template = "{% load static %}{% include 'missing.html' %}{% static 'missing.css' %}\
                        {% set total = 3 %}";
        for (settings, reported) in [
            (
                "
            import os

            if os.environ.get('LOCAL'):
                ROOT = '/src/local'
            else:
                ROOT = '/src/shared'

            INSTALLED_APPS = ['shop']

            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [ROOT],
                    'APP_DIRS': True,
                },
            ]

            STATICFILES_DIRS = [ROOT]
            ",
                SET_REPORTED,
            ),
            // where a directory can't be named at all, django's own compile of the template isn't
            // run, and the tag is reported by its name
            (
                "
            import os

            INSTALLED_APPS = ['shop']

            TEMPLATES = [
                {
                    'BACKEND': 'django.template.backends.django.DjangoTemplates',
                    'DIRS': [os.environ['TEMPLATE_ROOT']],
                    'APP_DIRS': True,
                },
            ]

            STATICFILES_DIRS = [os.environ['STATIC_ROOT']]
            ",
                "unknown-template-tag Error: no template tag named `set` [set]",
            ),
        ] {
            assert_eq!(
                compiled_at(settings, "shop/templates/shop/page.html", template).diagnostics(),
                [reported],
                "{settings}"
            );
        }
    }

    /// an app with a tag library of its own, installed beside django
    const WIDGETS_APP: &[(&str, &str)] = &[
        ("widgets/__init__.py", ""),
        ("widgets/templatetags/__init__.py", ""),
        (
            "widgets/templatetags/widgets.py",
            "
            from django import template

            register = template.Library()

            @register.filter
            def shout(value): ...
            ",
        ),
    ];

    #[test]
    fn an_app_installed_by_any_statement_django_runs_brings_its_libraries() {
        for apps in [
            "INSTALLED_APPS = ['shop']\nINSTALLED_APPS += ['widgets']",
            "INSTALLED_APPS = ['shop']\nINSTALLED_APPS.append('widgets')",
            "INSTALLED_APPS: list[str] = ['shop', 'widgets']",
            "import os\nif os.environ.get('LOCAL'):\n    INSTALLED_APPS = ['shop', 'widgets']\n\
             else:\n    INSTALLED_APPS = ['shop', 'widgets']",
            "def apps():\n    return ['shop', 'widgets']\nINSTALLED_APPS = apps()",
        ] {
            let settings = format!("{apps}\n{APP_DIRS_ENGINE}\n");
            let diagnostics = compiled_among(
                &settings,
                &[],
                WIDGETS_APP,
                "shop/templates/shop/page.html",
                "{% load widgets %}{{ title|shout }}",
            )
            .diagnostics();
            assert_eq!(diagnostics, Vec::<String>::new(), "{apps}");
        }
    }

    #[test]
    fn a_setting_reassigned_from_its_own_value_holds_the_new_value() {
        let settings = format!(
            "INSTALLED_APPS = ['shop']\nINSTALLED_APPS = INSTALLED_APPS + ['widgets']\n\
             {APP_DIRS_ENGINE}\n"
        );
        assert_eq!(
            compiled_among(
                &settings,
                &[],
                WIDGETS_APP,
                "shop/templates/shop/page.html",
                "{% load widgets %}{{ title|shout }}{% set total = 3 %}",
            )
            .diagnostics(),
            [SET_REPORTED]
        );
    }

    #[test]
    fn an_app_a_star_imported_base_installs_brings_its_libraries() {
        let base = "INSTALLED_APPS = ['shop', 'widgets']";
        let settings = format!("from project.base import *\n{APP_DIRS_ENGINE}\n");
        assert_eq!(
            compiled_among(
                &settings,
                &[("project/base.py", base)],
                WIDGETS_APP,
                "shop/templates/shop/page.html",
                "{% load widgets %}{{ title|shout }}",
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn nothing_after_a_tag_with_a_parser_of_its_own_is_read() {
        // `swallow` may read as much of what follows as it likes
        assert_eq!(
            compiled("{% load shop_tags %}{% swallow %}{% block a %}x{% endblock b %}")
                .diagnostics(),
            Vec::<String>::new()
        );
        assert_eq!(
            compiled("{% block a %}x{% endblock b %}{% load shop_tags %}{% swallow %}")
                .diagnostics(),
            [
                "unmatched-template-close Error: this closes nothing: the block open here is `a` \
                 [{% endblock b %}]"
            ]
        );
    }

    #[test]
    fn nothing_after_a_library_that_cannot_be_read_in_full_is_read() {
        // `odd` registers in a loop, so what a name means after it is loaded is unknown
        assert_eq!(
            compiled("{% load odd %}{% block a %}x{% endblock b %}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn nothing_after_a_tag_django_raises_something_else_for_is_read() {
        // `ValueError` from splitting a `filter` with nothing after its name, and
        // `StopIteration` from looking for the end of a translated string
        assert_eq!(
            compiled("{% filter %}{% block a %}x{% endblock b %}{% endfilter %}").diagnostics(),
            Vec::<String>::new()
        );
        assert_eq!(
            compiled("{% firstof _('a b %}{% block a %}x{% endblock b %}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn nothing_inside_a_comment_or_a_verbatim_is_read() {
        assert_eq!(
            compiled(
                "{% comment %}{% block a %}x{% endblock b %}{% endcomment %}\
                 {% verbatim %}{% block a %}x{% endblock b %}{% endverbatim %}\
                 {# {% block %} #}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_filter_given_an_argument_it_does_not_take_is_reported() {
        assert_eq!(
            compiled("{{ title|upper:'a' }}").diagnostics(),
            ["invalid-template-filter-arguments Error: filter `upper` takes no argument [upper]"]
        );
    }

    #[test]
    fn a_filter_not_given_the_argument_it_needs_is_reported() {
        assert_eq!(
            compiled("{{ title|default }}{% if title|default %}x{% endif %}").diagnostics(),
            [
                "invalid-template-filter-arguments Error: filter `default` needs an argument \
                 [default]",
                "invalid-template-filter-arguments Error: filter `default` needs an argument \
                 [default]",
            ]
        );
    }

    #[test]
    fn a_filter_given_what_its_function_takes_is_not_reported() {
        assert_eq!(
            compiled(
                "{{ price|floatformat }}{{ price|floatformat:2 }}{{ title|default:'a'|upper }}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_filter_of_a_library_is_read_from_its_function() {
        assert_eq!(
            compiled("{% load shop_tags %}{{ x|price }}{{ x|price:'usd' }}{{ x|plain:1 }}")
                .diagnostics(),
            ["invalid-template-filter-arguments Error: filter `plain` takes no argument [plain]"]
        );
    }

    #[test]
    fn a_filter_wrapped_by_a_decorator_that_is_not_djangos_is_not_checked() {
        // what `cached` hands `register.filter` may take anything
        assert_eq!(
            compiled("{% load shop_tags %}{{ x|wrapped:1 }}{{ x|wrapped }}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_filter_tag_checks_its_filters_and_refuses_escape() {
        assert_eq!(
            compiled("{% filter upper|escape %}x{% endfilter %}").diagnostics(),
            [
                "invalid-template-tag-arguments Error: `filter` does not take `escape`: use \
                 `autoescape` [escape]"
            ]
        );
        assert_eq!(
            compiled("{% filter default %}x{% endfilter %}").diagnostics(),
            [
                "invalid-template-filter-arguments Error: filter `default` needs an argument \
                 [default]"
            ]
        );
    }

    #[test]
    fn a_filter_nothing_registers_is_reported_where_django_compiles_one() {
        assert_eq!(
            compiled("{% filter nope %}x{% endfilter %}{{ x|1 }}{% if x|nope %}y{% endif %}")
                .diagnostics(),
            [
                "unknown-template-filter Error: no template filter named `nope` [nope]",
                "unknown-template-filter Error: no template filter named `1` [1]",
                "unknown-template-filter Error: no template filter named `nope` [nope]",
            ]
        );
    }

    #[test]
    fn a_filter_in_an_argument_django_does_not_compile_is_not_reported() {
        assert_eq!(
            compiled("{% now 'Y'|nope %}{% block x|y %}x{% endblock %}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_filter_of_a_library_not_loaded_is_reported_with_its_load() {
        assert_eq!(
            compiled("{{ x|plain }}").diagnostics(),
            [
                "unloaded-template-library Error: filter `plain` needs `{% load shop_tags %}` \
                 [plain]"
            ]
        );
    }

    #[test]
    fn a_tag_nothing_registers_is_reported_where_django_compiles_the_template() {
        assert_eq!(
            compiled(
                "{% if x %}{% nope %}{% endif %}{% load calls %}{% boxx %}{% nope %}{% endboxx %}"
            )
            .diagnostics(),
            [
                "unknown-template-tag Error: no template tag named `nope` [{% nope %}]",
                "unknown-template-tag Error: no template tag named `nope` [{% nope %}]",
            ]
        );
    }

    #[test]
    fn a_load_of_a_word_that_is_no_library_name_is_reported() {
        // `load` splits its arguments on spaces, so a string is no library's name
        for (template, word) in [
            ("{% load \"t u\" %}", "\"t"),
            ("{% load 1 %}", "1"),
            ("{% load 'a %}", "'a"),
            ("{% load calls 'a' %}", "'a'"),
            ("{% load greet from 'calls' %}", "'calls'"),
        ] {
            assert_eq!(
                compiled(template).diagnostics(),
                [format!(
                    "unknown-template-library Error: no tag library named `{word}` [{word}]"
                )],
                "{template}"
            );
        }
    }

    #[test]
    fn a_load_of_a_library_that_is_not_there_is_reported_once() {
        assert_eq!(
            compiled("{% load nope %}").diagnostics(),
            ["unknown-template-library Error: no tag library named `nope` [nope]"]
        );
    }

    #[test]
    fn blocks_are_paired_the_way_django_pairs_them() {
        // a named `verbatim` ends only at the `endverbatim` naming it, `{% empty c %}`
        // ends the loop without being its `empty`, a tag broken across lines is
        // text, and a block tag ends at its `end_name`
        assert_eq!(
            compiled(
                "{% verbatim v %}{% endverbatim %}{% endverbatim v %}\
                 {% if a\n%}x\
                 {% load calls %}{% boxed %}x{% stop %}\
                 {% for a in b %}x{% empty c %}y"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_block_tag_closed_by_a_name_other_than_its_end_name_is_reported() {
        assert_eq!(
            compiled("{% load calls %}{% boxed %}x{% endboxed %}").diagnostics(),
            [
                "unclosed-template-block Error: unclosed `boxed` [{% boxed %}]",
                "unmatched-template-close Error: `endboxed` closes nothing [{% endboxed %}]",
            ]
        );
    }

    #[test]
    fn names_after_a_tag_with_a_parser_of_its_own_are_left_to_the_older_check() {
        // `swallow` stops the compiler, and the older check looks for a filter in
        // every tag's arguments
        assert_eq!(
            compiled("{% load shop_tags %}{% swallow %}{% now 'Y'|nope %}").diagnostics(),
            ["unknown-template-filter Error: no template filter named `nope` [nope]"]
        );
    }

    #[test]
    fn names_a_library_not_read_in_full_may_register_are_not_reported() {
        // `odd` registers in a loop, so any name may be one of its
        assert_eq!(
            compiled("{% load odd %}{{ x|nope }}{% nope %}{% now 'Y'|nope %}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_library_is_what_its_module_binds_register_to_once_the_module_has_run() {
        // `first` went into a library `register` was then rebound from, and
        // `elsewhere` into one django never takes
        assert_eq!(
            compiled("{% load twice %}{{ x|second }}{{ x|first }}{{ x|elsewhere }}").diagnostics(),
            [
                "unknown-template-filter Error: no template filter named `first` [first]",
                "unknown-template-filter Error: no template filter named `elsewhere` [elsewhere]",
            ]
        );
    }

    #[test]
    fn a_library_bound_to_another_name_is_read_through_either() {
        assert_eq!(
            compiled(
                "{% load aliased %}{{ x|shout }}{{ x|pair:1 }}{{ x|nope }}\
                 {% load made_as %}{{ x|loud }}{{ x|louder }}{{ x|nada }}"
            )
            .diagnostics(),
            [
                "unknown-template-filter Error: no template filter named `nope` [nope]",
                "unknown-template-filter Error: no template filter named `nada` [nada]",
            ]
        );
        // a name bound to the library and to something else may be either where it is used,
        // and one used before it is bound raises `NameError` when the library is imported
        assert_eq!(
            compiled("{% load rebound %}{{ x|nope }}{% load too_soon %}{{ x|nope }}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_function_defined_before_its_library_is_made_may_register() {
        // its body runs when it is called, which may be once the library is made
        assert_eq!(
            compiled("{% load set_up %}{{ x|later }}{{ x|later:1 }}{{ x|nope }}").diagnostics(),
            ["unknown-template-filter Error: no template filter named `nope` [nope]"]
        );
    }

    #[test]
    fn a_registration_named_by_its_functions_name_is_read() {
        // the decorator a call without a function returns registers nothing where
        // nothing keeps it
        assert_eq!(
            compiled("{% load named %}{{ x|loud }}{{ x|unkept }}").diagnostics(),
            ["unknown-template-filter Error: no template filter named `unkept` [unkept]"]
        );
    }

    #[test]
    fn names_in_a_template_holding_a_word_beyond_ascii_are_left_to_the_older_check() {
        // django's `\w` takes `é`, and the compiler leaves a word holding it alone
        assert_eq!(
            compiled("{{ x|é }}{{ y|nope }}").diagnostics(),
            [
                "unknown-template-filter Error: no template filter named `é` [é]",
                "unknown-template-filter Error: no template filter named `nope` [nope]"
            ]
        );
    }

    #[test]
    fn a_branch_outside_any_tag_that_takes_it_is_reported() {
        assert_eq!(
            compiled("x{% else %}y").diagnostics(),
            [
                "misplaced-template-tag Error: `else` is outside any tag that takes it \
                 [{% else %}]"
            ]
        );
        assert_eq!(
            compiled("{% if a %}{% empty %}{% endif %}").diagnostics(),
            [
                "misplaced-template-tag Error: the `if` open here does not take `empty` at this \
                 point [{% empty %}]"
            ]
        );
    }

    #[test]
    fn an_elif_after_an_else_is_reported() {
        assert_eq!(
            compiled("{% if a %}x{% else %}y{% elif b %}z{% endif %}").diagnostics(),
            [
                "misplaced-template-tag Error: the `if` open here does not take `elif` at this \
                 point [{% elif b %}]"
            ]
        );
    }

    #[test]
    fn the_branches_a_tag_takes_are_not_reported() {
        assert_eq!(
            compiled(
                "{% if a %}{% elif b %}{% else %}{% endif %}\
                 {% for x in y %}{% empty %}{% endfor %}\
                 {% ifchanged %}{% else %}{% endifchanged %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_verbatim_its_closing_tag_does_not_name_is_reported_unclosed() {
        assert_eq!(
            compiled("{% verbatim raw %}x{% endverbatim %}").diagnostics(),
            ["unclosed-template-block Error: unclosed `verbatim` [{% verbatim raw %}]"]
        );
    }

    #[test]
    fn an_unclosed_block_is_reported_once() {
        assert_eq!(
            compiled("{% if a %}\n<p>hi</p>\n").diagnostics(),
            ["unclosed-template-block Error: unclosed `if` [{% if a %}]"]
        );
    }

    #[test]
    fn a_variable_or_a_tag_with_nothing_in_it_is_reported() {
        assert_eq!(
            compiled("{{ }}{% %}").diagnostics(),
            [
                "invalid-template-expression Error: empty `{{ }}` [{{ }}]",
                "invalid-template-expression Error: empty `{% %}` [{% %}]",
            ]
        );
    }

    #[test]
    fn text_django_cannot_read_after_a_variable_is_reported() {
        assert_eq!(
            compiled("{{ user name }}").diagnostics(),
            ["invalid-template-expression Error: `name` cannot follow `user` [name]"]
        );
        assert_eq!(
            compiled("{% if title|upper! %}x{% endif %}").diagnostics(),
            ["invalid-template-expression Error: `!` cannot follow `title|upper` [!]"]
        );
    }

    #[test]
    fn a_name_starting_with_an_underscore_is_reported() {
        assert_eq!(
            compiled("{{ _private }}{{ user._meta }}").diagnostics(),
            [
                "invalid-template-expression Error: `_private`: a variable or an attribute \
                 cannot start with an underscore [_private]",
                "invalid-template-expression Error: `user._meta`: a variable or an attribute \
                 cannot start with an underscore [user._meta]",
            ]
        );
    }

    #[test]
    fn a_string_that_is_never_closed_is_reported() {
        assert_eq!(
            compiled("{{ \"none }}").diagnostics(),
            ["invalid-template-expression Error: `\"none` is not a variable or a literal [\"none]"]
        );
    }

    #[test]
    fn an_expression_django_reads_is_not_reported() {
        assert_eq!(
            compiled(
                "{{ user.books.0|default:_('a b')|upper }}{{ 'a b'|upper }}{{ 1.5e3 }}{{ -1 }}\
                 {{ title|default:\"it's\" }}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_for_that_is_not_written_for_x_in_y_is_reported() {
        assert_eq!(
            compiled("{% for book %}x{% endfor %}").diagnostics(),
            [
                "invalid-template-tag-arguments Error: `for` is written `for x in y` [{% for book %}]"
            ]
        );
        assert_eq!(
            compiled("{% for a, in books %}x{% endfor %}").diagnostics(),
            [
                "invalid-template-tag-arguments Error: `for` takes names to loop over, separated \
                 by commas [a,]"
            ]
        );
    }

    #[test]
    fn a_condition_if_cannot_read_is_reported() {
        assert_eq!(
            compiled("{% if a and %}x{% endif %}").diagnostics(),
            [
                "invalid-template-tag-arguments Error: this condition is not one `if` can read \
                 [if a and]"
            ]
        );
        assert_eq!(
            compiled("{% if a %}x{% elif b c %}y{% endif %}").diagnostics(),
            [
                "invalid-template-tag-arguments Error: this condition is not one `if` can read \
                 [elif b c]"
            ]
        );
        assert_eq!(
            compiled("{% if a %}x{% else b %}y{% endif %}").diagnostics(),
            ["invalid-template-tag-arguments Error: `else` takes no argument [{% else b %}]"]
        );
    }

    #[test]
    fn a_for_and_an_if_django_reads_are_not_reported() {
        assert_eq!(
            compiled(
                "{% for a, b in books reversed %}{% endfor %}\
                 {% if not a or b in c and d is not e %}{% elif a >= 1 %}{% endif %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_with_that_binds_nothing_is_reported() {
        assert_eq!(
            compiled("{% with book %}x{% endwith %}").diagnostics(),
            [
                "invalid-template-tag-arguments Error: `with` needs at least one `name=value` \
                 [{% with book %}]"
            ]
        );
        assert_eq!(
            compiled("{% with a=1 book %}x{% endwith %}").diagnostics(),
            ["invalid-template-tag-arguments Error: `with` takes `name=value`, not `book` [book]"]
        );
    }

    #[test]
    fn an_include_or_a_url_with_arguments_django_refuses_is_reported() {
        assert_eq!(
            compiled("{% include %}{% include 'shop/base.html' only only %}{% url %}")
                .diagnostics(),
            [
                "invalid-template-tag-arguments Error: `include` needs the template to include \
                 [{% include %}]",
                "invalid-template-tag-arguments Error: `include` takes `only` once [only]",
                "invalid-template-tag-arguments Error: `url` needs the name of a route [{% url %}]",
            ]
        );
    }

    #[test]
    fn a_with_and_an_include_django_reads_are_not_reported() {
        assert_eq!(
            compiled(
                "{% with a=1 b=c.d %}{% endwith %}{% with c as d %}{% endwith %}\
                 {% include 'shop/base.html' with a=1 only %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn arguments_a_tag_of_djangos_does_not_take_are_reported() {
        let reported = |template: &str| compiled(template).diagnostics();
        let arguments =
            |message: &str| vec![format!("invalid-template-tag-arguments Error: {message}")];

        assert_eq!(
            reported("{% now %}"),
            arguments("`now` takes one argument, the format [{% now %}]")
        );
        assert_eq!(
            reported("{% firstof %}"),
            arguments("`firstof` needs at least one value [{% firstof %}]")
        );
        assert_eq!(
            reported("{% cycle %}"),
            arguments("`cycle` needs at least one value [{% cycle %}]")
        );
        assert_eq!(
            reported("{% resetcycle %}"),
            arguments("no `cycle` above to reset [{% resetcycle %}]")
        );
        assert_eq!(
            reported("{% templatetag nope %}"),
            arguments("`templatetag` takes no `nope` [nope]")
        );
        assert_eq!(
            reported("{% autoescape maybe %}x{% endautoescape %}"),
            arguments("`autoescape` takes `on` or `off` [{% autoescape maybe %}]")
        );
        assert_eq!(
            reported("{% widthratio a b %}"),
            arguments(
                "`widthratio` takes three values: this, the maximum and the width \
                 [{% widthratio a b %}]"
            )
        );
        assert_eq!(
            reported("{% regroup books by author %}"),
            arguments(
                "`regroup` is written `regroup list by attribute as name` \
                 [{% regroup books by author %}]"
            )
        );
        assert_eq!(
            reported("{% lorem 1 2 3 %}"),
            arguments("`lorem` takes a count, `w`, `p` or `b`, and `random` [{% lorem 1 2 3 %}]")
        );
        assert_eq!(
            reported("{% load nope from i18n %}"),
            arguments("`i18n` has no tag or filter named `nope` [nope]")
        );
    }

    #[test]
    fn a_partial_named_twice_or_closed_under_another_name_is_reported() {
        assert_eq!(
            compiled("{% partialdef a %}x{% endpartialdef b %}").diagnostics(),
            [
                "unmatched-template-close Error: this closes nothing: the partial open here is \
                 `a` [{% endpartialdef b %}]"
            ]
        );
        assert_eq!(
            compiled("{% partialdef a %}{% endpartialdef %}{% partialdef a %}{% endpartialdef %}")
                .diagnostics(),
            [
                "duplicate-template-block Error: partial `a` is defined more than once \
                 [{% partialdef a %}]"
            ]
        );
    }

    #[test]
    fn arguments_a_tag_of_djangos_takes_are_not_reported() {
        assert_eq!(
            compiled(
                "{% now 'Y' %}{% now 'Y' as year %}{% firstof a b 'c' %}\
                 {% cycle 'a' 'b' as row %}{% resetcycle row %}{% templatetag openblock %}\
                 {% autoescape off %}{% endautoescape %}{% widthratio a b 100 %}\
                 {% regroup books by author as groups %}{% lorem 3 p random %}\
                 {% load translate from i18n %}\
                 {% partialdef a inline %}{% endpartialdef a %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn arguments_a_tag_of_djangos_libraries_does_not_take_are_reported() {
        let reported = |template: &str| compiled(template).diagnostics();
        let arguments =
            |message: &str| vec![format!("invalid-template-tag-arguments Error: {message}")];

        assert_eq!(
            reported("{% load i18n %}{% translate %}"),
            arguments("`translate` needs the text to translate [{% translate %}]")
        );
        assert_eq!(
            reported("{% load i18n %}{% trans 'a' noop noop %}"),
            arguments("`trans` takes `noop` once [noop]")
        );
        assert_eq!(
            reported("{% load i18n %}{% translate 'a' nope %}"),
            arguments("`translate` takes `noop`, `context` and `as`, not `nope` [nope]")
        );
        assert_eq!(
            reported(
                "{% load i18n %}{% blocktranslate %}a{% if b %}{% endif %}{% endblocktranslate %}"
            ),
            arguments("`blocktranslate` takes text and variables, and no other tag [{% if b %}]")
        );
        assert_eq!(
            reported("{% load i18n %}{% blocktranslate count n=a %}x{% endblocktranslate %}"),
            arguments(
                "`blocktranslate` with `count` needs a `{% plural %}` before this \
                 [{% endblocktranslate %}]"
            )
        );
        assert_eq!(
            reported("{% load i18n %}{% get_current_language lang %}"),
            arguments(
                "`get_current_language` is written `get_current_language as name` \
                 [{% get_current_language lang %}]"
            )
        );
        assert_eq!(
            reported("{% load static %}{% static %}"),
            arguments("`static` needs the path of a file [{% static %}]")
        );
        assert_eq!(
            reported("{% load l10n %}{% localize maybe %}x{% endlocalize %}"),
            arguments("`localize` takes `on` or `off` [{% localize maybe %}]")
        );
        assert_eq!(
            reported("{% load tz %}{% timezone %}x{% endtimezone %}"),
            arguments("`timezone` takes one argument [{% timezone %}]")
        );
        assert_eq!(
            reported("{% load cache %}{% cache 500 %}x{% endcache %}"),
            arguments("`cache` needs a timeout and a name for what it caches [{% cache 500 %}]")
        );
    }

    #[test]
    fn arguments_a_tag_of_djangos_libraries_takes_are_not_reported() {
        assert_eq!(
            compiled(
                "{% load i18n static l10n tz cache %}\
                 {% translate 'a' context 'b' as c %}\
                 {% blocktranslate count n=a trimmed %}one{% plural %}{{ n }} many{% endblocktranslate %}\
                 {% blocktrans with a=b %}{{ a|upper:1 }}{% endblocktrans %}\
                 {% get_current_language as lang %}{% language 'en' %}{% endlanguage %}\
                 {% static path as url %}\
                 {% localize on %}{% endlocalize %}{% localtime off %}{% endlocaltime %}\
                 {% timezone zone %}{% endtimezone %}{% get_current_timezone as zone %}\
                 {% cache 500 sidebar user using='pages' %}{% endcache %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn arguments_a_simple_tag_of_a_library_does_not_take_are_reported() {
        let reported =
            |template: &str| compiled(&format!("{{% load cards %}}{template}")).diagnostics();
        let arguments =
            |message: &str| vec![format!("invalid-template-tag-arguments Error: {message}")];

        assert_eq!(
            reported("{% greet 'a' '!' 'b' %}"),
            arguments("`greet` is given too many positional arguments ['b']")
        );
        assert_eq!(
            reported("{% greet %}"),
            arguments("`greet` needs a value for `name` [{% greet %}]")
        );
        assert_eq!(
            reported("{% greet nope=1 %}"),
            arguments("`greet` takes no keyword argument `nope` [nope=1]")
        );
        assert_eq!(
            reported("{% greet name='a' name='b' %}"),
            arguments("`greet` is given `name` twice [name='b']")
        );
        assert_eq!(
            reported("{% greet name='a' '!' %}"),
            arguments("`greet` takes no positional argument after a keyword argument ['!']")
        );
        assert_eq!(
            reported("{% stamp %}"),
            arguments("`stamp` needs a value for `ink` [{% stamp %}]")
        );
        // an `inclusion_tag` takes no `as name`, which is two more arguments to it
        assert_eq!(
            reported("{% card 't' as c %}"),
            arguments("`card` is given too many positional arguments [as]")
        );
        assert_eq!(
            reported("{% panel %}x{% endpanel %}"),
            arguments("`panel` needs a value for `title` [{% panel %}]")
        );
    }

    #[test]
    fn arguments_a_simple_tag_of_a_library_takes_are_not_reported() {
        assert_eq!(
            compiled(
                "{% load cards %}\
                 {% greet 'a' %}{% greet 'a' '?' as g %}{% greet name='a' punctuation='?' %}\
                 {% badge 'a' 'b' 'c' size=2 color='red' %}{% stamp ink='blue' %}\
                 {% card 't' %}{% panel 't' as p %}x{% endpanel %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
        // `parse_bits` takes the last of the positional parameters left for the
        // ones with a default, so django compiles this and the call fails when
        // the template renders
        assert_eq!(
            compiled("{% load cards %}{% greet punctuation='?' %}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn what_a_library_registers_by_calling_its_methods_is_read() {
        assert_eq!(
            compiled(
                "{% load calls %}\
                 {{ x|shout }}{{ x|pair:1 }}{{ x|kw }}{{ x|lam }}{{ x|lam:2 }}{{ x|greet }}\
                 {% called %}{% hi 'a' %}{% later 'a' %}{% card 't' %}{% boxx %}x{% endboxx %}"
            )
            .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_filter_registered_twice_takes_what_the_last_registration_takes() {
        assert_eq!(
            compiled("{% load replaced %}{{ x|dup }}{{ x|dup:1 }}").diagnostics(),
            ["invalid-template-filter-arguments Error: filter `dup` takes no argument [dup]"]
        );
        // a registration a function makes, or one that may not run, may be the last one made
        assert_eq!(
            compiled("{% load replaced %}{{ x|later }}{{ x|later:1 }}{{ x|maybe }}{{ x|maybe:1 }}")
                .diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_tag_registered_twice_reads_the_template_as_the_last_registration_does() {
        assert_eq!(
            compiled(
                "{% load replaced %}{% swap %}{% swap 1 %}{% swap as v %}\
                 {% recompiled %}{% recompiled 1 %}{% unboxed %}{% unboxed %}x{% endunboxed %}"
            )
            .diagnostics(),
            [
                "invalid-template-tag-arguments Error: `swap` is given too many positional \
                 arguments [1]",
                "invalid-template-tag-arguments Error: `swap` is given too many positional \
                 arguments [as]",
                "invalid-template-tag-arguments Error: `recompiled` is given too many positional \
                 arguments [1]",
                "unmatched-template-close Error: `endunboxed` closes nothing [{% endunboxed %}]",
            ]
        );
        // a registration a function makes may be the last one made
        assert_eq!(
            compiled("{% load replaced %}{% later_tag %}{% later_tag 1 %}").diagnostics(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn arguments_a_registration_by_call_does_not_take_are_reported() {
        assert_eq!(
            compiled("{% load calls %}{{ x|shout:1 }}{{ x|pair }}{% hi %}{% card %}").diagnostics(),
            [
                "invalid-template-filter-arguments Error: filter `shout` takes no argument \
                 [shout]",
                "invalid-template-filter-arguments Error: filter `pair` needs an argument [pair]",
                "invalid-template-tag-arguments Error: `hi` needs a value for `name` [{% hi %}]",
                "invalid-template-tag-arguments Error: `card` needs a value for `title` \
                 [{% card %}]",
            ]
        );
    }

    #[test]
    fn a_simple_tag_whose_function_is_wrapped_is_checked_only_for_its_expressions() {
        assert_eq!(
            compiled("{% load cards %}{% cached 1 2 3 %}{% cached _x %}").diagnostics(),
            [
                "invalid-template-expression Error: `_x`: a variable or an attribute cannot start \
                 with an underscore [_x]"
            ]
        );
    }

    #[test]
    fn nothing_after_a_simple_tag_whose_registration_raises_is_read() {
        // `broken` takes the context without a parameter for it, which raises
        // when the library is imported
        assert_eq!(
            compiled("{% load cards %}{% broken 'a' %}{% block a %}x{% endblock b %}")
                .diagnostics(),
            Vec::<String>::new()
        );
    }
}
