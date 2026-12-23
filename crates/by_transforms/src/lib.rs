pub mod columns;
pub mod config;
pub mod functions;
mod reverse_transforms;
pub mod runtime;
mod semantic_syntax;
pub(crate) mod source_map;
mod transforms;
mod type_fn_lowering;
pub(crate) mod type_info;

pub use config::{Config, FloatLiteralLowering, PythonVersion, SoundnessPositions};
pub use transforms::repeated_underscore::{
    UnderscoreLowerings, WrittenNames, positional_only_count, python_parameter_name,
    repeated_underscore_lowerings,
};
pub use transforms::soundness::{SoundnessSites, soundness_sites};
pub use type_fn_lowering::install_type_function_lowering;

/// A module's `main` as the program's command line — the reading the entry-point
/// guard and its argument parser are generated from.
pub mod entry_point {
    pub use crate::transforms::main_function::{
        Choice, CliSpelling, Converter, EntryParameter, EntryPoint, ParameterKind, entry_point,
        main_guards,
    };
}

use columns::{Columns, Runs};
use source_map::Replacement;
use transforms::own_line::OwnLines;
use transforms::quotes::WrittenQuotes;
use transforms::repeated_underscore::{CodeNames, PrivateNames, SynthesizedClasses};

use std::collections::{BTreeSet, HashSet};

use ruff_db::files::{File, system_path_to_file};
use ruff_db::system::{DbWithWritableSystem as _, SystemPath, SystemPathBuf};
use ruff_diagnostics::{Edit, Fix, IsolationLevel, SourceMap};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, Stmt};
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange, TextSize};
use salsa::Setter as _;
use ty_project::{ProjectMetadata, TestDb};

/// Creates a single-file in-memory database for transpilation, analysing at ty's newest
/// python.
///
/// The source is registered at `/input.by`.
pub(crate) fn make_in_memory_db(source: &str) -> (TestDb, File) {
    make_in_memory_db_at(source, PythonVersion::latest_ty())
}

/// a single-file db over `source` read as the python it is: transpiled output, which
/// python runs, and which is to be understood the way python understands it
fn make_in_memory_python_db(source: &str) -> (TestDb, File) {
    let mut db = TestDb::new(ProjectMetadata::new(
        ruff_python_ast::name::Name::new_static(""),
        SystemPathBuf::from("/"),
    ));
    db.init_program_with_python_version(PythonVersion::latest_ty())
        .expect("program init failed");
    db.write_file("/output.py", source)
        .expect("write file failed");
    let file = system_path_to_file(&db, "/output.py").expect("file not in db");
    (db, file)
}

/// [`make_in_memory_db`], analysing the source at `python_version`
fn make_in_memory_db_at(source: &str, python_version: PythonVersion) -> (TestDb, File) {
    install_type_function_lowering();
    let mut db = TestDb::new(ProjectMetadata::new(
        ruff_python_ast::name::Name::new_static(""),
        SystemPathBuf::from("/"),
    ));
    db.init_program_with_python_version(python_version)
        .expect("program init failed");
    db.write_file("/input.by", source)
        .expect("write file failed");
    let file = system_path_to_file(&db, "/input.by").expect("file not in db");
    (db, file)
}

/// A caller-supplied capability to build a *second* database over the same
/// project as the one it hands to [`transpile_typed`].
///
/// A pre-pass — erased-union reification, name qualification, enum lowering, moving
/// statements to lines of their own —
/// can rewrite the source before phase 0 runs, and phase 0's type-aware passes
/// must query a db whose contents are the source they walk. Given this
/// capability the transpiler keeps the real project (its metadata, search paths
/// and sibling files) and serves only the rewritten file from memory; without
/// it, phase 0 falls back to a single-file db that resolves nothing outside the
/// file — correct, but blind to imports.
///
/// The database must be a *new* one, not a clone: salsa handles cloned from one
/// database share storage, so the source override would be visible through the
/// caller's own db.
pub type RebuildProject<'a> = &'a dyn Fn() -> Option<Box<dyn ty_python_semantic::Db>>;

/// A rebuilt project db in which one file reads as rewritten source.
struct Overlaid {
    db: Box<dyn ty_python_semantic::Db>,
    file: File,
}

/// Rebuild the project db and serve `source` as the contents of `path`, so
/// type-aware passes see the rewritten source with the project still around it.
///
/// Returns `None` when the caller supplied no [`RebuildProject`], the rebuild
/// failed, or the rebuilt db doesn't hold `path` — every one of which leaves the
/// single-file fallback in place.
fn overlay_rewritten_source(
    rebuild: Option<RebuildProject<'_>>,
    path: &SystemPath,
    source: &str,
) -> Option<Overlaid> {
    let mut db = rebuild?()?;
    let file = system_path_to_file(&*db, path).ok()?;
    let text = ruff_db::source::source_text(&*db, file)
        .with_text(source.to_owned(), &SourceMap::default());
    file.set_source_text_override(&mut *db).to(Some(text));
    Some(Overlaid { db, file })
}

/// Qualify every context-sensitively resolved name (`a: Color = Red` →
/// `Color.Red`) against the *original* source — before the enum lowering
/// rewrites `enum class` to python, so ty resolves the same source it checks.
///
/// `project`, when `Some`, supplies the real project db + file so an enum
/// imported from another module resolves. Returns a borrowed `Cow` when nothing
/// was qualified, which is also the signal that the caller's db still matches
/// the source.
fn run_context_sensitive_phase<'a>(
    source: &'a str,
    db: &dyn ty_python_semantic::Db,
    file: File,
) -> (std::borrow::Cow<'a, str>, Option<Runs>) {
    let parsed = ruff_db::parsed::parsed_module(db, db.program_file(file).python_file(db)).load(db);
    if !parsed.errors().is_empty() {
        return (std::borrow::Cow::Borrowed(source), None);
    }
    let model = ty_python_semantic::LoweringModel::new(db, db.program_file(file));
    model.infer_in_check_order();
    transforms::context_sensitive::qualify(source, parsed.suite(), &model)
}

/// Give every erased-union parameter (`list[int] | list[str]`) a reified type
/// parameter, so the specialization travels with the call instead of being
/// asked of a value that erased it.
///
/// Runs *before* the phase-0 AST passes, like the qualification phase above and
/// for the same reason: phase 0 re-parses and re-infers its input, so the
/// passes that act on the rewrite see it as ordinary source. Edits stay within
/// the def header and the annotations, so line numbering is unaffected.
fn run_erased_union_phase<'a>(
    source: &'a str,
    db: &dyn ty_python_semantic::Db,
    file: File,
    config: &Config,
) -> (std::borrow::Cow<'a, str>, Option<Runs>) {
    // the reified parameter carries a call's specialization into the body, and a
    // stub has no body to carry it to. its declaration keeps the union written
    if config.is_stub {
        return (std::borrow::Cow::Borrowed(source), None);
    }
    let parsed = ruff_db::parsed::parsed_module(db, db.program_file(file).python_file(db)).load(db);
    if !parsed.errors().is_empty() {
        return (std::borrow::Cow::Borrowed(source), None);
    }
    let model = ty_python_semantic::LoweringModel::new(db, db.program_file(file));
    model.infer_in_check_order();
    transforms::erased_union::reify(source, parsed.suite(), &model, config.min_version)
}

/// Transpile `.by` source text to python without a project db (single-file:
/// type-aware passes see only this file). Used for stdin input and tests; the
/// file-backed [`transpile_typed`] resolves cross-module types.
///
/// the module is analysed at ty's newest python, whatever `config` targets. a
/// project analyses at its own version, which can differ in what the analysis
/// finds — a builtin a newer python adds, say — so [`transpile_analysed_at`]
/// takes one
pub fn transpile(source: &str, config: &Config) -> Result<String, String> {
    transpile_analysed_at(source, config, PythonVersion::latest_ty())
}

/// [`transpile`], analysing the module at `python_version`, as `by transpile`
/// analyses a project's modules at the project's version
pub fn transpile_analysed_at(
    source: &str,
    config: &Config,
    python_version: PythonVersion,
) -> Result<String, String> {
    transpile_with_report(source, config, python_version).map(|(output, _)| output)
}

/// Like [`transpile_analysed_at`], and also reports what the emitted python
/// needs installed to run.
fn transpile_with_report(
    source: &str,
    config: &Config,
    python_version: PythonVersion,
) -> Result<(String, RuntimeRequirements), String> {
    if config.is_python {
        return Ok((source.to_owned(), RuntimeRequirements::default()));
    }
    verify_destructuring_target(source, config).map_err(|e| e.message)?;

    // one db over the original source, shared by the qualification phase below
    // and — as long as nothing rewrites the source — by phase 0's type-aware
    // passes, which would otherwise build an identical one of their own
    let (local_db, local_file) = make_in_memory_db_at(source, python_version);
    let parsed = ruff_db::parsed::parsed_module(
        &local_db,
        ty_python_semantic::Db::program_file(&local_db, local_file).python_file(&local_db),
    )
    .load(&local_db);
    // what the author wrote, before any rewrite, so phase 3 can tell a helper
    // call the transpiler emitted from a name the program reads itself
    let author = AuthorNames::new(parsed.suite()).with_star_imports(
        &local_db,
        ty_python_semantic::Db::program_file(&local_db, local_file),
    );
    // the names the module spells as written, which a repeated `_` parameter is
    // numbered around and a lowering's typing name kept clear of. read before any
    // rewrite, as the native compiler reads them
    let code_names = CodeNames::of(parsed.suite());
    let written_names = WrittenNames::new(source).with_code(&code_names);
    let as_written = source;

    // --- Erased-union reification: give a `list[int] | list[str]` parameter a
    // reified type parameter, while the source is still the one ty checks ---
    let (reified, reified_columns) = run_erased_union_phase(source, &local_db, local_file, config);
    let reified_changed = matches!(reified, std::borrow::Cow::Owned(_));
    let source = reified.as_ref();

    // that rewrite edits signatures, so the qualification phase below needs a
    // db over what it is actually editing rather than the pre-rewrite source
    let rebuilt = reified_changed.then(|| make_in_memory_db_at(source, python_version));
    let (qualify_db, qualify_file) = match &rebuilt {
        Some((db, file)) => (db as &dyn ty_python_semantic::Db, *file),
        None => (&local_db as &dyn ty_python_semantic::Db, local_file),
    };

    // --- Context-sensitive resolution: qualify names resolved against their
    // expected type (`a: Color = Red` → `Color.Red`) while the source is still
    // the one ty checks ---
    let (qualified, qualified_columns) =
        run_context_sensitive_phase(source, qualify_db, qualify_file);
    let qualified_changed = matches!(qualified, std::borrow::Cow::Owned(_));
    let source = qualified.as_ref();

    // --- Enum lowering: rewrite `enum` sum types to Python before the main
    // pipeline, so member bodies (copied verbatim) are lowered downstream ---
    let enum_lowered = transforms::enums::lower(source, config);
    if let Some(first) = enum_lowered.errors.first() {
        return Err(first.clone());
    }

    // --- Shared lines: a statement that lowers to several gets a line of its own, so the
    // passes below can write them in the block it belongs to ---
    let own_lines = OwnLines::separate(enum_lowered.output.as_ref(), config.min_version);
    let source = OwnLines::output(own_lines.as_ref(), enum_lowered.output.as_ref());
    let working_source = source;
    let private_names = PrivateNames::decide(
        ty_python_semantic::private_symbols(&local_db, local_file)
            .iter()
            .map(ruff_python_ast::name::Name::as_str),
        &[as_written, source],
        ty_python_semantic::extension_backing_functions(&local_db, local_file),
    );
    let synthesized_classes = SynthesizedClasses::default();
    let quotes = WrittenQuotes::default();
    let written_names = written_names
        .with_private(&private_names)
        .with_synthesized(&synthesized_classes);

    // --- Phase 0: AST rewrite passes ---
    let unchanged = !reified_changed
        && !qualified_changed
        && own_lines.is_none()
        && matches!(enum_lowered.output, std::borrow::Cow::Borrowed(_));
    let told = std::cell::RefCell::new(std::collections::BTreeMap::new());
    let site_origin = transforms::call_site::SiteOrigin {
        by_source: as_written,
        file: ty_python_semantic::types::context_params::call_site_file(&local_db, local_file),
        working_columns: working_columns_against_by(
            source,
            as_written,
            [
                own_lines.as_ref().map(|moved| &moved.columns),
                enum_lowered.columns.as_ref(),
                qualified_columns.as_ref(),
                reified_columns.as_ref(),
            ],
        ),
    };
    let transforms::ast_driver::PhaseZero {
        output: source,
        errors: ast_errors,
        columns: phase0_columns,
        functions: phase0_functions,
        imports_typing_extensions,
        ..
    } = transforms::ast_driver::run_against_source(
        source,
        written_names,
        &quotes,
        config,
        if unchanged {
            transforms::ast_driver::SemanticSource::Project(&local_db, local_file)
        } else {
            transforms::ast_driver::SemanticSource::Fresh(python_version)
        },
        &told,
        &site_origin,
    );
    if let Some(first) = ast_errors.first() {
        return Err(first.clone());
    }
    let source = source.as_ref();

    // --- Phase 1: basedpython lowering ---
    let (db, file) = make_in_memory_db_at(source, python_version);
    let source_ref = ruff_db::source::source_text(&db, file);
    let src = source_ref.as_str();
    let module = ruff_db::parsed::parsed_module(
        &db,
        ty_python_semantic::Db::program_file(&db, file).python_file(&db),
    )
    .load(&db);
    let model = ty_python_semantic::LoweringModel::new(
        &db,
        ty_python_semantic::Db::program_file(&db, file),
    );
    if let Some(err) = module.errors().iter().find(|e| e.is_basedpython_only()) {
        return Err(err.to_string());
    }
    let LoweringResult {
        output,
        errors,
        columns: lowering_columns,
    } = run_lowering_phase(src, module.suite(), config);
    if let Some(first) = errors.first() {
        return Err(first.clone());
    }

    // --- Phase 2: import-redirect, surface-syntax cleanup, lazy-import marking ---
    let (final_output, redirect_columns, redirected) = run_import_redirect_phase(output, config);
    let requirements = RuntimeRequirements::new(
        config,
        imports_typing_extensions || redirected,
        told.into_inner(),
    );
    let (final_output, cleanup_columns) =
        run_anon_named_tuple_cleanup(final_output, written_names, &quotes, config)?;
    let (final_output, lazy_columns) = run_lazy_import_phase(
        final_output,
        config,
        written_names,
        &model.eagerly_imported_modules(),
        &model.eagerly_imported_names(),
        &quotes.texts(),
    )?;
    let (final_output, polyfill_columns) = run_version_polyfill_phase(final_output, config);

    // --- Phase 3: syntax verification ---
    verify_syntax(&final_output, &author).map_err(|e| e.message)?;
    verify_target_syntax(&final_output, config).map_err(|e| e.message)?;
    let described = Described {
        original: as_written,
        working: working_source,
        before_phase0: [
            own_lines.as_ref().map(|moved| &moved.columns),
            enum_lowered.columns.as_ref(),
            qualified_columns.as_ref(),
            reified_columns.as_ref(),
        ],
        after_phase0: [
            &lowering_columns,
            &redirect_columns,
            &cleanup_columns,
            &lazy_columns,
            &polyfill_columns,
        ],
    };
    functions::resolve(
        &final_output,
        &described.output_columns(phase0_columns, &final_output),
        &described.function_kinds(&phase0_functions),
    )
    .map_err(|e| e.message)?;

    Ok((final_output, requirements))
}

/// Transpile using ty's full type inference. `db` and `file` must already
/// have semantic analysis available (i.e. the file is indexed in the project).
///
/// Pipeline:
/// 1. **Lowering phase** — uses the supplied db (with salsa cache). Runs all
///    basedpython→python transforms; produces python source plus the preamble.
/// 2. **Import-redirect phase** — fresh in-memory db against the lowering
///    output. Rewrites `from typing import X` to `from typing_extensions import X`
///    where X is not yet in stdlib at the configured min version.
/// 3. **Syntax verification** — final parse to catch structural errors.
pub fn transpile_typed(
    db: &dyn ty_python_semantic::Db,
    file: File,
    config: &Config,
    rebuild: Option<RebuildProject<'_>>,
) -> Result<String, TranspileError> {
    transpile_typed_with_map(db, file, config, rebuild).map(|(out, _)| out)
}

/// Like [`transpile_typed`] but also returns a line table mapping each output
/// line (0-indexed) back to the originating `.by` line, or `None` for generated
/// lines (preambles, synthesized classes). Used by `by run` to rewrite runtime
/// tracebacks into `.by` coordinates.
///
/// On failure, [`TranspileError::output_range`] (a span in the generated python)
/// is mapped back to the originating `.by` range here, so the caller can render
/// a source-annotated diagnostic.
pub(crate) fn transpile_typed_with_map(
    db: &dyn ty_python_semantic::Db,
    file: File,
    config: &Config,
    rebuild: Option<RebuildProject<'_>>,
) -> Result<(String, Vec<Option<u32>>), TranspileError> {
    transpile_typed_with_report(db, file, config, rebuild)
        .map(|report| (report.python, report.line_map))
}

/// What the emitted python needs at run time that the standard library does not
/// provide.
///
/// Lowering for an older python can put a name in the output that only
/// `typing_extensions` has there — `Self` on 3.9, say. That is a real dependency
/// of the built artifact, and nothing in the source says so, which is why the
/// transpile is what reports it: a wheel that shipped without it would install
/// cleanly and fail on the first import.
///
/// An import the author wrote is theirs to declare, but a name the lowering itself reads is
/// needed whether or not the module already imports it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RuntimeRequirements {
    typing_extensions: bool,
    /// what the runtime is to be told of each class of a stub the module reads as a type, a row
    /// of python data by the path that names what it describes
    told: std::collections::BTreeMap<String, String>,
}

/// What the emitted python needs when lowering reached for `typing_extensions`.
///
/// One floor for every name rather than one per name: which release of
/// `typing_extensions` first carried each backport is not something the emitted
/// code records, and a floor too low is a wheel that installs and then fails on
/// an import. It has to cover every name
/// [`ty_python_semantic::basedpython_typing_added_in`] can redirect, which is why
/// it lives beside the pass that does the redirecting rather than beside the
/// command that reports it. The lowerings that write an import of their own are
/// covered too, and the newest name any of them takes is `Sentinel`, from 4.14.
const TYPING_EXTENSIONS_REQUIREMENT: &str = "typing_extensions>=4.14";

impl RuntimeRequirements {
    /// What a module written for `config` needs, `imports_typing_extensions` saying whether the
    /// lowering wrote an import of it.
    fn new(
        config: &Config,
        imports_typing_extensions: bool,
        told: std::collections::BTreeMap<String, String>,
    ) -> Self {
        Self {
            // a stub is never imported, and the checker that reads it brings
            // its own `typing_extensions`
            typing_extensions: imports_typing_extensions && !config.is_stub,
            told,
        }
    }

    /// Fold in what another module needed.
    pub fn merge(&mut self, other: Self) {
        self.typing_extensions |= other.typing_extensions;
        self.told.extend(other.told);
    }

    /// What the runtime is to be told of the classes of a stub the program reads as types, which
    /// whatever holds the program's helpers holds.
    pub fn told(&self) -> &std::collections::BTreeMap<String, String> {
        &self.told
    }

    /// The requirements, spelled the way a `[project] dependencies` entry is.
    ///
    /// A list rather than a set of flags, so that a second requirement is a line
    /// here instead of an edit at every place a caller asks what is needed.
    pub fn specifiers(&self) -> Vec<&'static str> {
        let mut specifiers = Vec::new();
        if self.typing_extensions {
            specifiers.push(TYPING_EXTENSIONS_REQUIREMENT);
        }
        specifiers
    }
}

/// what a transpile answers of the python it wrote
#[derive(Debug)]
pub struct TranspileReport {
    /// the python
    pub python: String,
    /// for each of its lines the `.by` line it came from
    pub line_map: Vec<Option<u32>>,
    /// for each of its lines which columns are the `.by`'s text, and where in the `.by` that text is
    pub columns: Columns,
    /// what the python needs installed to run
    pub requirements: RuntimeRequirements,
    /// each function it defines that the transpiler wrote or renamed, and what it stands for
    pub functions: functions::Functions,
}

/// the class of python's exception a syntax error of a module's source is raised as
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxErrorClass {
    SyntaxError,
    /// an indentation python does not expect, a dedent to none of the indentations open, or a
    /// clause with no indented block after it
    IndentationError,
    /// an indentation that tabs and spaces measure in different orders
    TabError,
}

impl SyntaxErrorClass {
    /// the name of python's exception
    pub const fn name(self) -> &'static str {
        match self {
            Self::SyntaxError => "SyntaxError",
            Self::IndentationError => "IndentationError",
            Self::TabError => "TabError",
        }
    }
}

/// a syntax error of the source of a module, which python would raise as it compiled the module
#[derive(Clone, Debug)]
pub struct SourceSyntaxError {
    pub class: SyntaxErrorClass,
    /// the error as the parser words it
    pub message: String,
    /// where it is in the source, `None` for one python names no place of
    pub range: Option<ruff_text_size::TextRange>,
}

/// the first syntax error of the source of `file`, for the python it targets: one the parser
/// found, or failing that, syntax the target python does not have, which the lowering keeps as it
/// is. no transpile of it can lower past it
pub fn first_source_syntax_error(
    db: &dyn ty_python_semantic::Db,
    file: File,
) -> Option<SourceSyntaxError> {
    use ruff_python_parser::{LexicalErrorType, ParseErrorType};

    let parsed = ruff_db::parsed::parsed_module(
        db,
        ty_python_semantic::Db::program_file(db, file).python_file(db),
    )
    .load(db);
    if let Some(first) = parsed.errors().first() {
        // python's class for each kind of error the parser has. a null byte is python's own
        // refusal of the whole source, which names no place in it
        let (class, message, range) = match &first.error {
            ParseErrorType::Lexical(LexicalErrorType::UnrecognizedToken { tok: '\0' }) => (
                SyntaxErrorClass::SyntaxError,
                "source code cannot contain null bytes".to_owned(),
                None,
            ),
            ParseErrorType::UnexpectedIndentation
            | ParseErrorType::ExpectedIndentedBlock(_)
            | ParseErrorType::Lexical(LexicalErrorType::IndentationError) => (
                SyntaxErrorClass::IndentationError,
                first.error.to_string(),
                Some(first.location),
            ),
            ParseErrorType::Lexical(LexicalErrorType::TabError) => (
                SyntaxErrorClass::TabError,
                first.error.to_string(),
                Some(first.location),
            ),
            error => (
                SyntaxErrorClass::SyntaxError,
                error.to_string(),
                Some(first.location),
            ),
        };
        return Some(SourceSyntaxError {
            class,
            message,
            range,
        });
    }
    let unsupported = parsed.unsupported_syntax_errors().first()?;
    Some(SourceSyntaxError {
        class: SyntaxErrorClass::SyntaxError,
        message: unsupported.to_string(),
        range: Some(unsupported.range),
    })
}

/// [`first_source_syntax_error`], as the transpile of `file` fails for it
pub fn source_syntax_error(db: &dyn ty_python_semantic::Db, file: File) -> Option<TranspileError> {
    let error = first_source_syntax_error(db, file)?;
    Some(TranspileError {
        message: error.message,
        output_range: None,
        by_range: error.range,
        kind: TranspileErrorKind::SourceSyntax,
    })
}

/// Like `transpile_typed_with_map`, and also reports what the emitted python
/// needs installed to run, and which columns of it are the `.by`'s text.
pub fn transpile_typed_with_report(
    db: &dyn ty_python_semantic::Db,
    file: File,
    config: &Config,
    rebuild: Option<RebuildProject<'_>>,
) -> Result<TranspileReport, TranspileError> {
    // whether the output is a stub is a fact about the file rather than about
    // the command that asked for it. `by build` hands every source it stages
    // the one config, so a flag each caller had to set would go unset there
    // so is whether its python is written for other tools to read: the setting can differ
    // between the project, an override and a script's own block, and the checker models
    // the module from the file's own
    install_type_function_lowering();
    let config = &Config {
        is_stub: file.source_type(db).is_stub(),
        compatibility: db.analysis_settings(file).compatibility,
        ..config.clone()
    };
    let source_ref = ruff_db::source::source_text(db, file);
    let original_source = source_ref.as_str();
    if config.is_python {
        let out = original_source.to_owned();
        return Ok(TranspileReport {
            python: out,
            line_map: source_map::line_table(original_source, &[]),
            columns: columns::answered(columns::identity(original_source)),
            requirements: RuntimeRequirements::default(),
            functions: Vec::new(),
        });
    }
    if let Some(error) = source_syntax_error(db, file) {
        return Err(error);
    }
    verify_destructuring_target(original_source, config)?;

    let parsed = ruff_db::parsed::parsed_module(
        db,
        ty_python_semantic::Db::program_file(db, file).python_file(db),
    )
    .load(db);
    let author = AuthorNames::new(parsed.suite())
        .with_star_imports(db, ty_python_semantic::Db::program_file(db, file));
    // the names the module spells as written, which a repeated `_` parameter is
    // numbered around and a lowering's typing name kept clear of. read before any
    // rewrite, as the native compiler reads them
    let code_names = CodeNames::of(parsed.suite());
    let written_names = WrittenNames::new(original_source).with_code(&code_names);

    // erased-union reification: give a `list[int] | list[str]` parameter a
    // reified type parameter, against the source ty checks. edits stay inside
    // the def header and the annotations, so line correspondence is unaffected
    let (reified, reified_columns) = run_erased_union_phase(original_source, db, file, config);
    let reified_changed = matches!(reified, std::borrow::Cow::Owned(_));

    // that rewrite edits signatures, so qualification needs a db over what it
    // is actually editing rather than the project file. that db, and any other
    // this module is analysed in on its own, analyses at the project's version
    let project_version = db.python_version_with_source(file).version;
    let rebuilt = reified_changed.then(|| make_in_memory_db_at(reified.as_ref(), project_version));
    let (qualify_db, qualify_file) = match &rebuilt {
        Some((rebuilt_db, rebuilt_file)) => {
            (rebuilt_db as &dyn ty_python_semantic::Db, *rebuilt_file)
        }
        None => (db, file),
    };

    // context-sensitive resolution: qualify names resolved against their expected
    // type (`a: Color = Red` → `Color.Red`) against the source ty checks, before
    // the enum lowering rewrites it. a within-line rewrite, so line
    // correspondence is unaffected
    let (qualified, qualified_columns) =
        run_context_sensitive_phase(reified.as_ref(), qualify_db, qualify_file);
    let qualified_changed = matches!(qualified, std::borrow::Cow::Owned(_));

    // enum lowering: rewrite `enum` sum types to Python first. when it fires,
    // the working source differs from the project file, so type-aware passes
    // and the final lowering run against a single-file db built from it
    let enum_lowered = transforms::enums::lower(qualified.as_ref(), config);
    if let Some(first) = enum_lowered.errors.first() {
        return Err(first.clone().into());
    }

    // a statement that lowers to several gets a line of its own
    let own_lines = OwnLines::separate(enum_lowered.output.as_ref(), config.min_version);
    let working_source = OwnLines::output(own_lines.as_ref(), enum_lowered.output.as_ref());
    let private_names = PrivateNames::decide(
        ty_python_semantic::private_symbols(db, file)
            .iter()
            .map(ruff_python_ast::name::Name::as_str),
        &[original_source, working_source],
        ty_python_semantic::extension_backing_functions(db, file),
    );
    let synthesized_classes = SynthesizedClasses::default();
    let quotes = WrittenQuotes::default();
    let written_names = written_names
        .with_private(&private_names)
        .with_synthesized(&synthesized_classes);
    // two independent facts, deliberately kept apart: `enum_changed` says the
    // enum phase *renumbered lines*, so the final map must compose through its
    // line map (which is empty when it didn't fire, and would map every line to
    // nothing). `source_changed` says the working source no longer matches the
    // project file, so a single-file db is needed. qualification changes the
    // second without changing the first — it only ever edits within a line
    let enum_changed = matches!(enum_lowered.output, std::borrow::Cow::Owned(_));
    let source_changed =
        reified_changed || qualified_changed || enum_changed || own_lines.is_some();

    // phase 0: AST passes. type-aware passes resolve cross-module imports from
    // the project db; when a pre-pass rewrote the source, that db is rebuilt
    // over the rewritten text rather than given up, so an enum or a qualified
    // name elsewhere in the file doesn't blind them. `phase0_map` maps spliced
    // lines → working (post-enum) lines
    let overlaid = if source_changed {
        file.path(db)
            .as_system_path()
            .and_then(|path| overlay_rewritten_source(rebuild, path, working_source))
    } else {
        None
    };
    let project = match &overlaid {
        Some(overlaid) => {
            transforms::ast_driver::SemanticSource::Project(&*overlaid.db, overlaid.file)
        }
        None if source_changed => transforms::ast_driver::SemanticSource::Fresh(project_version),
        None => transforms::ast_driver::SemanticSource::Project(db, file),
    };
    // which imports must stay eager, computed against the *project* db: a
    // single-file db cannot resolve the modules that declare the conformances
    let eager_model = ty_python_semantic::LoweringModel::new(db, db.program_file(file));
    let eager_imports = eager_model.eagerly_imported_modules();
    let eager_names = eager_model.eagerly_imported_names();
    let told = std::cell::RefCell::new(std::collections::BTreeMap::new());
    let site_origin = transforms::call_site::SiteOrigin {
        by_source: original_source,
        file: ty_python_semantic::types::context_params::call_site_file(db, file),
        working_columns: working_columns_against_by(
            working_source,
            original_source,
            [
                own_lines.as_ref().map(|moved| &moved.columns),
                enum_lowered.columns.as_ref(),
                qualified_columns.as_ref(),
                reified_columns.as_ref(),
            ],
        ),
    };
    let transforms::ast_driver::PhaseZero {
        output: spliced,
        errors: ast_errors,
        line_map: phase0_map,
        columns: phase0_columns,
        functions: phase0_functions,
        imports_typing_extensions,
    } = transforms::ast_driver::run_against_source(
        working_source,
        written_names,
        &quotes,
        config,
        project,
        &told,
        &site_origin,
    );
    if let Some(first) = ast_errors.first() {
        return Err(first.clone().into());
    }
    let spliced_lines = line_count(spliced.as_ref());
    let (output, errors, lowering_columns) = if let std::borrow::Cow::Owned(modified) = spliced {
        let (local_db, local_file) = make_in_memory_db(&modified);
        let local_source_ref = ruff_db::source::source_text(&local_db, local_file);
        let src = local_source_ref.as_str();
        let module = ruff_db::parsed::parsed_module(
            &local_db,
            ty_python_semantic::Db::program_file(&local_db, local_file).python_file(&local_db),
        )
        .load(&local_db);
        let LoweringResult {
            output,
            errors,
            columns,
        } = run_lowering_phase(src, module.suite(), config);
        (output, errors, columns)
    } else if source_changed {
        // ast_driver made no further changes, but the working source differs
        // from the project file — parse it in a single-file db
        let (local_db, local_file) = make_in_memory_db(working_source);
        let local_source_ref = ruff_db::source::source_text(&local_db, local_file);
        let src = local_source_ref.as_str();
        let module = ruff_db::parsed::parsed_module(
            &local_db,
            ty_python_semantic::Db::program_file(&local_db, local_file).python_file(&local_db),
        )
        .load(&local_db);
        let LoweringResult {
            output,
            errors,
            columns,
        } = run_lowering_phase(src, module.suite(), config);
        (output, errors, columns)
    } else {
        let module =
            ruff_db::parsed::parsed_module(db, db.program_file(file).python_file(db)).load(db);
        let LoweringResult {
            output,
            errors,
            columns,
        } = run_lowering_phase(original_source, module.suite(), config);
        (output, errors, columns)
    };
    if let Some(first) = errors.first() {
        return Err(first.clone().into());
    }

    let (final_output, redirect_columns, redirected) = run_import_redirect_phase(output, config);
    let requirements = RuntimeRequirements::new(
        config,
        imports_typing_extensions || redirected,
        told.into_inner(),
    );
    let (final_output, cleanup_columns) =
        run_anon_named_tuple_cleanup(final_output, written_names, &quotes, config)?;
    let (final_output, lazy_columns) = run_lazy_import_phase(
        final_output,
        config,
        written_names,
        &eager_imports,
        &eager_names,
        &quotes.texts(),
    )?;
    let (final_output, polyfill_columns) = run_version_polyfill_phase(final_output, config);

    let described = Described {
        original: original_source,
        working: working_source,
        before_phase0: [
            own_lines.as_ref().map(|moved| &moved.columns),
            enum_lowered.columns.as_ref(),
            qualified_columns.as_ref(),
            reified_columns.as_ref(),
        ],
        after_phase0: [
            &lowering_columns,
            &redirect_columns,
            &cleanup_columns,
            &lazy_columns,
            &polyfill_columns,
        ],
    };
    let output_columns = described.output_columns(phase0_columns, &final_output);

    // phases 1-2c only prepend preambles at the top and edit within lines, so
    // the spliced body keeps its line correspondence: prepend one `None` per
    // generated leading line to lift `phase0_map` into final-output coordinates.
    // when the enum phase fired, or a statement was moved to a line of its own, also
    // compose `working → original .by` lines.
    //
    // both sides are counted in lines rather than `\n`s, and deliberately: a
    // phase between the two that only supplied a missing final terminator has
    // added no line, and counting terminators would read that as one more
    // prepended line and shift every entry after the preamble by one
    let prepended = line_count(&final_output).saturating_sub(spliced_lines);
    let composed = own_lines
        .iter()
        .map(|moved| &moved.line_map)
        .chain(enum_changed.then_some(&enum_lowered.line_map))
        .fold(phase0_map, |map, inner| {
            map.into_iter()
                .map(|line| line.and_then(|line| inner.get(line as usize).copied().flatten()))
                .collect::<Vec<Option<u32>>>()
        });
    // the module docstring stays first, so the generated lines land after it —
    // its lines keep their own mapping ahead of the `None`s
    let kept =
        newline_count(&final_output[..transforms::source_util::docstring_end(&final_output)])
            .min(composed.len());
    let mut line_map: Vec<Option<u32>> = Vec::with_capacity(prepended + composed.len());
    line_map.extend(composed[..kept].iter().copied());
    line_map.extend(std::iter::repeat_n(None, prepended));
    line_map.extend(composed[kept..].iter().copied());

    // verify last: on failure, map the generated span back to a `.by` range
    let verified = verify_syntax(&final_output, &author)
        .and_then(|()| verify_target_syntax(&final_output, config))
        .and_then(|()| {
            functions::resolve(
                &final_output,
                &output_columns,
                &described.function_kinds(&phase0_functions),
            )
        });
    let functions = match verified {
        Ok(functions) => functions,
        Err(mut err) => {
            // a range already set is one in the `.by` source to begin with — the
            // helper-name clash points at where the author bound the name
            err.by_range = err.by_range.or_else(|| {
                err.output_range.and_then(|r| {
                    output_range_to_by_range(
                        &line_map,
                        &output_columns,
                        &final_output,
                        original_source,
                        r,
                    )
                })
            });
            return Err(err);
        }
    };

    Ok(TranspileReport {
        python: final_output,
        line_map,
        columns: columns::answered(output_columns),
        requirements,
        functions,
    })
}

/// how each step of a transpile described its output against its input, from the `.by` the
/// transpile read to the python it wrote
struct Described<'a> {
    /// the `.by`
    original: &'a str,
    /// the source phase 0 read, which the functions it records name ranges of
    working: &'a str,
    /// the columns of each step before phase 0 that changed what it was given, against that,
    /// the last step first
    before_phase0: [Option<&'a Runs>; 4],
    /// the columns of each step after phase 0, against what it was given, the first step first
    after_phase0: [&'a Runs; 5],
}

impl Described<'_> {
    /// the columns of `output`, which phase 0's `phase0` columns and the steps after it describe,
    /// against the `.by`: each step's composed from the last back to the first, then checked
    /// against the `.by` itself
    fn output_columns(&self, phase0: Runs, output: &str) -> Runs {
        let working = self.working_columns(phase0);
        let composed = self
            .after_phase0
            .iter()
            .fold(working, |inner, outer| columns::compose(outer, &inner));
        columns::verified(composed, output, self.original)
    }

    /// `columns`, of a text against the source phase 0 read, composed onto the `.by`
    fn working_columns(&self, columns: Runs) -> Runs {
        self.before_phase0
            .into_iter()
            .flatten()
            .fold(columns, |columns, inner| columns::compose(&columns, inner))
    }

    /// what each function phase 0 recorded stands for, the ranges of its source it named placed
    /// in the `.by`
    fn function_kinds(
        &self,
        records: &[functions::FunctionRecord],
    ) -> Vec<functions::FunctionKind> {
        let working = self.working_columns(columns::identity(self.working));
        let working = columns::verified(working, self.working, self.original);
        functions::kinds(records, self.working, &working)
    }
}

/// the columns of `working`, the source phase 0 reads, against `original`, the `.by`, which the
/// steps before phase 0 that changed what they were given describe, the last step first. `None`
/// when no step changed it, and the two are one text
fn working_columns_against_by(
    working: &str,
    original: &str,
    before_phase0: [Option<&Runs>; 4],
) -> Option<Runs> {
    (working != original).then(|| {
        let composed = before_phase0
            .into_iter()
            .flatten()
            .fold(columns::identity(working), |columns, inner| {
                columns::compose(&columns, inner)
            });
        columns::verified(composed, working, original)
    })
}

fn newline_count(s: &str) -> usize {
    s.bytes().filter(|&b| b == b'\n').count()
}

/// How many lines `s` has, which is how many entries a line table for it holds.
///
/// One more than [`newline_count`] when the last line has no terminator, because
/// that line exists all the same — python numbers it and a traceback names it.
/// Empty text has no lines at all, as distinct from one blank one.
fn line_count(s: &str) -> usize {
    newline_count(s) + usize::from(!(s.is_empty() || s.ends_with('\n')))
}

/// Re-runs the synthesized-type lowerings on post-transform output to catch the
/// types other transforms (e.g. the PEP-695 polyfill) copied verbatim from the
/// source after the original passes ran, and the anonymous named tuple value
/// forms among them
fn run_anon_named_tuple_cleanup(
    mut source: String,
    written: WrittenNames,
    quotes: &WrittenQuotes,
    config: &Config,
) -> Result<(String, Runs), String> {
    let mut described = columns::identity(&source);
    for _ in 0..4 {
        match run_cleanup_round(&source, written, quotes, config)? {
            CleanupRound::Skipped | CleanupRound::Unchanged => return Ok((source, described)),
            CleanupRound::Lowered(lowered, columns) => {
                described = columns::compose(&columns, &described);
                source = lowered;
            }
        }
    }
    Ok((source, described))
}

/// what one round of [`run_anon_named_tuple_cleanup`] did
#[derive(Debug, PartialEq, Eq)]
enum CleanupRound {
    /// the output spells nothing the cleanup lowers, so the round built no db and asked the
    /// checker nothing
    Skipped,
    /// the output was analysed and nothing in it needed lowering
    Unchanged,
    /// the output with what was left lowered, which the next round reads again, and its
    /// columns against the round's input
    Lowered(String, Runs),
}

/// one round of [`run_anon_named_tuple_cleanup`] over `source`
///
/// the only basedpython-only syntax the round lowers is an anonymous named tuple form and an
/// inline protocol — a typed dict literal type is a python dict display, which the round writes
/// as its class only beside one of those — and the only other thing it does is construct each
/// plain tuple literal the checker reads as an anonymous named tuple. the checker makes that
/// type only from a form the parser flags (`DynamicNamedTupleAnchor::Anonymous`), and the
/// round's db reads nothing but `source` and the vendored stubs, none of which spells one
/// (`vendored_stubs_spell_no_anonymous_named_tuple` checks that). so a `source` that spells
/// neither has nothing to lower or construct, and the round leaves it before building a db
fn run_cleanup_round(
    source: &str,
    written: WrittenNames,
    quotes: &WrittenQuotes,
    config: &Config,
) -> Result<CleanupRound, String> {
    // read as basedpython, the way the round's db reads it
    let parsed = ruff_python_parser::parse_unchecked_source(
        source,
        ruff_python_ast::PySourceType::BasedPython,
    );
    if SurfaceSyntax::find(parsed.suite(), SurfaceSyntax::CLEANED_UP).is_none() {
        return Ok(CleanupRound::Skipped);
    }
    let (db, file) = make_in_memory_db(source);
    let source_ref = ruff_db::source::source_text(&db, file);
    let src = source_ref.as_str();
    let module = ruff_db::parsed::parsed_module(
        &db,
        ty_python_semantic::Db::program_file(&db, file).python_file(&db),
    )
    .load(&db);
    let model = ty_python_semantic::LoweringModel::new(
        &db,
        ty_python_semantic::Db::program_file(&db, file),
    );

    let synthesized = std::rc::Rc::new(transforms::synthesized_types::SynthesizedTypes::name_all(
        src,
        written,
        quotes,
        &model,
        config,
        module.suite(),
        &[],
        &[],
    ));
    if let Some(err) = synthesized.errors.first() {
        return Err(err.clone());
    }
    let mut anon = transforms::anon_named_tuple::AnonNamedTuple::new(
        src,
        written,
        quotes,
        &model,
        config.clone(),
        synthesized.clone(),
    );
    anon.annotations_evaluated = annotations_evaluated(module.suite(), config);
    for stmt in module.suite() {
        anon.visit_stmt(stmt);
    }
    anon.finish();
    if let Some(err) = anon.errors.first() {
        return Err(err.clone());
    }

    let mut edits = anon.take_text_edits();
    if edits.is_empty() && !anon.needs_import && synthesized.is_empty() {
        return Ok(CleanupRound::Unchanged);
    }
    // an earlier run over the pre-splice source already emitted a class (and its
    // imports) for a type whose edit an AST pass then re-rendered away, so only what
    // the spliced output is actually missing gets prepended. matched as a run of
    // whole lines: a bare `contains` would let `from typing import ProtocolFoo`
    // suppress the `Protocol` import that is needed
    let mut preamble = String::new();
    let source_lines: Vec<&str> = source.lines().collect();
    let push_missing = |preamble: &mut String, entry: &str| {
        let entry_lines: Vec<&str> = entry.lines().collect();
        let present = !entry_lines.is_empty()
            && source_lines
                .windows(entry_lines.len())
                .any(|window| window == entry_lines.as_slice());
        if !present {
            preamble.push_str(entry);
            preamble.push('\n');
        }
    };
    if anon.needs_import {
        push_missing(
            &mut preamble,
            &written.import_from("typing", &["NamedTuple"]),
        );
    }
    for line in synthesized.imports.iter().cloned().chain(runtime_entries(
        config,
        &synthesized.helpers,
        source,
        written,
    )) {
        push_missing(&mut preamble, line.trim_end_matches('\n'));
    }
    for defs in [synthesized.declarations.clone(), anon.class_defs()] {
        for class_def in defs.split_inclusive("\n\n") {
            push_missing(&mut preamble, class_def.trim_end_matches('\n'));
        }
    }
    for kind in [
        transforms::synthesized_types::SynthesizedKind::TypedDict,
        transforms::synthesized_types::SynthesizedKind::Protocol,
    ] {
        edits.extend(
            synthesized
                .of_kind(kind)
                .into_iter()
                .map(|(range, name)| Fix::safe_edit(Edit::range_replacement(name, range))),
        );
    }

    let (body, applied) = apply_transforms_once(src, edits);
    let columns = applied_columns(src, &body, &applied, &HashSet::new());
    Ok(if preamble.is_empty() {
        CleanupRound::Lowered(body, columns)
    } else {
        let (spliced, spliced_columns) = splice_preamble_described(&body, &preamble);
        CleanupRound::Lowered(spliced, columns::compose(&spliced_columns, &columns))
    })
}

/// basedpython-only syntax [`run_anon_named_tuple_cleanup`] lowers when an earlier pass left it
/// in the output
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SurfaceSyntax {
    /// an anonymous named tuple, as a type `(name: T, ...)` or as a value `(name=v, ...)`
    AnonymousNamedTuple,
    /// `protocol(...)`
    InlineProtocol,
}

impl SurfaceSyntax {
    /// what [`run_anon_named_tuple_cleanup`] lowers
    const CLEANED_UP: &[Self] = &[Self::AnonymousNamedTuple, Self::InlineProtocol];

    fn of(expr: &Expr) -> Option<Self> {
        match expr {
            Expr::Tuple(tuple) if tuple.is_anon_named_tuple || tuple.is_anon_named_tuple_value => {
                Some(Self::AnonymousNamedTuple)
            }
            Expr::ProtocolType(_) => Some(Self::InlineProtocol),
            _ => None,
        }
    }

    /// the first expression in `stmts`, in source order, that spells one of `kinds`
    fn find(stmts: &[Stmt], kinds: &[Self]) -> Option<(Self, TextRange)> {
        struct Finder<'a> {
            kinds: &'a [SurfaceSyntax],
            found: Option<(SurfaceSyntax, TextRange)>,
        }
        impl<'ast> Visitor<'ast> for Finder<'_> {
            fn visit_stmt(&mut self, stmt: &'ast Stmt) {
                if self.found.is_none() {
                    walk_stmt(self, stmt);
                }
            }
            fn visit_expr(&mut self, expr: &'ast Expr) {
                if self.found.is_some() {
                    return;
                }
                if let Some(kind) = SurfaceSyntax::of(expr)
                    && self.kinds.contains(&kind)
                {
                    self.found = Some((kind, expr.range()));
                    return;
                }
                walk_expr(self, expr);
            }
        }
        let mut finder = Finder { kinds, found: None };
        finder.visit_body(stmts);
        finder.found
    }
}

/// Rewrite stdlib imports to `typing_extensions` where the imported name is
/// not yet available at the configured min version, answering whether an import that
/// runs was
fn run_import_redirect_phase(source: String, config: &Config) -> (String, Runs, bool) {
    let (db, file) = make_in_memory_db(&source);
    let source_ref = ruff_db::source::source_text(&db, file);
    let src = source_ref.as_str();
    let module = ruff_db::parsed::parsed_module(
        &db,
        ty_python_semantic::Db::program_file(&db, file).python_file(&db),
    )
    .load(&db);

    let mut typing_redirect =
        transforms::typing_redirect::TypingRedirect::new(src, module.tokens(&db), config.clone());
    for stmt in module.suite() {
        typing_redirect.visit_stmt(stmt);
    }

    if typing_redirect.edits.is_empty() {
        let columns = columns::identity(&source);
        return (source, columns, false);
    }

    let runs_redirected = typing_redirect.runs_redirected;
    let (output, applied) = apply_transforms_once(src, typing_redirect.edits);
    let columns = applied_columns(src, &output, &applied, &HashSet::new());
    (output, columns, runs_redirected)
}

/// Lazy-import marking phase: walks the post-typing-redirect output and
/// prepends `lazy ` (PEP 810, Python 3.15+) to every `import` and
/// `from import` statement. Skips `from __future__` and star imports.
///
/// Below 3.15 the keyword does not parse, so the imports are lowered onto the
/// runtime's polyfill instead: a module import binds a lazily loaded module, and
/// a `from` import binds nothing at all, every read of the name being written as
/// a read through the module's `_LazyFrom`, which resolves it on first use. A
/// redundant `lazy` keyword written in source is stripped so the output stays
/// valid
///
/// `eager` names the modules that must not be deferred whatever the target: a
/// module declaring a conformance exists at runtime only because its
/// registration ran, so deferring it defers the conformance out of existence
///
/// `eager_names` names the *bindings* that must be bound to the real object where
/// the import is written: what `except` catches, a special form, and a name an
/// annotation, a decorator or a forward reference written as a string reads, whose
/// readers look them up in the module's namespace or tell them apart by identity as
/// the module is executing. `quotes` are the type expressions inside the forward
/// references the lowering wrote as strings, recorded as it wrote them
///
/// `authored` is the names of the module as it was written, which say what a helper this phase
/// gives the module is read by, as they said for the helpers phase 0 gave it. `source` spells the
/// names of those helpers already, so asking it would give the same helper a second name
///
/// A stub defers nothing: it is never executed, and deferring its imports would
/// hand a checker a call result where the stub declares a module or a class
fn run_lazy_import_phase(
    source: String,
    config: &Config,
    authored: WrittenNames,
    eager: &[String],
    eager_names: &[String],
    quotes: &[String],
) -> Result<(String, Runs), String> {
    let (db, file) = make_in_memory_python_db(&source);
    let source_ref = ruff_db::source::source_text(&db, file);
    let src = source_ref.as_str();
    let module = ruff_db::parsed::parsed_module(
        &db,
        ty_python_semantic::Db::program_file(&db, file).python_file(&db),
    )
    .load(&db);
    let model = ty_python_semantic::LoweringModel::new(
        &db,
        ty_python_semantic::Db::program_file(&db, file),
    );
    // the lowering writes imports of its own — an enum's `ClassVar` among them — which
    // the source the transpile began from never held, so the output is asked too. the
    // annotations are read off the output for the same reason: a lowering writes those
    let mut eager_names = eager_names.to_vec();
    eager_names.extend(model.eagerly_imported_names());
    eager_names.extend(transforms::lazy_import::annotation_names(
        module.suite(),
        src,
    ));
    eager_names.extend(transforms::lazy_import::forward_reference_names(quotes));
    eager_names.extend(transforms::lazy_import::decorator_names(module.suite()));

    let deferral = if config.is_stub {
        transforms::lazy_import::Deferral::Never
    } else if config.min_version >= ruff_python_ast::PythonVersion::from((3, 15)) {
        transforms::lazy_import::Deferral::Keyword
    } else {
        transforms::lazy_import::Deferral::Polyfill
    };
    let deferrable = if deferral == transforms::lazy_import::Deferral::Polyfill
        && config.defer_from_imports
    {
        transforms::lazy_import::deferrable_reads(module.suite(), model.deferrable_from_imports())
    } else {
        std::collections::HashMap::default()
    };
    let code = CodeNames::of(module.suite());
    let written = transforms::repeated_underscore::WrittenNames::new(src).with_code(&code);
    let holder = written.fresh("_by_lazy");
    // the runtime is what the polyfill itself runs on
    let mut eager = eager.to_vec();
    eager.extend(config.runtime_module.clone());
    let mut lazy = transforms::lazy_import::LazyImport::new(
        src,
        module.tokens(&db),
        deferral,
        config.lazy_imports,
        config.bind_extension_modules,
        config.is_type_def_body,
        &eager,
        &eager_names,
        deferrable.keys().copied().collect(),
        &holder,
        written,
    );
    for stmt in module.suite() {
        lazy.visit_stmt(stmt);
    }
    let mut edits = std::mem::take(&mut lazy.edits);
    // a read of a deferred name is the name read through the holder: `Point` is
    // `_by_lazy.Point`. where the read spells the name it binds, which it does unless the
    // module reads it some other way, the holder goes in front of the name the author wrote,
    // as a qualifier that keeps the read theirs
    let mut qualifiers: HashSet<Edit> = HashSet::new();
    for (alias, bound) in &lazy.deferred {
        for read in deferrable.get(alias).into_iter().flatten() {
            let edit = if &src[*read] == bound.as_str() {
                let qualifier = Edit::insertion(format!("{holder}."), read.start());
                qualifiers.insert(qualifier.clone());
                qualifier
            } else {
                Edit::range_replacement(format!("{holder}.{bound}"), *read)
            };
            edits.push(Fix::safe_edit(edit));
        }
    }
    let deferred_names: Vec<String> = lazy
        .deferred
        .iter()
        .map(|(_, bound)| bound.clone())
        .collect();

    let helpers = transforms::lazy_import::polyfill_helpers(&lazy, !deferred_names.is_empty());
    if edits.is_empty() && helpers.is_empty() {
        let columns = columns::identity(&source);
        return Ok((source, columns));
    }

    let (mut body, applied) = apply_transforms_once(src, edits);
    let mut described = applied_columns(src, &body, &applied, &qualifiers);
    // a builtin the module binds for itself is read under a name of the lowering's own, which
    // is imported ahead of everything
    let builtins = written.builtin_imports(&body, config.min_version.minor);
    if !builtins.is_empty() {
        let (spliced, columns) =
            splice_preamble_described(&body, &format!("{}\n", builtins.join("\n")));
        described = columns::compose(&columns, &described);
        body = spliced;
    }
    // phase 0 already gave the module the helpers *it* needed. where that was an import of the
    // runtime written beside it, the helpers this phase needs belong on that same line rather
    // than on a second one naming the same module
    if let Some(module) = config.runtime_module.as_deref()
        && !helpers.is_empty()
    {
        let line = runtime::import_line(module, helpers.iter().copied(), authored);
        let before = body.clone();
        let left_over = transforms::ast_driver::merge_into_own_imports(&mut body, vec![line]);
        if before != body {
            described = columns::compose(&columns::equal_lines(&before, &body), &described);
        }
        if let Some(line) = left_over.first() {
            let (spliced, columns) = splice_preamble_described(&body, &format!("{line}\n"));
            described = columns::compose(&columns, &described);
            body = spliced;
        }
    } else {
        let preamble = runtime_preamble(config, &helpers, &body, authored);
        if !preamble.is_empty() {
            let (spliced, columns) = splice_helpers_described(&body, &preamble);
            described = columns::compose(&columns, &described);
            body = spliced;
        }
    }
    if deferred_names.is_empty() {
        return Ok((body, described));
    }
    let globals = written.builtin("globals");
    let lines = transforms::lazy_import::holder_lines(&holder, &deferred_names, &globals);
    let mut block = String::new();
    for import in written.builtin_imports(&lines, config.min_version.minor) {
        block.push_str(&import);
        block.push('\n');
    }
    block.push_str(&lines);
    let (inserted, columns) = insert_after_binding(&body, runtime::LAZY_FROM.name(), &block)?;
    Ok((inserted, columns::compose(&columns, &described)))
}

/// `text` inserted on the line after the top-level statement of `module` that binds `name`,
/// a runtime helper the preamble provides. a module that does not bind it was not given it,
/// and the lines that need it have nowhere to go
fn insert_after_binding(module: &str, name: &str, text: &str) -> Result<(String, Runs), String> {
    let parsed =
        ruff_python_parser::parse_unchecked_source(module, ruff_python_ast::PySourceType::Python);
    let Some(statement) = parsed
        .suite()
        .iter()
        .find(|stmt| runtime::bindings(stmt).contains_key(name))
    else {
        return Err(format!(
            "the lazy-import polyfill needs `{name}`, and the module was not given it"
        ));
    };
    let end = usize::from(statement.end());
    let at = module[end..]
        .find('\n')
        .map_or(module.len(), |newline| end + newline + 1);
    let separator = if at == module.len() && !module.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    Ok(columns::edited(
        module,
        &[(
            at,
            at,
            Replacement::generated(&format!("{separator}{text}"), at),
        )],
    ))
}

/// The lines that give `module`, python, the runtime helpers it calls: an import of
/// the module a build wrote them to, or the definitions themselves when this
/// transpile has nowhere to write one.
///
/// Both come out of `_by_runtime.py`, so the pasted-in form and the imported one
/// are the same code either way.
fn runtime_preamble(
    config: &Config,
    helpers: &[runtime::Helper],
    module: &str,
    as_written: WrittenNames,
) -> String {
    runtime_entries(config, helpers, module, as_written).concat()
}

/// The same lines, one per entry and each newline-terminated, for a caller that
/// prepends them one at a time. Pasted in, the definitions read a builtin `module`
/// binds for itself under a name of their own, imported ahead of them.
///
/// `as_written` is the names of the module as it was written, which say what the emitted code
/// reads a helper by.
fn runtime_entries(
    config: &Config,
    helpers: &[runtime::Helper],
    module: &str,
    as_written: WrittenNames,
) -> Vec<String> {
    if helpers.is_empty() {
        return Vec::new();
    }
    if let Some(runtime_module) = config.runtime_module.as_deref() {
        return vec![format!(
            "{}\n",
            runtime::import_line(runtime_module, helpers.iter().copied(), as_written)
        )];
    }
    let parsed =
        ruff_python_parser::parse_unchecked_source(module, ruff_python_ast::PySourceType::Python);
    let code = transforms::repeated_underscore::CodeNames::of(parsed.suite());
    let written = transforms::repeated_underscore::WrittenNames::new(module).with_code(&code);
    // a definition an earlier phase already pasted is there for these helpers to read too:
    // `_ByLiteralRange` reads the `_by_int_range` a soundness check needed first
    let pasted: HashSet<&str> = runtime::pasted_definitions(parsed.suite(), module)
        .into_iter()
        .map(|range| module[range].trim_end())
        .collect();
    let definitions: Vec<String> =
        runtime::inline(helpers.iter().copied(), parsed.suite(), written, as_written)
            .into_iter()
            .filter(|definition| !pasted.contains(definition.trim_end()))
            .collect();
    written
        .builtin_imports(&definitions.concat(), config.min_version.minor)
        .into_iter()
        .map(|import| format!("{import}\n"))
        .chain(definitions)
        .collect()
}

/// Version polyfill phase: rewrite syntax the target python cannot parse into
/// syntax it can — a `match` statement, and the types of a bracketless `except`.
/// Runs over the finished python rather than over `.by`, so a `match` an earlier
/// lowering *generated* — for a statement expression, an enum's exhaustiveness —
/// is lowered by the same code as one the author wrote.
///
/// Nothing here changes how many lines the file has: the polyfills rewrite
/// headers in place and pad them back to their original height, so the only
/// lines they add are the runtime preamble's, at the top, where the line map
/// already accounts for generated leading lines.
fn run_version_polyfill_phase(source: String, config: &Config) -> (String, Runs) {
    // the polyfills rewrite headers in place and keep every line where it was, so a line they
    // did not touch is the line it was. the match polyfill's imports and the runtime's
    // definitions its tests call are spliced above them
    let (source, mut described) = match transforms::match_polyfill::lowered(&source, config) {
        Some(lowered) => {
            let described = columns::equal_lines(&source, &lowered.body);
            let (body, imports) = splice_preamble_described(&lowered.body, &lowered.imports);
            let (body, runtime) = splice_helpers_described(&body, &lowered.runtime);
            let described = columns::compose(&runtime, &columns::compose(&imports, &described));
            (body, described)
        }
        None => {
            let described = columns::identity(&source);
            (source, described)
        }
    };
    let before = source.clone();
    let output = transforms::except_polyfill::lower(source, config);
    if output != before {
        described = columns::compose(&columns::equal_lines(&before, &output), &described);
    }
    (output, described)
}

/// Re-parse the transpiled output *as the target python version* and report any
/// construct that version cannot parse, or that python refuses to compile on any
/// version from it on
///
/// [`verify_syntax`] asks whether the output is python at all; this asks whether
/// it is python the file's declared floor can run. Without it, syntax no
/// polyfill covers — `except*`, t-strings, a PEP 701 f-string — is emitted
/// verbatim and fails at import time in generated code the author never wrote,
/// and so does python that parses but does not compile: an assignment
/// expression in a comprehension's iterable, a capture pattern that makes the
/// remaining cases unreachable
fn verify_target_syntax(source: &str, config: &Config) -> Result<(), TranspileError> {
    let options = ruff_python_parser::ParseOptions::from(ruff_python_ast::PySourceType::Python)
        .with_target_version(config.min_version);
    let parsed = ruff_python_parser::parse_unchecked(source, options);
    if let Some(first) = parsed.unsupported_syntax_errors().first() {
        // the parser's own wording already names both versions: "Cannot use
        // `except*` on Python 3.9 (syntax was added in Python 3.11)"
        return Err(TranspileError {
            kind: TranspileErrorKind::InvalidSyntax,
            message: first.to_string(),
            output_range: Some(first.range),
            by_range: None,
        });
    }
    // a `.by` source holds back python's two `match` checks, because a bare
    // `case A:` name may be an enum member of the subject rather than the
    // capture it looks like. by here every name is spelled out, so they apply
    // with the rest
    if let Some(module) = parsed.syntax().as_module()
        && let Some(error) =
            semantic_syntax::first_error(&module.body, source, config.min_version, config.is_stub)
    {
        return Err(TranspileError {
            kind: TranspileErrorKind::InvalidSyntax,
            message: format!("transpiler produced invalid Python: {error}"),
            output_range: Some(error.range),
            by_range: None,
        });
    }
    Ok(())
}

/// refuse a destructuring written for a target that has no `match` statement, as `by check`
/// reports it there
///
/// a destructuring is written as a `match` statement, which the `match` lowering rewrites for a
/// target from 3.8, so [`verify_target_syntax`] finds nothing of it in the output. the parser
/// holds it to 3.10 all the same, in `UnsupportedSyntaxErrorKind::is_lowered_by_basedpython`,
/// which decides the version for this check and the checker both. every other kind is checked
/// on the output, which is the python the target runs
fn verify_destructuring_target(source: &str, config: &Config) -> Result<(), TranspileError> {
    let source_type = if config.is_stub {
        ruff_python_ast::PySourceType::BasedPythonStub
    } else {
        ruff_python_ast::PySourceType::BasedPython
    };
    let options =
        ruff_python_parser::ParseOptions::from(source_type).with_target_version(config.min_version);
    let parsed = ruff_python_parser::parse_unchecked(source, options);
    let Some(first) = parsed
        .unsupported_syntax_errors()
        .iter()
        .find(|error| error.kind == ruff_python_parser::UnsupportedSyntaxErrorKind::Destructuring)
    else {
        return Ok(());
    };
    Err(TranspileError {
        kind: TranspileErrorKind::InvalidSyntax,
        message: first.to_string(),
        output_range: None,
        by_range: Some(first.range),
    })
}

/// Splice `preamble` into `body` where generated lines belong: after the module
/// docstring and any `from __future__ import`, each of which is only valid
/// where it already is. the columns are the result's against `body`
fn splice_preamble_described(body: &str, preamble: &str) -> (String, Runs) {
    let at = transforms::source_util::preamble_offset(body);
    columns::edited(body, &[(at, at, Replacement::generated(preamble, at))])
}

/// [`splice_preamble_described`], for a preamble of definitions the transpiler writes for
/// itself, each function of which is a helper of its own
fn splice_helpers_described(body: &str, preamble: &str) -> (String, Runs) {
    let at = transforms::source_util::preamble_offset(body);
    columns::edited(
        body,
        &[(at, at, functions::helper_definitions(preamble, at))],
    )
}

/// the columns of `output`, what [`apply_transforms_once`] made of `source` with the `applied`
/// edits it answered, against `source`. an insertion in `qualifiers` is a qualifier written in
/// front of the author's name, and every other edit the transpiler's
///
/// the edits are the ones the text was made with, in the order they were made, so describing
/// them writes the same text; were it ever not, the lines that differ would be described as the
/// transpiler's rather than the description trusted
fn applied_columns(
    source: &str,
    output: &str,
    applied: &[Edit],
    qualifiers: &HashSet<Edit>,
) -> Runs {
    let edits: Vec<(usize, usize, Replacement)> = applied
        .iter()
        .map(|edit| {
            let (start, end) = (usize::from(edit.start()), usize::from(edit.end()));
            let content = edit.content().unwrap_or_default();
            let mut replacement = Replacement::default();
            if qualifiers.contains(edit) {
                replacement.push_qualifier(content, start);
            } else {
                replacement.push_generated(content, start);
            }
            (start, end, replacement)
        })
        .collect();
    let ascending = edits.windows(2).all(|pair| pair[0].1 <= pair[1].0);
    if ascending {
        let (described, columns) = columns::edited(source, &edits);
        if described == output {
            return columns;
        }
    }
    columns::equal_lines(source, output)
}

/// Re-parse the transpiled source as **python** (`.py`) and surface any parse
/// errors as a transpile failure. We never want to emit invalid Python: this
/// guards against both structural malformations from buggy edits (unbalanced
/// brackets, truncated strings) and any leftover basedpython surface syntax
/// that some transform forgot to lower.
///
/// In addition to parse errors, this walks the resulting AST for any
/// basedpython-only flags (`is_anon_named_tuple` / `is_anon_named_tuple_value`)
/// since the unified parser accepts those — a leftover flag in the output
/// means a transform passed responsibility for invalid Python down the chain
/// and we abort here.
/// whether the lowering preamble writes `from __future__ import annotations`
/// over a module: asked for, or on a target below 3.10, whose runtime cannot
/// evaluate the `X | Y` annotations the optional lowering itself produces —
/// unless the module is a stub or spells the import itself
fn writes_future_annotations(stmts: &[Stmt], config: &Config) -> bool {
    (config.inject_future_annotations || config.min_version < PythonVersion::PY310)
        && !config.is_stub
        && !has_future_annotations(stmts)
}

/// whether python evaluates the output's annotations as their definitions run:
/// not in a stub, not on a version that defers them (3.14), and not under a
/// `from __future__ import annotations` the module spells or the preamble writes.
/// every pass that quotes an annotation asks this, so a forward reference is
/// quoted exactly when nothing else defers it
fn annotations_evaluated(stmts: &[Stmt], config: &Config) -> bool {
    !config.is_stub
        && !config.min_version.defers_annotations()
        && !has_future_annotations(stmts)
        && !writes_future_annotations(stmts, config)
}

/// True when the user source already imports `annotations` from
/// `__future__`, so the lowering doesn't emit a duplicate
fn has_future_annotations(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| {
        let Stmt::ImportFrom(node) = s else {
            return false;
        };
        node.module.as_deref() == Some("__future__")
            && node
                .names
                .iter()
                .any(|alias| alias.name.as_str() == "annotations")
    })
}

/// A transpile failure. `message` is human-facing and free of internal
/// artifacts (no "byte range"). `output_range` is the span in the *generated*
/// python that triggered the failure; `by_range` is that span mapped back to
/// the originating `.by` source, which callers use to render a source-annotated
/// diagnostic.
#[derive(Debug, Clone)]
pub struct TranspileError {
    pub message: String,
    pub output_range: Option<ruff_text_size::TextRange>,
    pub by_range: Option<ruff_text_size::TextRange>,
    pub kind: TranspileErrorKind,
}

/// What a transpile failure is, so that it reaches the user through the channel that fits.
///
/// They are not interchangeable. A source that does not parse and a refusal are about the module,
/// and the author can act on them; the others are about the transpiler, and the reader's next step
/// is to report them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TranspileErrorKind {
    /// the `.by` source does not parse, as `by check` reports for a module it checks
    SourceSyntax,
    /// the python the transpiler produced does not parse, or needs syntax the target version
    /// does not have
    #[default]
    InvalidSyntax,
    /// the module is well-formed basedpython with no correct lowering, and the message says
    /// what to change
    Refused,
    /// a refusal for a module that binds a name its lowering writes a runtime helper under, which
    /// `by check` reports as well, asking only a module [`binds_a_helper_name`] says can have one
    HelperNameClash,
    /// the transpiler broke a contract of its own — emitting a call to a helper it never asked
    /// for, or leaving surface syntax unlowered
    Bug,
}

impl std::fmt::Display for TranspileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for TranspileError {
    fn from(message: String) -> Self {
        Self {
            message,
            output_range: None,
            by_range: None,
            kind: TranspileErrorKind::default(),
        }
    }
}

fn verify_syntax(source: &str, author: &AuthorNames) -> Result<(), TranspileError> {
    use ruff_python_ast::PySourceType;

    let parsed = ruff_python_parser::parse_unchecked_source(source, PySourceType::Python);
    let parse_errors = parsed.errors();
    if let Some(first) = parse_errors.first() {
        if std::env::var_os("BY_TRANSPILE_DEBUG").is_some() {
            #[expect(clippy::print_stderr, reason = "opt-in debug dump behind an env var")]
            {
                eprintln!("=== INVALID TRANSPILED OUTPUT ===\n{source}\n=== END ===");
            }
        }
        // `first.error` is the clean message; the full `Display` would append
        // "at byte range …" which is meaningless to the user
        return Err(TranspileError {
            kind: TranspileErrorKind::InvalidSyntax,
            message: format!("transpiler produced invalid Python: {}", first.error),
            output_range: Some(first.location),
            by_range: None,
        });
    }

    verify_runtime_helpers(parsed.suite(), &author.reads)?;
    verify_no_helper_name_clash(parsed.suite(), author)?;
    verify_no_shadowed_helper(parsed.suite(), author)
}

/// what the author's own source does with the names the lowering also uses: which it reads, and
/// which it binds at module scope
///
/// Both halves are read before any rewrite, so a name that reaches phase 3 can be told apart from
/// one the transpiler put there.
pub(crate) struct AuthorNames {
    /// every name the source reads
    reads: HashSet<String>,
    /// every name one of the source's own top-level statements binds, how many of them bind it,
    /// and where the first one is. the runtime is only ever provided at module scope, so this is
    /// the scope where a name of the author's and a name of the lowering's are the same binding
    binds_at_module_scope: std::collections::HashMap<String, (usize, TextRange)>,
    /// each scope of the source's own that takes a helper name over, and how many reads of that
    /// name the source itself makes under it — the reads that are the author's to have written
    shadows: HelperShadows,
}

/// what a parse does with the helper names its own scopes take over: where the taking-over
/// scopes are, and how many reads land on them
///
/// keyed by the helper name alone, not by the scope that binds it. the author's half of the
/// count is read from the `.by` source and the other half from the lowered output, and the
/// two parses have no scope in common to key on: a lowering renames a scope (a class's
/// `private def helper` reaches the output as `__helper`) and writes scopes of its own, so a
/// per-scope key reads the one scope under two names and reports the module for a read it
/// made itself
#[derive(Default)]
struct HelperShadows {
    /// helper name → where in the `.by` source the first scope that takes it over was
    /// written, and what to call that scope
    scopes: std::collections::HashMap<String, (TextRange, String)>,
    /// helper name → how many reads one of those bindings, rather than module scope, answers
    reads: std::collections::HashMap<String, usize>,
}

impl HelperShadows {
    fn of(suite: &[Stmt]) -> Self {
        let found = runtime::shadowing(suite);
        let mut scopes: std::collections::HashMap<String, (TextRange, String)> =
            std::collections::HashMap::new();
        // `runtime::shadowing` hands the scopes back in source order, so the first entry for
        // a name is the scope the author wrote first
        for (name, range, scope) in found.scopes {
            scopes.entry(name).or_insert((range, scope));
        }
        let mut reads: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for (name, _) in found.reads {
            *reads.entry(name).or_insert(0) += 1;
        }
        Self { scopes, reads }
    }
}

impl AuthorNames {
    fn new(suite: &[Stmt]) -> Self {
        let mut binds_at_module_scope: std::collections::HashMap<String, (usize, TextRange)> =
            std::collections::HashMap::new();
        for stmt in suite {
            // the range is the binding's own, so a refusal points at the `x` of `x = 1`
            // rather than at the whole statement. a function's `global` binds here too
            for (name, range) in runtime::module_bindings(stmt) {
                binds_at_module_scope
                    .entry(name)
                    .and_modify(|(count, _)| *count += 1)
                    .or_insert((1, range));
            }
        }
        Self {
            reads: names_written(suite),
            binds_at_module_scope,
            shadows: HelperShadows::of(suite),
        }
    }

    /// these names, with each helper's name a star import in `file` binds as bound by that import.
    /// the binding is none of the source's own statements, so a helper the output is given binds
    /// the name once more than they account for
    fn with_star_imports(
        mut self,
        db: &dyn ty_python_semantic::Db,
        file: ty_python_core::ProgramFile,
    ) -> Self {
        if self.binds_at_module_scope.contains_key("*") {
            for (name, range) in
                ty_python_semantic::star_imported_names(db, file, runtime::defined_names())
            {
                self.binds_at_module_scope.entry(name).or_insert((0, range));
            }
        }
        self
    }

    #[cfg(test)]
    fn none() -> Self {
        Self {
            reads: HashSet::new(),
            binds_at_module_scope: std::collections::HashMap::new(),
            shadows: HelperShadows::default(),
        }
    }
}

/// whether `suite`, a module as the author wrote it, binds the name of a runtime helper, in any
/// scope. a [`TranspileErrorKind::HelperNameClash`] needs that, and whether the lowering writes
/// that helper takes lowering the module to find out, so this is what is asked first
///
/// what a star import binds takes knowing the module it imports, so one counts as binding it
pub fn binds_a_helper_name(suite: &[Stmt]) -> bool {
    let author = AuthorNames::new(suite);
    !author.shadows.scopes.is_empty()
        || author
            .binds_at_module_scope
            .keys()
            .any(|name| name == "*" || runtime::defines(name))
}

/// reject output whose module binds a name the runtime helpers it was given bind
///
/// the helpers reach a module under fixed names — pasted in as definitions, or
/// imported from the `_by_runtime` beside it — and both renderings put those names
/// in the module's own globals, ahead of everything the author wrote. a module that
/// binds one of them itself therefore takes the helper's name over, and the lowered
/// lines that run after it call the author's value: `_soundness_check = 3` beside a
/// checked call raises `TypeError: 'int' object is not callable`, and
/// `from typing import Optional` beside a `Some(...)` raises `Cannot instantiate
/// typing.Optional`. The lowering has no way to spell the helper other than its
/// name, so the clash is reported rather than miscompiled
fn verify_no_helper_name_clash(suite: &[Stmt], author: &AuthorNames) -> Result<(), TranspileError> {
    let mut provided: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for stmt in suite {
        for name in runtime::module_bindings(stmt).into_keys() {
            if runtime::defines(&name) {
                *provided.entry(name).or_insert(0) += 1;
            }
        }
    }
    // the author's own top-level bindings are in `suite` too, so a name bound more often there
    // than the author bound it is one the preamble also binds — and the module then has two
    // bindings of the one name, of which the author's is the later and therefore the live one
    let mut clashes: Vec<(&String, TextRange)> = author
        .binds_at_module_scope
        .iter()
        .filter(|(name, (count, _))| provided.get(*name).is_some_and(|provided| provided > count))
        .map(|(name, (_, range))| (name, *range))
        .collect();
    clashes.sort_by(|a, b| a.1.start().cmp(&b.1.start()).then_with(|| a.0.cmp(b.0)));
    match clashes.first() {
        Some((name, range)) => Err(TranspileError {
            kind: TranspileErrorKind::HelperNameClash,
            message: format!(
                "this module binds `{name}`, which is the name a runtime helper its lowering \
                 needs is provided under, so the lowered code would read this module's value \
                 instead of the helper. Rename it"
            ),
            output_range: None,
            by_range: Some(*range),
        }),
        None => Ok(()),
    }
}

/// reject output whose lowered code reads a helper through a name one of the module's own
/// scopes has taken over
///
/// [`verify_no_helper_name_clash`] answers this at module scope, where the author's binding and
/// the preamble's are the same binding. A `def`, `class`, `lambda` or comprehension that binds a
/// helper name instead *shadows* the preamble's, for that scope alone — so a module is only
/// wrong when the lowering emits a read of the name inside such a scope:
///
/// ```python
/// def go() -> str:
///     _soundness_check = "mine"          # the author's own local
///     return _soundness_check(pick(xs, 0), str)   # the lowering's read, which finds it
/// ```
///
/// A scope that binds the name and reads it *itself* is not that — `from typing import Optional`
/// beside a `return Optional` is a module using its own import — so the author's own reads are
/// subtracted: the refusal is for a read the module's own source does not account for.
///
/// The subtraction is per helper name across the whole module, not per scope: see
/// [`HelperShadows`] for why the two parses have no scope to key on. So a read the author makes
/// under one scope pays for a read the lowering emits under another, and a module that both
/// reads a helper name itself and has the lowering emit that name elsewhere is let through.
/// Telling the two apart needs the emitted reads marked where they are emitted.
fn verify_no_shadowed_helper(suite: &[Stmt], author: &AuthorNames) -> Result<(), TranspileError> {
    let output = HelperShadows::of(suite);
    let own = own_shadowed_reads_in(suite);
    let mut emitted: Vec<&String> = output
        .reads
        .iter()
        .filter(|(name, count)| {
            let accounted = author.shadows.reads.get(*name).copied().unwrap_or(0)
                + own.get(name.as_str()).copied().unwrap_or(0);
            **count > accounted
        })
        .map(|(name, _)| name)
        .collect();
    // the message names one scope, so the choice has to be stable: the one the author wrote
    // first, and failing a scope of the author's at all, the name itself
    emitted.sort_by_key(|name| {
        (
            author
                .shadows
                .scopes
                .get(*name)
                .map_or(u32::MAX, |(range, _)| range.start().into()),
            (*name).clone(),
        )
    });
    let Some(name) = emitted.first() else {
        return Ok(());
    };
    let written = author.shadows.scopes.get(*name);
    // the span is the binding's own rather than the scope's, which is the only thing to
    // point at when the scope has no name — a comprehension or a lambda gives an author
    // nothing to search for, and the line the name is bound on does
    let range = written.map(|(range, _)| *range);
    let binder = match written {
        Some((_, scope)) => format!("{scope} binds"),
        None => "this module binds".to_owned(),
    };
    Err(TranspileError {
        kind: TranspileErrorKind::HelperNameClash,
        message: format!(
            "{binder} `{name}`, which is the name a runtime helper its lowering needs is \
             provided under, so the lowered code in that scope would read this binding \
             instead of the helper. Rename it"
        ),
        output_range: None,
        by_range: range,
    })
}

/// how many shadowed reads of each helper name the runtime definitions this output was *given*
/// make on their own behalf
///
/// some of the runtime shadows on purpose: `_by_character_class` builds a local `class
/// Character` and hands it back, and those reads say nothing about the module it was written
/// beside. they only reach the output when the definition that makes them was pasted into it,
/// so a build that imports the helper from `_by_runtime` instead gets no allowance for them
fn own_shadowed_reads_in(suite: &[Stmt]) -> std::collections::HashMap<&'static str, usize> {
    let bound: HashSet<String> = suite
        .iter()
        .flat_map(|stmt| runtime::bindings(stmt).into_keys())
        .collect();
    let mut counts: std::collections::HashMap<&'static str, usize> =
        std::collections::HashMap::new();
    for ((name, scope), count) in runtime::own_shadowed_reads() {
        if bound.contains(scope) {
            *counts.entry(name.as_str()).or_insert(0) += count;
        }
    }
    counts
}

/// every name the author's own source reads
fn names_written(suite: &[Stmt]) -> HashSet<String> {
    use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr, walk_stmt};

    struct Reads(HashSet<String>);
    impl SourceOrderVisitor<'_> for Reads {
        fn visit_expr(&mut self, expr: &ruff_python_ast::Expr) {
            if let ruff_python_ast::Expr::Name(name) = expr
                && name.ctx.is_load()
            {
                self.0.insert(name.id.to_string());
            }
            walk_expr(self, expr);
        }
    }
    let mut reads = Reads(HashSet::new());
    for stmt in suite {
        walk_stmt(&mut reads, stmt);
    }
    reads.0
}

/// reject output that calls a runtime helper the module was never given
///
/// a transform emits a call and records the helper it needs in two different
/// places. forgetting the second half produces python that parses, checks, and
/// raises `NameError` the first time the lowered line runs
///
/// only a name the author's source never reads is put down to the transpiler:
/// one the author wrote is theirs to have bound, however they bound it. the
/// runtime is only ever provided at module scope, as an import or a pasted
/// definition, so that is where the name has to be bound
fn verify_runtime_helpers(suite: &[Stmt], written: &HashSet<String>) -> Result<(), TranspileError> {
    use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr, walk_stmt};

    struct Emitted<'a> {
        written: &'a HashSet<String>,
        reads: Vec<(String, TextRange)>,
    }
    impl SourceOrderVisitor<'_> for Emitted<'_> {
        fn visit_expr(&mut self, expr: &ruff_python_ast::Expr) {
            if let ruff_python_ast::Expr::Name(name) = expr
                && name.ctx.is_load()
                && runtime::defines(name.id.as_str())
                && !self.written.contains(name.id.as_str())
            {
                self.reads.push((name.id.to_string(), Ranged::range(name)));
            }
            walk_expr(self, expr);
        }
    }

    let provided: HashSet<String> = suite
        .iter()
        .flat_map(|stmt| runtime::bindings(stmt).into_keys())
        .collect();
    let mut emitted = Emitted {
        written,
        reads: Vec::new(),
    };
    for stmt in suite {
        walk_stmt(&mut emitted, stmt);
    }
    match emitted
        .reads
        .into_iter()
        .find(|(name, _)| !provided.contains(name))
    {
        Some((name, range)) => Err(TranspileError {
            kind: TranspileErrorKind::Bug,
            message: format!(
                "transpiler emitted a call to the runtime helper `{name}` without asking for \
                 it, so the module it produced does not define it"
            ),
            output_range: Some(range),
            by_range: None,
        }),
        None => Ok(()),
    }
}

/// map a range of the generated python to the `.by` text it is about
///
/// where the range starts in text the author wrote — a run the columns say was copied from the
/// `.by` — it maps onto that text, as far as the run goes: an error about the `a` of a `case a:`
/// the lowering left as it was is put on the author's `a`. text the transpiler wrote itself has
/// no column in the `.by`, and the most the line table says is which `.by` line it was written
/// for, so such a range maps to the whole of that line
fn output_range_to_by_range(
    line_map: &[Option<u32>],
    columns: &Runs,
    final_output: &str,
    by_source: &str,
    output_range: TextRange,
) -> Option<TextRange> {
    copied_by_range(columns, final_output, by_source, output_range).or_else(|| {
        output_offset_to_by_range(line_map, final_output, by_source, output_range.start())
    })
}

/// the `.by` text a range of the generated python covers, when it starts in a run the author
/// wrote. it is cut short where that run ends, past which the bytes are the transpiler's
fn copied_by_range(
    columns: &Runs,
    final_output: &str,
    by_source: &str,
    output_range: TextRange,
) -> Option<TextRange> {
    let start = usize::from(output_range.start()).min(final_output.len());
    let output_line = newline_count(&final_output[..start]);
    let line_start = final_output[..start].rfind('\n').map_or(0, |i| i + 1);
    let column = u32::try_from(start - line_start).ok()?;
    let segment = columns.get(output_line)?.iter().find(|segment| {
        // an empty range just past the run is still about the text that ends there
        segment.start <= column
            && (column < segment.end || (output_range.is_empty() && column == segment.end))
    })?;
    let columns::RunOrigin::Copied {
        line,
        column: copied_from,
    } = segment.origin
    else {
        return None;
    };
    // a copied column counts a BOM on the first line, which is part of the text it was copied from
    let by_start = line_start_after_newlines(by_source, line as usize)?
        + (copied_from + column - segment.start) as usize;
    let length = u32::from(output_range.len()).min(segment.end - column) as usize;
    let by_end = by_start + length;
    // the renderer strips a BOM from the snippet it prints; see `by_line_start`
    let by_start = by_start.max(usize::from(by_source.bom_start_offset()));
    Some(TextRange::new(
        TextSize::try_from(by_start).ok()?,
        TextSize::try_from(by_end.max(by_start)).ok()?,
    ))
}

/// Map a byte offset in the generated python to a byte range in the original
/// `.by` source, via the line table: the full `.by` line it was written for
fn output_offset_to_by_range(
    line_map: &[Option<u32>],
    final_output: &str,
    by_source: &str,
    output_offset: TextSize,
) -> Option<TextRange> {
    let output_line =
        newline_count(&final_output[..usize::from(output_offset).min(final_output.len())]);
    let by_line = (*line_map.get(output_line)?)? as usize;

    let start = by_line_start(by_source, by_line)?;
    let end = by_source[start..]
        .find('\n')
        .map_or(by_source.len(), |i| start + i);
    Some(TextRange::new(
        TextSize::try_from(start).ok()?,
        TextSize::try_from(end).ok()?,
    ))
}

/// the offset of the 0-based `line` of `by_source`
///
/// the first line starts after any BOM: the diagnostic renderer strips one from the snippet it
/// prints, so an annotation that covered it would run past the end of that buffer
fn by_line_start(by_source: &str, line: usize) -> Option<usize> {
    if line == 0 {
        return Some(usize::from(by_source.bom_start_offset()));
    }
    line_start_after_newlines(by_source, line)
}

/// the offset just past the `line`th newline of `by_source`, which is 0 for the first line
fn line_start_after_newlines(by_source: &str, line: usize) -> Option<usize> {
    let mut start = 0;
    for _ in 0..line {
        start = by_source[start..].find('\n').map(|i| start + i + 1)?;
    }
    Some(start)
}

/// Result of phase 1 (basedpython lowering)
struct LoweringResult {
    /// the output's columns against the source the phase was given
    columns: Runs,
    /// The full transformed source: preamble + body
    output: String,
    /// Hard transpile errors collected from individual transforms — abort the
    /// pipeline rather than emit partial / invalid output
    errors: Vec<String>,
}

/// Every basedpython transform now runs in `ast_driver`; this phase only
/// prepends the opt-in `from __future__ import annotations` preamble when
/// `inject_future_annotations` is set (off by default — forward references
/// are quoted surgically by `auto_quote` instead)
fn run_lowering_phase(source: &str, stmts: &[Stmt], config: &Config) -> LoweringResult {
    let whole = source;
    let mut output = String::new();
    // a BOM stays at offset 0 — moved off it by the preamble it is no longer a
    // BOM, just a character python refuses to tokenize
    let (bom, source) = source.split_at(usize::from(source.bom_start_offset()));
    output.push_str(bom);
    let mut columns = None;
    if writes_future_annotations(stmts, config) {
        // a string is the module's `__doc__` only while it is the first statement,
        // so the import goes after it rather than over it — a module whose
        // annotations had to be deferred used to read back no docstring at all.
        // every later phase splices at the same place, and the line map is built
        // for it: see `run_...` phases 2 and 2c, and `kept` in `transpile_inner`
        let at = transforms::source_util::docstring_end(source);
        output.push_str(&source[..at]);
        output.push_str("from __future__ import annotations\n");
        output.push_str(&source[at..]);
        let at = bom.len() + at;
        columns = Some(
            columns::edited(
                whole,
                &[(
                    at,
                    at,
                    Replacement::generated("from __future__ import annotations\n", at),
                )],
            )
            .1,
        );
    } else {
        output.push_str(source);
    }

    LoweringResult {
        columns: columns.unwrap_or_else(|| columns::identity(whole)),
        output,
        errors: Vec::new(),
    }
}

#[cfg(test)]
mod lowering_preamble {
    use super::{Config, PythonVersion, transpile};

    /// the transpiled form of `source` on a target whose runtime cannot evaluate
    /// `X | Y` annotations, so the deferred-annotations import is emitted
    fn with_future_import(source: &str) -> String {
        let out = transpile(
            source,
            &Config {
                min_version: PythonVersion::PY39,
                ..Config::test_default()
            },
        )
        .unwrap_or_else(|error| panic!("{source:?}: {error}"));
        assert!(
            out.contains("from __future__ import annotations"),
            "expected the deferred-annotations import:\n{out}"
        );
        out
    }

    /// a string is the module's `__doc__` only while it is the first statement, so
    /// the deferred-annotations import goes after it. a module built from a `.by`
    /// file whose annotations had to be deferred used to read back no docstring
    #[test]
    fn the_future_import_goes_after_the_module_docstring() {
        let out = with_future_import("\"\"\"what this module is for.\"\"\"\n\nx: int = 1\n");
        assert!(
            out.starts_with("\"\"\"what this module is for.\"\"\"\n"),
            "the docstring is no longer first:\n{out}"
        );
    }

    /// a module with no docstring keeps the import at the very top, where a first
    /// statement that only looks like one — an expression, an assignment — must not
    /// be mistaken for it
    #[test]
    fn a_module_without_a_docstring_keeps_the_import_first() {
        for source in ["x: int = 1\n", "print(\"not a docstring\")\n"] {
            let out = with_future_import(source);
            assert!(
                out.starts_with("from __future__ import annotations\n"),
                "{source:?} gave:\n{out}"
            );
        }
    }
}

/// The `T | None` → `T?` rewrite of [`reverse_transpile`], on its own, as
/// `(range, replacement)` text edits over `source`.
///
/// The vendored typeshed is committed already reverse-transpiled, so a fresh
/// sync's reverse pass never reaches it again — and replaying the whole pass
/// over the committed `.byi` would have the rest of the transforms read
/// basedpython as if it were the python they invert. `by_typeshed_patch`
/// replays just this rewrite instead, which is what keeps the rule in one
/// place rather than in a second copy written against the stub form.
pub fn optional_marker_edits(source: &str) -> Vec<(TextRange, String)> {
    let (db, file) = make_in_memory_db(source);
    let source_ref = ruff_db::source::source_text(&db, file);
    let module = ruff_db::parsed::parsed_module(
        &db,
        ty_python_semantic::Db::program_file(&db, file).python_file(&db),
    )
    .load(&db);
    let model = ty_python_semantic::LoweringModel::new(
        &db,
        ty_python_semantic::Db::program_file(&db, file),
    );
    let mut pass =
        reverse_transforms::optional_type::OptionalTypeReverse::new(source_ref.as_str(), &model);
    for stmt in module.suite() {
        pass.visit_stmt(stmt);
    }
    pass.edits
}

/// Rewrite standard Python source into idiomatic basedpython.
///
/// Counterpart to [`transpile`]: detects polyfill output patterns and
/// rewrites them to the basedpython surface form. Used for ecosystem
/// round-trip testing — `transpile(reverse_transpile(py))` should produce
/// AST-equivalent code to `transpile(py)`.
pub fn reverse_transpile(source: &str, config: &Config) -> Result<String, String> {
    // every transform below keys its edits on one parse, so the annotation
    // strings are unquoted first: the transforms then see `A | None` where
    // the source wrote `"A | None"`
    let source = reverse_transforms::forward_references::unquote_forward_references(source);
    let (db, file) = make_in_memory_db(&source);
    let source_ref = ruff_db::source::source_text(&db, file);
    let src = source_ref.as_str();
    let module = ruff_db::parsed::parsed_module(
        &db,
        ty_python_semantic::Db::program_file(&db, file).python_file(&db),
    )
    .load(&db);
    let model = ty_python_semantic::LoweringModel::new(
        &db,
        ty_python_semantic::Db::program_file(&db, file),
    );

    let mut super_kw_rev = reverse_transforms::super_keyword::SuperKeywordReverse::new(src);
    let mut anon_named_tuple_rev =
        reverse_transforms::anon_named_tuple::AnonNamedTupleReverse::new(src, module.suite());
    let mut empty_decls =
        reverse_transforms::empty_declarations::EmptyDeclarations::new(config.is_stub);
    let mut literal_types = reverse_transforms::literal_types::LiteralReverse::new(src, &model);
    let mut subscript = reverse_transforms::subscript::SubscriptReverse::new(
        src,
        &model,
        reverse_transforms::subscript::python_parameter_lists(src),
    );
    let mut indent_string =
        reverse_transforms::dedent_string::IndentString::new(src, module.suite());
    let mut type_mapping = reverse_transforms::type_mapping::TypeMappingReverse::new();
    let mut callable = {
        let c = reverse_transforms::callable::CallableReverse::new(src, &model);
        if config.is_stub { c.stub() } else { c }
    };
    let mut intersection = reverse_transforms::intersection::IntersectionReverse::new(src, &model);
    let mut not_rev = reverse_transforms::not_type::NotTypeReverse::new(src, &model);
    let mut decorated_type_rev =
        reverse_transforms::decorated_type::DecoratedTypeReverse::new(src, &model);
    let mut optional_rev = reverse_transforms::optional_type::OptionalTypeReverse::new(src, &model);
    let mut dynamic_keyword_rev =
        reverse_transforms::dynamic_keyword::DynamicKeywordReverse::new(src, &model);
    let mut literal_string_rev =
        reverse_transforms::literal_string::LiteralStringReverse::new(&model);
    let mut type_is_rev = reverse_transforms::type_is::TypeIsReverse::new(src, &model);
    let mut identity_rev = reverse_transforms::identity_swap::IdentitySwapReverse::new(src);
    let mut tuple_type =
        reverse_transforms::tuple_type::TupleTypeReverse::new(src, &model, config.is_stub);
    let mut unpack = reverse_transforms::unpack::UnpackReverse::new(src, &model);
    let mut overload = reverse_transforms::overload::OverloadReverse::new(src);
    let mut modifiers_rev =
        reverse_transforms::modifiers::ModifiersReverse::new(src, config.is_stub, &model);
    let mut enums_rev = reverse_transforms::enums::EnumsReverse::new();
    let mut extension_rev =
        reverse_transforms::extension::ExtensionReverse::new(src, module.suite());
    let mut coalesce_rev = reverse_transforms::coalesce::CoalesceReverse::new(src);
    let mut generics_rev = reverse_transforms::generics::GenericsReverse::new(src);
    let mut auto_quote_rev = reverse_transforms::auto_quote::AutoQuoteReverse::new(src);
    let mut compat_rev = reverse_transforms::compat::CompatReverse::new();
    let mut none_chain_rev = reverse_transforms::none_chain::NoneChainReverse::new(src);
    let mut flexible_keyword_rev =
        reverse_transforms::flexible_keyword::FlexibleKeywordReverse::new(src);
    let mut reified_generic_rev =
        reverse_transforms::reified_generic::ReifiedGenericReverse::new(src);
    let mut runtime_helpers_rev = reverse_transforms::runtime_helpers::RuntimeHelpersReverse::new(
        src,
        module.tokens(&db),
        module.suite(),
        &model,
    );
    let mut self_read_rev = reverse_transforms::self_read::SelfReadReverse::new(src);
    let mut string_tag_rev = reverse_transforms::string_tag::StringTagReverse::new(src);
    let mut unique_loop_bindings_rev =
        reverse_transforms::unique_loop_bindings::UniqueLoopBindingsReverse::new(src);
    let mut typing_redirect_rev = reverse_transforms::typing_redirect::TypingRedirectReverse::new();
    let mut export_import_rev = reverse_transforms::export_import::ExportImportReverse::new(
        src,
        config.is_stub,
        ty_python_core::generated_dunder_all::binds_dunder_all(module.suite(), src),
    );

    for stmt in module.suite() {
        super_kw_rev.visit_stmt(stmt);
        anon_named_tuple_rev.visit_stmt(stmt);
        subscript.visit_stmt(stmt);
        indent_string.visit_stmt(stmt);
        type_mapping.visit_stmt(stmt);
        intersection.visit_stmt(stmt);
        not_rev.visit_stmt(stmt);
        decorated_type_rev.visit_stmt(stmt);
        optional_rev.visit_stmt(stmt);
        dynamic_keyword_rev.visit_stmt(stmt);
        literal_string_rev.visit_stmt(stmt);
        type_is_rev.visit_stmt(stmt);
        identity_rev.visit_stmt(stmt);
        tuple_type.visit_stmt(stmt);
        unpack.visit_stmt(stmt);
        modifiers_rev.visit_stmt(stmt);
        enums_rev.visit_stmt(stmt);
        extension_rev.visit_stmt(stmt);
        coalesce_rev.visit_stmt(stmt);
        auto_quote_rev.visit_stmt(stmt);
        compat_rev.visit_stmt(stmt);
        none_chain_rev.visit_stmt(stmt);
        flexible_keyword_rev.visit_stmt(stmt);
        reified_generic_rev.visit_stmt(stmt);
        runtime_helpers_rev.visit_stmt(stmt);
        self_read_rev.visit_stmt(stmt);
        string_tag_rev.visit_stmt(stmt);
        export_import_rev.visit_stmt(stmt);
        unique_loop_bindings_rev.visit_stmt(stmt);
        // `callable` rewrites callable annotations to the arrow form. it runs
        // for stubs too, but in a restricted "stub" mode (set above) that only
        // rewrites the gradual `Callable[..., R]` form — the `Callable[[A, B],
        // R]` list form is left intact, since ty's native basedpython parser
        // can't carry `Unpack[Ts]`/`*Ts` through the arrow and stubs would
        // lose generic callable info
        callable.visit_stmt(stmt);
        // skip transforms that change runtime/display semantics when
        // rewriting stubs:
        //  - `literal_types` strips `Literal[...]` to bare literals, but a
        //    bare `1 | 2` in a `TypeAlias = ...` RHS evaluates at runtime
        //    as integer OR (= `3`) rather than `Literal[1, 2]`
        //  - `typing_redirect` rewrites `typing_extensions` imports, but
        //    stubs use them deliberately for version-aware re-exports
        //  - `generics` turns `X: TypeAlias = T` into PEP 695 `type X = T`,
        //    which resolves lazily and changes alias display in diagnostics
        if !config.is_stub {
            literal_types.visit_stmt(stmt);
            typing_redirect_rev.visit_stmt(stmt);
            generics_rev.visit_stmt(stmt);
        }
    }
    empty_decls.visit_body(module.suite());
    overload.visit_body(module.suite());

    let mut fixes: Vec<Fix> = Vec::new();
    fixes.extend(super_kw_rev.edits);
    fixes.extend(anon_named_tuple_rev.edits);
    fixes.extend(empty_decls.edits);
    fixes.extend(literal_types.edits);
    fixes.extend(subscript.edits);
    fixes.append(&mut indent_string.edits);
    fixes.extend(type_mapping.edits);
    fixes.extend(callable.edits);
    fixes.extend(intersection.edits);
    fixes.extend(not_rev.edits);
    fixes.extend(decorated_type_rev.edits);
    fixes.extend(
        optional_rev
            .edits
            .into_iter()
            .map(|(range, text)| Fix::safe_edit(Edit::range_replacement(text, range))),
    );
    // the stars of `*args: *dynamic` go in front of the `dynamic`, and a run of `*args` takes the
    // tuple it is written as along, so these come ahead of what rewrites either
    fixes.extend(unpack.edits);
    fixes.extend(dynamic_keyword_rev.edits);
    fixes.extend(reverse_transforms::value_type::value_type_edits(
        src,
        module.suite(),
        &model,
    ));
    fixes.extend(literal_string_rev.edits);
    fixes.extend(type_is_rev.edits);
    fixes.extend(identity_rev.edits);
    fixes.extend(tuple_type.edits);
    fixes.extend(overload.edits);
    fixes.extend(modifiers_rev.edits);
    fixes.extend(enums_rev.edits);
    fixes.extend(extension_rev.edits);
    fixes.extend(coalesce_rev.edits);
    fixes.extend(generics_rev.edits);
    fixes.extend(auto_quote_rev.edits);
    fixes.extend(compat_rev.edits);
    fixes.extend(none_chain_rev.edits);
    fixes.extend(flexible_keyword_rev.edits);
    fixes.extend(reified_generic_rev.edits);
    fixes.extend(runtime_helpers_rev.edits);
    fixes.extend(self_read_rev.edits);
    fixes.extend(string_tag_rev.edits);
    fixes.extend(unique_loop_bindings_rev.edits);
    fixes.extend(typing_redirect_rev.edits);
    fixes.extend(export_import_rev.edits);

    // an f-string `=` field prints the source text between its braces, so a rewrite of the
    // expression there would change what the program prints rather than only how it is
    // written. the `.by` written here has to print what this python printed, so those
    // spans are left exactly as they are, but for a string that would hold other text
    //
    // a t-string reports every one of its fields that way, not only a `=` one, so all of
    // them are left alone for the same reason
    let mut printed = transforms::debug_field::printed_expressions(module.suite());
    printed.extend(transforms::template_expression::read_expressions(
        module.suite(),
    ));
    if !printed.is_empty() {
        fixes.retain(|fix| {
            !fix.edits().iter().any(|edit| {
                printed
                    .iter()
                    .any(|span| span.contains_range(TextRange::new(edit.start(), edit.end())))
            })
        });
    }

    fixes.extend(indent_string.undedented(module.suite())?);

    let body = apply_transforms_once(src, fixes).0;
    // most reverse transforms swap an import-backed feature (`@dataclass`,
    // `@final`, `NamedTuple` subclassing, `Callable[...]` annotations) for
    // a basedpython keyword form. the original `from typing import ...`
    // lines become dead. strip them so the produced `.by` source is clean
    if config.prune_unused_imports_after_reverse {
        Ok(reverse_transforms::prune_imports::prune_unused_imports(
            &body,
        ))
    } else {
        Ok(body)
    }
}

/// Apply fixes to source in a single forward pass, mirroring ruff's
/// `apply_fixes` algorithm. Fixes are sorted by start position; overlapping
/// fixes and isolation-group conflicts are skipped (first wins)
fn apply_transforms_once(source: &str, mut fixes: Vec<Fix>) -> (String, Vec<Edit>) {
    fixes.sort_by_key(Fix::min_start);

    let mut output = String::with_capacity(source.len());
    let mut last_pos = TextSize::default();
    let mut applied: BTreeSet<Edit> = BTreeSet::default();
    let mut isolated: HashSet<u32> = HashSet::default();
    let mut kept: Vec<Edit> = Vec::new();

    for fix in &fixes {
        let new_edits: Vec<&Edit> = fix
            .edits()
            .iter()
            .filter(|e| !applied.contains(*e))
            .collect();

        let Some(first) = new_edits.first() else {
            continue;
        };

        if let IsolationLevel::Group(id) = fix.isolation()
            && !isolated.insert(id)
        {
            continue;
        }

        if first.start() < last_pos {
            continue;
        }

        for edit in new_edits {
            output.push_str(&source[usize::from(last_pos)..usize::from(edit.start())]);
            let content = edit.content().unwrap_or_default();
            output.push_str(content);
            last_pos = edit.end();
            applied.insert(edit.clone());
            kept.push(edit.clone());
        }
    }
    output.push_str(&source[usize::from(last_pos)..]);
    (output, kept)
}

#[cfg(test)]
pub(crate) mod python_passthrough {
    use super::*;

    fn py(source: &str) -> String {
        transpile(
            source,
            &Config {
                is_python: true,
                ..Config::default()
            },
        )
        .unwrap()
    }

    pub(crate) fn unchanged(source: &str) {
        assert_eq!(py(source), source);
    }

    /// No-op identity helper retained for backwards compatibility with test
    /// `check` functions. The lazy-import transform only fires when
    /// `min_version >= 3.15`; tests that use `Config::default()` (3.10) get
    /// plain imports, so no adjustment is needed
    pub(crate) fn lazify_expected(s: &str) -> String {
        s.to_owned()
    }

    #[test]
    fn normal_class_unchanged() {
        unchanged("class A: ...\n");
    }

    #[test]
    fn decorated_class_unchanged() {
        unchanged("@dataclass\nclass A:\n    x: int\n");
    }
}

#[cfg(test)]
mod python_parse_errors {
    use super::*;

    /// parse `source` as a `.py` file and return the parse error messages
    fn parse_errors_in_py(source: &str) -> Vec<String> {
        let mut db = ty_project::TestDb::new(ty_project::ProjectMetadata::new(
            ruff_python_ast::name::Name::new_static(""),
            ruff_db::system::SystemPathBuf::from("/"),
        ));
        db.init_program().expect("program init failed");
        db.write_file("/input.py", source)
            .expect("write file failed");
        let file = ruff_db::files::system_path_to_file(&db, "/input.py").expect("file not in db");
        let module = ruff_db::parsed::parsed_module(
            &db,
            ty_python_semantic::Db::program_file(&db, file).python_file(&db),
        )
        .load(&db);
        module.errors().iter().map(ToString::to_string).collect()
    }

    #[test]
    fn abstract_class_in_py_errors() {
        let errs = parse_errors_in_py("abstract class A: ...\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `abstract class` in .py file"
        );
        assert!(
            errs[0].contains("abstract"),
            "expected error mentioning `abstract`, got: {errs:?}"
        );
    }

    #[test]
    fn final_class_in_py_errors() {
        let errs = parse_errors_in_py("final class A: ...\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `final class` in .py file"
        );
        assert!(
            errs[0].contains("final"),
            "expected error mentioning `final`, got: {errs:?}"
        );
    }

    #[test]
    fn abstract_method_in_py_errors() {
        let errs = parse_errors_in_py("class A:\n    abstract def f(self): ...\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `abstract def` in .py file"
        );
        assert!(
            errs[0].contains("abstract"),
            "expected error mentioning `abstract`, got: {errs:?}"
        );
    }

    #[test]
    fn bare_class_in_py_errors() {
        let errs = parse_errors_in_py("class A\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for body-less class in .py file"
        );
    }

    #[test]
    fn normal_class_in_py_no_errors() {
        let errs = parse_errors_in_py("class A: ...\n");
        assert!(errs.is_empty(), "unexpected parse errors: {errs:?}");
    }

    #[test]
    fn abstract_class_in_by_no_errors() {
        // .by files: basedpython syntax is valid — no parse errors
        let (db, file) = make_in_memory_db("abstract class A: ...\n");
        let module = ruff_db::parsed::parsed_module(
            &db,
            ty_python_semantic::Db::program_file(&db, file).python_file(&db),
        )
        .load(&db);
        assert!(
            module.errors().is_empty(),
            "unexpected parse errors in .by file: {:?}",
            module.errors()
        );
    }

    #[test]
    fn optional_type_in_py_errors() {
        let errs = parse_errors_in_py("x: int?\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `T?` optional type in .py file"
        );
        assert!(
            errs[0].contains("optional/result type"),
            "expected error mentioning optional/result type, got: {errs:?}"
        );
    }

    #[test]
    fn result_type_in_py_errors() {
        let errs = parse_errors_in_py("x: int ? ValueError\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `T ? E` result type in .py file"
        );
    }

    #[test]
    fn propagate_operator_in_py_errors() {
        let errs = parse_errors_in_py("x = foo()^\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `^` propagate in .py file"
        );
        assert!(
            errs[0].contains("propagate"),
            "expected error mentioning propagate, got: {errs:?}"
        );
    }

    #[test]
    fn force_unwrap_in_py_errors() {
        let errs = parse_errors_in_py("x = foo()!\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `!` force-unwrap in .py file"
        );
        assert!(
            errs[0].contains("force-unwrap"),
            "expected error mentioning force-unwrap, got: {errs:?}"
        );
    }

    #[test]
    fn xor_still_valid_in_py() {
        // a real bitwise-xor expression must NOT be flagged as basedpython-only
        let errs = parse_errors_in_py("x = a ^ b\n");
        assert!(errs.is_empty(), "unexpected parse errors: {errs:?}");
    }

    #[test]
    fn checked_cast_in_py_errors() {
        let errs = parse_errors_in_py("b = a cast? int\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `cast?` in .py file"
        );
        assert!(
            errs.iter().any(|e| e.contains("cast?")),
            "expected error mentioning `cast?`, got: {errs:?}"
        );
    }

    #[test]
    fn bang_cast_in_py_errors() {
        let errs = parse_errors_in_py("b = a cast! int\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `cast!` in .py file"
        );
        assert!(
            errs.iter().any(|e| e.contains("cast!")),
            "expected error mentioning `cast!`, got: {errs:?}"
        );
    }

    #[test]
    fn plain_cast_still_valid_in_py_after_checked() {
        // `cast` (the identifier / regular call) must not be mistaken for `cast?`
        let errs = parse_errors_in_py("cast = 5\nb = cast(int, a)\n");
        assert!(errs.is_empty(), "unexpected parse errors: {errs:?}");
    }

    #[test]
    fn sentinel_in_py_errors() {
        let errs = parse_errors_in_py("sentinel A\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for `sentinel` declaration in .py file"
        );
        assert!(
            errs[0].contains("sentinel"),
            "expected error mentioning `sentinel`, got: {errs:?}"
        );
    }

    #[test]
    fn enum_sumtype_in_py_errors() {
        let errs = parse_errors_in_py("enum class Color:\n    case Red\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for sum-type `enum` in .py file"
        );
        assert!(
            errs[0].contains("enum"),
            "expected error mentioning `enum`, got: {errs:?}"
        );
    }

    #[test]
    fn enum_sumtype_in_by_no_errors() {
        let (db, file) = make_in_memory_db("enum class Color:\n    case Red, Green\n");
        let module = ruff_db::parsed::parsed_module(
            &db,
            ty_python_semantic::Db::program_file(&db, file).python_file(&db),
        )
        .load(&db);
        assert!(
            module.errors().is_empty(),
            "unexpected parse errors in .by file: {:?}",
            module.errors()
        );
    }

    #[test]
    fn enum_module_attr_access_unaffected_in_py() {
        // `enum.Enum` / `enum = …` are ordinary Python and must not be mistaken
        // for a based-enum declaration
        let errs = parse_errors_in_py("import enum\nx = enum.Enum\nenum = 5\n");
        assert!(
            errs.is_empty(),
            "unexpected parse errors in .py file: {errs:?}"
        );
    }

    #[test]
    fn bare_class_in_by_no_errors() {
        let (db, file) = make_in_memory_db("class A\n");
        let module = ruff_db::parsed::parsed_module(
            &db,
            ty_python_semantic::Db::program_file(&db, file).python_file(&db),
        )
        .load(&db);
        assert!(
            module.errors().is_empty(),
            "unexpected parse errors in .by file: {:?}",
            module.errors()
        );
    }

    #[test]
    fn init_call_inside_method_parses_in_py() {
        // regression: a plain `init(...)` call inside a method of a class is
        // valid python (cpython's `mimetypes.py` does exactly this). it must not
        // be mistaken for the basedpython init-method shorthand, which would
        // raise "`init(...)` method shorthand is not valid in .py files"
        let errs = parse_errors_in_py("class C:\n    def __init__(self):\n        init()\n");
        assert!(
            errs.is_empty(),
            "unexpected parse errors in .py file: {errs:?}"
        );
    }

    #[test]
    fn postfix_await_in_py_errors() {
        let errs = parse_errors_in_py("async def f():\n    g().await\n");
        assert!(
            !errs.is_empty(),
            "expected parse error for postfix `.await` in .py file"
        );
        assert!(
            errs[0].contains("await"),
            "expected error mentioning `await`, got: {errs:?}"
        );
    }

    #[test]
    fn postfix_await_in_by_no_errors() {
        let (db, file) = make_in_memory_db("async def f():\n    g().await\n");
        let module = ruff_db::parsed::parsed_module(
            &db,
            ty_python_semantic::Db::program_file(&db, file).python_file(&db),
        )
        .load(&db);
        assert!(
            module.errors().is_empty(),
            "unexpected parse errors in .by file: {:?}",
            module.errors()
        );
    }
}

#[cfg(test)]
mod transpile_error {
    use super::columns::{Run, RunOrigin};
    use super::*;
    use ruff_python_ast::PySourceType;
    use ruff_python_parser::UnsupportedSyntaxErrorKind as Kind;
    use ruff_text_size::TextSize;

    /// basedpython holds back python's two `match` checks for a `.by` source,
    /// where a bare `case A:` name may be an enum member rather than a capture.
    /// The emitted python has every name spelled out, so a `match` that is
    /// invalid there has to be caught rather than written out.
    #[test]
    fn verify_target_syntax_rejects_an_invalid_match() {
        for source in [
            // alternatives that bind different names
            "match x:\n    case a | b:\n        pass\n",
            // a capture that makes the remaining cases unreachable
            "match x:\n    case a:\n        pass\n    case 2:\n        pass\n",
            // nested in a function, which the scan has to reach
            "def f(x):\n    match x:\n        case a | b:\n            pass\n",
        ] {
            let err = verify_target_syntax(source, &Config::test_default()).unwrap_err();
            assert!(
                err.message
                    .starts_with("transpiler produced invalid Python:"),
                "got: {}",
                err.message
            );
        }
    }

    /// The qualified spelling a resolved case name lowers to binds nothing, so
    /// the alternatives agree and the check has nothing to say.
    #[test]
    fn verify_target_syntax_accepts_a_qualified_match() {
        verify_target_syntax(
            "match x:\n    case Color.Red | Color.Green:\n        pass\n    case Color.Blue:\n        pass\n",
            &Config::test_default(),
        )
        .unwrap();
    }

    /// python parses an assignment expression in a comprehension's iterable, and
    /// refuses to compile it, so it is refused here rather than at import
    #[test]
    fn verify_target_syntax_rejects_what_python_does_not_compile() {
        let err =
            verify_target_syntax("[x for x in (t := xs)]\n", &Config::test_default()).unwrap_err();
        assert!(
            err.message.contains("comprehension iterable"),
            "got: {}",
            err.message
        );
    }

    /// how many kinds of syntax the parser holds a python version to
    const KINDS: usize = 22;

    /// the name of `kind`'s variant. a new kind fails to compile here until it is counted in
    /// [`KINDS`] and given an example in `the_target_syntax_the_lowering_keeps_is_refused`
    fn variant(kind: Kind) -> &'static str {
        match kind {
            Kind::Match => "Match",
            Kind::Walrus => "Walrus",
            Kind::ExceptStar => "ExceptStar",
            Kind::UnparenthesizedNamedExpr(_) => "UnparenthesizedNamedExpr",
            Kind::ParenthesizedKeywordArgumentName => "ParenthesizedKeywordArgumentName",
            Kind::StarTuple(_) => "StarTuple",
            Kind::RelaxedDecorator(_) => "RelaxedDecorator",
            Kind::PositionalOnlyParameter => "PositionalOnlyParameter",
            Kind::TypeParameterList => "TypeParameterList",
            Kind::LazyImportStatement => "LazyImportStatement",
            Kind::TypeAliasStatement => "TypeAliasStatement",
            Kind::TypeParamDefault => "TypeParamDefault",
            Kind::Pep701FString(_) => "Pep701FString",
            Kind::ParenthesizedContextManager => "ParenthesizedContextManager",
            Kind::StarExpressionInIndex => "StarExpressionInIndex",
            Kind::StarAnnotation => "StarAnnotation",
            Kind::UnpackingInComprehension(_) => "UnpackingInComprehension",
            Kind::UnparenthesizedUnpackInFor => "UnparenthesizedUnpackInFor",
            Kind::UnparenthesizedExceptionTypes => "UnparenthesizedExceptionTypes",
            Kind::TemplateStrings => "TemplateStrings",
            Kind::UnaryPlusMatchPattern => "UnaryPlusMatchPattern",
            Kind::Destructuring => "Destructuring",
        }
    }

    /// the parser holds a `.by` file to the python it targets for every kind of syntax the
    /// lowering leaves standing, and to none the lowering rewrites
    /// (`UnsupportedSyntaxErrorKind::is_lowered_by_basedpython`). so that a checker reports
    /// exactly what the transpile refuses, each kind is written here at a python too old for
    /// it, and the transpile refuses it exactly when the parser says the lowering keeps it
    #[test]
    fn the_target_syntax_the_lowering_keeps_is_refused() {
        // the python spelling of each kind, and the basedpython forms written as one
        let python = PySourceType::Python;
        let basedpython = PySourceType::BasedPython;
        let examples = [
            ("let (a, b) := x\n", PythonVersion::PY37, basedpython),
            (
                "if let [a] := x:\n    pass\n",
                PythonVersion::PY37,
                basedpython,
            ),
            (
                "match x:\n    case 1:\n        pass\n",
                PythonVersion::PY37,
                python,
            ),
            (
                "match x:\n    case 1:\n        pass\n",
                PythonVersion::PY39,
                python,
            ),
            (
                "match x:\n    case +1:\n        pass\n",
                PythonVersion::PY39,
                python,
            ),
            (
                "match x:\n    case +1:\n        pass\n",
                PythonVersion::PY312,
                python,
            ),
            ("if (y := 1):\n    pass\n", PythonVersion::PY37, python),
            (
                "try:\n    pass\nexcept* ValueError:\n    pass\n",
                PythonVersion::PY310,
                python,
            ),
            ("print(a[y := 0])\n", PythonVersion::PY38, python),
            ("f((a)=1)\n", PythonVersion::PY38, python),
            ("def f(a):\n    return 1, *a\n", PythonVersion::PY37, python),
            ("@d[0]\ndef f():\n    pass\n", PythonVersion::PY38, python),
            ("def f(a, /):\n    pass\n", PythonVersion::PY37, python),
            (
                "def f[T](x: T) -> T:\n    return x\n",
                PythonVersion::PY311,
                python,
            ),
            ("lazy import json\n", PythonVersion::PY314, python),
            ("type A = int\n", PythonVersion::PY311, python),
            (
                "class C[T = int]:\n    pass\n",
                PythonVersion::PY312,
                python,
            ),
            ("f\"{d[\"a\"]}\"\n", PythonVersion::PY311, python),
            (
                "with (open(a) as x, open(b) as y):\n    pass\n",
                PythonVersion::PY38,
                python,
            ),
            (
                "def f[*Ts](x: tuple[*Ts]) -> None:\n    pass\n",
                PythonVersion::PY310,
                python,
            ),
            (
                "def f[*Ts](*args: *Ts) -> None:\n    pass\n",
                PythonVersion::PY310,
                python,
            ),
            ("[*x for x in a]\n", PythonVersion::PY314, python),
            ("for x in *a, *b:\n    pass\n", PythonVersion::PY38, python),
            (
                "try:\n    pass\nexcept ValueError, TypeError:\n    pass\n",
                PythonVersion::PY313,
                python,
            ),
            ("t\"{a}\"\n", PythonVersion::PY313, python),
        ];

        let mut covered = HashSet::new();
        for (source, version, source_type) in examples {
            let options =
                ruff_python_parser::ParseOptions::from(source_type).with_target_version(version);
            let parsed = ruff_python_parser::parse_unchecked(source, options);
            let kinds: Vec<Kind> = parsed
                .unsupported_syntax_errors()
                .iter()
                .map(|error| error.kind)
                .collect();
            assert!(!kinds.is_empty(), "{source:?} is fine on {version}");
            covered.extend(kinds.iter().map(|kind| variant(*kind)));
            let kept = kinds
                .iter()
                .any(|kind| !kind.is_lowered_by_basedpython(version));
            // every real transpile lowers imports, which is what rewrites a written `lazy`
            let config = Config {
                min_version: version,
                lazy_imports: true,
                bind_extension_modules: true,
                ..Config::test_default()
            };
            let refused = transpile(source, &config).is_err();
            assert_eq!(
                refused,
                kept,
                "{source:?} on {version}: the parser says {kinds:?} is {}",
                if kept { "kept" } else { "lowered" }
            );
        }
        assert_eq!(covered.len(), KINDS, "covered only {covered:?}");
    }

    #[test]
    fn verify_syntax_message_has_no_byte_range() {
        let err = verify_syntax("def f(:\n    pass\n", &AuthorNames::none()).unwrap_err();
        assert!(
            !err.message.contains("byte range"),
            "message must not leak internal byte ranges: {}",
            err.message
        );
        assert!(
            err.message
                .starts_with("transpiler produced invalid Python:"),
            "got: {}",
            err.message
        );
        assert!(
            err.output_range.is_some(),
            "a parse error should carry its span"
        );
    }

    #[test]
    fn maps_output_offset_to_by_line_range() {
        // two generated preamble lines, then the body maps 1:1 to source
        let by_source = "a = 1\nb = 2\nc = 3\n";
        let final_output = "PREAMBLE\nPREAMBLE\na = 1\nb = 2\nc = 3\n";
        let line_map = [None, None, Some(0), Some(1), Some(2)];

        let offset = TextSize::try_from(final_output.find("c = 3").unwrap()).unwrap();
        let range = output_offset_to_by_range(&line_map, final_output, by_source, offset)
            .expect("offset should map to a .by line");
        assert_eq!(&by_source[range], "c = 3");
    }

    /// a range in text the author wrote maps onto that text, and one in text the transpiler
    /// wrote around it onto the line it was written for
    #[test]
    fn maps_output_range_in_copied_text_to_its_by_text() {
        let by_source = "if True:\n    print(a)\n";
        let final_output = "import x\nif True:\n    _wrap(print(a))\n";
        let line_map = [None, Some(0), Some(1)];
        let copied = |start, end, line, column| Run {
            start,
            end,
            origin: RunOrigin::Copied { line, column },
        };
        let columns = vec![
            vec![],
            vec![copied(0, 8, 0, 0)],
            vec![copied(0, 4, 1, 0), copied(10, 18, 1, 4)],
        ];
        let range_of = |text: &str, at: &str| {
            let start = TextSize::try_from(final_output.find(at).unwrap()).unwrap();
            TextRange::at(start, TextSize::try_from(text.len()).unwrap())
        };

        let range = output_range_to_by_range(
            &line_map,
            &columns,
            final_output,
            by_source,
            range_of("a", "a))"),
        )
        .expect("a copied range maps");
        assert_eq!(range, TextRange::at(TextSize::new(19), TextSize::new(1)));
        assert_eq!(&by_source[range], "a");

        // `print(a))` runs past the copied text into the `)` the transpiler wrote
        let range = output_range_to_by_range(
            &line_map,
            &columns,
            final_output,
            by_source,
            range_of("print(a))", "print(a))"),
        )
        .expect("a copied range maps");
        assert_eq!(&by_source[range], "print(a)");

        let range = output_range_to_by_range(
            &line_map,
            &columns,
            final_output,
            by_source,
            range_of("_wrap", "_wrap"),
        )
        .expect("a generated range maps to its line");
        assert_eq!(&by_source[range], "    print(a)");
    }

    /// a copied column on the first line counts the BOM it was copied after, and is not moved
    /// past it a second time
    #[test]
    fn copied_range_on_the_first_line_of_a_bom_file_is_its_by_text() {
        let by_source = "\u{feff}print(a)\n";
        let columns = columns::identity(by_source);
        let start = TextSize::try_from(by_source.find('a').expect("an `a`")).unwrap();
        let range = output_range_to_by_range(
            &[Some(0)],
            &columns,
            by_source,
            by_source,
            TextRange::at(start, TextSize::new(1)),
        )
        .expect("a copied range maps");
        assert_eq!(&by_source[range], "a");
    }

    #[test]
    fn first_line_range_excludes_a_bom() {
        let by_source = "\u{feff}a = 1\nb = 2\n";
        let final_output = "a = 1\nb = 2\n";
        let line_map = [Some(0), Some(1)];

        let range = output_offset_to_by_range(&line_map, final_output, by_source, TextSize::new(0))
            .expect("offset should map to a .by line");
        assert_eq!(&by_source[range], "a = 1");
    }
}

/// Transpilation that depends on type information resolved across module
/// boundaries. These exercise `transpile_typed` with a real multi-file db so
/// type-aware passes (`generic_call`, `literal_types`, …) see imported types.
#[cfg(test)]
mod cross_file {
    use super::*;
    use ruff_db::files::system_path_to_file;
    use ty_project::{ProjectMetadata, TestDb};

    /// a project db over `files`, keeping the file list so the project can be
    /// built a second time — the [`RebuildProject`] capability a real caller
    /// supplies, for when a pre-pass rewrites the source
    struct Project {
        files: Vec<(String, String)>,
        db: TestDb,
    }

    impl Project {
        fn db(&self) -> &TestDb {
            &self.db
        }

        fn rebuild(&self) -> Box<dyn ty_python_semantic::Db> {
            Box::new(build_db(&self.files))
        }
    }

    fn build_db(files: &[(String, String)]) -> TestDb {
        let mut db = TestDb::new(ProjectMetadata::new(
            ruff_python_ast::name::Name::new_static(""),
            SystemPathBuf::from("/"),
        ));
        db.init_program().expect("program init failed");
        for (path, src) in files {
            db.write_file(path, src).expect("write file failed");
        }
        db
    }

    fn project_db(files: &[(&str, &str)]) -> Project {
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(path, src)| ((*path).to_owned(), (*src).to_owned()))
            .collect();
        let db = build_db(&files);
        Project { files, db }
    }

    fn transpile_file(project: &Project, path: &str, config: &Config) -> String {
        let file = system_path_to_file(project.db(), path).expect("file not in db");
        let rebuild = || Some(project.rebuild());
        transpile_typed(project.db(), file, config, Some(&rebuild)).expect("transpile failed")
    }

    /// a literal conversion whose target is reached through a package
    /// re-export: `Dp` is declared in `ui.geometry` and re-exported by
    /// `ui/__init__`, and the file only imports `ui`. the conversion must
    /// import the class from its declaring module — spelled through the
    /// package the file does import — under the mangled alias, instead of
    /// giving up because no import names `ui.geometry` itself
    #[test]
    fn conversion_target_reached_through_a_re_export_imports_its_declaring_module() {
        let project = project_db(&[
            ("/ui/__init__.by", "from .geometry export Dp\n"),
            (
                "/ui/geometry.by",
                "frozen data class Dp:\n    value: float\n\n    class def __of__(cls, value: int | float) -> Dp:\n        return Dp(float(value))\n",
            ),
            (
                "/main.by",
                "from ui import Dp\n\ndef pad(amount: Dp) -> float:\n    return amount.value\n\nprint(pad(8))\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains("from ui.geometry import Dp as _by_conv__ui_dgeometry__Dp"),
            "the declaring module is spelled through the imported package, got:\n{out}"
        );
        assert!(
            out.contains("print(pad(_by_conv__ui_dgeometry__Dp.__of__(8)))"),
            "the literal converts through the alias, got:\n{out}"
        );
    }

    /// the same through a relative import inside the package: the spelling
    /// stays relative, so it does not depend on how the package is rooted
    #[test]
    fn conversion_target_reached_through_a_relative_re_export_stays_relative() {
        let project = project_db(&[
            ("/ui/__init__.by", "from .geometry export Dp\n"),
            (
                "/ui/geometry.by",
                "frozen data class Dp:\n    value: float\n\n    class def __of__(cls, value: int | float) -> Dp:\n        return Dp(float(value))\n",
            ),
            (
                "/ui/widgets.by",
                "from . import Dp\n\ndef pad(amount: Dp) -> float:\n    return amount.value\n\nprint(pad(8))\n",
            ),
        ]);
        let out = transpile_file(&project, "/ui/widgets.by", &Config::test_default());
        assert!(
            out.contains("from .geometry import Dp as _by_conv___dgeometry__Dp"),
            "got:\n{out}"
        );
        assert!(
            out.contains("_by_conv___dgeometry__Dp.__of__(8)"),
            "got:\n{out}"
        );
    }
    /// `f[int](1)` must lower to `f(1)` only because ty resolves the imported
    /// `f` to a generic *function* (constructor calls like `Foo[int](1)` keep
    /// their args). that resolution requires cross-module type info — the
    /// single-file path can't see `f` and would leave the broken `f[int](1)`.
    #[test]
    fn generic_call_stripped_via_imported_function() {
        let project = project_db(&[
            ("/mod_a.by", "def f[T](t: T) -> T: ...\n"),
            ("/mod_b.by", "from mod_a import f\nresult = f[int](1)\n"),
        ]);
        let out = transpile_file(&project, "/mod_b.by", &Config::test_default());
        assert!(
            out.contains("result = f(1)"),
            "imported generic function should strip type args, got:\n{out}"
        );
        assert!(
            !out.contains("f[int]"),
            "type args should be gone, got:\n{out}"
        );
    }

    /// the same call, in a file that also declares an `enum class`. the enum
    /// lowering rewrites the source before phase 0, and phase 0 then drops the
    /// project db because the working source no longer matches the file
    /// (`transpile_typed_with_map`'s `source_changed` → `project = None`) — so
    /// every type-aware pass loses cross-module *and* project resolution, and
    /// this call is left as the broken `f[int](1)`. an unrelated declaration
    /// elsewhere in the file must not change what a call lowers to.
    ///
    /// reordering cannot fix it: phase 0 depends on running against the
    /// enum-lowered source (`inferred_annotation` skips the `__slots__ = ()`
    /// the enum lowering re-feeds through the pipeline). the fix is to give
    /// phase 0 a db that keeps the project's metadata and system while serving
    /// the rewritten source for this one file — a `System` wrapper passed to
    /// `ProjectDatabase::fallible`, which needs a capability threaded in from
    /// the caller that owns the real db
    #[test]
    fn cross_module_resolution_survives_an_enum_in_the_same_file() {
        let project = project_db(&[
            ("/mod_a.by", "def f[T](t: T) -> T: ...\n"),
            (
                "/mod_b.by",
                "from mod_a import f\n\nenum class Colour:\n    case Red\n\nresult = f[int](1)\n",
            ),
        ]);
        let out = transpile_file(&project, "/mod_b.by", &Config::test_default());
        assert!(
            out.contains("result = f(1)"),
            "an enum elsewhere in the file must not blind cross-module resolution, got:\n{out}"
        );
    }

    /// the same defect reached by *qualification* rather than by an enum
    /// declaration, which is the likelier trigger and the wider one: one
    /// unqualified member of an enum imported from elsewhere — `return Red`,
    /// the headline example of context-sensitive resolution — is enough, since
    /// `qualified_changed` sets `source_changed` on its own
    ///
    /// so composing two shipped basedpython features in one file silently
    /// breaks the second, with a clean `by check` and valid emitted python
    #[test]
    fn cross_module_resolution_survives_a_qualified_name_in_the_same_file() {
        let project = project_db(&[
            ("/mod_a.by", "def f[T](t: T) -> T: ...\n"),
            ("/colours.by", "enum class Colour:\n    case Red, Green\n"),
            (
                "/mod_b.by",
                "from mod_a import f\nfrom colours import Colour\n\ndef pick() -> Colour:\n    return Red\n\nresult = f[int](1)\n",
            ),
        ]);
        let out = transpile_file(&project, "/mod_b.by", &Config::test_default());
        assert!(
            out.contains("Colour.Red"),
            "the qualification itself should still happen, got:\n{out}"
        );
        assert!(
            out.contains("result = f(1)"),
            "a qualified name elsewhere in the file must not blind cross-module \
             resolution, got:\n{out}"
        );
    }

    /// an imported *reified* generic function keeps its `[int]` specialization
    /// — the `@generic` wrapper routes it through `__getitem__`. only the
    /// cross-module type tells us `f` reifies `T` (value-position use), so the
    /// single-file path can't make this call
    #[test]
    fn imported_reified_function_call_site_preserved() {
        let project = project_db(&[
            (
                "/mod_a.by",
                "def f[T](t: object) -> bool:\n    return isinstance(t, T)\n",
            ),
            ("/mod_b.by", "from mod_a import f\nresult = f[int](1)\n"),
        ]);
        let config = Config {
            min_version: PythonVersion::PY312,
            ..Config::test_default()
        };
        let out = transpile_file(&project, "/mod_b.by", &config);
        assert!(
            out.contains("f[int](1)"),
            "reified call site must keep its type args, got:\n{out}"
        );
    }

    /// an imported plain class subscript-call (`Box[int](1)`) is a real generic
    /// constructor and must be preserved — the cross-module type tells us it's
    /// a class, not a function.
    #[test]
    fn imported_class_constructor_preserved() {
        let project = project_db(&[
            (
                "/mod_a.by",
                "class Box[T]:\n    def __init__(self, t: T): ...\n",
            ),
            ("/mod_b.by", "from mod_a import Box\nb = Box[int](1)\n"),
        ]);
        let out = transpile_file(&project, "/mod_b.by", &Config::test_default());
        assert!(
            out.contains("Box[int](1)"),
            "imported generic constructor must keep its type args, got:\n{out}"
        );
    }

    /// an extension declared in an imported module resolves at call sites in
    /// the importing module: the lowering rewrites the call to the backing
    /// function and emits its precise import. the surface stays `import ext`
    #[test]
    fn imported_extension_rewrites_call_and_adds_import() {
        let project = project_db(&[
            (
                "/ext.by",
                "extension list:\n    def second(self) -> Element:\n        return self[1]\n",
            ),
            (
                "/main.by",
                "import ext\n\nxs = [1, 2, 3]\nprint(xs.second())\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains("from ext import _by_ext__list__second"),
            "backing-function import should be emitted, got:\n{out}"
        );
        assert!(
            out.contains("print(_by_ext__list__second(xs))"),
            "call should be rewritten, got:\n{out}"
        );
        // the defining module lowers the block itself
        let ext_out = transpile_file(&project, "/ext.by", &Config::test_default());
        assert!(
            ext_out.contains("def _by_ext__list__second(self):"),
            "defining module should lower the block, got:\n{ext_out}"
        );
    }

    /// an importing module calls a backing function by the name the declaring module declares
    /// it under, which is past what the declaring module spells
    #[test]
    fn an_imported_backing_function_is_called_by_its_declared_name() {
        let project = project_db(&[
            (
                "/ext.by",
                "def _by_ext__list__second() -> None: ...\n\nextension list:\n    def second(self) -> Element:\n        return self[1]\n",
            ),
            (
                "/main.by",
                "import ext\n\nxs = [1, 2, 3]\nprint(xs.second())\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains("from ext import _by_ext2__list__second")
                && out.contains("print(_by_ext2__list__second(xs))"),
            "got:\n{out}"
        );
        let ext_out = transpile_file(&project, "/ext.by", &Config::test_default());
        assert!(
            ext_out.contains("def _by_ext2__list__second(self):"),
            "got:\n{ext_out}"
        );
    }

    /// a project with no conformance anywhere is byte-for-byte unaffected.
    ///
    /// whether a requirement dispatches is a whole-program question — a
    /// conformance is written downstream of the interface, so no per-file gate is
    /// sound — but "does this project contain one at all" *is* answerable, and
    /// without it every protocol member access in every python project would be
    /// rewritten, naming the protocol at runtime where a `TYPE_CHECKING`-only
    /// import could not survive it
    #[test]
    fn a_project_without_conformances_is_untouched() {
        let project = project_db(&[(
            "/main.by",
            "from typing import Protocol\n\nclass Shape(Protocol):\n    def area(self) -> int: ...\n\ndef total(s: Shape) -> int:\n    return s.area()\n",
        )]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(out.contains("return s.area()"), "got:\n{out}");
        assert!(!out.contains("_by_witness"), "got:\n{out}");
        assert!(!out.contains("_by_conformances"), "got:\n{out}");
    }

    /// laziness is only given up where it has to be: for a module whose
    /// *execution* is the point of the import.
    ///
    /// a conformance registers itself when its module runs, so importing one
    /// lazily would defer the conformance out of existence. nothing else earns
    /// that: an ordinary extension is resolved at transpile time, and a module
    /// that merely imports a conforming one is not where any conformance is
    /// applicable — ty grants visibility one level, so this mirrors it
    #[test]
    fn only_a_direct_conformance_import_gives_up_laziness() {
        let project = project_db(&[
            (
                "/plainext.by",
                "extension list:\n    def second(self) -> Element:\n        return self[1]\n",
            ),
            ("/iface.by", "protocol Show:\n    def show(self) -> str\n"),
            (
                "/adapters.by",
                "from iface import Show\n\nextension str(Show):\n    override def show(self) -> str:\n        return self\n",
            ),
            ("/mid.by", "import adapters\n\nVALUE = 1\n"),
            (
                "/main.by",
                "import plainext\nimport mid\nimport adapters\n\nxs = [1, 2, 3]\nprint(xs.second())\n",
            ),
        ]);
        // `test_default` turns laziness off, and the whole point here is what it
        // does when it is on
        let config = Config {
            lazy_imports: true,
            bind_extension_modules: true,
            ..Config::test_default()
        };
        let out = transpile_file(&project, "/main.by", &config);
        assert!(
            out.contains("plainext = _lazy_module(\"plainext\")"),
            "an ordinary extension needs nothing to have run, got:\n{out}"
        );
        assert!(
            out.contains("mid = _lazy_module(\"mid\")"),
            "merely reaching a conformance is not declaring one, got:\n{out}"
        );
        assert!(
            out.contains("import adapters"),
            "the conformance's own module must be imported eagerly, got:\n{out}"
        );
        assert!(
            !out.contains("adapters = _lazy_module"),
            "the registration would never run, got:\n{out}"
        );
    }

    /// a conformance declared in another module dispatches from here: the
    /// registration lives with the conformance, and this file only needs to spell
    /// the interface. the whole point of the feature is invisible in one file
    #[test]
    fn an_imported_conformance_dispatches_here() {
        let project = project_db(&[
            ("/iface.by", "protocol Show:\n    def show(self) -> str\n"),
            (
                "/adapters.by",
                "from iface import Show\n\nextension str(Show):\n    override def show(self) -> str:\n        return self\n",
            ),
            (
                "/main.by",
                "import adapters\nfrom iface import Show\n\ndef render(value: Show) -> str:\n    return value.show()\n\nprint(render(\"hi\"))\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains("return _by_witness(value, _by_conv__iface__Show, \"show\")()"),
            "the requirement should dispatch through the table, got:\n{out}"
        );
        // the conformance is not this file's to register
        assert!(
            !out.contains("_by_conform(_by_conv__iface__Show,"),
            "got:\n{out}"
        );

        // the declaring module emits both halves, naming the backing function it
        // lowered itself
        let adapters_out = transpile_file(&project, "/adapters.by", &Config::test_default());
        assert!(
            adapters_out.contains(
                "_by_conform(_by_conv__iface__Show, str, {\"show\": _by_ext__str__show})"
            ),
            "the declaring module should register the table, got:\n{adapters_out}"
        );
    }

    /// a conformance whose requirement is answered by a protocol extension in a
    /// third module has to import that module's backing function into the
    /// registration — the table names a function, not a member
    #[test]
    fn a_registration_imports_a_default_from_another_module() {
        let project = project_db(&[
            (
                "/iface.by",
                "protocol Show:\n    def show(self) -> str\n\nextension Show:\n    def show(self) -> str:\n        return \"?\"\n",
            ),
            (
                "/adapters.by",
                "from iface import Show\n\nextension str(Show): ...\n",
            ),
        ]);
        let out = transpile_file(&project, "/adapters.by", &Config::test_default());
        assert!(
            out.contains("_by_ext__Show__show") && out.contains("from iface import"),
            "the default's backing function must be imported, got:\n{out}"
        );
        assert!(
            out.contains(
                "_by_conform(_by_conv__iface__Show, str, {\"show\": _by_ext__Show__show})"
            ),
            "got:\n{out}"
        );
    }

    /// a conversion dunder travels with the type rather than with imports, so a
    /// `__from__` on an imported class converts here even though this file never
    /// mentions the target by name. the lowering then has to bring the class in
    /// itself — that import is the whole difference from the single-file case
    #[test]
    fn imported_from_converts_and_imports_the_target() {
        let project = project_db(&[
            (
                "/temps.by",
                "class Celsius:\n    degrees: float = 0.0\n\n\
                 class Fahrenheit:\n    degrees: float = 0.0\n\n    \
                 @classmethod\n    def __from__(cls, value: Celsius) -> Self:\n        return cls()\n\n\
                 def report(t: Fahrenheit) -> None: ...\n",
            ),
            (
                "/main.by",
                "from temps import Celsius, report\n\nreport(Celsius())\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains(
                "from temps import Celsius, report, Fahrenheit as _by_conv__temps__Fahrenheit"
            ),
            "the target class should be imported under its alias, got:\n{out}"
        );
        assert!(
            out.contains("report(_by_conv__temps__Fahrenheit.__from__(Celsius()))"),
            "argument should be converted, got:\n{out}"
        );
    }

    /// a cross-module target is *always* imported under a mangled alias, even
    /// when the file already binds its own name. reusing that binding is not
    /// safe: it may be conditional (`if TYPE_CHECKING:`) or come after the site,
    /// and the end-of-scope type a symbol lookup reports says nothing about either
    #[test]
    fn an_already_imported_target_still_uses_its_alias() {
        let project = project_db(&[
            (
                "/temps.by",
                "class Celsius:\n    degrees: float = 0.0\n\n\
                 class Fahrenheit:\n    degrees: float = 0.0\n\n    \
                 @classmethod\n    def __from__(cls, value: Celsius) -> Self:\n        return cls()\n",
            ),
            (
                "/main.by",
                "from temps import Celsius, Fahrenheit\n\n\
                 def report(t: Fahrenheit) -> None: ...\n\nreport(Celsius())\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains("report(_by_conv__temps__Fahrenheit.__from__(Celsius()))"),
            "argument should be converted through the alias, got:\n{out}"
        );
        assert!(
            !out.contains("from temps import Fahrenheit\n"),
            "the bare name must never be rebound, got:\n{out}"
        );
    }

    /// a file with its own, unrelated class of the target's name must still
    /// convert correctly: the bare import would be shadowed by that class, and
    /// the call would reach the wrong object at runtime
    #[test]
    fn a_local_class_of_the_same_name_does_not_capture_the_conversion() {
        let project = project_db(&[
            (
                "/temps.by",
                "class Celsius:\n    degrees: float = 0.0\n\n\
                 class Fahrenheit:\n    degrees: float = 0.0\n\n    \
                 @classmethod\n    def __from__(cls, value: Celsius) -> Self:\n        return cls()\n\n\
                 def report(t: Fahrenheit) -> None: ...\n",
            ),
            (
                "/main.by",
                "from temps import Celsius, report\n\n\
                 class Fahrenheit:\n    unrelated: int = 0\n\nreport(Celsius())\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains(
                "from temps import Celsius, report, Fahrenheit as _by_conv__temps__Fahrenheit"
            ),
            "the alias keeps the local class intact, got:\n{out}"
        );
        assert!(
            out.contains("report(_by_conv__temps__Fahrenheit.__from__(Celsius()))"),
            "the conversion must not go through the local class, got:\n{out}"
        );
    }

    /// two classes of one name from two modules are two conversion targets, so they are
    /// imported under two aliases: under one, the second import would rebind the first and
    /// both conversions would go through whichever class was imported last
    #[test]
    fn same_named_targets_from_two_modules_get_two_aliases() {
        let length = |factor: u32| {
            format!(
                "frozen data class Length:\n    value: float\n\n    \
                 class def __of__(cls, value: int) -> Length:\n        \
                 return Length(float(value * {factor}))\n"
            )
        };
        let metric = length(1000);
        let imperial = length(12);
        let project = project_db(&[
            ("/metric.by", metric.as_str()),
            ("/imperial.by", imperial.as_str()),
            (
                "/main.by",
                "import metric\nimport imperial\n\n\
                 def m(amount: metric.Length) -> float:\n    return amount.value\n\n\
                 def i(amount: imperial.Length) -> float:\n    return amount.value\n\n\
                 print(m(2), i(2))\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains("from metric import Length as _by_conv__metric__Length"),
            "got:\n{out}"
        );
        assert!(
            out.contains("from imperial import Length as _by_conv__imperial__Length"),
            "got:\n{out}"
        );
        assert!(
            out.contains(
                "print(m(_by_conv__metric__Length.__of__(2)), i(_by_conv__imperial__Length.__of__(2)))"
            ),
            "got:\n{out}"
        );
    }

    /// a module and a class name are written into an alias so that no two imports share one:
    /// a `_` in the module is `_u` and a `.` is `_d`, so `a_b.c` and `a.b_c` stay apart
    #[test]
    fn a_module_path_is_written_into_its_alias_unambiguously() {
        let length = "frozen data class Length:\n    value: float\n\n    \
                      class def __of__(cls, value: int) -> Length:\n        \
                      return Length(float(value))\n";
        let project = project_db(&[
            ("/a_b/__init__.by", ""),
            ("/a_b/c.by", length),
            ("/a/__init__.by", ""),
            ("/a/b_c.by", length),
            (
                "/main.by",
                "import a_b.c\nimport a.b_c\n\n\
                 def f(x: a_b.c.Length, y: a.b_c.Length) -> float:\n    return x.value + y.value\n\n\
                 print(f(1, 2))\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains("from a_b.c import Length as _by_conv__a_ub_dc__Length"),
            "got:\n{out}"
        );
        assert!(
            out.contains("from a.b_c import Length as _by_conv__a_db_uc__Length"),
            "got:\n{out}"
        );
    }

    /// a file that spells a name beginning with the alias prefix gets another prefix, so no
    /// alias can rebind a name of the file's own, nor be rebound by it
    #[test]
    fn a_file_spelling_the_alias_prefix_gets_another() {
        let project = project_db(&[
            (
                "/temps.by",
                "class Celsius:\n    degrees: float = 0.0\n\n\
                 class Fahrenheit:\n    degrees: float = 0.0\n\n    \
                 @classmethod\n    def __from__(cls, value: Celsius) -> Self:\n        return cls()\n\n\
                 def report(t: Fahrenheit) -> None: ...\n",
            ),
            (
                "/main.by",
                "from temps import Celsius, report\n\n\
                 _by_conv__temps__Fahrenheit = 1\n\nreport(Celsius())\n",
            ),
        ]);
        let out = transpile_file(&project, "/main.by", &Config::test_default());
        assert!(
            out.contains("report(_by_conv2__temps__Fahrenheit.__from__(Celsius()))"),
            "got:\n{out}"
        );
        assert!(
            out.contains("_by_conv__temps__Fahrenheit = 1"),
            "got:\n{out}"
        );
    }

    /// the line map must point a runtime statement in the generated python back
    /// to the line it came from in the `.by` source — the basis of `by run`'s
    /// traceback rewriting. exercised through a lazy import (large generated
    /// preamble) and an intersection annotation (within-line rewrite)
    #[test]
    fn line_map_points_runtime_line_to_by_source() {
        let src = "from collections.abc import Iterator\n\nx: int & str\n\ndef boom() -> int:\n    return 1 // 0\n";
        let project = project_db(&[("/m.by", src)]);
        let file = system_path_to_file(project.db(), "/m.by").expect("file not in db");
        let (out, map) =
            transpile_typed_with_map(project.db(), file, &Config::test_default(), None)
                .expect("transpile failed");

        let out_idx = out
            .lines()
            .position(|l| l.contains("return 1 // 0"))
            .expect("statement present in output");
        let by_line = map[out_idx].expect("output line should map to source") as usize;
        let by_src: Vec<&str> = src.lines().collect();
        assert_eq!(
            by_src[by_line],
            "    return 1 // 0",
            "line map should point at the originating .by line, got line {by_line}: {:?}",
            by_src.get(by_line)
        );
    }

    /// the map for one source, spelled with and without a final newline, and the
    /// python the one without is transpiled to
    fn map_both_ways(body: &str) -> (String, Vec<Option<u32>>, Vec<Option<u32>>) {
        let mut transpiled = Vec::new();
        for src in [body.to_owned(), format!("{body}\n")] {
            let project = project_db(&[("/m.by", &src)]);
            let file = system_path_to_file(project.db(), "/m.by").expect("file not in db");
            transpiled.push(
                transpile_typed_with_map(project.db(), file, &Config::test_default(), None)
                    .expect("transpile failed"),
            );
        }
        let (_, with_newline) = transpiled.pop().expect("two maps");
        let (out, without) = transpiled.pop().expect("two maps");
        (out, without, with_newline)
    }

    /// the entry of `map` for the line of `out` that is `line`
    fn mapped(out: &str, map: &[Option<u32>], line: &str) -> Option<u32> {
        let index = out
            .lines()
            .position(|written| written == line)
            .unwrap_or_else(|| panic!("`{line}` is not in the output:\n{out}"));
        map[index]
    }

    /// A trailing newline terminates the last line; it does not add one. So the
    /// two spellings of the same program are the same program, and the debugger
    /// must be told the same thing about both.
    ///
    /// It was not: the table was built per `\n`, so a file that ended without one
    /// lost the entry for its own last line and every entry the entry-point
    /// epilogue appended slid up over it. A breakpoint on that line was then
    /// refused as generated prelude — a claim about a line the user wrote
    /// themselves.
    #[test]
    fn a_missing_final_newline_does_not_cost_the_last_line_its_mapping() {
        let body = "def g():\n    print(2)\n\ndef main():\n    g()";
        let (out, without, with_newline) = map_both_ways(body);

        assert_eq!(
            without, with_newline,
            "the two spellings of one program must map alike"
        );
        // the last line the user wrote maps to itself: `    g()` is `.by` line 4
        assert_eq!(
            mapped(&out, &without, "    g()"),
            Some(4),
            "map:\n{without:?}"
        );
    }

    /// the same, through the enum lowering — a second table producer, which
    /// counted completed lines the same way and dropped the last one alike
    #[test]
    fn a_missing_final_newline_maps_the_last_line_through_the_enum_lowering() {
        let body = "enum class Colour:\n    case Red\n    case Green\n\ndef main():\n    print(Colour.Red)";
        let (out, without, with_newline) = map_both_ways(body);

        assert_eq!(
            without, with_newline,
            "the two spellings of one program must map alike"
        );
        assert_eq!(
            mapped(&out, &without, "    print(Colour.Red)"),
            Some(5),
            "`    print(Colour.Red)` is .by line 5, map:\n{without:?}"
        );
    }

    /// the `__main__` guard the transpiler appends is the call of `main` the author
    /// asked for by writing `main`, so each line of it is charged to the line `main` is
    /// defined on, which a traceback and a debugger then name for the module's frame
    /// while `main` runs, where they named line 0 of the `.by`
    #[test]
    fn the_main_guard_is_charged_to_the_line_main_is_defined_on() {
        for (src, defined_on) in [
            // a function defined after `main`, so the guard follows lines of another
            (
                "import sys\n\n\ndef main():\n    helper()\n\n\ndef helper():\n    print(sys.argv)\n",
                3,
            ),
            // a command line, parsed by lines of the guard's own ahead of the call
            (
                "def main(name: str, count: int = 1):\n    print(name * count)\n",
                0,
            ),
            // `asyncio.run`, and the import of `asyncio` the guard needs
            ("async def main():\n    print(1)\n", 0),
        ] {
            let project = project_db(&[("/m.by", src)]);
            let file = system_path_to_file(project.db(), "/m.by").expect("file not in db");
            let (out, map) =
                transpile_typed_with_map(project.db(), file, &Config::test_default(), None)
                    .expect("transpile failed");
            let guard = out
                .lines()
                .position(|line| line == "if __name__ == \"__main__\":")
                .unwrap_or_else(|| panic!("no guard in:\n{out}"));
            assert_eq!(
                map[guard..],
                vec![Some(defined_on); out.lines().count() - guard],
                "the guard of:\n{out}\nis not charged to `.by` line {defined_on}: {map:?}"
            );
        }
    }

    /// the map is indexed by generated line, so it has to be exactly as long as
    /// the generated python has lines — an entry short and every lookup past the
    /// gap answers for its neighbour
    #[test]
    fn the_map_has_one_entry_per_generated_line() {
        for body in [
            "print(1)",
            "print(1)\n",
            "def main():\n    print(1)",
            "x: int & str\nprint(1)",
            "enum class E:\n    case A\nprint(E.A)",
        ] {
            let project = project_db(&[("/m.by", body)]);
            let file = system_path_to_file(project.db(), "/m.by").expect("file not in db");
            let (out, map) =
                transpile_typed_with_map(project.db(), file, &Config::test_default(), None)
                    .expect("transpile failed");
            assert_eq!(
                map.len(),
                super::line_count(&out),
                "one entry per generated line for {body:?}"
            );
        }
    }
}

#[cfg(test)]
mod runtime_helper_check {
    use super::{AuthorNames, Config, transpile, verify_syntax};

    fn verify(output: &str, written: &[&str]) -> Result<(), String> {
        let mut author = AuthorNames::none();
        author.reads = written.iter().map(|name| (*name).to_owned()).collect();
        verify_syntax(output, &author).map_err(|error| error.message)
    }

    #[test]
    fn a_helper_call_nothing_provides_is_rejected() {
        let error = verify("x = _lazy_module(\"os\")\n", &[]).unwrap_err();
        assert!(error.contains("`_lazy_module`"), "{error}");
    }

    /// the runtime is only ever provided at module scope, so a binding inside a
    /// function provides nothing to a call outside it
    #[test]
    fn a_binding_inside_a_function_provides_nothing() {
        let error = verify(
            "def f():\n    _lazy_module = 1\nx = _lazy_module(\"os\")\n",
            &[],
        )
        .unwrap_err();
        assert!(error.contains("`_lazy_module`"), "{error}");
    }

    #[test]
    fn an_import_provides_the_helper() {
        verify(
            "from app._by_runtime import _lazy_module\nx = _lazy_module(\"os\")\n",
            &[],
        )
        .unwrap();
    }

    /// a helper whose name the program could share is checked all the same when
    /// the author never wrote it
    #[test]
    fn a_public_helper_is_checked() {
        assert!(verify("x = Optional(1)\n", &[]).is_err());
        verify("x = Optional(1)\n", &["Optional"]).unwrap();
    }

    /// a name the author wrote is theirs, however they bound it — here through a
    /// star import nothing can see into
    #[test]
    fn a_helper_name_the_author_reads_is_theirs() {
        transpile(
            "from helpers import *\n\nprint(_by_alias(1))\n",
            &Config::test_default(),
        )
        .unwrap();
    }

    /// the unit-test config turns the soundness checks off, so a case about them
    /// asks for the default set
    fn checked_config() -> Config {
        Config {
            soundness: crate::config::SoundnessPositions::defaults(),
            ..Config::test_default()
        }
    }

    fn clash(source: &str, config: &Config) -> String {
        transpile(source, config).expect_err("binding a helper's name should be reported")
    }

    /// the helper reaches the module under its own name and the module's own
    /// binding takes it over, so every lowered line below reads the module's value
    #[test]
    fn a_module_that_binds_a_helper_name_is_reported() {
        let error = clash(
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "xs: list[str] = [\"a\"]\n",
                "_soundness_check = 3\n",
                "print(pick(xs, 0))\n",
            ),
            &checked_config(),
        );
        assert!(error.contains("`_soundness_check`"), "{error}");
    }

    /// `Optional` is the wrapper `Some(...)` builds, and `from typing import
    /// Optional` is how a program most easily takes that name over
    #[test]
    fn a_typing_import_that_takes_the_wrapper_name_is_reported() {
        let error = clash(
            "from typing import Optional\n\nx = Some(3)\nprint(x!)\n",
            &Config::test_default(),
        );
        assert!(error.contains("`Optional`"), "{error}");
    }

    /// the module's own binding need not be the one it wrote last: whatever the module binds at
    /// module scope runs after the preamble, so it is the live one from there on
    #[test]
    fn an_import_that_takes_a_helper_name_is_reported() {
        let error = clash(
            concat!(
                "from string import capwords as _soundness_check\n",
                "\n",
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "xs: list[str] = [\"a\"]\n",
                "print(pick(xs, 0))\n",
            ),
            &checked_config(),
        );
        assert!(error.contains("`_soundness_check`"), "{error}");
    }

    /// a function that declares a helper's name `global` binds it at module scope, as a
    /// module-level assignment would
    #[test]
    fn a_global_binding_in_a_function_is_reported() {
        let error = clash(
            concat!(
                "def rebind():\n",
                "    if True:\n",
                "        global _force_unwrap\n",
                "        _force_unwrap = lambda v: 99\n",
                "\n",
                "def f(y: int?) -> int:\n",
                "    return y!\n",
            ),
            &Config::test_default(),
        );
        assert!(error.contains("`_force_unwrap`"), "{error}");
    }

    /// a binding in a nested scope shadows the helper for that scope alone, so it is reported
    /// only when the lowering emits a read of the name inside it — here the checked return
    /// value, which lands one line below the author's own local
    #[test]
    fn a_binding_a_lowered_line_reads_in_the_same_function_is_reported() {
        let error = clash(
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "def go() -> str:\n",
                "    _soundness_check = \"mine\"\n",
                "    xs: list[str] = [\"a\"]\n",
                "    return pick(xs, 0)\n",
            ),
            &checked_config(),
        );
        assert!(error.contains("`_soundness_check`"), "{error}");
        assert!(error.contains("`go` binds"), "{error}");
    }

    /// a comprehension is a scope of its own, so a target of its that spells a helper name
    /// takes the name over for the element the lowering emits into. this transpiled to
    /// `[_soundness_check(pick(xs, 0), str) for _soundness_check in range(1)]`, which raises
    /// `TypeError: 'int' object is not callable`
    #[test]
    fn a_comprehension_target_a_lowered_element_reads_is_reported() {
        let error = clash(
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "xs: list[str] = [\"a\"]\n",
                "ys = [pick(xs, 0) for _soundness_check in range(1)]\n",
            ),
            &checked_config(),
        );
        assert!(error.contains("`_soundness_check`"), "{error}");
        // python calls that scope `<listcomp>`, which names nothing the author wrote, so
        // the refusal describes it instead and points at the binding's own line
        assert!(error.contains("a list comprehension binds"), "{error}");
    }

    /// the other scopes an author cannot name: a lambda, a generator expression, a set
    /// comprehension and a dict comprehension. each is described rather than called by
    /// python's own `<lambda>` / `<genexpr>` name for it
    #[test]
    fn a_scope_with_no_name_of_its_own_is_described() {
        let preamble = concat!(
            "def pick[T](items: list[T], i: int) -> T:\n",
            "    return items[i]\n",
            "\n",
            "xs: list[str] = [\"a\"]\n",
        );
        for (tail, described) in [
            (
                "f = lambda _soundness_check: pick(xs, 0)\n",
                "a lambda binds",
            ),
            (
                "ys = (pick(xs, 0) for _soundness_check in range(1))\n",
                "a generator expression binds",
            ),
            (
                "ys = {pick(xs, 0) for _soundness_check in range(1)}\n",
                "a set comprehension binds",
            ),
            (
                "ys = {pick(xs, 0): 1 for _soundness_check in range(1)}\n",
                "a dict comprehension binds",
            ),
        ] {
            let error = clash(&format!("{preamble}{tail}"), &checked_config());
            assert!(error.contains(described), "{tail}: {error}");
            assert!(error.contains("`_soundness_check`"), "{tail}: {error}");
        }
    }

    /// the first iterable of a comprehension is evaluated where the comprehension is
    /// written, before its scope exists, so a lowering that emits into that iterable reads
    /// the helper and not the target
    #[test]
    fn a_comprehension_target_does_not_cover_its_first_iterable() {
        transpile(
            concat!(
                "def pick[T](items: list[T], i: int) -> list[T]:\n",
                "    return items\n",
                "\n",
                "xs: list[str] = [\"a\"]\n",
                "ys = [xs for _soundness_check in pick(xs, 0)]\n",
            ),
            &checked_config(),
        )
        .unwrap();
    }

    /// and a comprehension whose target reads its own name is the module's own business,
    /// exactly as a function's local is
    #[test]
    fn a_comprehension_target_the_module_reads_itself_is_left_alone() {
        transpile(
            "ys = [Optional for Optional in range(1)]\nprint(Some(3)!)\n",
            &Config::test_default(),
        )
        .unwrap();
    }

    /// a `:=` binds like any other assignment, wherever the expression around it is
    /// evaluated. this transpiled to `_soundness_check(pick(xs, 0), str)` two lines below
    /// `if (_soundness_check := 3)`, which raises `TypeError: 'int' object is not callable`
    #[test]
    fn a_walrus_that_takes_a_helper_name_is_reported() {
        for source in [
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "if (_soundness_check := 3):\n",
                "    pass\n",
                "xs: list[str] = [\"a\"]\n",
                "print(pick(xs, 0))\n",
            ),
            // and inside a function, where it shadows for that scope alone
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "def go() -> str:\n",
                "    xs: list[str] = [\"a\"]\n",
                "    if (_soundness_check := 3):\n",
                "        pass\n",
                "    return pick(xs, 0)\n",
            ),
        ] {
            let error = clash(source, &checked_config());
            assert!(error.contains("`_soundness_check`"), "{error}");
        }
    }

    /// a `case` binds too, through the names its pattern captures and through its body
    #[test]
    fn a_match_case_that_takes_a_helper_name_is_reported() {
        for source in [
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "match 1:\n",
                "    case _soundness_check:\n",
                "        pass\n",
                "xs: list[str] = [\"a\"]\n",
                "print(pick(xs, 0))\n",
            ),
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "match 1:\n",
                "    case 1:\n",
                "        _soundness_check = 3\n",
                "xs: list[str] = [\"a\"]\n",
                "print(pick(xs, 0))\n",
            ),
        ] {
            let error = clash(source, &checked_config());
            assert!(error.contains("`_soundness_check`"), "{error}");
        }
    }

    /// every basedpython binding form binds too: a destructuring `let`, the pattern of an
    /// `if let` clause, the pattern of a destructuring `for`, and the statement a statement
    /// expression holds. each of these transpiled to `_soundness_check(pick(xs, 0), str)`
    /// beside a module that had taken the name over, which raises
    /// `TypeError: 'tuple' object is not callable` the first time the lowered line runs
    ///
    /// they were each found one at a time, which is why [`runtime::bindings`] now answers for
    /// every statement by name rather than defaulting the ones nobody thought of
    #[test]
    fn a_basedpython_binding_form_that_takes_a_helper_name_is_reported() {
        let preamble = concat!(
            "def pick[T](items: list[T], i: int) -> T:\n",
            "    return items[i]\n",
            "\n",
            "xs: list[str] = [\"a\"]\n",
        );
        for tail in [
            // a destructuring `let`
            "let (_soundness_check, b) := (1, 2)\nprint(pick(xs, 0))\n",
            // the pattern of an `if let` clause
            "if let (_soundness_check, b) := (1, 2):\n    pass\nprint(pick(xs, 0))\n",
            // the pattern of a destructuring `for`
            "for (_soundness_check, b) in [(1, 2)]:\n    pass\nprint(pick(xs, 0))\n",
            // the statement a statement expression holds
            "y = match 1:\n    case _soundness_check:\n        1\nprint(pick(xs, 0))\n",
        ] {
            let error = clash(&format!("{preamble}{tail}"), &checked_config());
            assert!(error.contains("`_soundness_check`"), "{tail}: {error}");
        }
    }

    /// the same binding in a function the lowering emits nothing into is the module's own
    /// business, and is left alone
    #[test]
    fn a_binding_no_lowered_line_reads_is_left_alone() {
        transpile(
            concat!(
                "def go() -> str:\n",
                "    _soundness_check = \"mine\"\n",
                "    return _soundness_check\n",
            ),
            &checked_config(),
        )
        .unwrap();
    }

    /// and an import written inside a function body is that function's own to read: the module
    /// accounts for the read itself, so nothing the lowering did lands on it
    #[test]
    fn a_nested_import_of_a_helper_name_the_module_reads_itself_is_left_alone() {
        transpile(
            concat!(
                "def f() -> object:\n",
                "    from typing import Optional\n",
                "    return Optional\n",
                "\n",
                "x = Some(3)\n",
                "print(x!)\n",
            ),
            &Config::test_default(),
        )
        .unwrap();
    }

    /// but a lowering that emits into that same function reads the import, not the wrapper:
    /// `Some(...)` beside the author's own `Optional` is one read more than the module made
    #[test]
    fn a_nested_import_a_lowered_line_reads_is_reported() {
        let error = clash(
            concat!(
                "def f() -> object:\n",
                "    from typing import Optional\n",
                "    x = Some(3)\n",
                "    return Optional\n",
            ),
            &Config::test_default(),
        );
        assert!(error.contains("`Optional`"), "{error}");
        assert!(error.contains("`f` binds"), "{error}");
    }

    /// a scope the lowering renames is the same scope: a class's `private def helper` reaches
    /// the output as `__helper`, and the import it reads is still the module's own. counting the
    /// author's reads per scope reported this correct program, because the `.by` source and
    /// the output spelled the one scope differently
    #[test]
    fn a_scope_the_lowering_renames_is_still_the_module_reading_its_own() {
        transpile(
            concat!(
                "class C:\n",
                "    private def helper(self) -> object:\n",
                "        from typing import Optional\n",
                "        return Optional\n",
                "\n",
                "x = Some(3)\n",
                "print(x!)\n",
            ),
            &Config::test_default(),
        )
        .unwrap();
    }

    /// the reads are counted per helper name across the module, so a read the lowering emits
    /// under one scope is reported even where the author reads the same name under another
    #[test]
    fn a_lowered_read_under_another_scope_is_still_reported() {
        let error = clash(
            concat!(
                "def a() -> object:\n",
                "    from typing import Optional\n",
                "    return Optional\n",
                "\n",
                "def b() -> object:\n",
                "    from typing import Optional\n",
                "    return Some(3)\n",
            ),
            &Config::test_default(),
        );
        assert!(error.contains("`Optional`"), "{error}");
        assert!(error.contains("`a` binds"), "{error}");
    }

    /// nothing is reported where the lowering never asked for the helper: the
    /// name is then the module's alone
    #[test]
    fn a_helper_name_no_lowering_needs_is_left_alone() {
        transpile(
            "from typing import Optional\n\nx: Optional[int] = 1\nprint(x)\n",
            &Config::test_default(),
        )
        .unwrap();
    }

    /// and nothing is reported for a module that only reads the name it was given
    #[test]
    fn reading_a_helper_the_lowering_provided_is_not_a_clash() {
        transpile(
            concat!(
                "def pick[T](items: list[T], i: int) -> T:\n",
                "    return items[i]\n",
                "\n",
                "xs: list[str] = [\"a\"]\n",
                "print(pick(xs, 0))\n",
            ),
            &checked_config(),
        )
        .unwrap();
    }
}

#[cfg(test)]
mod synthesized_class_names {
    use super::{Config, transpile};

    /// the name of the class `out` declares under `prefix`, a name a lowering synthesized
    fn synthesized(out: &str, prefix: &str) -> String {
        let at = out
            .find(&format!("class {prefix}"))
            .unwrap_or_else(|| panic!("no `{prefix}` class in:\n{out}"))
            + "class ".len();
        out[at..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect()
    }

    /// a class a lowering synthesizes for a shape is named after the shape, and a module
    /// that already spells that name has it passed over, as every name a lowering binds
    /// is. otherwise the module's own definition and the synthesized one would be one
    /// name, and whichever came last would be read for both
    #[test]
    fn a_synthesized_class_name_the_module_spells_is_passed_over() {
        for (source, prefix) in [
            (
                "def f() -> (a: int, b: str):\n    return (a=1, b=\"x\")\n",
                "_AnonNamedTuple_",
            ),
            ("def f(d: {\"a\": int}): ...\n", "_TypedDict_"),
            ("def f(p: protocol(a: int)): ...\n", "_Protocol_"),
            ("def f(c: (a: int) -> str): ...\n", "_Callable_"),
        ] {
            let config = Config::test_default();
            let name = synthesized(&transpile(source, &config).unwrap(), prefix);
            let with_own = format!("{source}class {name}: ...\n");
            let out = transpile(&with_own, &config).unwrap();
            assert_eq!(
                synthesized(&out, prefix),
                format!("{name}2"),
                "the module's own `{name}` is passed over:\n{out}"
            );
        }
    }
}

#[cfg(test)]
mod leftover_surface_syntax {
    use ruff_db::files::{File, system_path_to_file, vendored_path_to_file};
    use ruff_db::system::DbWithWritableSystem as _;
    use ruff_db::vendored::{FileType, VendoredPathBuf};
    use ruff_python_ast::PySourceType;

    use super::{
        CleanupRound, Config, SurfaceSyntax, WrittenNames, WrittenQuotes, make_in_memory_db,
        run_cleanup_round,
    };

    /// what the cleanup finds to lower in `source`
    fn spells(source: &str) -> Option<SurfaceSyntax> {
        let parsed = ruff_python_parser::parse_unchecked_source(source, PySourceType::BasedPython);
        SurfaceSyntax::find(parsed.suite(), SurfaceSyntax::CLEANED_UP).map(|(kind, _)| kind)
    }

    #[test]
    fn an_anonymous_named_tuple_type_is_left_over() {
        assert_eq!(
            spells("def f(p: list[(a: int, b: str)]) -> None: ...\n"),
            Some(SurfaceSyntax::AnonymousNamedTuple)
        );
    }

    #[test]
    fn an_anonymous_named_tuple_value_is_left_over() {
        assert_eq!(
            spells("def f() -> object:\n    return [(a=1, b=2)]\n"),
            Some(SurfaceSyntax::AnonymousNamedTuple)
        );
    }

    #[test]
    fn an_inline_protocol_type_is_left_over() {
        assert_eq!(
            spells("def f(p: int | protocol(a: int)) -> None: ...\n"),
            Some(SurfaceSyntax::InlineProtocol)
        );
    }

    #[test]
    fn an_inline_protocol_value_is_left_over() {
        assert_eq!(
            spells("class A:\n    P = protocol(a: int)\n"),
            Some(SurfaceSyntax::InlineProtocol)
        );
    }

    /// phase 3 reads the output as python, which rejects every basedpython-only form, so one
    /// an earlier pass left behind fails the transpile rather than reaching python
    #[test]
    fn phase_3_rejects_a_leftover_basedpython_form() {
        for output in [
            "a = b = 1\nprint(a === b)\n",
            "a = b = 1\nprint(a !== b)\n",
            "x: (a: int)\n",
            "x = (a=1)\n",
            "P = protocol(a: int)\n",
            "y = 1\nx: typeof y = y\n",
        ] {
            let error = super::verify_syntax(output, &super::AuthorNames::none())
                .expect_err("a leftover basedpython form must not pass phase 3");
            assert_eq!(
                error.kind,
                super::TranspileErrorKind::InvalidSyntax,
                "{output:?}"
            );
            assert!(
                error.message.contains("is not valid in .py files"),
                "{output:?}: {}",
                error.message
            );
        }
    }

    /// python that names its own named tuple and protocol, and builds plain tuples
    const PYTHON: &str = concat!(
        "from typing import NamedTuple, Protocol\n",
        "\n",
        "class P(NamedTuple):\n",
        "    a: int\n",
        "\n",
        "class Q(Protocol):\n",
        "    a: int\n",
        "\n",
        "def f(p: P = P(1), q: tuple[int, int] = (1, 2)) -> P:\n",
        "    return P(*q[:1])\n",
    );

    #[test]
    fn python_spells_none_of_it() {
        assert_eq!(spells(PYTHON), None);
    }

    fn round(source: &str) -> CleanupRound {
        let quotes = WrittenQuotes::default();
        run_cleanup_round(
            source,
            WrittenNames::new(source),
            &quotes,
            &Config::test_default(),
        )
        .expect("the round should succeed")
    }

    /// the speedup: an output with nothing left to lower is passed over before any db is built
    #[test]
    fn a_round_over_python_builds_no_db() {
        assert_eq!(round(PYTHON), CleanupRound::Skipped);
    }

    #[test]
    fn a_round_over_a_leftover_lowers_it() {
        let CleanupRound::Lowered(lowered, _) =
            round("def f(p: (a: int)) -> int:\n    return p.a\n")
        else {
            panic!("the leftover anonymous named tuple was not lowered");
        };
        assert_eq!(spells(&lowered), None, "{lowered}");
    }

    /// a round names the types it lowers with the names the module's own source leaves free,
    /// as the lowering before it did, so a typed dict literal inside a leftover anonymous named
    /// tuple reads the `TypedDict` base and the class that lowering already declared, rather
    /// than declaring them a second time under names of their own
    #[test]
    fn a_round_reuses_the_typed_dict_declarations_already_written() {
        let config = Config {
            runtime_module: Some("pkg._by_runtime".to_owned()),
            ..Config::test_default()
        };
        let source = "a: {\"k\": int}\ndef f(p: (q: {\"k\": int})) -> None: ...\n";
        let lowered = crate::transpile("a: {\"k\": int}\n", &config).expect("transpile");
        let leftover = format!("{lowered}def f(p: (q: {{\"k\": int}})) -> None: ...\n");
        let quotes = WrittenQuotes::default();
        let CleanupRound::Lowered(cleaned, _) =
            run_cleanup_round(&leftover, WrittenNames::new(source), &quotes, &config)
                .expect("the round should succeed")
        else {
            panic!("the leftover anonymous named tuple was not lowered:\n{leftover}");
        };
        assert_eq!(spells(&cleaned), None, "{cleaned}");
        assert_eq!(
            cleaned.matches("    _TypedDict = _ByTypedDict\n").count(),
            1,
            "{cleaned}"
        );
        assert_eq!(cleaned.matches("class _TypedDict_").count(), 1, "{cleaned}");
        assert!(
            cleaned.contains("    q: _TypedDict_") && !cleaned.contains("_TypedDict2"),
            "{cleaned}"
        );
    }

    /// whether the db reads `file` as spelling an anonymous named tuple anywhere
    fn spells_anonymous_named_tuple(db: &ty_project::TestDb, file: File) -> bool {
        let module = ruff_db::parsed::parsed_module(
            db,
            ty_python_semantic::Db::program_file(db, file).python_file(db),
        )
        .load(db);
        SurfaceSyntax::find(module.suite(), &[SurfaceSyntax::AnonymousNamedTuple]).is_some()
    }

    /// the cleanup passes over an output that spells no anonymous named tuple without asking
    /// the checker which of its plain tuples it reads as one, which holds only while nothing
    /// else its db reads spells one either
    #[test]
    fn vendored_stubs_spell_no_anonymous_named_tuple() {
        let (mut db, _) = make_in_memory_db("");
        db.write_file("/control.byi", "def f(p: (a: int, b: str)) -> None: ...\n")
            .expect("write file failed");
        let control = system_path_to_file(&db, "/control.byi").expect("file not in db");
        assert!(
            spells_anonymous_named_tuple(&db, control),
            "the scan must see a stub that does spell one"
        );

        let mut scanned = 0;
        let mut spelling = Vec::new();
        let mut directories = vec![VendoredPathBuf::from("")];
        while let Some(directory) = directories.pop() {
            let entries: Vec<_> = ruff_db::Db::vendored(&db)
                .read_directory(&directory)
                .collect();
            for entry in entries {
                match entry.file_type() {
                    FileType::Directory => directories.push(entry.into_path()),
                    FileType::File => {
                        if !matches!(entry.path().extension(), Some("pyi" | "byi")) {
                            continue;
                        }
                        let file = vendored_path_to_file(&db, entry.path())
                            .expect("a listed vendored file exists");
                        scanned += 1;
                        if spells_anonymous_named_tuple(&db, file) {
                            spelling.push(entry.path().to_string());
                        }
                    }
                }
            }
        }
        assert!(scanned > 0, "no vendored stub was scanned");
        assert!(
            spelling.is_empty(),
            "these vendored stubs spell an anonymous named tuple, so the cleanup in \
             `run_cleanup_round` can no longer pass over an output that spells none without \
             asking the checker: {spelling:?}"
        );
    }
}

#[cfg(test)]
mod version_polyfill_columns {
    use super::columns::{Run, RunOrigin};
    use super::{Config, PythonVersion, run_version_polyfill_phase};

    /// a `match` lowered for a target that predates it pastes the runtime its tests call above
    /// the module, so the module grows, yet each line the lowering did not rewrite is still
    /// copied from where it was, and the lines it pasted are its own
    #[test]
    fn a_polyfilled_match_keeps_the_columns_of_the_lines_it_left() {
        let source = concat!(
            "def first(x):\n",
            "    match x:\n",
            "        case [a, *_]:\n",
            "            return a\n",
            "        case _:\n",
            "            return None\n",
        );
        let config = Config {
            min_version: PythonVersion::PY39,
            ..Config::test_default()
        };
        let (output, columns) = run_version_polyfill_phase(source.to_owned(), &config);
        let lines: Vec<&str> = output.lines().collect();
        assert!(lines.len() > source.lines().count(), "{output}");
        assert_eq!(columns.len(), lines.len(), "{output}");

        let line_of = |text: &str| {
            lines
                .iter()
                .position(|line| *line == text)
                .unwrap_or_else(|| panic!("no line `{text}` in:\n{output}"))
        };
        let copied = |end: usize, line: u32| {
            vec![Run {
                start: 0,
                end: u32::try_from(end).unwrap(),
                origin: RunOrigin::Copied { line, column: 0 },
            }]
        };
        for (by_line, text) in [
            (0, "def first(x):"),
            (3, "            return a"),
            (5, "            return None"),
        ] {
            assert_eq!(
                columns[line_of(text)],
                copied(text.len(), by_line),
                "{output}"
            );
        }
        // the pasted runtime is above the module's first line, and none of it is copied
        for line in &columns[..line_of("def first(x):")] {
            assert!(
                line.iter()
                    .all(|segment| !matches!(segment.origin, RunOrigin::Copied { .. })),
                "{output}"
            );
        }
    }
}
