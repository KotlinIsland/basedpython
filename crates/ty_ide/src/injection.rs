//! basedpython language injection: where a fragment of another language sits
//! inside a basedpython file, and which language it is written in.
//!
//! nothing here reads a fragment. an injection says *where* one is and *what*
//! it is; acting on that is the editor's job, which injects the language it was
//! told and lets its own support for that language take over. so a language
//! `by` knows nothing about works exactly as well as basedpython does, and the
//! only thing this module has to get right is deciding the language.
//!
//! two markers say it outright. a comment above a statement, which is how
//! editors have spelled this for years:
//!
//! ```by
//! # language=javascript
//! script = "const x = 1"
//! ```
//!
//! and a parameter that declares what it is handed, which is the same statement
//! made once for every caller:
//!
//! ```by
//! def run(source: Annotated[str, "language=javascript"]): ...
//!
//! run("const x = 1")
//! ```
//!
//! the second one travels. a string handed to a parameter that only passes it
//! on is the same fragment one call further out, so the language reaches it
//! too:
//!
//! ```by
//! def run_twice(source: str):
//!     run(source)
//!     run(source)
//!
//! run_twice("const x = 1")  # javascript, by way of `run`
//! ```
//!
//! that walk is deliberately timid, because it is inference nobody wrote down.
//! it follows a parameter only while the parameter is handed straight on: a body
//! that rebinds the name, or that uses it from a nested scope, gives up and
//! reports nothing. being wrong here would put a language on a string that is
//! not written in it, and an editor would then report ordinary text as broken
//! code.
//!
//! only a plain string literal holds a fragment. an f-string is a string with
//! holes in it, and the text between the holes is not a program in any language
//! — an editor handed it would report the gaps as errors — so one is left alone
//! however it is marked

use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_db::source::source_text;
use ruff_python_ast::str::dedented_runs;
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::visitor::source_order::{
    SourceOrderVisitor, TraversalSignal, walk_body, walk_expr, walk_stmt,
};
use ruff_python_ast::{self as ast, AnyNodeRef};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_semantic::SemanticModel;
use ty_python_semantic::types::ide_support::{
    call_signature_details, invalid_regex_checks_pattern, is_re_pattern_parameter,
};

use crate::Db;

/// How far a language is carried from the parameter that declares it back
/// towards the call sites that supply the string.
///
/// Each hop is one call, so this bounds how many functions a fragment may be
/// handed through untouched. Chains of pure pass-through parameters do not get
/// deep in real code, and an unbounded walk would pay for a whole call graph on
/// every keystroke.
const MAX_PROPAGATION_DEPTH: usize = 8;

/// The text both spellings share.
const MARKER: &str = "language=";

/// the language a pattern handed to python's `re` functions is written in: regular expressions
/// as python's `re` reads them, `(?P<name>...)` groups and all. PyCharm calls its own support for
/// that language this; an editor with only a generic regular expression language maps it there
const PYTHON_REGEX: &str = "PythonRegExp";

/// A fragment of another language inside a basedpython file.
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct Injection {
    /// The language the fragment is written in, exactly as the marker spelled
    /// it. Nothing here interprets it — an editor matches it against the
    /// languages it has.
    pub language: String,

    /// Where the fragment's text is in the host file, quotes excluded, in source
    /// order. The fragment is the contents of all of them joined.
    ///
    /// Usually one, but not always, and a client that assumes one is wrong twice
    /// over. An implicitly concatenated string has a range per piece, because
    /// `"SELECT *" " FROM t"` is one query written as two literals. And a
    /// dedented triple-quoted string has a range per line, because the
    /// indentation between them is not part of the text the literal stands
    /// for — see `content_ranges`.
    pub ranges: Box<[TextRange]>,

    /// What decided the language, which is what an editor shows a user who asks
    /// why a string is being treated as another language.
    pub origin: InjectionOrigin,

    /// whether `by` checks the fragment itself: the pattern of a call to one of
    /// python's `re` functions that `invalid-regex` compiles as `re` would. an
    /// editor whose own support for the language reports errors too can leave
    /// them to `by` here, where reporting them as well would say each twice
    pub checked: bool,
}

/// What decided that a fragment is in a particular language.
///
/// Ordered by how directly the marker names the string it applies to, which is
/// the order two answers about one string are resolved in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, get_size2::GetSize)]
pub enum InjectionOrigin {
    /// A `# language=` comment on the statement above.
    Comment,

    /// The parameter this string is passed to declares the language.
    Declared,

    /// The parameter this string is passed to hands it on to one that declares
    /// the language.
    Propagated,
}

impl InjectionOrigin {
    /// The wire name, which is what a client sees.
    pub const fn as_str(self) -> &'static str {
        match self {
            InjectionOrigin::Comment => "comment",
            InjectionOrigin::Declared => "declared",
            InjectionOrigin::Propagated => "propagated",
        }
    }
}

/// Every fragment of another language in a file, in source order.
///
/// A boxed slice because this is a Salsa-cached value, which a `Vec` built by
/// pushing would leave holding its spare capacity for as long as the file is
/// open.
#[derive(Debug, Default, PartialEq, Eq, get_size2::GetSize)]
pub struct Injections(Box<[Injection]>);

impl std::ops::Deref for Injections {
    type Target = [Injection];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Every fragment of another language in `file`, in source order.
///
/// Tracked so that the features that need it — the `by/injections` request and
/// the semantic tokens, which ask on every edit — resolve each call site's
/// signature once per edit rather than once per request.
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub fn injections<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> Injections {
    let parsed = parsed_module(db, file.python_file(db));
    let module = parsed.load(db);
    let model = SemanticModel::new(db, file);
    let source = source_text(db, file.file(db));

    let markers = comment_markers(db, &module, source.as_str());

    let mut finder = InjectionFinder {
        db,
        model: &model,
        source: source.as_str(),
        // only basedpython dedents a triple-quoted string, so only there is the
        // text a literal stands for something other than the run between its
        // quotes
        dedents: file.file(db).source_type(db).is_basedpython(),
        markers: &markers,
        expectations: Expectations::default(),
        found: Vec::new(),
        checked: FxHashSet::default(),
    };
    walk_body(&mut finder, module.suite());

    let mut found = finder.found;
    // a string is checked however its language was decided: a marker over an `re` call says
    // what the pattern already is
    for injection in &mut found {
        injection.checked = finder.checked.contains(&injection.ranges);
    }
    // One string can be reached both ways — a marked statement whose string is
    // also a call argument. Sorting by origin puts the marker the reader wrote
    // closest to the string first, and the duplicate behind it is dropped.
    found.sort_by_key(|injection| {
        (
            injection.ranges.first().map(Ranged::start),
            injection.origin,
        )
    });
    found.dedup_by(|left, right| left.ranges == right.ranges);
    Injections(found.into_boxed_slice())
}

/// Every `# language=<id>` comment in the file, as (comment range, language).
fn comment_markers(
    db: &dyn Db,
    module: &ParsedModuleRef,
    source: &str,
) -> Vec<(TextRange, String)> {
    module
        .tokens(db)
        .iter()
        .filter(|token| token.kind() == TokenKind::Comment)
        .filter_map(|token| {
            let language = language_from_marker(&source[token.range()])?;
            Some((token.range(), language))
        })
        .collect()
}

/// The language a marker names, from either spelling's text.
///
/// The id runs to the next space, so a comment can carry a trailing note and a
/// language whose name has a space in it cannot be spelled. No language has one.
fn language_from_marker(text: &str) -> Option<String> {
    let (_, rest) = text.split_once(MARKER)?;
    let id = rest.split_whitespace().next()?;
    (!id.is_empty()).then(|| id.to_string())
}

/// What a parameter was already found to expect, so that a function called many
/// times in one file is looked at once.
///
/// Only answers reached without running into [`MAX_PROPAGATION_DEPTH`] are kept,
/// which is every answer started from a call site: one cut short by the bound
/// depends on how far along a chain it was asked, and reusing it somewhere
/// nearer the start would report nothing where there was something to report.
type Expectations<'db> = FxHashMap<(Definition<'db>, String), Option<(String, InjectionOrigin)>>;

struct InjectionFinder<'a, 'db> {
    db: &'db dyn Db,
    model: &'a SemanticModel<'db>,
    source: &'a str,
    /// Whether this file's triple-quoted strings are auto-dedented, which is a
    /// basedpython rule and not a python one.
    dedents: bool,
    markers: &'a [(TextRange, String)],
    expectations: Expectations<'db>,
    found: Vec<Injection>,
    /// the text ranges of the string literals `invalid-regex` checks, as
    /// [`Injection::ranges`] gives them
    checked: FxHashSet<Box<[TextRange]>>,
}

impl InjectionFinder<'_, '_> {
    /// The language a marker comment gives the statement starting at
    /// `statement`, if nothing but blank lines and further comments separate
    /// them.
    ///
    /// A marker with a statement between it and this one belongs to that one.
    /// More comments do not break the run, so a marker can be written above the
    /// note that explains it.
    fn marker_for_statement(&self, statement: &ast::Stmt) -> Option<String> {
        self.markers
            .iter()
            .rev()
            .find(|(range, _)| range.end() <= statement.start())
            // a marker trailing the statement before is that statement's, not this one's
            .filter(|(range, _)| {
                let line_start = self.source[..range.start().to_usize()]
                    .rfind('\n')
                    .map_or(0, |newline| newline + 1);
                self.source[line_start..range.start().to_usize()]
                    .chars()
                    .all(char::is_whitespace)
            })
            .filter(|(range, _)| {
                let between = TextRange::new(range.end(), statement.start());
                self.source
                    .get(between.start().to_usize()..between.end().to_usize())
                    .is_some_and(|text| {
                        text.lines().all(|line| {
                            line.trim().is_empty() || line.trim_start().starts_with('#')
                        })
                    })
            })
            .map(|(_, language)| language.clone())
    }

    /// the language a marker comment at the end of `statement`'s last line gives it, when
    /// `statement` is a simple statement and nothing but spaces comes between the two
    ///
    /// a compound statement ends with the end of its body, whose own last statement the
    /// comment trails, and a statement followed by another on its line is not the one the
    /// comment ends
    fn trailing_marker(&self, statement: &ast::Stmt) -> Option<String> {
        if is_compound(statement) {
            return None;
        }
        self.markers
            .iter()
            .find(|(range, _)| range.start() >= statement.end())
            .filter(|(range, _)| {
                self.source
                    .get(statement.end().to_usize()..range.start().to_usize())
                    .is_some_and(|between| between.chars().all(|c| c == ' ' || c == '\t'))
            })
            .map(|(_, language)| language.clone())
    }

    /// Record every string literal in `statement`'s own expressions as a
    /// fragment of `language`.
    ///
    /// A nested statement's strings are not its own: a marker above a `def`
    /// marks the signature it is attached to, not every string in the body.
    fn mark_statement(&mut self, statement: &ast::Stmt, language: &str) {
        let mut strings = StringLiteralCollector::default();
        walk_stmt(&mut strings, statement);
        for string in strings.found {
            self.found.push(Injection {
                language: language.to_string(),
                ranges: content_ranges(string, self.source, self.dedents),
                origin: InjectionOrigin::Comment,
                checked: false,
            });
        }
    }

    /// Record the string arguments of `call` whose parameters name a language.
    fn mark_call_arguments(&mut self, call: &ast::ExprCall) {
        for (index, argument) in call.arguments.iter_source_order().enumerate() {
            let ast::Expr::StringLiteral(string) = argument.value() else {
                continue;
            };
            let Some((language, origin)) = self.language_of_argument(call, index) else {
                continue;
            };
            self.found.push(Injection {
                language,
                ranges: content_ranges(string, self.source, self.dedents),
                origin,
                checked: false,
            });
        }
    }

    /// The language declared for the parameter that argument `index` of `call`
    /// binds to.
    fn language_of_argument(
        &mut self,
        call: &ast::ExprCall,
        index: usize,
    ) -> Option<(String, InjectionOrigin)> {
        for (definition, name) in parameters_matching(self.model, call, index) {
            let key = (definition, name);
            let found = match self.expectations.get(&key) {
                Some(known) => known.clone(),
                None => {
                    let found = parameter_language(self.db, key.0, &key.1, 0);
                    self.expectations.insert(key, found.clone());
                    found
                }
            };
            if found.is_some() {
                return found;
            }
        }
        None
    }
}

/// The parameters argument `index` of `call` could bind to, as the function that
/// declares each and the parameter's name.
///
/// More than one when the callee is a union or is overloaded, in which case the
/// argument is the same string whichever signature took it.
fn parameters_matching<'db>(
    model: &SemanticModel<'db>,
    call: &ast::ExprCall,
    index: usize,
) -> Vec<(Definition<'db>, String)> {
    call_signature_details(model, call)
        .into_iter()
        .filter_map(|details| {
            let definition = details.definition?;
            let parameter = (*details.argument_to_displayed_parameter_mapping.get(index)?)?;
            Some((definition, details.parameters.get(parameter)?.name.clone()))
        })
        .collect()
}

impl<'db> SourceOrderVisitor<'db> for InjectionFinder<'_, 'db> {
    fn visit_stmt(&mut self, statement: &'db ast::Stmt) {
        if let Some(language) = self
            .marker_for_statement(statement)
            .or_else(|| self.trailing_marker(statement))
        {
            self.mark_statement(statement, &language);
        }
        walk_stmt(self, statement);
    }

    fn visit_expr(&mut self, expr: &'db ast::Expr) {
        if let ast::Expr::Call(call) = expr {
            self.mark_call_arguments(call);
            if let Some(ast::Expr::StringLiteral(pattern)) =
                call.arguments.find_argument_value("pattern", 0)
                && invalid_regex_checks_pattern(self.model, call)
            {
                self.checked
                    .insert(content_ranges(pattern, self.source, self.dedents));
            }
        }
        walk_expr(self, expr);
    }
}

/// Where a string expression's *text* is, as ranges of the file it is written in.
///
/// Not always the range between the quotes. basedpython dedents a triple-quoted
/// string the way java dedents a text block — the whitespace that lines the body
/// up with the code around it belongs to the layout, not to the string — so the
/// text such a literal stands for is not one run of the source. It is the run
/// after the indent on each line, and those are the ranges reported.
///
/// Getting this from the source rather than from the value is what lets a client
/// *edit* the fragment: an editor injecting a language needs somewhere in the
/// file to put every character back, and a character that only exists after a
/// dedent has nowhere. Reporting the runs that survive the dedent gives it
/// exactly the text the program will hold and a place for all of it.
///
/// `dedents` says whether this file is dedented at all, which python is not.
/// Beyond that the condition is the transpiler's own, in `by_transforms`'s
/// `dedent_string`: a lone triple-quoted literal. A fragment written as several
/// adjacent literals is left as written there, so it is left as written here
/// too, and the two agree about what the program holds.
///
/// the runs are [`dedented_runs`]', the rule the transpiler and the parser read
/// the string by. a string shaped like a dedented one that has no reading as one,
/// its closing quotes indented past its content or a `\` ending its last line, is
/// an error there and is left as written, so it is left as written here too
fn content_ranges(
    string: &ast::ExprStringLiteral,
    source: &str,
    dedents: bool,
) -> Box<[TextRange]> {
    if dedents
        && let Some(part) = string.as_single_part_string()
        && let Some(runs) = dedented_runs(source, part.range, part.flags.into(), &[])
    {
        return runs.into_boxed_slice();
    }
    string
        .value
        .iter()
        .map(ast::StringLiteral::content_range)
        .collect()
}

/// The language the parameter named `name` of the function `definition` defines
/// expects: either because it says so, or because it hands the value on to a
/// parameter that does.
fn parameter_language(
    db: &dyn Db,
    definition: Definition<'_>,
    name: &str,
    depth: usize,
) -> Option<(String, InjectionOrigin)> {
    if depth > MAX_PROPAGATION_DEPTH {
        return None;
    }

    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let DefinitionKind::Function(function) = definition.kind(db) else {
        return None;
    };
    let function = function.node(&parsed);

    let parameter = function
        .parameters
        .iter()
        .find(|parameter| parameter.name().as_str() == name)?;

    if let Some(annotation) = parameter.annotation()
        && let Some(language) = language_of_annotation(annotation)
    {
        return Some((language, InjectionOrigin::Declared));
    }
    // what python's own `re` functions take as a pattern is a regular expression, which their
    // stubs cannot say in the annotation, so it is read as declared here
    if is_re_pattern_parameter(db, definition, name) {
        return Some((PYTHON_REGEX.to_string(), InjectionOrigin::Declared));
    }

    // Nothing declared here, so follow the value: if the body does no more than
    // hand this parameter on, whatever the parameter it reaches expects is what
    // reaches this one too.
    let mut uses = PassThroughUses::new(name);
    walk_body(&mut uses, &function.body);
    if uses.rebound || uses.found.is_empty() {
        return None;
    }

    let model = SemanticModel::new(db, definition.program_file(db));
    uses.found.into_iter().find_map(|(call, index)| {
        parameters_matching(&model, call, index)
            .into_iter()
            .find_map(|(inner, name)| parameter_language(db, inner, &name, depth + 1))
            // Whatever named the language, this parameter is one call further
            // out than the one that did.
            .map(|(language, _)| (language, InjectionOrigin::Propagated))
    })
}

/// whether `statement` has a body of statements of its own
fn is_compound(statement: &ast::Stmt) -> bool {
    matches!(
        statement,
        ast::Stmt::FunctionDef(_)
            | ast::Stmt::ClassDef(_)
            | ast::Stmt::If(_)
            | ast::Stmt::For(_)
            | ast::Stmt::While(_)
            | ast::Stmt::With(_)
            | ast::Stmt::Try(_)
            | ast::Stmt::Match(_)
    ) || matches!(statement, ast::Stmt::Let(stmt) if !stmt.orelse.is_empty())
}

/// The language an annotation declares, from `Annotated[T, "language=<id>"]`.
///
/// [PEP 593](https://peps.python.org/pep-0593/) put `Annotated`'s metadata there
/// for exactly this: a value a tool agrees to read, which the type checker
/// passes through untouched. So a marked parameter is still a `str` parameter,
/// and marking one cannot make working code stop checking.
fn language_of_annotation(annotation: &ast::Expr) -> Option<String> {
    let ast::Expr::Subscript(subscript) = annotation else {
        return None;
    };
    if !is_annotated(&subscript.value) {
        return None;
    }
    let ast::Expr::Tuple(arguments) = subscript.slice.as_ref() else {
        return None;
    };
    // The first element is the type itself; the rest is the metadata.
    arguments
        .elts
        .iter()
        .skip(1)
        .find_map(|element| match element {
            ast::Expr::StringLiteral(string) => language_from_marker(string.value.to_str()),
            _ => None,
        })
}

/// Whether an expression spells `Annotated`, however it was imported.
fn is_annotated(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Name(name) => name.id.as_str() == "Annotated",
        ast::Expr::Attribute(attribute) => attribute.attr.as_str() == "Annotated",
        _ => false,
    }
}

/// The string literals in one statement's own expressions.
#[derive(Default)]
struct StringLiteralCollector<'a> {
    /// How many statements the walk has entered, so that the one it started at
    /// is entered and everything nested inside it is not.
    depth: usize,
    found: Vec<&'a ast::ExprStringLiteral>,
}

impl<'a> SourceOrderVisitor<'a> for StringLiteralCollector<'a> {
    fn enter_node(&mut self, node: AnyNodeRef<'a>) -> TraversalSignal {
        if node.is_statement() {
            self.depth += 1;
            if self.depth > 1 {
                return TraversalSignal::Skip;
            }
        }
        TraversalSignal::Traverse
    }

    fn visit_expr(&mut self, expr: &'a ast::Expr) {
        if let ast::Expr::StringLiteral(string) = expr {
            self.found.push(string);
        }
        walk_expr(self, expr);
    }
}

/// The calls a parameter is handed to, unchanged, inside a function body.
struct PassThroughUses<'a> {
    name: &'a str,
    /// The call and argument index of each use as an argument.
    found: Vec<(&'a ast::ExprCall, usize)>,
    /// Whether the body assigns the name, which makes every use of it ambiguous.
    rebound: bool,
}

impl<'a> PassThroughUses<'a> {
    fn new(name: &'a str) -> Self {
        Self {
            name,
            found: Vec::new(),
            rebound: false,
        }
    }
}

impl<'a> SourceOrderVisitor<'a> for PassThroughUses<'a> {
    fn enter_node(&mut self, node: AnyNodeRef<'a>) -> TraversalSignal {
        // A nested scope may bind the same name to something else entirely, and
        // deciding which binding a use means is more than this walk can do.
        match node {
            AnyNodeRef::StmtFunctionDef(_)
            | AnyNodeRef::StmtClassDef(_)
            | AnyNodeRef::ExprLambda(_) => TraversalSignal::Skip,
            _ => TraversalSignal::Traverse,
        }
    }

    fn visit_stmt(&mut self, statement: &'a ast::Stmt) {
        if binds_name(statement, self.name) {
            self.rebound = true;
        }
        walk_stmt(self, statement);
    }

    fn visit_expr(&mut self, expr: &'a ast::Expr) {
        if let ast::Expr::Call(call) = expr {
            for (index, argument) in call.arguments.iter_source_order().enumerate() {
                if let ast::Expr::Name(name) = argument.value()
                    && name.id.as_str() == self.name
                {
                    self.found.push((call, index));
                }
            }
        }
        walk_expr(self, expr);
    }
}

/// Whether a statement binds `name` to something new.
fn binds_name(statement: &ast::Stmt, name: &str) -> bool {
    let mut bound = false;
    let mut note = |target: &ast::Expr| {
        if let ast::Expr::Name(bound_name) = target
            && bound_name.id.as_str() == name
        {
            bound = true;
        }
    };
    match statement {
        ast::Stmt::Assign(assign) => assign.targets.iter().for_each(&mut note),
        ast::Stmt::AnnAssign(assign) => note(&assign.target),
        ast::Stmt::AugAssign(assign) => note(&assign.target),
        ast::Stmt::For(for_statement) => note(&for_statement.target),
        ast::Stmt::With(with_statement) => {
            for item in &with_statement.items {
                if let Some(target) = &item.optional_vars {
                    note(target);
                }
            }
        }
        _ => {}
    }
    bound
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{CursorTest, IntoDiagnostic};
    use insta::assert_snapshot;
    use ruff_db::diagnostic::{Annotation, Diagnostic, DiagnosticId, LintName, Severity, Span};
    use ruff_db::files::File;

    impl CursorTest {
        fn injections(&self) -> String {
            let found = injections(&self.db, self.program_file(self.cursor.file));
            if found.is_empty() {
                return "no injections".to_string();
            }
            let file = self.cursor.file;
            self.render_diagnostics(found.iter().map(|injection| FoundInjection {
                file,
                injection: injection.clone(),
            }))
        }
    }

    /// A file with nothing but the source under test in it. The cursor the
    /// harness insists on is parked at the end, where it marks nothing.
    fn injection_test(source: &str) -> CursorTest {
        CursorTest::builder()
            .source("main.by", format!("{source}<CURSOR>"))
            .build()
    }

    /// The same, in a file python's rules apply to.
    fn python_injection_test(source: &str) -> CursorTest {
        CursorTest::builder()
            .source("main.py", format!("{source}<CURSOR>"))
            .build()
    }

    struct FoundInjection {
        file: File,
        injection: Injection,
    }

    impl IntoDiagnostic for FoundInjection {
        fn into_diagnostic(self) -> Diagnostic {
            let mut ranges = self.injection.ranges.into_iter();
            let mut main = Diagnostic::new(
                DiagnosticId::Lint(LintName::of("injection")),
                Severity::Info,
                format!(
                    "{} ({}{})",
                    self.injection.language,
                    self.injection.origin.as_str(),
                    if self.injection.checked {
                        ", checked"
                    } else {
                        ""
                    }
                ),
            );
            let first = ranges.next().expect("an injection to cover something");
            main.annotate(Annotation::primary(Span::from(self.file).with_range(first)));
            for range in ranges {
                main.annotate(Annotation::secondary(
                    Span::from(self.file).with_range(range),
                ));
            }
            main
        }
    }

    #[test]
    fn comment_marks_the_statement_below_it() {
        let test = injection_test(
            "\
# language=javascript
script = \"const x = 1\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: javascript (comment)
         --> main.by:2:11
          |
        2 | script = "const x = 1"
          |           ^^^^^^^^^^^
        "#);
    }

    #[test]
    fn a_comment_that_is_not_a_marker_marks_nothing() {
        let test = injection_test(
            "\
# just a comment
script = \"const x = 1\"
",
        );

        assert_snapshot!(test.injections(), @"no injections");
    }

    #[test]
    fn the_marked_language_is_whatever_was_written() {
        let test = injection_test(
            "\
# language=basedpython
snippet = \"None\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: basedpython (comment)
         --> main.by:2:12
          |
        2 | snippet = "None"
          |            ^^^^
        "#);
    }

    #[test]
    fn a_note_below_the_marker_does_not_break_it() {
        let test = injection_test(
            "\
# language=javascript
# what this runs, and why
script = \"const x = 1\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: javascript (comment)
         --> main.by:3:11
          |
        3 | script = "const x = 1"
          |           ^^^^^^^^^^^
        "#);
    }

    #[test]
    fn a_statement_between_takes_the_marker() {
        let test = injection_test(
            "\
# language=javascript
first = \"const x = 1\"
second = \"not javascript\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: javascript (comment)
         --> main.by:2:10
          |
        2 | first = "const x = 1"
          |          ^^^^^^^^^^^
        "#);
    }

    #[test]
    fn a_marker_above_a_def_reaches_its_signature_and_not_its_body() {
        let test = injection_test(
            "\
# language=javascript
def f(source = \"const x = 1\"):
    other = \"not javascript\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: javascript (comment)
         --> main.by:2:17
          |
        2 | def f(source = "const x = 1"):
          |                 ^^^^^^^^^^^
        "#);
    }

    /// basedpython dedents a triple-quoted string, so the text such a literal
    /// stands for is not the run of source between its quotes: it is what is
    /// left of each line after the indentation the code around it put there.
    /// An editor told otherwise would read the fragment one indent deeper than
    /// the program will, and would put an indent on every line of it.
    #[test]
    fn a_dedented_string_reports_the_text_it_stands_for() {
        let test = injection_test(
            "\
def render():
    # language=html
    page = \"\"\"
    <div>
    asdf
    </div>
    \"\"\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: html (comment)
         --> main.by:4:5
          |
        4 |     <div>
          |     ^^^^^
        5 |     asdf
          |     ----
        6 |     </div>
          |     ------
        "#);
    }

    /// A blank line inside a dedented string is erased entirely, exactly as the
    /// transpiler erases it, and what is left of it is the newline that ended
    /// it. Reporting the whitespace as content would put it in the fragment.
    #[test]
    fn a_blank_line_in_a_dedented_string_contributes_only_its_newline() {
        let test = injection_test(
            "\
def render():
    # language=html
    page = \"\"\"
    <div>

    </div>
    \"\"\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: html (comment)
         --> main.by:4:5
          |
        4 |     <div>
          |     ^^^^^
        5 |
          | -
        6 |     </div>
          |     ------
        "#);
    }

    /// a `\` ending the last line of a dedented string would continue it onto the
    /// newline the dedent drops, so the string has no dedented reading: the
    /// transpiler reports it and the parser keeps it as written, and so does the
    /// fragment
    #[test]
    fn a_string_the_dedent_cannot_read_is_reported_as_written() {
        let test = injection_test(
            "\
def render():
    # language=html
    page = \"\"\"
    <div>\\
    \"\"\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: html (comment)
         --> main.by:3:15
          |
        3 |       page = """
          |  _______________^
        4 | |     <div>\
        5 | |     """
          | |____^
        "#);
    }

    /// python does not dedent a triple-quoted string, so in a python file the
    /// text the literal stands for is the whole run between its quotes,
    /// indentation and both newlines included. Reporting the dedented runs there
    /// would hand an editor a fragment the program does not hold.
    #[test]
    fn a_python_file_is_not_dedented() {
        let test = python_injection_test(
            "\
def render():
    # language=html
    page = \"\"\"
    <div>
    asdf
    </div>
    \"\"\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: html (comment)
         --> main.py:3:15
          |
        3 |       page = """
          |  _______________^
        4 | |     <div>
        5 | |     asdf
        6 | |     </div>
        7 | |     """
          | |____^
        "#);
    }

    /// The transpiler dedents a lone triple-quoted literal and leaves a
    /// concatenation as written, so a fragment written as several adjacent
    /// literals keeps its indentation and is reported with it.
    ///
    /// Dedenting one half of a concatenation would report a fragment that no
    /// stage of the language agrees with.
    #[test]
    fn a_concatenated_triple_quoted_part_is_not_dedented() {
        let test = injection_test(
            "\
def render():
    # language=html
    page = \"\"\"
    <div>
    \"\"\" \"</div>\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: html (comment)
         --> main.by:3:15
          |
        3 |       page = """
          |  _______________^
        4 | |     <div>
        5 | |     """ "</div>"
          | |____^     ------
        "#);
    }

    #[test]
    fn concatenated_parts_are_one_fragment() {
        let test = injection_test(
            "\
# language=sql
query = \"SELECT *\" \" FROM t\"
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: sql (comment)
         --> main.by:2:10
          |
        2 | query = "SELECT *" " FROM t"
          |          ^^^^^^^^   -------
        "#);
    }

    #[test]
    fn a_parameter_declares_what_it_is_handed() {
        let test = injection_test(
            "\
from typing import Annotated

def run(source: Annotated[str, \"language=javascript\"]): ...

run(\"const x = 1\")
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: javascript (declared)
         --> main.by:5:6
          |
        5 | run("const x = 1")
          |      ^^^^^^^^^^^
        "#);
    }

    #[test]
    fn a_keyword_argument_is_matched_to_its_parameter() {
        let test = injection_test(
            "\
from typing import Annotated

def run(first: str, source: Annotated[str, \"language=javascript\"]): ...

run(source=\"const x = 1\", first=\"plain\")
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: javascript (declared)
         --> main.by:5:13
          |
        5 | run(source="const x = 1", first="plain")
          |             ^^^^^^^^^^^
        "#);
    }

    #[test]
    fn the_language_travels_through_a_parameter_passed_straight_on() {
        let test = injection_test(
            "\
from typing import Annotated

def f1(s: Annotated[str, \"language=basedpython\"]): ...

def f2(s: str):
    f1(s)

f2(\"None\")
",
        );

        assert_snapshot!(test.injections(), @r#"
        info[injection]: basedpython (propagated)
         --> main.by:8:5
          |
        8 | f2("None")
          |     ^^^^
        "#);
    }

    #[test]
    fn a_rebound_parameter_stops_the_language_travelling() {
        let test = injection_test(
            "\
from typing import Annotated

def f1(s: Annotated[str, \"language=basedpython\"]): ...

def f2(s: str):
    s = \"something else\"
    f1(s)

f2(\"None\")
",
        );

        assert_snapshot!(test.injections(), @"no injections");
    }

    #[test]
    fn the_language_travels_across_modules() {
        let test = CursorTest::builder()
            .source(
                "runner.by",
                "\
from typing import Annotated

def run(source: Annotated[str, \"language=javascript\"]): ...
",
            )
            .source(
                "main.by",
                "\
from runner import run

def run_later(source: str):
    run(source)

run_later(\"const x = 1\")<CURSOR>
",
            )
            .build();

        assert_snapshot!(test.injections(), @r#"
        info[injection]: javascript (propagated)
         --> main.by:6:12
          |
        6 | run_later("const x = 1")
          |            ^^^^^^^^^^^
        "#);
    }

    #[test]
    fn a_marker_trailing_the_statement_marks_it() {
        let test = injection_test(
            "\
query = \"select * from users\"  # language=sql
other = \"not marked\"<CURSOR>
",
        );
        assert_snapshot!(test.injections(), @r#"
        info[injection]: sql (comment)
         --> main.by:1:10
          |
        1 | query = "select * from users"  # language=sql
          |          ^^^^^^^^^^^^^^^^^^^
        "#);
    }

    #[test]
    fn a_trailing_marker_after_a_second_statement_is_that_one_s() {
        let test = injection_test(
            "\
first = \"a\"; second = \"b\"  # language=sql<CURSOR>
",
        );
        assert_snapshot!(test.injections(), @r#"
        info[injection]: sql (comment)
         --> main.by:1:24
          |
        1 | first = "a"; second = "b"  # language=sql
          |                        ^
        "#);
    }

    /// what `re.compile` and the other `re` functions take as their pattern is python's regular
    /// expression syntax, resolved through the call rather than read off the name `re`
    #[test]
    fn a_re_pattern_is_python_s_regular_expressions() {
        let test = injection_test(
            "\
import re
from re import sub as replace

word = re.compile(\"(?P<word>\\\\w+)\")
replace(\"a+\", \"b\", \"aaa\")
re.split(\",\", \"a,b\")<CURSOR>
",
        );
        assert_snapshot!(test.injections(), @r#"
        info[injection]: PythonRegExp (declared, checked)
         --> main.by:4:20
          |
        4 | word = re.compile("(?P<word>\\w+)")
          |                    ^^^^^^^^^^^^^^

        info[injection]: PythonRegExp (declared, checked)
         --> main.by:5:10
          |
        5 | replace("a+", "b", "aaa")
          |          ^^

        info[injection]: PythonRegExp (declared, checked)
         --> main.by:6:11
          |
        6 | re.split(",", "a,b")
          |           ^
        "#);
    }

    /// `invalid-regex` checks a pattern whose text and flags it can read, however the language
    /// was decided, and leaves the rest to the editor: one whose flags it cannot read, and one
    /// handed on through a parameter, whose text it does not know at the `re` call
    #[test]
    fn a_re_pattern_by_checks_is_marked_checked() {
        let test = injection_test(
            "\
import re

def flags() -> int: ...

re.compile(\"a+\", re.IGNORECASE | re.VERBOSE)
re.compile(\"a+\", flags())
# language=RegExp
re.match(\"b+\", \"bbb\")

def find(pattern: str, text: str):
    return re.search(pattern, text)

find(\"[0-9]+\", \"abc 123\")
",
        );
        assert_snapshot!(test.injections(), @r#"
        info[injection]: PythonRegExp (declared, checked)
         --> main.by:5:13
          |
        5 | re.compile("a+", re.IGNORECASE | re.VERBOSE)
          |             ^^

        info[injection]: PythonRegExp (declared)
         --> main.by:6:13
          |
        6 | re.compile("a+", flags())
          |             ^^

        info[injection]: RegExp (comment, checked)
         --> main.by:8:11
          |
        8 | re.match("b+", "bbb")
          |           ^^

        info[injection]: RegExp (comment)
         --> main.by:8:17
          |
        8 | re.match("b+", "bbb")
          |                 ^^^

        info[injection]: PythonRegExp (propagated)
          --> main.by:13:7
           |
        13 | find("[0-9]+", "abc 123")
           |       ^^^^^^
        "#);
    }

    #[test]
    fn a_re_pattern_travels_through_a_parameter_passed_straight_on() {
        let test = injection_test(
            "\
import re

def find(pattern: str, text: str):
    return re.search(pattern, text)

find(\"[0-9]+\", \"abc 123\")<CURSOR>
",
        );
        assert_snapshot!(test.injections(), @r#"
        info[injection]: PythonRegExp (propagated)
         --> main.by:6:7
          |
        6 | find("[0-9]+", "abc 123")
          |       ^^^^^^
        "#);
    }
}
