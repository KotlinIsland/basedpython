//! AST → AST rewrite passes for basedpython lowering.
//!
//! Each pass receives the parsed module AST and mutates it. After every
//! pass runs, the driver re-renders each touched top-level statement
//! through [`ruff_python_codegen::Generator`] (basedpython mode) and
//! splices the result back into the source string. The output is then
//! handed to the post-codegen text phases (import-redirect, lazy-import,
//! compat, verify).
//!
//! Capabilities a pass may use:
//!
//! - mutate any expression / statement in place via the [`Transformer`]
//!   protocol
//! - declare hoisted statements (new top-level lines that must precede a
//!   particular original statement — e.g. anon-NT class synthesis)
//! - declare required imports (full `import …` / `from … import …` lines
//!   that the driver prepends to the source)
//! - declare sub-statement text edits, for rewrites that would otherwise leak
//!   when an outer transform copies operand source verbatim (variance keyword
//!   blanking)
//!
//! AST passes always engage — there is no gate. The text-edit pipeline
//! is intentionally not invoked for any construct an AST pass handles.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use ruff_python_ast::str::Quote;
use ruff_python_ast::visitor::transformer::Transformer;
use ruff_python_ast::{Expr, ModModule, PySourceType, Stmt, Suite};
use ruff_python_codegen::{Generator, Indentation, Mode};
use ruff_python_parser::parse_unchecked_source;
use ruff_source_file::LineEnding;
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_python_semantic::fstring_fields::{FStringFields, LiteralValue};

use super::operand::Operand;
use super::quotes::WrittenQuotes;
use super::source_util::{expression_on_one_line, preamble_offset};
use super::{
    annotation, anon_named_tuple, auto_quote, build_stamps, call_site, callable, character_type,
    checked_cast, checker_markers, class_pattern_star, class_subscript, coalesce, compat,
    conformance, context_params, conversion, debug_field, decl_site_variance, decorated_binding,
    decorator_keyword, dedent_string, destructure, distributed_call, django_lookup, dunder_all,
    dynamic_keyword, empty_declarations, export_import, extension, flexible_keyword, float_const,
    force_unwrap, frameworks, generic_call, generics, grapheme_string, identity_swap, if_let,
    implicit_receiver, implicit_typing, inferred_annotation, inferred_base_arguments, init_method,
    just_float, kw_subscript, literal_string, literal_types, local_once, main_function, match_type,
    modifiers, module_api, mutable_defaults, name_rewrites, none_chain, operand_guard,
    optional_type, overload, parametric_is, postfix_await, propagate, properties, protocol_type,
    qualified_name, raises_clause, reified_class, reified_generic, repeated_underscore,
    runtime_union, runtime_variance, sentinel, some_ctor, soundness, statement_expression,
    static_resource, string_tag, super_keyword, symbolic_type_op, synthesized_types,
    template_expression, template_type, top_star, trailing_lambda, tuple_index, type_fn, type_is,
    type_reification, typed_dict_literal, typed_lambda, typeof_keyword, unbound_members,
    unique_loop_bindings, unpack, use_site_variance, visibility_rename,
};
use crate::Config;
use crate::columns::Runs;
use crate::functions::FunctionRecord;
use crate::source_map::{Origin, Replacement};
use crate::type_info::TypeInfo;

/// Holds the db backing the type-aware passes. `Local` owns a single-file
/// in-memory db; `Project` borrows the caller's project db (cross-module
/// imports resolve). Either way the parse + [`SemanticModel`] the passes use
/// come from this one db, preserving `inferred_type` node-identity lookups.
///
/// [`SemanticModel`]: ty_python_semantic::SemanticModel
enum SemDb<'p> {
    Project(&'p dyn ty_python_semantic::Db, ruff_db::files::File),
    Local(ty_project::TestDb, ruff_db::files::File),
}

/// what [`run_against_source`]'s type-aware passes analyse the module in
#[derive(Clone, Copy)]
pub(crate) enum SemanticSource<'p> {
    /// the caller's db, which holds the source being lowered
    Project(&'p dyn ty_python_semantic::Db, ruff_db::files::File),
    /// a single-file db of its own, analysing the source at this python
    Fresh(ruff_python_ast::PythonVersion),
}

/// One fragment of a [`PassContext::template_edits`] replacement: literal text,
/// or a passthrough span of original source. Passthrough spans are materialized
/// with any sibling edits inside them applied, so a wide rewrite (e.g.
/// `a ?? b` → `a if a is not None else b`) composes with lowerings inside its
/// operands instead of clobbering them via first-wins overlap dedup
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Fragment {
    Lit(String),
    Src(TextRange),
    /// a passthrough of an expression, in parentheses where what it is written as would be
    /// read as another expression without them
    Operand(Operand),
    /// a passthrough written as a string, the forward reference python reads lazily: a
    /// type expression, with whatever lowers inside it lowered too. what it lowered to is
    /// recorded, so the names it reads are bound where they are imported. only
    /// [`WrittenQuotes::quote_span`](super::quotes::WrittenQuotes::quote_span) makes one
    Quote(super::quotes::QuotedSpan),
    /// a passthrough of the lines a function is decorated on, or of the point ahead of its
    /// `def` where a lowering writes one, for a template that writes the function at the
    /// start of a line where the source has it after `indent`
    ///
    /// the indentation of the source's last line, which is the one the next token stands on,
    /// is left out, and that of each line a lowering wrote. a line the source continues a
    /// decorator on, inside its brackets or a string, stays as it is written
    Decorators {
        span: TextRange,
        indent: String,
    },
    /// a passthrough of the callee of a method, for a template that writes the receiver at its
    /// start elsewhere. text inserted at that start belongs to the receiver: `(await ` ahead of
    /// `later().await.shown` awaits what `shown` is read off
    Callee(TextRange),
    /// a passthrough of the parenthesized arguments of a call, for a template that has written
    /// the `(` and an argument of its own: a comma, the arguments with whatever is lowered or
    /// added among them, and the `)`. only the `)` where nothing is written between them
    ArgumentsAfter(TextRange),
    /// a string the lowering writes as a value, spelled where its edit lands: a string literal
    /// as [`FStringFields::str_literal`] spells it, or, where no literal can be written, as
    /// its code points ([`spell_strings`])
    Str(String),
    /// python text the lowering writes, each string literal in which is a value of its own,
    /// spelled as a [`Fragment::Str`] is
    Code(String),
    /// the name of a function the lowering writes or renames, or the `lambda` of a lambda it
    /// writes, with what the function stands for (see [`crate::functions`])
    Function(String, FunctionRecord),
}

impl Fragment {
    /// the text of the fragments that pass no source through, written where no f-string is:
    /// a statement of its own, or a node printed from the syntax tree, which spells its
    /// strings itself
    pub(crate) fn text_outside_fields(fragments: &[Fragment]) -> String {
        fragments
            .iter()
            .map(|fragment| match fragment {
                Fragment::Lit(text) | Fragment::Code(text) | Fragment::Function(text, _) => {
                    text.clone()
                }
                Fragment::Str(value) => ty_python_semantic::python_str_literal(value),
                Fragment::Src(_)
                | Fragment::Operand(_)
                | Fragment::Quote(_)
                | Fragment::Decorators { .. }
                | Fragment::Callee(_)
                | Fragment::ArgumentsAfter(_) => String::new(),
            })
            .collect()
    }

    /// `expr` as one of the arguments of a call. an unpacking says what it unpacks itself
    pub(crate) fn argument(expr: &Expr) -> Self {
        match expr {
            Expr::Starred(starred) => Fragment::Src(starred.range()),
            _ => Fragment::Operand(Operand::element(expr)),
        }
    }

    /// the source span this fragment passes through, quoted or not
    pub(crate) fn passthrough(&self) -> Option<TextRange> {
        match self {
            Fragment::Lit(_) | Fragment::Str(_) | Fragment::Code(_) | Fragment::Function(..) => {
                None
            }
            Fragment::Src(span)
            | Fragment::Decorators { span, .. }
            | Fragment::Callee(span)
            | Fragment::ArgumentsAfter(span) => Some(*span),
            Fragment::Operand(operand) => Some(operand.span()),
            Fragment::Quote(quoted) => Some(quoted.range()),
        }
    }
}

/// `value` as a python expression that evaluates to it, written at `range`: the string literal
/// [`FStringFields::str_literal`] spells there, or, where none can be written, [`text_call`].
/// `Err` is that call, whose helper the module has to be given
fn str_value(fields: &FStringFields, range: TextRange, value: &str) -> Result<String, String> {
    fields
        .str_literal(range, value)
        .map_err(|_| text_call(value))
}

/// `text`, python written at `range`, with each string and bytes literal in it spelled as
/// [`str_value`] spells a string, and the helpers the [`literal_call`]s among them read
fn code_value(
    fields: &FStringFields,
    range: TextRange,
    text: &str,
) -> (String, BTreeSet<crate::runtime::Helper>) {
    let mut helpers = BTreeSet::new();
    let spelled = fields.respell(range, text, |value, _| {
        let (call, helper) = literal_call(value);
        helpers.insert(helper);
        Ok::<_, std::convert::Infallible>(call)
    });
    (spelled.unwrap_or_else(|never| match never {}), helpers)
}

/// a call of [`crate::runtime::TEXT`] with the code points of `value`, which needs no quote
pub(crate) fn text_call(value: &str) -> String {
    let points = value
        .chars()
        .map(|character| u32::from(character).to_string())
        .collect::<Vec<_>>();
    format!("{}({})", crate::runtime::TEXT.name(), points.join(", "))
}

/// `value` as a call that needs no quote: [`text_call`] for a string, and a call of
/// [`crate::runtime::DATA`] with each byte for bytes. with the helper it reads
fn literal_call(value: &LiteralValue) -> (String, crate::runtime::Helper) {
    match value {
        LiteralValue::Str(value) => (text_call(value), crate::runtime::TEXT),
        LiteralValue::Bytes(value) => {
            let bytes = value.iter().map(u8::to_string).collect::<Vec<_>>();
            (
                format!("{}({})", crate::runtime::DATA.name(), bytes.join(", ")),
                crate::runtime::DATA,
            )
        }
    }
}

/// writes each [`Fragment::Str`] and [`Fragment::Code`] of `templates` as the text
/// [`str_value`] and [`code_value`] spell, and the helpers they read
fn spell_strings<'t>(
    fields: &FStringFields,
    templates: impl Iterator<Item = (TextRange, &'t mut Vec<Fragment>)>,
) -> BTreeSet<crate::runtime::Helper> {
    let mut helpers = BTreeSet::new();
    for (range, fragments) in templates {
        for fragment in fragments.iter_mut() {
            let spelled = match fragment {
                Fragment::Str(value) => str_value(fields, range, value).unwrap_or_else(|call| {
                    helpers.insert(crate::runtime::TEXT);
                    call
                }),
                Fragment::Code(text) => {
                    let (spelled, read) = code_value(fields, range, text);
                    helpers.extend(read);
                    spelled
                }
                Fragment::Lit(_)
                | Fragment::Src(_)
                | Fragment::Operand(_)
                | Fragment::Quote(_)
                | Fragment::Decorators { .. }
                | Fragment::Callee(_)
                | Fragment::ArgumentsAfter(_)
                | Fragment::Function(..) => {
                    continue;
                }
            };
            *fragment = Fragment::Lit(spelled);
        }
    }
    helpers
}

/// the empty range at `offset`
fn offset_range(offset: usize) -> TextRange {
    TextRange::empty(TextSize::try_from(offset).unwrap_or_default())
}

/// what the splice asks of the module besides its edits
struct SpliceEnv<'a> {
    /// told the text of each forward reference the splice writes as a string
    record_quote: &'a dyn Fn(&str),
    /// where the module's f-string replacement fields are, which a forward reference written
    /// in one is spelled for
    fields: &'a FStringFields,
    /// a string left with no spelling where it is written
    errors: RefCell<Vec<String>>,
    /// whether a forward reference was written as a [`text_call`], whose helper the module has
    /// to be given
    reads_text: std::cell::Cell<bool>,
    /// what each function the splice writes the name of stands for, by the index its name is
    /// marked with
    functions: RefCell<Vec<FunctionRecord>>,
}

impl<'a> SpliceEnv<'a> {
    fn new(record_quote: &'a dyn Fn(&str), fields: &'a FStringFields) -> Self {
        Self {
            record_quote,
            fields,
            errors: RefCell::new(Vec::new()),
            reads_text: std::cell::Cell::new(false),
            // a helper is marked by every step of the transpile with the one index
            functions: RefCell::new(vec![FunctionRecord::Helper]),
        }
    }

    /// `name`, written by an edit at `anchor`, marked with the index of `record` among the
    /// functions written. a transpile writing more functions than an index can count fails
    fn push_function(
        &self,
        out: &mut Replacement,
        name: &str,
        anchor: usize,
        record: &FunctionRecord,
    ) {
        if *record == FunctionRecord::Helper {
            out.push_function(name, anchor, crate::functions::HELPER);
            return;
        }
        let mut functions = self.functions.borrow_mut();
        let Ok(index) = u32::try_from(functions.len()) else {
            self.errors.borrow_mut().push(format!(
                "the transpile writes more functions than its record of them can count, at \
                 `{name}`"
            ));
            out.push_generated(name, anchor);
            return;
        };
        functions.push(record.clone());
        out.push_function(name, anchor, index);
    }

    /// `text`, written by an edit at `anchor`, with the part of it `function` says is a
    /// function's name marked with what that function stands for
    fn push_text(
        &self,
        out: &mut Replacement,
        text: &str,
        function: Option<&TextFunction>,
        anchor: usize,
    ) {
        match function {
            Some(function) if text.get(function.name.clone()).is_some() => {
                out.push_generated(&text[..function.name.start], anchor);
                self.push_function(out, &text[function.name.clone()], anchor, &function.record);
                out.push_generated(&text[function.name.end..], anchor);
            }
            _ => out.push_generated(text, anchor),
        }
    }
}

/// a string delimiter `text` does not already use, to write it as a string literal of
/// python's that holds exactly `text`
fn quote_delimiter(text: &str) -> &'static str {
    ["\"", "'", "\"\"\"", "'''"]
        .into_iter()
        .find(|delimiter| {
            !text.contains(delimiter)
                && delimiter
                    .chars()
                    .next()
                    .is_none_or(|quote| !text.ends_with(quote))
        })
        .unwrap_or("\"")
}

/// a line of [`PassContext::epilogue`], with the source line it is charged to in the
/// line table
pub(crate) struct EpilogueLine {
    text: String,
    /// the offset in the source of what the line runs on the author's behalf, whose
    /// line every location in it then names: a traceback, a debugger's stack and a
    /// profile read it from the code object `by run` compiles, and a debugger stops
    /// there. `None` for a line no one place in the source asks for, such as
    /// `__all__`, which every `export` adds a name to
    charged_to: Option<TextSize>,
}

impl EpilogueLine {
    /// a line no line of the source stands for
    pub(crate) fn unattributed(text: String) -> Self {
        Self {
            text,
            charged_to: None,
        }
    }

    /// a line that runs what the source written at `at` asks for
    pub(crate) fn charged_to(text: String, at: TextSize) -> Self {
        Self {
            text,
            charged_to: Some(at),
        }
    }
}

/// a text edit that writes the name of a function a lowering writes or renames — see
/// [`PassContext::text_functions`]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TextFunction {
    /// where the edit is
    pub(crate) range: TextRange,
    /// what the edit writes
    pub(crate) text: String,
    /// the bytes of `text` that are the function's name
    pub(crate) name: std::ops::Range<usize>,
    /// what the function stands for
    pub(crate) record: FunctionRecord,
}

/// Mutable state shared across every pass during a single transpile.
#[derive(Default)]
pub(crate) struct PassContext {
    /// Top-level statements that any pass inserted. Each entry is
    /// `(insert_before_idx, stmt)` where `insert_before_idx` is the
    /// 0-based index in the **original** module body before which the
    /// new statement should appear. Multiple inserts at the same idx
    /// preserve declared order.
    pub(crate) hoisted: Vec<(usize, Stmt)>,
    /// Full source lines to prepend to the file (e.g. `from typing import cast`).
    /// Deduped before emission.
    pub(crate) required_imports: Vec<String>,
    /// Runtime helpers the emitted code calls, by the name it calls them under.
    /// The driver turns these into an import of the module a build writes them
    /// to, or — when there is no such module — into the definitions themselves.
    /// See [`crate::runtime`]
    pub(crate) runtime: BTreeSet<crate::runtime::Helper>,
    /// Indices into the *original* module body of statements any pass
    /// mutated (so the driver knows to re-render them). Indices may
    /// repeat — the driver dedupes.
    pub(crate) changed: Vec<usize>,
    /// Sub-statement text edits: `(range_in_source, replacement)`. Used
    /// by passes that rewrite a single sub-expression (e.g. an annotation
    /// inside a `final def` signature) without disturbing the rest of the
    /// statement. Avoids whole-statement codegen for cases where the
    /// surrounding context contains basedpython markers a sibling pass
    /// hasn't lowered yet
    pub(crate) text_edits: Vec<(TextRange, String)>,
    /// the [`text_edits`](Self::text_edits) that write the name of a function, each with the
    /// part of its text that is the name and what the function stands for (see
    /// [`crate::functions`]). an edit is found by its range and its text
    pub(crate) text_functions: Vec<TextFunction>,
    /// Indices into [`text_edits`](Self::text_edits) of the edits a later pass withdrew,
    /// because a replacement of its own re-renders what they wrote. They stay in the list,
    /// whose order is how the driver knows which pass wrote each edit, and are left out
    /// of the output
    pub(crate) withdrawn_text_edits: Vec<usize>,
    /// the same for [`template_edits`](Self::template_edits): indices of the templates a later
    /// pass withdrew, because a replacement of its own writes each out, passthroughs and all
    pub(crate) withdrawn_template_edits: Vec<usize>,
    /// the lowering of the pass that made each of [`template_edits`](Self::template_edits), by
    /// index, which the driver records as each pass finishes. a pass writing a template out
    /// leaves one alone whose lowering it writes itself — see [`TypeAwarePass::subsumes`]
    pub(crate) template_lowerings: Vec<Option<Lowering>>,
    /// the same for each of [`text_edits`](Self::text_edits)
    pub(crate) text_lowerings: Vec<Option<Lowering>>,
    /// Structured sub-statement edits whose replacement is a [`Fragment`] list.
    /// Unlike `text_edits` (whose plain string wins over anything nested inside
    /// it — which is a transpile error unless the pass writes that lowering itself,
    /// see [`TypeAwarePass::subsumes`]), the `Src` passthrough spans of a template are
    /// materialized with the sibling edits they contain applied — use this for any
    /// rewrite that re-emits operand source
    pub(crate) template_edits: Vec<(TextRange, Vec<Fragment>)>,
    /// Templates inserted at a *statement* boundary — a guard a pass injects
    /// ahead of the statement starting at that offset. Identical to a
    /// zero-width [`template_edits`](Self::template_edits) entry except that a
    /// rewrite of the statement's own first expression cannot absorb it: a
    /// statement materialized inside an expression is a syntax error, not a
    /// composition
    pub(crate) statement_inserts: Vec<(TextSize, Vec<Fragment>)>,
    /// Sub-statement edits standing in for a construct the same pass re-emits
    /// somewhere else: the `_MISSING` a mutable default leaves in the
    /// signature, whose written value the body guard evaluates instead.
    ///
    /// Identical to a [`template_edits`](Self::template_edits) entry except
    /// that it leads every other edit at its span. The others are rewrites of
    /// the construct, and the construct is no longer here — they materialize
    /// where the pass re-emits it. Without this they would be ordered against
    /// the substitution by shape alone, which cannot tell two substitutions of
    /// one span apart
    pub(crate) relocating_edits: Vec<(TextRange, Vec<Fragment>)>,
    /// Soundness checks made in top-level statements an AST pass rewrote, by the
    /// statement's index in the original module body. The nodes a pass changed are
    /// printed from the syntax tree, where a text edit made at a node the pass
    /// replaced does not land, so these are written into that tree before it is
    /// printed
    pub(crate) rerendered_checks: Vec<(usize, Vec<super::soundness::RerenderedCheck>)>,
    /// Hard transpile errors a pass surfaced — abort the pipeline rather
    /// than emit partial / invalid output. Each entry is a human-readable
    /// message suitable for showing the user
    pub(crate) errors: Vec<String>,
    /// Lines to append AFTER the spliced body (e.g. modifiers' auto-
    /// generated `__all__ = [...]`). Driver emits each as its own line
    pub(crate) epilogue: Vec<EpilogueLine>,
    /// The modules a *synthesized* annotation qualifies a class with that the source
    /// never imported under their own names (`decimal` for an inferred
    /// `decimal.Decimal` annotation). The annotation is written as a string
    /// ([`SynthesizedType::annotation_in`]), so the module is read only by a checker
    /// and by `typing.get_type_hints`
    ///
    /// [`SynthesizedType::annotation_in`]: crate::type_info::SynthesizedType::annotation_in
    pub(crate) type_only_imports: BTreeSet<String>,
    /// The names the extension backing functions are declared under, which the driver
    /// hoists to the module top once lowering is done
    pub(crate) extension_backing_functions: BTreeSet<String>,
    /// Whether python evaluates an annotation as its definition runs
    /// ([`crate::annotations_evaluated`])
    pub(crate) annotations_evaluated: bool,
    /// Source ranges of operations that `symbolic_type_op` resolved up front
    /// (e.g. `1 + 1` → `Literal[2]`). Type-aware passes skip these via
    /// [`walk_type_positions_skipping`](super::type_expr_walker::walk_type_positions_skipping)
    /// so they don't re-process an operation that no longer appears in the output
    pub(crate) claimed_type_op_ranges: Vec<TextRange>,
    /// The `typeof` nodes nested under a structural type form, which the
    /// type-expression lowerer rewrites as part of that form. Every other `typeof`
    /// is lowered in the syntax tree, and only there
    pub(crate) structural_typeof_ranges: Vec<TextRange>,
    /// Every type expression already lowered to a fixed spelling, as `(range, rendered)`
    /// pairs: the operations above, and each type the
    /// [synthesized type namer](super::synthesized_types) gave a class. A pass that replaces a
    /// type or a statement whole subsumes any of them inside it — skipping is not enough, the
    /// rendered text has to be spliced into the replacement or the source is re-emitted and
    /// reaches the runtime
    pub(crate) type_substitutions: Vec<(TextRange, String)>,
    /// The class each synthesized type of the module names, named in one walk so that each
    /// kind can name the others inside it
    pub(crate) synthesized: std::rc::Rc<super::synthesized_types::SynthesizedTypes>,
    /// where python refuses an assignment expression in the module the type-aware
    /// passes walk, which every pass binding a temporary asks
    pub(crate) walrus_regions: super::walrus_scope::WalrusRegions,
    /// the replacement fields of the module's f-strings, which a pass writing a string of its
    /// own asks how it is spelled where it lands ([`FStringFields::str_literal`])
    pub(crate) fstring_fields: FStringFields,
}

/// a lowering whose edits another pass may leave out of its own, because that pass writes
/// the construct the edit lowers itself — see [`TypeAwarePass::subsumes`]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lowering {
    AnonNamedTuple,
    Callable,
    ClassSubscript,
    ContextParams,
    Conversion,
    DynamicKeyword,
    FloatConst,
    GenericPolyfill,
    KwSubscript,
    InferredAnnotation,
    JustFloat,
    /// the whitespace the keyword blanking collapses. only spacing is at stake, so any
    /// edit it lands inside may leave it out
    KeywordPadding,
    /// `literal str`, written `LiteralString`
    LiteralString,
    LiteralType,
    LocalOnce,
    /// what the runtime is told about variance, see [`runtime_variance`]
    RuntimeVariance,
    MatchType,
    Modifiers,
    NoneChain,
    NoneCoalesce,
    OptionalType,
    ParametricIs,
    ProtocolType,
    /// a `raises` clause, which no python function has
    RaisesClause,
    RepeatedUnderscore,
    RuntimeUnion,
    /// the tuple a starred subscript of a value reads, below 3.11
    StarredIndex,
    StatementExpression,
    SymbolicTypeOp,
    TemplateType,
    /// `X[*]`, written `Top[X[Any]]`
    TopStar,
    TupleLiteralType,
    /// a narrowing predicate written as a type, written `TypeIs[T]`
    TypeIs,
    /// a read of a type parameter the generics polyfill declares, written as the name it is
    /// declared under
    TypeParameterName,
    TypedDictLiteral,
    Typeof,
    Unpack,
    VarianceStrip,
    VisibilityRename,
}

/// A single AST-level rewrite pass.
pub(crate) trait AstPass {
    /// Run the pass against the entire parsed module. The pass is free
    /// to mutate any statement in place, declare hoisted statements,
    /// and request runtime imports via [`PassContext`].
    fn run(&self, module: &mut ModModule, ctx: &mut PassContext);

    /// See [`TypeAwarePass::runtime_only`].
    fn runtime_only(&self) -> bool {
        false
    }

    /// See [`TypeAwarePass::lowering`].
    fn lowering(&self) -> Option<Lowering> {
        None
    }

    /// See [`TypeAwarePass::subsumes`].
    fn subsumes(&self) -> &'static [Lowering] {
        &[]
    }

    /// what a transform conflict calls the pass
    fn name(&self) -> &'static str {
        short_type_name(std::any::type_name::<Self>())
    }
}

/// Type-aware pass that reads semantic info from the salsa-owned parsed
/// module + [`SemanticModel`]. Operates strictly via [`PassContext`]
/// `text_edits` / `required_imports`; the input AST is shared & immutable
/// because `inferred_type` queries bind to its exact node identities
///
/// [`SemanticModel`]: ty_python_semantic::SemanticModel
pub(crate) trait TypeAwarePass {
    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext);

    /// whether everything this pass emits exists for what the code does when
    /// it runs — a check, a registration, an entry point — rather than to spell
    /// something a checker reads. a stub is read and never run, so the driver
    /// leaves such a pass out of a stub's transpile
    ///
    /// a pass that lowers syntax must never say so: left out, its construct
    /// would reach the output as something python cannot parse
    fn runtime_only(&self) -> bool {
        false
    }

    /// the lowering this pass's edits make, when another pass may write the constructs
    /// they lower itself — see [`subsumes`](Self::subsumes)
    fn lowering(&self) -> Option<Lowering> {
        None
    }

    /// the lowerings whose constructs this pass writes itself, wherever one of its edits
    /// covers them: an edit such a lowering makes inside one of this pass's edits is left
    /// out of the output, and that is not a loss
    ///
    /// every other edit inside one of this pass's edits has to land in source the edit
    /// passes through, or the transpile is refused. so a lowering is listed here only
    /// where this pass writes what that lowering would have written, and a lowering added
    /// later that reaches inside one of its edits is refused until it is
    fn subsumes(&self) -> &'static [Lowering] {
        &[]
    }

    /// what a transform conflict calls the pass
    fn name(&self) -> &'static str {
        short_type_name(std::any::type_name::<Self>())
    }
}

/// `path::to::Type<Args>` as `Type`
fn short_type_name(name: &'static str) -> &'static str {
    let bare = name.split('<').next().unwrap_or(name);
    bare.rsplit("::").next().unwrap_or(bare)
}

/// Adapter: lift a [`Transformer`] (visitor that mutates AST in place)
/// into an [`AstPass`] that auto-tracks which top-level statements
/// changed. The transformer must record its mutation status into the
/// supplied `Cell<bool>`; the adapter resets the cell per statement.
pub(crate) struct VisitorPass<'a, T: Transformer> {
    inner: &'a T,
    changed_cell: &'a std::cell::Cell<bool>,
    imports: Vec<String>,
    hoist: RefCell<Vec<(usize, Stmt)>>,
    /// Sub-statement text edits the pass wants the driver to apply. Pass
    /// computes the new sub-AST, renders it via [`render_expr`], and pushes
    /// `(original_range, replacement)` here
    text_edits: RefCell<Vec<(TextRange, String)>>,
    lowering: Option<Lowering>,
}

impl<T: Transformer> AstPass for VisitorPass<'_, T> {
    fn lowering(&self) -> Option<Lowering> {
        self.lowering
    }

    fn name(&self) -> &'static str {
        short_type_name(std::any::type_name::<T>())
    }

    fn run(&self, module: &mut ModModule, ctx: &mut PassContext) {
        for (idx, stmt) in module.body.iter_mut().enumerate() {
            self.changed_cell.set(false);
            self.inner.visit_stmt(stmt);
            if self.changed_cell.get() {
                ctx.changed.push(idx);
            }
        }
        ctx.required_imports.extend(self.imports.iter().cloned());
        ctx.hoisted.extend(self.hoist.borrow_mut().drain(..));
        ctx.text_edits
            .extend(self.text_edits.borrow_mut().drain(..));
    }
}

/// Render a statement back to python source using ruff's [`Generator`].
/// Basedpython mode handles surviving basedpython-only AST nodes.
pub(crate) fn render_stmt(stmt: &Stmt) -> String {
    let indent = Indentation::default();
    Generator::new(&indent, LineEnding::Lf)
        .with_mode(Mode::BasedPython)
        .stmt(stmt)
}

/// Render an expression back to python source using ruff's [`Generator`].
/// Used by passes that emit sub-statement text edits.
pub(crate) fn render_expr(expr: &Expr) -> String {
    let indent = Indentation::default();
    Generator::new(&indent, LineEnding::Lf)
        .with_mode(Mode::BasedPython)
        .expr(expr)
}

/// A sub-statement edit's replacement: plain text, or a template whose `Src`
/// passthrough spans compose with nested edits.
enum SubPatch {
    /// plain text, with the part of it that is the name of a function it writes, if any
    Text(String, Option<TextFunction>),
    Template(Vec<Fragment>),
    /// a template anchored at a statement boundary — see
    /// [`PassContext::statement_inserts`]. Materializes exactly like
    /// [`SubPatch::Template`]; the difference is only in what may claim it
    Statement(Vec<Fragment>),
    /// a template standing in for a construct the same pass re-emits somewhere
    /// else — see [`PassContext::relocating_edits`]. Materializes exactly like
    /// [`SubPatch::Template`]; the difference is only that it leads every other
    /// edit at its span
    Relocating(Vec<Fragment>),
    /// a node an AST pass rewrote, re-emitted at its range — see
    /// [`super::rerender`]. Materializes exactly like [`SubPatch::Template`], and
    /// leads the other rewrites at its span, as printing the whole statement
    /// used to. an insertion at its boundary is not absorbed: the text it prints
    /// there is the node's own, which no insertion targets
    Rerendered(Vec<Fragment>),
}

/// whether a template spanning `start..end` only wraps it: its one passthrough
/// is the whole span, and everything else it emits is text around it
fn is_wrapper(frags: &[Fragment], start: usize, end: usize) -> bool {
    let mut passthroughs = frags.iter().filter_map(Fragment::passthrough);
    passthroughs
        .next()
        .is_some_and(|range| usize::from(range.start()) == start && usize::from(range.end()) == end)
        && passthroughs.next().is_none()
}

/// The sub-edits a template materializes, in position order: those nested in
/// its own range, plus those its `Src` passthrough spans contain.
///
/// The two normally coincide, because a template re-emits the span it replaces.
/// A *relocating* template passes source through from somewhere else — the
/// default re-evaluation guard re-emits a parameter default at the body start —
/// and the lowerings inside that span have to materialize where the source
/// lands, not where it was written.
///
/// A [`SubPatch::Relocating`] edit is the one thing that does *not* travel with
/// that source. It is the stand-in a pass leaves at the span it moved a
/// construct away from — the `_MISSING` marker where the default was written —
/// and a passthrough of exactly that span, from outside the template's own range,
/// is the place the construct moved *to*. Materializing the stand-in there too
/// would put the marker at both ends and the construct at neither, which is how
/// a `decorator def` whose header template re-emits the whole signature came to
/// emit `if tags is _MISSING: tags = _MISSING`.
fn template_claimees(
    frags: &[Fragment],
    all: &[(usize, usize, SubPatch)],
    claimed: &[bool],
    self_idx: usize,
    own: Option<(usize, usize)>,
) -> Vec<usize> {
    (0..all.len())
        .filter(|&m| m != self_idx && claimed[m])
        .filter(|&m| {
            let (s, e) = (all[m].0, all[m].1);
            let in_own = own.is_some_and(|(start, end)| s >= start && e <= end && s != end);
            // a boundary insertion at a passthrough's end is left to
            // `apply_within`'s `include_end`, which knows whether an adjacent
            // span will re-emit it
            let in_src = frags.iter().filter_map(Fragment::passthrough).any(|span| {
                let (span_start, span_end) = (usize::from(span.start()), usize::from(span.end()));
                s >= span_start
                    && e <= span_end
                    && !(matches!(all[m].2, SubPatch::Relocating(_))
                        && (s, e) == (span_start, span_end))
            });
            in_own || in_src
        })
        .collect()
}

/// Whether a template over `range` puts text there other than the text already
/// written there.
///
/// Read fragment by fragment against the covered source, so neither side is
/// built up: a literal has to match the source ahead of it, and a passthrough
/// has to be the very span it stands at.
///
/// A `Src` passthrough carries any sibling edit that falls inside it, which this
/// reading leaves out — but such a sibling is an entry of the same edit list, and
/// the caller asks the list as a whole. So a template that only re-emits what it
/// covers answers `false` here while a real rewrite nested inside it still
/// answers `true` under its own entry.
fn rewrites_covered_source(range: TextRange, frags: &[Fragment], source: &str) -> bool {
    let Some(covered) = source.get(usize::from(range.start())..usize::from(range.end())) else {
        return true;
    };
    let mut rest = covered;
    for frag in frags {
        let piece = match frag {
            Fragment::Lit(text) | Fragment::Function(text, _) => text.as_str(),
            // a quote writes delimiters no source has there, and a string is the lowering's
            Fragment::Quote(_)
            | Fragment::Str(_)
            | Fragment::Code(_)
            | Fragment::Decorators { .. }
            | Fragment::Callee(_)
            | Fragment::ArgumentsAfter(_) => return true,
            Fragment::Src(span) => {
                match source.get(usize::from(span.start())..usize::from(span.end())) {
                    Some(text) => text,
                    None => return true,
                }
            }
            Fragment::Operand(operand) => match source.get(operand.span().to_std_range()) {
                Some(text) if operand.needs_parentheses(text) == Some(false) => text,
                _ => return true,
            },
        };
        match rest.strip_prefix(piece) {
            Some(tail) => rest = tail,
            None => return true,
        }
    }
    !rest.is_empty()
}

/// Materialize a template's fragments into `out`. `Src` passthrough spans are
/// emitted from original source with the contained sub-edits (indices into
/// `all`) applied.
///
/// `anchor` is the start of the edit the template belongs to. Its literal text
/// is charged to that offset in the line table: a hoisted `def` header, an
/// injected keyword argument, a `nonlocal` line — none of them has a line of
/// its own, and the construct the edit rewrites is the one they stand for.
#[expect(clippy::too_many_arguments)]
fn materialize_fragments(
    out: &mut Replacement,
    frags: &[Fragment],
    source: &str,
    all: &[(usize, usize, SubPatch)],
    contained: &[usize],
    anchor: usize,
    emitted: &mut [bool],
    env: &SpliceEnv,
) {
    // whether a passthrough of this template other than the one at `i` starts at `at`
    let starts_at = |i: usize, at: TextSize| {
        frags.iter().enumerate().any(|(j, fragment)| {
            j != i
                && matches!(
                    fragment,
                    Fragment::Src(span) | Fragment::Decorators { span, .. } if span.start() == at
                )
        })
    };
    // the edits a passthrough of `span` applies, where text inserted at its start is another's
    let after_start = |span: &TextRange| -> Vec<usize> {
        let start = usize::from(span.start());
        contained
            .iter()
            .copied()
            .filter(|&edit| (all[edit].0, all[edit].1) != (start, start))
            .collect()
    };
    for (i, frag) in frags.iter().enumerate() {
        match frag {
            Fragment::Lit(s) => out.push_generated(s, anchor),
            Fragment::Function(name, record) => env.push_function(out, name, anchor, record),
            // every one is spelled before the splice ([`spell_strings`]), where the helper a
            // spelling may read can still be given
            Fragment::Str(value) => match str_value(env.fields, offset_range(anchor), value) {
                Ok(spelled) => out.push_generated(&spelled, anchor),
                Err(_) => env.errors.borrow_mut().push(format!(
                    "the string {value:?} was left unspelled where no quote can hold it"
                )),
            },
            Fragment::Code(text) => match code_value(env.fields, offset_range(anchor), text) {
                (spelled, helpers) if helpers.is_empty() => out.push_generated(&spelled, anchor),
                _ => env.errors.borrow_mut().push(format!(
                    "`{text}` was left unspelled where no quote can hold a string in it"
                )),
            },
            Fragment::Quote(quoted_span) => {
                let span = quoted_span.range();
                let mut quoted = Replacement::default();
                apply_within(
                    &mut quoted,
                    source,
                    usize::from(span.start()),
                    usize::from(span.end()),
                    all,
                    contained,
                    true,
                    emitted,
                    env,
                );
                // python compiles the string by itself, outside whatever brackets let the source
                // break the type over lines
                if let Some(parts) = expression_on_one_line(quoted.text()) {
                    let mut one_line = Replacement::default();
                    for (spaced, part) in parts {
                        if spaced {
                            one_line.push_generated(" ", anchor);
                        }
                        one_line.append_part(&quoted, part.to_std_range());
                    }
                    quoted = one_line;
                }
                (env.record_quote)(quoted.text());
                // in an f-string's replacement field, before python 3.12, the string takes the
                // quote the f-strings around it leave and holds neither quote nor backslash.
                // where it cannot, it is written as its code points: python reads the string a
                // forward reference is whatever expression it was written as
                let delimiter = match env.fields.verbatim_quote(span, quoted.text()) {
                    Ok(Some(Quote::Double)) => "\"",
                    Ok(Some(Quote::Single)) => "'",
                    Ok(None) => quote_delimiter(quoted.text()),
                    Err(_) => {
                        env.reads_text.set(true);
                        out.push_generated(&text_call(quoted.text()), anchor);
                        continue;
                    }
                };
                out.push_generated(delimiter, anchor);
                // python reads the escapes of this string before those of one inside it
                let mut written = 0;
                for (backslash, _) in quoted.text().match_indices('\\') {
                    out.append_part(&quoted, written..backslash);
                    out.push_generated("\\", anchor);
                    written = backslash;
                }
                out.append_part(&quoted, written..quoted.text().len());
                out.push_generated(delimiter, anchor);
            }
            Fragment::Operand(operand) => {
                let span = operand.span();
                let mut written = Replacement::default();
                apply_within(
                    &mut written,
                    source,
                    usize::from(span.start()),
                    usize::from(span.end()),
                    all,
                    contained,
                    true,
                    emitted,
                    env,
                );
                match operand.needs_parentheses(written.text()) {
                    Some(true) => {
                        out.push_generated("(", anchor);
                        out.append(&written);
                        out.push_generated(")", anchor);
                    }
                    Some(false) => out.append(&written),
                    None => env.errors.borrow_mut().push(format!(
                        "transform conflict: `{}` was written as `{}`, which is not an expression",
                        &source[span],
                        written.text()
                    )),
                }
            }
            Fragment::Src(span) => {
                // a zero-width insertion at this span's end is deferred to a `Src`
                // span of this template that starts there (which emits it at its
                // start), so two passthroughs meeting at that point don't both emit
                // it. the two need not be adjacent: a statement expression's
                // anonymous `def` is moved in front of the statement it was the
                // value of, so its `def` starts where the statement's prefix, emitted
                // after it, ends. when no span starts there (the next fragment is
                // literal text, or this is the last fragment) there is nothing to
                // defer it to, so this span must emit it — otherwise a wrap whose
                // closing token sits at the span boundary (a reified `[1]` →
                // `list[int]([1])`) loses that token
                apply_within(
                    out,
                    source,
                    usize::from(span.start()),
                    usize::from(span.end()),
                    all,
                    contained,
                    !starts_at(i, span.end()),
                    emitted,
                    env,
                );
            }
            Fragment::Callee(span) => apply_within(
                out,
                source,
                usize::from(span.start()),
                usize::from(span.end()),
                all,
                &after_start(span),
                !starts_at(i, span.end()),
                emitted,
                env,
            ),
            Fragment::Decorators { span, indent } => {
                let mut written = Replacement::default();
                apply_within(
                    &mut written,
                    source,
                    usize::from(span.start()),
                    usize::from(span.end()),
                    all,
                    contained,
                    !starts_at(i, span.end()),
                    emitted,
                    env,
                );
                append_unindented(out, &written, indent);
            }
            Fragment::ArgumentsAfter(span) => {
                let mut written = Replacement::default();
                apply_within(
                    &mut written,
                    source,
                    usize::from(span.start()),
                    usize::from(span.end()),
                    all,
                    // text inserted between a callee and its arguments ends the callee
                    &after_start(span),
                    true,
                    emitted,
                    env,
                );
                let text = written.text();
                let Some(inside) = text
                    .strip_prefix('(')
                    .and_then(|rest| rest.strip_suffix(')'))
                else {
                    env.errors.borrow_mut().push(format!(
                        "transform conflict: the arguments `{}` were written as `{text}`, which \
                         is not a list of arguments",
                        &source[*span],
                    ));
                    continue;
                };
                if inside.trim().is_empty() {
                    out.push_generated(")", anchor);
                } else {
                    let broken = inside.starts_with(char::is_whitespace);
                    out.push_generated(if broken { "," } else { ", " }, anchor);
                    out.append_part(&written, 1..text.len());
                }
            }
        }
    }
}

/// append `written`, the text of a [`Fragment::Decorators`], without the `indent` of the lines
/// a lowering wrote and of the line after its last line break
fn append_unindented(out: &mut Replacement, written: &Replacement, indent: &str) {
    let text = written.text();
    let mut kept = 0;
    let mut offset = 0;
    for (run, origin) in written.runs() {
        let copied = matches!(origin, Origin::Copied(_));
        for (index, _) in run.match_indices('\n') {
            let line = offset + index + 1;
            if text[line..].starts_with(indent) && (!copied || text[line..] == *indent) {
                out.append_part(written, kept..line);
                kept = line + indent.len();
            }
        }
        offset += run.len();
    }
    out.append_part(written, kept..text.len());
}

/// Emit `source[s0..e0]` with the edits from `contained` (indices into `all`,
/// in position order) that fall inside the span applied, first-wins on
/// overlap. Nested templates recurse; a same-start insertion at depth ≥ 2 is
/// emitted ahead of its nested template rather than absorbed into it (only the
/// top-level claim pass implements absorption). `statement_expression` nests
/// templates — one statement expression inside another's suite, and any pass
/// whose template lands inside the suite it passes through. `include_end` controls
/// whether a zero-width insertion exactly at `e0` is emitted here (see
/// [`materialize_fragments`]). every edit written out is marked in `emitted`
#[expect(clippy::too_many_arguments)]
fn apply_within(
    out: &mut Replacement,
    source: &str,
    s0: usize,
    e0: usize,
    all: &[(usize, usize, SubPatch)],
    contained: &[usize],
    include_end: bool,
    emitted: &mut [bool],
    env: &SpliceEnv,
) {
    let mut cursor = s0;
    let mut k = 0;
    while k < contained.len() {
        let idx = contained[k];
        let (s, e) = (all[idx].0, all[idx].1);
        // outside this span, a deferred boundary insertion at its end, or
        // overlapping an already-applied edit — skip
        if s < cursor || s < s0 || e > e0 || (!include_end && s == e && s == e0) {
            k += 1;
            continue;
        }
        out.push_source(source, cursor, s);
        emitted[idx] = true;
        match &all[idx].2 {
            SubPatch::Text(t, function) => env.push_text(out, t, function.as_ref(), s),
            SubPatch::Template(frags)
            | SubPatch::Statement(frags)
            | SubPatch::Relocating(frags)
            | SubPatch::Rerendered(frags) => {
                let inner: Vec<usize> = contained[k + 1..]
                    .iter()
                    .copied()
                    .filter(|&m| all[m].0 >= s && all[m].1 <= e && all[m].0 != e)
                    .collect();
                materialize_fragments(out, frags, source, all, &inner, s, emitted, env);
            }
        }
        cursor = cursor.max(e);
        k += 1;
    }
    out.push_source(source, cursor, e0);
}

/// the sub-statement edits spliced into the source, first-wins on overlap, and an error
/// for each edit the splice loses. `origins` names, by index into `authors`, who wrote
/// each edit
///
/// an edit is left out when a wider edit it sits inside prints text of its own over it: a
/// node an AST pass rewrote that no longer passes the edit's source through, a template
/// that writes the construct itself, or a plain-text replacement. whatever the edit made of
/// the construct is then gone — whether or not the printed text happens to spell the
/// construct again — so that is refused rather than emitted, unless the wider edit
/// accounts for it (see [`lost_edits`])
fn splice(
    source: &str,
    sub_edits: Vec<(usize, usize, SubPatch)>,
    origins: Vec<Vec<usize>>,
    authors: &[Author],
    env: &SpliceEnv,
) -> (Vec<(usize, usize, Replacement)>, Vec<String>) {
    let mut edits: Vec<(usize, usize, Replacement)> = Vec::new();
    let mut emitted = vec![false; sub_edits.len()];
    let mut tagged: Vec<_> = sub_edits.into_iter().zip(origins).collect();
    // start asc. tie-break by edit shape:
    //   1. zero-width insertions first — they don't consume bytes, so any
    //      following deletion/replacement at the same start can still apply.
    //      a statement-anchored insertion leads them: it emits whole statements
    //      that must precede everything the statement itself lowers to
    //   2. then wider replacements before narrower ones — so a wider edit
    //      wins over (or, for templates, absorbs) a narrow one nested inside
    //      it
    //   3. at one identical span, a *relocating* edit leads: it says the
    //      construct has moved, and the pass that moved it re-emits the span
    //      itself, so every other edit there materializes at the new home
    //   4. then a *wrapper* — a template whose one passthrough is its whole
    //      span, adding text around the construct without removing any of it.
    //      it claims the other edits at that span and materializes them inside
    //      its passthrough, so whatever the construct becomes ends up inside the
    //      wrapping (a quoted forward reference around an arrow type the
    //      callable lowering replaced as text)
    //   5. then a node an AST pass rewrote, which the syntax tree says the
    //      construct became — see [`super::rerender`]
    //   6. then a *substitution* — plain text, or a template with no `Src`
    //      passthrough — ahead of a *rewrite*, a template that re-emits part of
    //      the span. a substitution says the construct does not appear here at
    //      all, which a rewrite of it cannot outrank
    tagged.sort_by(|(a, _), (b, _)| {
        let priority = |e: &(usize, usize, SubPatch)| {
            let rewrites = i64::from(match &e.2 {
                SubPatch::Text(..) => false,
                SubPatch::Template(frags)
                | SubPatch::Statement(frags)
                | SubPatch::Relocating(frags)
                | SubPatch::Rerendered(frags) => frags.iter().any(|frag| {
                    !matches!(frag, Fragment::Quote(_)) && frag.passthrough().is_some()
                }),
            });
            let statement = i64::from(!matches!(e.2, SubPatch::Statement(_)));
            let relocating = i64::from(!matches!(e.2, SubPatch::Relocating(_)));
            let wraps = i64::from(
                !matches!(&e.2, SubPatch::Template(frags) if is_wrapper(frags, e.0, e.1)),
            );
            let rerendered = i64::from(!matches!(e.2, SubPatch::Rerendered(_)));
            // (start, is_replacement_not_insertion, statement-insert-first,
            //  neg_end-for-wider-first, relocating-first, wrapper-first,
            //  rerendered-first, substitution-before-rewrite)
            if e.1 == e.0 {
                (
                    e.0, 0i64, statement, 0i64, relocating, wraps, rerendered, rewrites,
                ) // insertion
            } else {
                #[allow(clippy::cast_possible_wrap)]
                let neg_end = -(e.1 as i64);
                (
                    e.0, 1i64, statement, neg_end, relocating, wraps, rerendered, rewrites,
                )
            }
        };
        priority(a).cmp(&priority(b))
    });
    let (sub_edits, origins): (Vec<_>, Vec<_>) = tagged.into_iter().unzip();
    // claim pre-pass: each replacement, outermost-first (the sort guarantees an
    // enclosing edit precedes anything inside it), claims the edits nested in
    // its span. a template *materializes* its claimees inside its `Src` spans;
    // a plain-text replacement drops them (first-wins). same-start zero-width
    // insertions are absorbed by a template (they target the construct's first
    // token, e.g. `_force_unwrap(` ahead of a coalesce operand) but stay
    // independent ahead of a plain-text replacement, preserving the documented
    // insertion + deletion compose behaviour. the one exception is a
    // statement-anchored insertion sharing a boundary: it emits statements, so
    // absorbing it into an expression rewrite of the statement it precedes
    // would splice a suite into the middle of an expression
    let mut claimed = vec![false; sub_edits.len()];
    for i in 0..sub_edits.len() {
        let (s_i, e_i) = (sub_edits[i].0, sub_edits[i].1);
        if e_i == s_i || claimed[i] {
            continue;
        }
        // a rerendered node claims what is inside it as a template does, but not an
        // insertion at its boundary, which targets the source around it
        let is_template = matches!(
            sub_edits[i].2,
            SubPatch::Template(_) | SubPatch::Statement(_) | SubPatch::Relocating(_)
        );
        for (m, edit) in sub_edits.iter().enumerate() {
            if m == i || claimed[m] {
                continue;
            }
            let (s_m, e_m) = (edit.0, edit.1);
            let inside = s_m >= s_i && e_m <= e_i && s_m != e_i;
            let boundary_insertion = s_m == e_m && (s_m == s_i || s_m == e_i);
            let anchored = matches!(edit.2, SubPatch::Statement(_));
            if inside && (is_template || !boundary_insertion) && !(boundary_insertion && anchored) {
                claimed[m] = true;
            }
        }
    }

    let mut cursor = 0usize;
    let mut i = 0;
    while i < sub_edits.len() {
        if claimed[i] {
            i += 1;
            continue;
        }
        let (start, end) = (sub_edits[i].0, sub_edits[i].1);
        if start < cursor {
            i += 1;
            continue;
        }
        // coalesce all unclaimed zero-width insertions sharing this start into
        // a single combined insertion (text concatenated in push order). this
        // sidesteps the replace_range-at-same-position ordering issue: each
        // pass pushes its slice in left-to-right intent order, and we
        // splice them as one contiguous string
        if end == start {
            let mut combined = Replacement::default();
            let mut j = i;
            while j < sub_edits.len() && sub_edits[j].0 == start && sub_edits[j].1 == start {
                if !claimed[j] {
                    emitted[j] = true;
                    match &sub_edits[j].2 {
                        SubPatch::Text(t, function) => {
                            env.push_text(&mut combined, t, function.as_ref(), start);
                        }
                        SubPatch::Template(frags)
                        | SubPatch::Statement(frags)
                        | SubPatch::Relocating(frags)
                        | SubPatch::Rerendered(frags) => {
                            let contained = template_claimees(frags, &sub_edits, &claimed, j, None);
                            materialize_fragments(
                                &mut combined,
                                frags,
                                source,
                                &sub_edits,
                                &contained,
                                start,
                                &mut emitted,
                                env,
                            );
                        }
                    }
                }
                j += 1;
            }
            edits.push((start, start, combined));
            i = j;
            continue;
        }
        emitted[i] = true;
        let repl = match &sub_edits[i].2 {
            // a plain-text replacement wins over anything inside it
            SubPatch::Text(t, function) => {
                let mut out = Replacement::default();
                env.push_text(&mut out, t, function.as_ref(), start);
                out
            }
            SubPatch::Template(frags)
            | SubPatch::Statement(frags)
            | SubPatch::Relocating(frags)
            | SubPatch::Rerendered(frags) => {
                // the claimees nested in this span materialize inside the
                // template's `Src` passthrough fragments
                let contained =
                    template_claimees(frags, &sub_edits, &claimed, i, Some((start, end)));
                let mut out = Replacement::default();
                materialize_fragments(
                    &mut out,
                    frags,
                    source,
                    &sub_edits,
                    &contained,
                    start,
                    &mut emitted,
                    env,
                );
                out
            }
        };
        edits.push((start, end, repl));
        cursor = end;
        i += 1;
    }

    let mut lost = lost_edits(source, &sub_edits, &origins, authors, &emitted);
    lost.extend(env.errors.take());
    (edits, lost)
}

/// the errors for the edits in `sub_edits`, in the order it is sorted in, that the splice
/// left out of its output — those not marked in `emitted` — and that nothing accounts for
///
/// the edits around one are those it sits inside, and those at exactly its range that sort
/// ahead of it, read nearest first — of several at one span, the later one is the nearer. one
/// that passes the source of the lost edit through writes nothing in its place, so if it was
/// left out itself and does not account for the lost edit, the reading goes on past it. the
/// nearest that does not pass it through writes text of its own for that source, which has to
/// account for the lost edit even if the splice left it out too: some of that text may stand
/// elsewhere, as the class an anonymous named tuple is declared as does, which holds the types
/// written in it. an edit accounts for one inside it when:
///
/// - it deletes what it covers, so nothing inside is printed at all, or writes only spacing in
///   its place
/// - it is at the same span and writes the same thing, as two lowerings of one construct
///   can
/// - its pass writes the constructs of every pass the lost edit came from itself — see
///   [`TypeAwarePass::subsumes`]
///
/// where that edit was left out, what was printed in its place has to account for it in turn,
/// which is asked of it as of any other: a pass that writes the constructs of another writes
/// what that one's edit would have, whatever it had accounted for included
///
/// that one pass wrote both accounts for nothing: a pass whose edit passes source through
/// leaves the edits inside it to be applied there, its own included, and an edit of its own
/// that lands in none of that source is lost like any other
///
/// a node an AST pass rewrote accounts for nothing: it prints what the syntax tree says,
/// which no edit of the source reaches
fn lost_edits(
    source: &str,
    sub_edits: &[(usize, usize, SubPatch)],
    origins: &[Vec<usize>],
    authors: &[Author],
    emitted: &[bool],
) -> Vec<String> {
    let mut errors = Vec::new();
    for (index, (start, end, _)) in sub_edits.iter().enumerate() {
        if emitted[index] {
            continue;
        }
        let (start, end) = (*start, *end);
        let lost: Vec<&Author> = origins[index]
            .iter()
            .filter_map(|&author| authors.get(author))
            .collect();
        let only_spacing = !lost.is_empty()
            && lost
                .iter()
                .all(|author| author.lowering == Some(Lowering::KeywordPadding));
        if only_spacing {
            continue;
        }
        let mut around: Vec<usize> = (0..sub_edits.len())
            .filter(|&other| {
                let (other_start, other_end) = (sub_edits[other].0, sub_edits[other].1);
                // text inserted where an edit starts or ends stands beside it. one written out
                // may have taken it in, but one that is lost too is nothing around it
                let beside = start == end && (start == other_start || start == other_end);
                other != index
                    && (emitted[other] || !beside)
                    && if (other_start, other_end) == (start, end) {
                        other < index
                    } else {
                        other_start <= start && end <= other_end && other_start < other_end
                    }
            })
            .collect();
        around.sort_by_key(|&other| {
            (
                sub_edits[other].1 - sub_edits[other].0,
                std::cmp::Reverse(other),
            )
        });
        let passes_through = |other: usize| match &sub_edits[other].2 {
            SubPatch::Text(..) => false,
            SubPatch::Template(frags)
            | SubPatch::Statement(frags)
            | SubPatch::Relocating(frags)
            | SubPatch::Rerendered(frags) => frags
                .iter()
                .filter_map(Fragment::passthrough)
                .any(|span| usize::from(span.start()) <= start && end <= usize::from(span.end())),
        };
        let accounts = |other: usize| {
            let patch = &sub_edits[other].2;
            // a space that keeps the tokens on either side apart prints nothing of what it
            // covers either
            let deletes = matches!(patch, SubPatch::Text(text, _) if text.trim().is_empty());
            let same = (sub_edits[other].0, sub_edits[other].1) == (start, end)
                && writes_the_same(patch, &sub_edits[index].2);
            let winner = match origins[other].as_slice() {
                [author] if !matches!(patch, SubPatch::Rerendered(_)) => Some(*author),
                _ => None,
            };
            let subsumed = winner.is_some_and(|winner| {
                !origins[index].is_empty()
                    && origins[index].iter().all(|&author| {
                        authors[author]
                            .lowering
                            .is_some_and(|lowering| authors[winner].subsumes.contains(&lowering))
                    })
            });
            deletes || same || subsumed
        };
        let mut accounted = false;
        let mut lost_to = around.first().copied();
        for &other in &around {
            lost_to = Some(other);
            if emitted[other] && passes_through(other) {
                break;
            }
            if accounts(other) {
                accounted = true;
                break;
            }
            if !passes_through(other) {
                break;
            }
        }
        if accounted {
            continue;
        }
        let what = if start == end {
            format!("text inserted at byte {start}")
        } else {
            let preview: String = source[start..end].chars().take(40).collect();
            format!("an edit of `{preview}`")
        };
        let by = match lost.as_slice() {
            [] => String::new(),
            names => format!(
                " by {}",
                names
                    .iter()
                    .map(|author| format!("`{}`", author.name))
                    .collect::<Vec<_>>()
                    .join(" and ")
            ),
        };
        let lost_to = match lost_to.map(|other| (other, &sub_edits[other].2)) {
            Some((_, SubPatch::Rerendered(_))) => {
                "lands inside a node an AST pass rewrote and prints again".to_owned()
            }
            Some((other, _)) => {
                let name = match origins[other].as_slice() {
                    [author] => authors.get(*author).map_or("another pass", |a| a.name),
                    _ => "another pass",
                };
                format!("lands inside a construct `{name}` writes itself")
            }
            None => "overlaps a construct another edit rewrote".to_owned(),
        };
        errors.push(format!(
            "transform conflict: {what}{by} {lost_to}, so the lowering would be lost"
        ));
    }
    errors
}

/// whether `a` and `b`, two edits of one span, put the same thing there
fn writes_the_same(a: &SubPatch, b: &SubPatch) -> bool {
    match (a, b) {
        (SubPatch::Text(a, a_function), SubPatch::Text(b, b_function)) => {
            a == b && a_function == b_function
        }
        (
            SubPatch::Template(a) | SubPatch::Statement(a) | SubPatch::Relocating(a),
            SubPatch::Template(b) | SubPatch::Statement(b) | SubPatch::Relocating(b),
        ) => a == b,
        _ => false,
    }
}

/// a pass, or a part of the driver, that writes edits into a [`PassContext`]
pub(crate) struct Author {
    name: &'static str,
    lowering: Option<Lowering>,
    subsumes: &'static [Lowering],
}

impl Author {
    /// the driver writing edits of its own
    fn driver(name: &'static str, lowering: Option<Lowering>) -> Self {
        Self {
            name,
            lowering,
            subsumes: &[],
        }
    }
}

/// the edit lists of a [`PassContext`], in the order the driver chains them
#[derive(Clone, Copy)]
enum EditList {
    Text,
    Template,
    Statement,
    Relocating,
}

/// who wrote each edit in a [`PassContext`] and rewrote each statement, read off how long
/// each list was as each author finished — the lists only ever grow while passes run
#[derive(Default)]
struct Authorship {
    authors: Vec<Author>,
    /// the length of the four edit lists, then of `changed`, as each author finished
    marks: Vec<[usize; 5]>,
}

#[cfg(test)]
thread_local! {
    /// the lowerings each pass declares it writes itself, by the pass's name, recorded as
    /// the passes run: the test holding every declaration to a case showing it reads them
    static DECLARED_SUBSUMPTIONS: RefCell<Vec<(&'static str, &'static [Lowering])>> =
        const { RefCell::new(Vec::new()) };
}

impl Authorship {
    fn finished(&mut self, author: Author, ctx: &mut PassContext) {
        #[cfg(test)]
        DECLARED_SUBSUMPTIONS
            .with(|declared| declared.borrow_mut().push((author.name, author.subsumes)));
        ctx.template_lowerings
            .resize(ctx.template_edits.len(), author.lowering);
        ctx.text_lowerings
            .resize(ctx.text_edits.len(), author.lowering);
        self.authors.push(author);
        self.marks.push([
            ctx.text_edits.len(),
            ctx.template_edits.len(),
            ctx.statement_inserts.len(),
            ctx.relocating_edits.len(),
            ctx.changed.len(),
        ]);
    }

    /// the author of the edit at `index` in `list`
    fn author_of(&self, list: EditList, index: usize) -> Option<usize> {
        self.marks
            .iter()
            .position(|mark| index < mark[list as usize])
    }

    /// the authors that rewrote each statement, by its index in `changed`, the context's
    /// list of rewritten statements before it is sorted
    fn rewriters(&self, changed: &[usize]) -> std::collections::HashMap<usize, Vec<usize>> {
        let mut rewriters: std::collections::HashMap<usize, Vec<usize>> =
            std::collections::HashMap::new();
        for (position, &statement) in changed.iter().enumerate() {
            if let Some(author) = self.marks.iter().position(|mark| position < mark[4]) {
                let authors = rewriters.entry(statement).or_default();
                if !authors.contains(&author) {
                    authors.push(author);
                }
            }
        }
        rewriters
    }
}

/// one `from <module> import …` statement of the module's own that a preamble line could join
struct OwnImport {
    /// the module as written, dots included, so `.mod` and `mod` are not the same target
    module: String,
    /// where to write more names: the end of the statement, which is ahead of any comment
    /// trailing it
    end: usize,
    /// the spellings it already imports, so a name it has is not added twice
    spellings: Vec<String>,
}

/// Fold each `from <module> import …` line of `imports` into a statement of `body`'s own
/// leading import block importing from the same module, and hand back the lines that found no
/// home there.
///
/// The preamble is written above the module's own imports, so a name the lowering needs and a
/// name the module imports from the same place land on two lines saying `from typing import`.
/// One line is what a reader — and the `.py` the build ships — should have. Folding also keeps
/// the output's line count unchanged, which the line table depends on: the preamble accounts
/// for the lines it adds, and a name written into a line that is already there adds none.
///
/// Only the leading block, only a statement written on one line, and only a name nothing else
/// in that block binds. Everything between the preamble's position and the statement is then an
/// import too, so moving the binding down to it cannot pass a read of the name — and cannot
/// change which binding wins, either.
///
/// And only a name the rest of the preamble does not read. The preamble is not imports alone:
/// a hoisted `class _Protocol_…(Protocol)` stands beside them and reads `Protocol` as it is
/// defined, so folding that import into the module's own line would leave the class with no
/// such name at all.
pub(crate) fn merge_into_own_imports(body: &mut String, imports: Vec<String>) -> Vec<String> {
    let at = preamble_offset(body);
    let parsed = ruff_python_parser::parse_unchecked_source(
        &body[at..],
        ruff_python_ast::PySourceType::Python,
    );
    let mut own: Vec<OwnImport> = Vec::new();
    // every name the block binds, which says whether folding a name into one of its statements
    // could change which binding the module ends up with
    let mut bound: Vec<(usize, String)> = Vec::new();
    for stmt in parsed.suite() {
        match stmt {
            Stmt::Import(import) => {
                for alias in &import.names {
                    let name = alias.asname.as_ref().map_or_else(
                        || alias.name.split('.').next().unwrap_or_default().to_owned(),
                        ToString::to_string,
                    );
                    bound.push((own.len(), name));
                }
            }
            Stmt::ImportFrom(import) => {
                let index = own.len();
                let module = format!(
                    "{}{}",
                    ".".repeat(import.level as usize),
                    import.module.as_ref().map_or("", |module| module.as_str())
                );
                let one_line = !body[at + usize::from(import.range().start())
                    ..at + usize::from(import.range().end())]
                    .contains('\n');
                let mut spellings = Vec::new();
                for alias in &import.names {
                    bound.push((
                        index,
                        alias.asname.as_ref().unwrap_or(&alias.name).to_string(),
                    ));
                    spellings.push(match &alias.asname {
                        Some(asname) => format!("{} as {asname}", alias.name),
                        None => alias.name.to_string(),
                    });
                }
                // a star import says nothing about what it binds, so nothing can be folded
                // into it or judged against it
                if one_line && !import.names.iter().any(|alias| &*alias.name == "*") {
                    own.push(OwnImport {
                        module,
                        end: at + usize::from(import.range().end()),
                        spellings,
                    });
                } else {
                    return imports;
                }
            }
            _ => break,
        }
    }

    // an import statement reads nothing, so this is what the preamble's *other* entries read
    let preamble_reads = crate::names_written(
        ruff_python_parser::parse_unchecked_source(
            &imports.join("\n"),
            ruff_python_ast::PySourceType::Python,
        )
        .suite(),
    );

    let mut left_over = Vec::new();
    let mut insertions: Vec<(usize, String)> = Vec::new();
    for line in imports {
        let Some((module, names)) = line
            .strip_prefix("from ")
            .and_then(|rest| rest.split_once(" import "))
            .filter(|(_, names)| !names.contains(['(', '*', '\n']))
        else {
            left_over.push(line);
            continue;
        };
        let Some(index) = own.iter().position(|entry| entry.module == module) else {
            left_over.push(line);
            continue;
        };
        let spellings: Vec<&str> = names.split(", ").collect();
        let elsewhere = spellings.iter().any(|spelling| {
            let bind = spelling.rsplit(" as ").next().unwrap_or(spelling);
            preamble_reads.contains(bind)
                || bound
                    .iter()
                    .any(|(owner, name)| *owner != index && name == bind)
        });
        if elsewhere {
            left_over.push(line);
            continue;
        }
        let added: Vec<&str> = spellings
            .into_iter()
            .filter(|spelling| !own[index].spellings.iter().any(|had| had == spelling))
            .collect();
        if !added.is_empty() {
            insertions.push((own[index].end, format!(", {}", added.join(", "))));
        }
    }
    // descending, so an earlier statement's offsets are still the ones the parse reported
    insertions.sort_by_key(|(end, _)| std::cmp::Reverse(*end));
    for (end, text) in insertions {
        body.insert_str(end, &text);
    }
    left_over
}

/// Coalesce repeated `from <module> import X` lines into a single
/// `from <module> import X, Y, ...` line. Preserves any non-matching
/// lines (e.g. `import foo`, a synthesized class) in their original
/// order. Names within a merged line are sorted and deduped
fn merge_from_imports(lines: Vec<String>) -> (Vec<String>, Vec<String>) {
    // preserve first-seen module order so tests that depend on specific
    // import sequence (e.g. `from typing import TypeVar, Generic` before
    // `from typing import Final`) stay stable. names within a module
    // also keep first-seen order (deduped)
    let mut groups: indexmap::IndexMap<String, Vec<String>> = indexmap::IndexMap::new();
    let mut other: Vec<String> = Vec::new();
    for line in lines {
        // an entry that spans lines is not an import line but a block, such as a
        // class a lowering synthesized. one that opens with a `from ... import`
        // would otherwise be merged as though the whole block were a name list, its
        // own lines becoming a "name" that every later import of that module lands
        // after, inside the block
        if !line.contains('\n')
            && let Some(rest) = line.strip_prefix("from ")
            && let Some((module, names)) = rest.split_once(" import ")
        {
            let entry = groups.entry(module.trim().to_owned()).or_default();
            for name in names.split(',') {
                let name = name.trim().to_owned();
                if !name.is_empty() && !entry.contains(&name) {
                    entry.push(name);
                }
            }
            continue;
        }
        other.push(line);
    }
    // `from` imports first (first-seen module order), then raw lines
    // (synthesized class defs etc.) so any class body referencing imported
    // names sees them already in scope. returned apart, so the runtime can go
    // between them
    let from_lines: Vec<String> = groups
        .into_iter()
        .map(|(module, names)| format!("from {module} import {}", names.join(", ")))
        .collect();
    (from_lines, other)
}

/// what phase 0 made of a source: the text, a borrowed `Cow` when nothing changed, the errors
/// its passes raised, for each line of the text the source line it came from, the text's columns
/// against the source, what each function it marks the name of stands for, by the index of
/// its mark, and whether a lowering wrote an import of `typing_extensions` into it
pub(crate) struct PhaseZero<'a> {
    pub(crate) output: Cow<'a, str>,
    pub(crate) errors: Vec<String>,
    pub(crate) line_map: Vec<Option<u32>>,
    pub(crate) columns: Runs,
    pub(crate) functions: Vec<FunctionRecord>,
    pub(crate) imports_typing_extensions: bool,
}

/// Run every registered AST pass against `source` and splice the rewritten
/// statements back into the source text.
///
/// `project`, when [`SemanticSource::Project`], supplies the real project db + file so
/// type-aware passes resolve cross-module imports (e.g. an imported generic function for
/// `generic_call`). The chosen db owns the parse the type-aware passes query:
/// `inferred_type` does AST node-identity lookups, so the model and the walked
/// suite must come from one db
pub(crate) fn run_against_source<'a>(
    source: &'a str,
    written: repeated_underscore::WrittenNames,
    quotes: &WrittenQuotes,
    config: &Config,
    project: SemanticSource<'_>,
    told: &RefCell<BTreeMap<String, String>>,
    site_origin: &call_site::SiteOrigin,
) -> PhaseZero<'a> {
    let spelling_helpers = RefCell::new(BTreeSet::new());
    let told_classes = RefCell::new(BTreeMap::new());
    let spelling_modules = RefCell::new(BTreeSet::new());
    let lowered_names = repeated_underscore::LoweredNames::new(source);
    let written = written
        .writing_spellings(
            &spelling_helpers,
            &told_classes,
            &spelling_modules,
            config.min_version,
        )
        .with_lowered(&lowered_names);
    // blank the keyword-prefix type markers — use-site variance and the
    // `literal`/`final` type modifiers — out up front; downstream passes
    // (callable, intersection) copy operand source verbatim and would leak the
    // keywords otherwise. blanking is length-preserving, so every range below
    // is valid in both the original and the blanked source
    let blanked = use_site_variance::blank(source);
    let source_ref: &str = blanked.source.as_ref();

    // the db keeps the *original* source, markers and all, so ty can answer
    // questions that depend on a use-site projection (`x is A[out int]`).
    // that's sound precisely because blanking preserves byte positions: the
    // db's parse and the blanked parse below agree on every node's range
    let sem = match project {
        SemanticSource::Project(pdb, pfile) => SemDb::Project(pdb, pfile),
        SemanticSource::Fresh(python_version) => {
            let (db, file) = crate::make_in_memory_db_at(source, python_version);
            SemDb::Local(db, file)
        }
    };
    let (sem_db, sem_file): (&dyn ty_python_semantic::Db, ruff_db::files::File) = match &sem {
        SemDb::Project(db, f) => (*db, *f),
        SemDb::Local(db, f) => (db, *f),
    };
    let parsed_handle =
        ruff_db::parsed::parsed_module(sem_db, sem_db.program_file(sem_file).python_file(sem_db))
            .load(sem_db);
    let semantic_model =
        ty_python_semantic::LoweringModel::new(sem_db, sem_db.program_file(sem_file))
            .with_subscripts_as_values(config.is_type_def_body);

    // identity line table for the no-change early returns: stripping variance
    // is within-line, so every line still maps to itself
    if !parsed_handle.errors().is_empty() {
        let (cow, columns) = stripped_with_columns(&blanked, source);
        let table = crate::source_map::line_table(cow.as_ref(), &[]);
        return PhaseZero {
            output: cow,
            errors: Vec::new(),
            line_map: table,
            columns,
            functions: vec![FunctionRecord::Helper],
            imports_typing_extensions: false,
        };
    }
    let parsed = parse_unchecked_source(source_ref, PySourceType::BasedPython);
    if !parsed.errors().is_empty() {
        let (cow, columns) = stripped_with_columns(&blanked, source);
        let table = crate::source_map::line_table(cow.as_ref(), &[]);
        return PhaseZero {
            output: cow,
            errors: Vec::new(),
            line_map: table,
            columns,
            functions: vec![FunctionRecord::Helper],
            imports_typing_extensions: false,
        };
    }
    semantic_model.infer_in_check_order();
    // the parentheses grouping an expression are visible in the tokens and
    // nowhere in the AST, so anything that needs them has to measure now — the
    // tokens go when the syntax tree is taken out of the parse
    let accessor_value_ranges =
        properties::collect_value_ranges(&parsed.syntax().body, parsed.tokens());
    // a default's marker shows the default on one line and without its comments, which
    // only the tokens tell apart from the text of a string
    let default_markers = mutable_defaults::DefaultMarkers::collect(
        &parsed.syntax().body,
        parsed.tokens(),
        source_ref,
    );
    // a statement an AST pass rewrote is re-emitted in the source's own indentation,
    // since the lines it passes through keep theirs
    let indentation = ruff_python_codegen::Stylist::from_tokens(parsed.tokens(), source_ref)
        .indentation()
        .clone();
    // comments are found in the tokens rather than read off the text, where a `#` may be
    // inside a string
    let comments = ruff_python_trivia::CommentRanges::from(parsed.tokens());
    // the none-coalesce lowering asks whether the operands it visits are parenthesized, and
    // a rewritten statement keeps the source's tokens between the nodes it passes through,
    // its comments among them
    let tokens = parsed.tokens().clone();
    let mut module = parsed.into_syntax();
    // a `type def` is erased with all that it holds, so no pass finds anything in one to lower
    let suite = type_fn::suite_without_type_functions(parsed_handle.suite());
    let suite: &Suite = &suite;
    type_fn::empty_type_functions(&mut module.body);
    // what each statement was before any pass rewrote it, which is what says which
    // of its nodes a pass rewrote
    let parsed_body = module.body.clone();
    // capture each top-level statement's original source range before any
    // pass mutates the AST. AST mutations replace nodes with synthesised
    // ones whose ranges are zeroed (default `TextRange`), so the splice
    // driver can't rely on `stmt.range()` after the passes run
    let original_ranges: Vec<(usize, usize)> = module
        .body
        .iter()
        .map(|s| (usize::from(s.range().start()), usize::from(s.range().end())))
        .collect();
    let mut ctx = PassContext {
        annotations_evaluated: crate::annotations_evaluated(&module.body, config),
        fstring_fields: FStringFields::collect(suite, config.min_version),
        ..PassContext::default()
    };

    // how each parameter list that repeats `_` is lowered is ty's answer, which every pass
    // that names a parameter reads through `written` — the ones walking a tree of their own
    // too, so it is read off the db's parse now, by range
    let underscore_lowerings = repeated_underscore::collect(
        suite,
        &semantic_model,
        config.min_version >= ruff_python_ast::PythonVersion::PY38,
    );
    let written = written.with_lowerings(&underscore_lowerings);
    // how each type-parameter list is declared, and what each name that a lowering of names
    // renames is written as, which every lowering printing a type whole asks
    let visibility_rewrites = visibility_rename::collect(suite, &semantic_model, written);
    written.bind_all(
        visibility_rewrites
            .names
            .iter()
            .map(|(_, name)| name.as_str()),
    );
    written.bind_all(
        visibility_rename::member_names(suite, source_ref)
            .iter()
            .map(String::as_str),
    );
    let polyfilled = std::rc::Rc::new(generics::PolyfilledTypeParams::decide(
        source_ref,
        written,
        &semantic_model,
        suite,
        config,
        &visibility_rewrites.names,
    ));
    written.bind_all(polyfilled.declared_names());
    let qualified_names = qualified_name::QualifiedNames::collect(
        source_ref,
        written,
        suite,
        &visibility_rewrites.names,
    );
    let name_rewrites = name_rewrites::NameRewrites::collect(
        suite,
        &semantic_model,
        source_ref,
        &polyfilled,
        &visibility_rewrites.names,
        written,
    );
    let written = written.with_rewrites(&name_rewrites);
    // the constant each call given a site passes, named as the passes writing the call ask
    let call_sites = call_site::CallSites::new(written);
    ctx.errors
        .extend(repeated_underscore::refused_reads(suite, &semantic_model));

    // resolve symbolic operations in type positions (`1 + 1` → `Literal[2]`)
    // up front, from the original parse where `typeof` operands are still
    // intact for ty to read. the pass replaces each operation node and must run
    // before `typeof` lowering so a `typeof` operand is consumed here
    // `literal str` is the one use-site modifier python can spell, so it lowers
    // to `LiteralString` rather than being erased with the other markers. it has
    // to be collected from the db's own (marker-bearing) parse, since the
    // blanked copy the passes walk no longer has a `literal` keyword in it
    let literal_string_rewrites = literal_string::collect(suite, &semantic_model, written);

    // a static resource import has no python spelling at all, so the document it
    // names is read now — from the db's own parse, which is the one the checker
    // answered about — and written into the module in the import's place
    let static_resource_pass = static_resource::StaticResource::new(
        static_resource::collect(suite, &semantic_model),
        source_ref,
    );

    let mut symbolic_folds = symbolic_type_op::collect_symbolic_folds(
        suite,
        &semantic_model,
        written,
        config.float_literals,
        config.min_version,
        &ctx.fstring_fields,
    );
    let symbolic_imports = std::mem::take(&mut symbolic_folds.imports);
    ctx.errors.append(&mut symbolic_folds.errors);
    ctx.claimed_type_op_ranges = symbolic_folds.claimed_ranges();
    ctx.type_substitutions = symbolic_folds.substitutions();
    let mut hoisted_substitutions = symbolic_folds.hoisted_substitutions();
    ctx.type_substitutions
        .extend(literal_string_rewrites.substitutions());
    hoisted_substitutions.extend(literal_string_rewrites.substitutions());
    // an f-string in a type position is written as the python spelling of the type ty resolved
    // it to, wherever it stands, a type some lowering writes whole included
    let template_types = template_type::collect(
        suite,
        &semantic_model,
        &ctx.claimed_type_op_ranges,
        written,
        &ctx.fstring_fields,
        config.min_version,
    );
    ctx.type_substitutions
        .extend(template_types.substitutions());
    hoisted_substitutions.extend(template_types.substitutions());
    let symbolic_pass = symbolic_type_op::SymbolicTypeOp::new(symbolic_folds);

    // every class a type expression lowers to — a typed dict literal, an anonymous named tuple,
    // an inline protocol — is named in one walk, innermost first, since each kind declares the
    // others nested inside it as its field types. the passes lowering each kind write the names,
    // and so does every other lowering that prints a type with one inside it
    let synthesized = synthesized_types::SynthesizedTypes::name_all(
        source_ref,
        written,
        quotes,
        &semantic_model,
        config,
        suite,
        &hoisted_substitutions,
        &ctx.claimed_type_op_ranges,
    );
    ctx.type_substitutions.extend(synthesized.substitutions());
    ctx.required_imports
        .extend(synthesized.imports.iter().cloned());
    if !synthesized.declarations.is_empty() {
        // one entry, so the sort of the imports cannot part a class from the ones it reads. one
        // trailing newline is kept, for the blank line between the classes and the module
        ctx.required_imports.push(format!(
            "{}\n",
            synthesized.declarations.trim_end_matches('\n')
        ));
    }
    ctx.runtime.extend(synthesized.helpers.iter().copied());
    ctx.errors.extend(synthesized.errors.iter().cloned());
    ctx.synthesized = std::rc::Rc::new(synthesized);

    // a `typeof` nested under a structural type-form (`&` / `or` / `not` / an
    // arrow) belongs to the type-expression lowerer's wide edit; the fold
    // skips those so its statement re-render doesn't drop that edit
    let typeof_skip = typeof_keyword::collect_structural_typeof_ranges(
        suite,
        &semantic_model,
        &ctx.claimed_type_op_ranges,
    );
    ctx.structural_typeof_ranges.clone_from(&typeof_skip);
    let typeof_inner =
        typeof_keyword::TypeofFold::new(typeof_skip, written.imported("ty_extensions", "TypeOf"));
    let typeof_pass = VisitorPass {
        inner: &typeof_inner,
        changed_cell: typeof_inner.changed_cell(),
        imports: vec![],
        hoist: RefCell::new(vec![]),
        text_edits: RefCell::new(vec![]),
        lowering: Some(Lowering::Typeof),
    };

    let tuple_index_pass = tuple_index::TupleIndexPass::new();

    let decorated_binding_pass = decorated_binding::DecoratedBindingPass::new(source_ref, written);

    let sentinel_inner = sentinel::Sentinel::new(written, &qualified_names, config.min_version);
    let sentinel_pass = VisitorPass {
        inner: &sentinel_inner,
        changed_cell: sentinel_inner.changed_cell(),
        imports: vec![],
        hoist: RefCell::new(vec![]),
        text_edits: RefCell::new(vec![]),
        lowering: None,
    };

    let repeated_underscore_pass =
        repeated_underscore::RepeatedUnderscore::new(source_ref, written);

    let typed_lambda_inner = typed_lambda::TypedLambda::new(source_ref);
    let typed_lambda_pass = VisitorPass {
        inner: &typed_lambda_inner,
        changed_cell: typed_lambda_inner.changed_cell(),
        imports: vec![],
        hoist: RefCell::new(vec![]),
        text_edits: RefCell::new(vec![]),
        lowering: None,
    };

    let export_import_pass = export_import::ExportImport::new(source_ref);
    let dynamic_keyword_pass = dynamic_keyword::DynamicKeywordPass::new(written);
    let character_type_pass = character_type::CharacterTypePass::new();
    let grapheme_string_pass = grapheme_string::GraphemeStringPass::new(written);
    let type_is_pass = type_is::TypeIs::new(source_ref, written);
    let top_star_pass = top_star::TopStar::new(written);
    let identity_swap_pass = identity_swap::IdentitySwap::new(source_ref);
    let compat_pass = compat::CompatRewrite::new(source_ref, config.clone());
    let string_tag_pass = string_tag::StringTagPass::new(source_ref, &comments, config.clone());
    let dedent_string_pass = dedent_string::DedentString::new(source_ref);
    let super_keyword_pass = super_keyword::SuperKeyword::new(written);
    let postfix_await_pass = postfix_await::PostfixAwait::new(source_ref);
    let mutable_defaults_pass = mutable_defaults::MutableDefaultsPass::new(
        source_ref,
        written,
        &default_markers,
        config.is_stub,
    );
    let unique_loop_bindings_pass =
        unique_loop_bindings::UniqueLoopBindingsPass::new(source_ref, config.unique_loop_bindings);
    let auto_quote_pass = auto_quote::AutoQuote {
        quotes,
        told_forward: config.class_variance,
    };
    let init_method_pass = init_method::InitMethod::new(
        source_ref,
        written,
        quotes,
        &default_markers,
        config.clone(),
    );
    let accessor_bodies = properties::AccessorBodies::new(source_ref, accessor_value_ranges);
    let properties_pass = properties::PropertiesPass::new(
        source_ref,
        written,
        accessor_bodies.clone(),
        config.min_version,
        config.is_stub,
    );
    let local_once_pass = local_once::LocalOncePass::new(source_ref);
    let raises_strip_pass = raises_clause::RaisesStripPass::new(source_ref);
    let checker_markers_pass = checker_markers::CheckerMarkersPass::new(
        source_ref,
        checker_markers::collect(suite, &semantic_model),
    );
    let raises_guard_pass =
        raises_clause::RaisesGuardPass::new(source_ref, written, config.runtime_raises_checks);
    let type_fn_pass = type_fn::TypeFnPass::new(source_ref);
    let match_type_pass = match_type::MatchTypePass::new(source_ref, written);
    let modifiers_pass = modifiers::ModifiersPass::new(
        source_ref,
        written,
        modifiers::collect_sealed_listings(suite, &semantic_model),
        &qualified_names,
        config,
    );
    let dunder_all_pass = dunder_all::DunderAllPass::new(
        written,
        config
            .generate_dunder_all
            .then(|| semantic_model.generated_dunder_all())
            .flatten()
            .map(|generated| dunder_all::ModuleExports {
                targets: generated
                    .star_exports
                    .iter()
                    .map(|star| semantic_model.star_export_target(star))
                    .collect(),
                generated,
            }),
        config.is_stub,
    );
    let main_function_pass = main_function::MainFunction::new(source_ref, written, config.session);
    let build_stamps_pass = build_stamps::BuildStampsPass::new(
        source_ref,
        config.stamps.clone(),
        config.stamps_undetermined,
    );
    let empty_declarations_pass = empty_declarations::EmptyDeclarations::new();
    let overload_pass = overload::Overload::new(source_ref, written, config.is_stub);
    let decorator_keyword_pass = decorator_keyword::DecoratorKeyword::new(
        source_ref,
        written,
        config.is_stub,
        decorator_keyword::collect_return_types(suite, &semantic_model, config.min_version),
    );
    let type_subscripts = std::rc::Rc::new(unpack::collect_type_subscripts(suite, &semantic_model));
    let starred_index_pass = unpack::StarredIndex {
        min_version: config.min_version,
        type_subscripts: std::rc::Rc::clone(&type_subscripts),
    };
    let unpack_pass =
        unpack::UnpackSyntax::new(source_ref, written, config.clone(), type_subscripts);
    let typed_dict_literal_pass = typed_dict_literal::TypedDictLiteralPass;
    let just_float_pass = just_float::JustFloatPass::new(written);
    let float_const_pass = float_const::FloatConstPass::new();
    let kw_subscript_pass = kw_subscript::KwSubscriptPass::new(source_ref, config.min_version);
    let generic_call_pass = generic_call::GenericCallStripPass::new(source_ref, config.min_version);
    let reified_generic_pass =
        reified_generic::ReifiedGenericPass::new(source_ref, written, config.min_version);
    let distributed_call_pass =
        distributed_call::DistributedCallPass::new(written, config.min_version);
    let reified_class_pass = reified_class::ReifiedClassPass::new(source_ref, config.min_version);
    let type_reification_pass =
        type_reification::TypeReificationPass::new(source_ref, written, config.min_version);
    let visibility_rename_pass = visibility_rename::VisibilityRenamePass {
        rewrites: visibility_rewrites,
    };
    let type_parameter_name_pass = name_rewrites::TypeParameterNamePass {
        names: &name_rewrites,
    };
    let parametric_is_pass = parametric_is::ParametricIsPass::new(source_ref, written);
    let class_subscript_pass = class_subscript::ClassSubscriptPass {
        written,
        min_version: config.min_version,
    };
    let runtime_variance_pass = runtime_variance::RuntimeVariancePass {
        written,
        source: source_ref,
        class_variance: config.class_variance,
        told_classes: &told_classes,
    };
    let implicit_typing_pass = implicit_typing::ImplicitTypingPass::new();
    let inferred_annotation_pass =
        inferred_annotation::InferredAnnotationPass::new(written, config.min_version);
    let inferred_base_arguments_pass = inferred_base_arguments::InferredBaseArgumentsPass::new(
        source_ref,
        written,
        config.clone(),
    );
    let template_type_pass = template_type::TemplateTypePass {
        found: &template_types,
        written,
    };
    let tuple_types_pass =
        annotation::TupleLiteralTypePass::new(source_ref, written, quotes, config.clone());
    let literal_types_pass = literal_types::LiteralTypePass::new(source_ref, written, config);
    let callable_pass =
        callable::CallableSyntaxPass::new(source_ref, written, quotes, config.clone());
    let protocol_type_pass = protocol_type::ProtocolTypePass;
    let coalesce_text_pass = coalesce::NoneCoalescePass::new(source_ref, &tokens);
    let force_unwrap_pass = force_unwrap::ForceUnwrapPass::new(source_ref);
    let flexible_keyword_pass = flexible_keyword::FlexibleKeywordPass;
    let some_ctor_pass = some_ctor::SomeCtorPass::new();
    let propagate_pass = propagate::PropagatePass::new(source_ref, written);
    let none_chain_pass = none_chain::NoneChainPass::new(source_ref, config.min_version);
    let optional_type_pass =
        optional_type::OptionalTypePass::new(source_ref, written, config.min_version);
    let runtime_union_pass =
        runtime_union::RuntimeUnionPass::new(written, config.min_version, config.float_literals);
    let generics_pass = generics::GenericPolyfillPass::new(
        source_ref,
        written,
        quotes,
        &qualified_names,
        config.clone(),
        polyfilled,
    );
    let soundness_pass = soundness::SoundnessPass::new(source_ref, written, config);
    let unbound_members_pass = unbound_members::UnboundMembersPass::new(source_ref);
    let operand_guard_pass =
        operand_guard::OperandGuardPass::new(source_ref, written, &default_markers);
    let checked_cast_pass = checked_cast::CheckedCastPass {
        source: source_ref,
        written,
    };
    let module_api_pass = module_api::ModuleApiPass::new(source_ref);
    let trailing_lambda_pass =
        trailing_lambda::TrailingLambdaPass::new(source_ref, written, &call_sites);
    let if_let_pass = if_let::IfLetPass::new(source_ref);
    let class_pattern_star_pass = class_pattern_star::ClassPatternStarPass::new(source_ref);
    let destructure_pass = destructure::DestructurePass::new(source_ref);
    let statement_expression_pass =
        statement_expression::StatementExpressionPass::new(source_ref, config.min_version);
    let context_params_pass =
        context_params::ContextParamsPass::new(source_ref, written, &call_sites);
    let call_site_name_pass = call_site::CallSiteNamePass;
    let call_site_parent_pass = call_site::CallSiteParentPass {
        source: source_ref,
        sites: &call_sites,
    };
    let extension_block_pass =
        extension::ExtensionBlockPass::new(source_ref, written, accessor_bodies, config);
    let extension_call_pass = extension::ExtensionCallPass { written };
    let witness_dispatch_pass = conformance::WitnessDispatchPass;
    let conversion_pass = conversion::ConversionPass::new(source_ref);
    let implicit_receiver_pass = implicit_receiver::ImplicitReceiverPass { written };
    let django_lookup_pass = django_lookup::DjangoLookupPass;
    let frameworks_pass = frameworks::FrameworksPass::new(source_ref);
    let variance_pass = decl_site_variance::VarianceStripPass::new(source_ref);
    let anon_named_tuple_pass =
        anon_named_tuple::AnonNamedTuplePass::new(source_ref, written, quotes, config.clone());

    // Order matters: passes that read source ranges via `text_edits` mode
    // must run BEFORE passes that mutate the AST (which zero source ranges
    // on synthesised nodes). All text-edit-emitting passes here read AST
    // node ranges to compute their edits; once another pass replaces an
    // Expr wholesale, its range is `TextRange::default()` and source lookups
    // are invalid.
    let passes: &[&dyn AstPass] = &[
        // a statement expression moves its enclosing statement's assignment
        // below a suite; every other lowering inside that suite composes through
        // the passthrough spans it emits, so it goes first
        &statement_expression_pass,
        // destructuring: the `let` statement, patterns in binding positions, and
        // the `and` pattern. Like `if let` it replaces headers only, so bodies
        // keep their source bytes and the lowerings inside them compose
        &destructure_pass,
        // text-edit-emitting passes first (read source ranges).
        // `from x export y` → `from x import y as y`: two source edits inside
        // an import statement, independent of every other pass
        &export_import_pass,
        &identity_swap_pass,
        &compat_pass,
        // a custom string tag wraps a template literal whose interpolations may
        // themselves lower; its template-edit passes interpolation source
        // through as `Src` fragments so those inner edits still compose
        &string_tag_pass,
        &dedent_string_pass,
        &super_keyword_pass,
        &postfix_await_pass,
        // strip `local` / `once` parameter modifiers (source-span deletions,
        // like init_method's `let` handling — must read ranges before any
        // AST-mutation pass zeroes them)
        &local_once_pass,
        // delete `raises` clauses (a source-span deletion, like `local` / `once`
        // — must read ranges before any AST-mutation pass zeroes them)
        &raises_strip_pass,
        // delete the checker markers. it also strips them from the AST, so
        // it has to run before any pass re-renders a statement one sits on
        &checker_markers_pass,
        // erase `type def` declarations; their applications were already folded to
        // the resolved type by the symbolic pass above
        &type_fn_pass,
        // erase `implements` declarations — a whole-line source deletion, so it
        // has to read ranges before any AST-mutation pass zeroes them
        &module_api_pass,
        // replace a match type's `case` blocks with a runtime value, and strip
        // `TypeVarTuple` bounds wherever they appear
        &match_type_pass,
        // a decorator above a binding: erase the decorator lines and wrap the
        // value. Before `modifiers`, whose prefix rewrite (`let a = ` →
        // `a: Final = `) sits immediately after the lines erased here, and early
        // enough that an equal-span rewrite of the same value from a later pass
        // is materialized inside the wrap rather than dropped against it
        &decorated_binding_pass,
        &modifiers_pass,
        &dunder_all_pass,
        // after `dunder_all` so the entry-point guard follows the `__all__` it
        // emits, and before the AST-mutation passes so `main`'s decorator
        // ranges are still valid for the `private` check
        &main_function_pass,
        // replaces a whole `build:` block with the class it lowers to, reading
        // the block's own source for each default — so it has to run while those
        // ranges still mean something, ahead of every mutation pass
        &build_stamps_pass,
        &empty_declarations_pass,
        &overload_pass,
        &decorator_keyword_pass,
        &unpack_pass,
        &starred_index_pass,
        &typed_dict_literal_pass,
        // AST-mutation passes second (may zero node ranges).
        // symbolic_type_op replaces whole operation nodes (consuming any
        // `typeof` operand) and reads original source ranges, so it must run
        // first among the mutation passes — before `typeof` and before any
        // pass that zeroes ranges
        &symbolic_pass,
        &typeof_pass,
        &sentinel_pass,
        &repeated_underscore_pass,
        &typed_lambda_pass,
        // a static resource import is replaced whole by the document it names,
        // as an edit of the source
        &static_resource_pass,
    ];
    let mut authorship = Authorship::default();
    for pass in passes {
        if config.is_stub && pass.runtime_only() {
            continue;
        }
        pass.run(&mut module, &mut ctx);
        authorship.finished(
            Author {
                name: pass.name(),
                lowering: pass.lowering(),
                subsumes: pass.subsumes(),
            },
            &mut ctx,
        );
    }

    // type-aware passes: operate on the salsa-owned parsed module (so
    // semantic queries hit the right AST nodes), emit text_edits / imports
    let type_aware: &[&dyn TypeAwarePass] = &[
        // each marker of `X[*]` is an edit of its own inside the subscript it wraps, so what
        // lowers around or inside it composes
        &top_star_pass,
        // framework gates only push errors (no edits), so their position is
        // order-independent; first, so a hard incompatibility surfaces
        // before any edit-conflict noise
        &frameworks_pass,
        // a narrowing predicate written as a type is `TypeIs[T]`, and no test that
        // `parametric_is` lowers
        &type_is_pass,
        // forward references are quoted with one wrapper template per span, so
        // the lowerings inside an annotation (an arrow, a `T?`) land between the
        // quotes wherever they come in the list
        &auto_quote_pass,
        // the `raises` runtime guard is a decorator inserted at the start of the
        // `def` line, so it composes with every edit inside the signature and
        // body (the clause deletion among them)
        &raises_guard_pass,
        // finds every call given a site ahead of the passes writing them, which names the
        // constants in source order, and binds the site of each function whose calls take its
        // children at the top of its body ahead of everything else written there, a default
        // lowered into the body among them, which reads the site of the function around it
        &call_site_parent_pass,
        // a `.by` operator dunder tests its operand before anything else in its body runs, so
        // it inserts at the top of the body ahead of every other pass that writes there but the
        // binding of the function's site: the soundness pass's entry checks would raise for an
        // operand this hands back
        &operand_guard_pass,
        // `init(...)` shorthand: rewrite to `def __init__`, strip `let`, and
        // synthesize `self.<name>: <ann> = <name>`. type-aware because the
        // synthesized annotation is fresh output that must reproduce whatever
        // lowering the parameter's own annotation gets (a callable arrow, a
        // `T?`, a bare `float`); the imports / hoisted classes those need are
        // requested by the sibling passes' visit of the same parameter
        &init_method_pass,
        // property accessor blocks: replace the whole `var`/`let` + `get`/`set`
        // construct with the python `@property` members the parser already
        // synthesized. it claims the construct span as one template, so it runs
        // among the early template-claiming passes; type positions and the
        // backing initialiser pass through as `Src` and still compose
        &properties_pass,
        // soundness wraps whole gated expressions in `_soundness_check(...)`
        // template edits; it runs first so an equal-span template from a
        // later pass (e.g. coalesce on a wrapped iterable) is claimed and
        // materialized inside the check rather than dropping it
        &soundness_pass,
        // a class is finished by a decorator above its others, and a class written to is wrapped
        // where it stands, so everything inside either still composes
        &unbound_members_pass,
        // a `private` method is reached by its mangled name; the edit replaces
        // the attribute identifier alone, so it composes with any rewrite of the
        // receiver it is read from
        &visibility_rename_pass,
        // a type parameter the generics polyfill declares is read by the name it is declared
        // under; the edit replaces the name alone, and a lowering printing a type whole writes
        // it itself
        &type_parameter_name_pass,
        // checked cast wraps `<value> cast? <type>` in `_checked_cast(...)`; its
        // template passes value + type through as `Src`, so lowerings inside
        // them (a `??` value, a `T?` type) still compose
        &checked_cast_pass,
        // trailing lambda blocks re-emit a whole statement as a def + call
        // template; the suite and the called expression pass through as `Src`,
        // so lowerings inside them (including nested trailing lambdas) are
        // claimed and materialized in place
        &trailing_lambda_pass,
        // fill in a class pattern's `*_` with the wildcards it stood for. the
        // edit covers the `*_` bytes alone, so it composes inside the header
        // templates the two pattern lowerings below build
        &class_pattern_star_pass,
        // `if let <pattern> := <subject>:` chains flatten onto a selector
        // variable. only the clause headers are replaced, so every body keeps
        // its source bytes and the lowerings inside them compose
        &if_let_pass,
        // context parameters: strip `context` prefixes, lower `context NAME =`
        // declarations, and append the resolved implicit arguments before each
        // call's closing paren. single insertions, so they compose inside any
        // wrapping template's `Src` spans (including the trailing-lambda one)
        &context_params_pass,
        // `extension` blocks lower to module-level backing functions; member
        // bodies pass through as `Src` spans so lowerings inside them (and
        // the call rewrites below) still compose
        &extension_block_pass,
        // type-directed rewrite of attribute accesses ty resolved to
        // extension members (`xs.second()` → `_by_ext__list__second(xs)`)
        &extension_call_pass,
        // a protocol *requirement* read off an interface-typed receiver goes
        // through the witness table its conformance registered, since the value
        // may carry no such attribute of its own. disjoint from the extension
        // rewrite above, which only fires where normal member lookup found
        // nothing — a requirement is a member of the interface
        &witness_dispatch_pass,
        // every conversion site the checker accepted wraps its value. reads
        // source ranges, so it runs alongside the extension passes and before
        // the AST-mutating ones
        &conversion_pass,
        // implicit receivers: `x.fn()` → `fn(x)` for a receiver callable in
        // scope, and a trailing lambda block's `self` / unqualified receiver
        // members → its receiver parameter. same shape as the extension rewrite
        // above, which wins when both could apply
        &implicit_receiver_pass,
        // django lookups written as expressions (`filter(author.name == "x")`)
        // become keyword arguments. the argument is replaced whole, with the
        // value passing through as `Src`, so lowerings inside it still compose;
        // disjoint from the call rewrites above, which target the callee
        &django_lookup_pass,
        &dynamic_keyword_pass,
        // import-only companion to the ty-side implicit `Character` resolution;
        // emits no text edits, so ordering among the type passes is free
        &character_type_pass,
        // the same for `CallSite`, which a value position reads as well
        &call_site_name_pass,
        &just_float_pass,
        &float_const_pass,
        &kw_subscript_pass,
        // reified generics wrap `def f[T]` (value-position `T`) in `@generic`;
        // must precede generic_call so the call-site strip skips the wrapped
        // function's specialized calls (they route through `generic.__getitem__`)
        &reified_generic_pass,
        // calls solved once per alternative of a union argument, which the pass above leaves
        // alone: it injects the one specialization a call has
        &distributed_call_pass,
        // reified class generics decorate `class A[T]` (value-position `T`) with
        // `@generic_class` and bind each read from its method's receiver. it
        // must precede type_reification, whose injected `A[int](…)` is what
        // reaches the specializer the decorator installs
        &reified_class_pass,
        &generic_call_pass,
        // type reification: bare generic constructor calls get their solved
        // specialization (`A(1)` → `A[int](1)`) and collection literals their
        // inferred element types (`[1, 2]` → `list[int]([1, 2])`). disjoint
        // from the two passes above — they handle *function* callees, this one
        // class callees and displays
        &type_reification_pass,
        // parametric type tests (`x is list[int]`): identity_swap leaves
        // keyword-form `is` pairs with a subscripted rhs for this pass, which
        // resolves them rust-style from static types (fold / reified-cell
        // token equality / witness probe / unchecked runtime probe)
        &parametric_is_pass,
        &class_subscript_pass,
        // what the runtime needs to answer a test the checker left it: a decorator above a
        // class that varies, and what a value position spells of a type argument
        &runtime_variance_pass,
        &implicit_typing_pass,
        // synthesize declared types for bare class-body assignments
        // (`class A: a = 1` → `a: int = 1`); a zero-width insertion at the
        // target name, disjoint from the value-position lowerings above
        &inferred_annotation_pass,
        // write the type arguments a generic base takes from the class body
        // (`class B(A)` → `class B(A[int])`); a zero-width insertion after the
        // base expression
        &inferred_base_arguments_pass,
        // an f-string in a type position replaces its whole span with the
        // python spelling of the type ty resolved it to. it runs before the
        // type-position passes below so its wide edit claims the holes, whose
        // own lowerings would otherwise be emitted for source that is gone
        &template_type_pass,
        &tuple_types_pass,
        &literal_types_pass,
        &callable_pass,
        // inline protocols hoist to a synthesized `Protocol` class; the wide
        // replacement covers the whole `protocol(...)` span, so it must follow
        // `callable` — whose visit of the same member types emits the imports
        // and `_Callable_*` classes our re-rendered copies name
        &protocol_type_pass,
        // `T?` → `T | None`; a type-position edit, disjoint from the
        // value-position `??` / `?.` lowerings below
        &optional_type_pass,
        // a PEP 604 union the runtime will evaluate (`isinstance(x, int | str)`)
        // is spelled the way the target can. its template covers the whole
        // union, and the sort puts a wider replacement first, so the lowerings
        // inside each arm are materialized rather than dropped
        &runtime_union_pass,
        // coalesce sees `?.` LHS via source ranges; must run BEFORE
        // none_chain so its wider `??` edit wins over none_chain's narrow
        // `?.` edit when both target the same span
        &coalesce_text_pass,
        // `expr!` → `_force_unwrap(expr)`; narrow insert/replace edits that compose
        // with sibling operator lowerings inside the operand
        &force_unwrap_pass,
        // `f(a.b=1)` → `f(**{"a.b": 1})`; the argument's value passes through as
        // `Src`, so lowerings inside it still compose
        &flexible_keyword_pass,
        // `expr.N` → `expr[N]`; a narrow replacement of the `.N` bytes only
        &tuple_index_pass,
        // grapheme string surface (`s.character_count` → `len(_by_graphemes(s))`,
        // …); receiver spans pass through as `Src` fragments, so sibling
        // lowerings inside compose
        &grapheme_string_pass,
        // mutable defaults → a `_MISSING` marker per default + body-prologue guard;
        // narrow edits, so the function body's own lowerings still apply
        &mutable_defaults_pass,
        // per-iteration loop bindings: a closure made in a loop body is applied
        // to the loop's values through a wrapper (or, for a `def`, gets a
        // closure-rebinding decorator). the closure passes through as `Src`, so
        // every lowering inside it still composes. after reified generics, so
        // the `@generic` line stays above the rebind and receives the rebuilt
        // function
        &unique_loop_bindings_pass,
        // `Some(x)` → `Optional(x)`; a narrow identifier rename
        &some_ctor_pass,
        // `expr^` → guard hoisted before the enclosing statement + unwrapped value
        &propagate_pass,
        &none_chain_pass,
        // generics emits wide replacements covering whole type-params
        // headers; variance's narrow def-site deletion gets dropped by
        // first-wins dedup when generics fires (3.10), survives when
        // generics doesn't (3.12+ native PEP 695)
        &generics_pass,
        &variance_pass,
        // anon_named_tuple must run BEFORE tuple_types so its outer-region
        // edits win when isolation conflicts arise — but tuple_types is
        // already earlier in this list. The cleanup-loop in lib.rs catches
        // anon-NT spans generics polyfill leaked verbatim into class headers
        &anon_named_tuple_pass,
    ];
    ctx.walrus_regions = super::walrus_scope::WalrusRegions::collect(suite);
    for pass in type_aware {
        if config.is_stub && pass.runtime_only() {
            continue;
        }
        pass.run(suite, &semantic_model, &mut ctx);
        authorship.finished(
            Author {
                name: pass.name(),
                lowering: pass.lowering(),
                subsumes: pass.subsumes(),
            },
            &mut ctx,
        );
    }

    // collect import requests the inner passes raised at the end of their run
    if typeof_inner.ever_changed() {
        ctx.required_imports
            .push(written.import_from("ty_extensions", &["TypeOf"]));
    }
    // symbolic folds that produced a `Literal[..]` or an `Any` (`dynamic + 1`) need the import
    ctx.required_imports.extend(symbolic_imports);
    // typed lambdas are removed as source deletions so the statement around
    // them is never re-rendered (see `typed_lambda`); collect them here
    ctx.text_edits.extend(typed_lambda_inner.take_edits());
    authorship.finished(Author::driver(typed_lambda_pass.name(), None), &mut ctx);
    if let Some(import) = sentinel_inner.import() {
        ctx.required_imports.push(import);
    }

    // collapse the padding `blank` left behind. these are ordinary edits, so a
    // statement an AST pass re-rendered (which never had the marker in its
    // AST) and a wider template edit (which materializes them inside its `Src`
    // spans) both come out clean; only a wider *plain* text edit keeps the
    // padding, which is valid Python either way
    for range in &blanked.ranges {
        // a marker rewritten to `LiteralString` has its whole range replaced
        // below; emitting the keyword collapse too would leave two plain text
        // edits racing for the same start offset
        if literal_string_rewrites.covers(*range) {
            continue;
        }
        ctx.text_edits
            .push((*range, use_site_variance::collapsed_to(source_ref, *range)));
    }
    authorship.finished(
        Author::driver("keyword blanking", Some(Lowering::KeywordPadding)),
        &mut ctx,
    );
    for (range, replacement) in literal_string_rewrites.edits() {
        ctx.text_edits.push((range, replacement));
    }
    authorship.finished(
        Author::driver("literal string", Some(Lowering::LiteralString)),
        &mut ctx,
    );
    if literal_string_rewrites.needs_import {
        ctx.required_imports
            .push(written.import_from("typing", &["LiteralString"]));
    }

    // the last thing written into the tree: a soundness check made in a statement an
    // `AstPass` rewrote, which the re-render reads rather than the edit list. it happens
    // here, ahead of the runtime block below, because the two rewrites that answer for
    // what a program reads back read the finished tree and can ask for a helper of their
    // own
    // one statement's checks go in together, in the order the passes made them: the test an
    // operator dunder makes of its operand runs ahead of the soundness checks of its parameters
    let mut rerendered_checks: Vec<(usize, Vec<super::soundness::RerenderedCheck>)> = Vec::new();
    for (idx, checks) in std::mem::take(&mut ctx.rerendered_checks) {
        match rerendered_checks.iter_mut().find(|(at, _)| *at == idx) {
            Some((_, existing)) => existing.extend(checks),
            None => rerendered_checks.push((idx, checks)),
        }
    }
    for (idx, checks) in rerendered_checks {
        if let Some(stmt) = module.body.get_mut(idx)
            && let Err(error) = super::soundness::place_in_rerendered(stmt, checks)
        {
            ctx.errors.push(error);
        }
    }

    // which t-string fields a pass replaced in the syntax tree, read before the `=` field
    // rewrite below moves any of them: the tree still holds one field per field the
    // author wrote, which is what matches the two up
    let fields_replaced_in_tree =
        template_expression::replaced_in_tree(&module, &parsed_body, &ctx.changed);

    // every edit that puts something other than what it covers at the span it covers —
    // which is to say, every lowering that actually lowered something. the two rewrites
    // below read this to decide which replacement fields report a text that is no longer
    // the author's
    //
    // an edit that writes back what it covers is left out. the keyword blanking makes a
    // plain one for every marker it collapses, and a type test against `None` on an
    // optional makes a template one — `a is not None` is the python spelling of
    // `a is None?`'s negation and of what the author wrote. acting on either would print
    // the same text out of a longer f-string, which is how a `.py` file's
    // `f"{(a if a is not None else b)=}"` stopped surviving a round trip
    let rewriting: Vec<TextRange> = ctx
        .text_edits
        .iter()
        .filter(|(range, replacement)| {
            source_ref.get(usize::from(range.start())..usize::from(range.end()))
                != Some(replacement.as_str())
        })
        .map(|(range, _)| *range)
        .chain(
            ctx.template_edits
                .iter()
                .filter(|(range, frags)| rewrites_covered_source(*range, frags, source_ref))
                .map(|(range, _)| *range),
        )
        .chain(
            ctx.relocating_edits
                .iter()
                .filter(|(range, frags)| rewrites_covered_source(*range, frags, source_ref))
                .map(|(range, _)| *range),
        )
        .chain(
            ctx.statement_inserts
                .iter()
                .map(|(at, _)| TextRange::empty(*at)),
        )
        .collect();
    // a t-string hands a reader the source text of every one of its fields, not only a
    // `=` one, so a field any lowering reached has to report what the author wrote. which
    // templates those are is known only now, from the finished edit list, for the same
    // reason the `=` fields above are
    let template_wraps = template_expression::claim(
        source_ref,
        &comments,
        suite,
        &rewriting,
        &fields_replaced_in_tree,
        config.min_version >= ruff_python_ast::PythonVersion::PY314,
    );

    // a synthesized annotation may name a class from a module the source never imports as it
    // runs — one it imports only for a checker, to keep out of an import cycle. the annotation
    // is a string, so nothing evaluates it but `typing.get_type_hints`. where imports are
    // deferred, the module is imported with the others, and runs only when that asks, after
    // every module is initialized. where they are not, an import would run it as this module
    // starts, so it is imported for a checker alone, and `get_type_hints` cannot resolve it
    let modules = std::mem::take(&mut ctx.type_only_imports);
    if !modules.is_empty() {
        let imports = modules.iter().map(|module| format!("import {module}"));
        if config.lazy_imports || config.is_stub {
            for module in &modules {
                written.record_import(module);
            }
            ctx.required_imports.extend(imports);
        } else {
            let mut block = format!(
                "{}\nif {}:",
                written.import_from("typing", &["TYPE_CHECKING"]),
                written.imported("typing", "TYPE_CHECKING")
            );
            for import in imports {
                block.push_str("\n    ");
                block.push_str(&import);
            }
            ctx.required_imports.push(block);
        }
    }

    // every pass that writes a call has asked for the site it passes by now. the constants
    // are definitions, so they follow the imports, `CallSite`'s among them
    match call_sites.declarations(site_origin, source_ref, config.is_stub) {
        Ok(Some(constants)) => {
            ctx.required_imports
                .push(call_site::CALL_SITE_IMPORT.to_owned());
            ctx.required_imports.push(constants);
        }
        Ok(None) => {}
        Err(error) => ctx.errors.push(error),
    }
    ctx.required_imports.sort();
    ctx.required_imports.dedup();
    let (imports, definitions) = merge_from_imports(std::mem::take(&mut ctx.required_imports));
    ctx.required_imports = imports;
    // the runtime goes after the imports and ahead of everything else: it needs
    // nothing from the module, and a synthesized class may name one of its
    // helpers where it is evaluated at once — `Optional` in the annotation of a
    // `NamedTuple` field. never sorted: set-up code follows its definition
    if template_wraps
        .iter()
        .any(template_expression::Wrap::rebuilds)
    {
        ctx.runtime.insert(crate::runtime::TEMPLATE_TEXT);
    }
    let templates = ctx
        .template_edits
        .iter_mut()
        .chain(ctx.relocating_edits.iter_mut())
        .map(|(range, fragments)| (*range, fragments))
        .chain(
            ctx.statement_inserts
                .iter_mut()
                .map(|(at, fragments)| (TextRange::empty(*at), fragments)),
        );
    let spelling_reads = spell_strings(&ctx.fstring_fields, templates);
    ctx.runtime.extend(spelling_reads);
    ctx.runtime.extend(spelling_helpers.take());
    ctx.required_imports.extend(
        spelling_modules
            .take()
            .iter()
            .map(|module| written.import_module(module)),
    );
    let told_classes = told_classes.take();
    // the module that holds its helpers itself holds what they read, if they read it. one that
    // imports them leaves that to the file it imports them from
    let tells_here = config.class_variance
        && !told_classes.is_empty()
        && (config.told_in_module
            || (config.runtime_module.is_none()
                && crate::runtime::reads_what_is_told(ctx.runtime.iter().copied())));
    if tells_here {
        ctx.runtime.insert(crate::runtime::TOLD);
    }
    let told_statement = tells_here.then(|| crate::runtime::told_statement(told_classes.values()));
    if config.class_variance {
        told.borrow_mut().extend(told_classes);
    }
    // who rewrote each statement, read before the list is put in order
    let rewritten_by = authorship.rewriters(&ctx.changed);
    ctx.changed.sort_unstable();
    ctx.changed.dedup();

    if ctx.changed.is_empty()
        && ctx.required_imports.is_empty()
        && ctx.runtime.is_empty()
        && definitions.is_empty()
        && told_statement.is_none()
        && ctx.hoisted.is_empty()
        && ctx.text_edits.is_empty()
        && ctx.template_edits.is_empty()
        && ctx.statement_inserts.is_empty()
        && ctx.epilogue.is_empty()
    {
        let (cow, columns) = stripped_with_columns(&blanked, source);
        let table = crate::source_map::line_table(cow.as_ref(), &[]);
        return PhaseZero {
            output: cow,
            errors: ctx.errors,
            line_map: table,
            columns,
            functions: vec![FunctionRecord::Helper],
            imports_typing_extensions: false,
        };
    }

    // splice changed statements back into the source string. process highest
    // index first so byte offsets in unmodified prefixes stay valid through
    // the loop. hoisted statements are emitted as text just before the
    // splice for their target idx
    let mut hoisted_by_idx: std::collections::BTreeMap<usize, Vec<Stmt>> =
        std::collections::BTreeMap::new();
    for (idx, stmt) in std::mem::take(&mut ctx.hoisted) {
        hoisted_by_idx.entry(idx).or_default().push(stmt);
    }

    // an f-string `=` field prints the source text between its braces, so a field whose
    // expression a pass replaced in the syntax tree would print that replacement rather
    // than what the author wrote. the field is taken apart here, once the tree is the one
    // the re-render will read, and the fields it claimed are kept so the edit-driven half
    // below leaves them alone
    let (debug_fields_claimed, debug_field_errors) =
        debug_field::rewrite_changed(&mut module, &parsed_body, &ctx.changed);
    ctx.errors.extend(debug_field_errors);

    let mut edited: Vec<TextRange> = ctx
        .text_edits
        .iter()
        .map(|(range, _)| *range)
        .chain(ctx.template_edits.iter().map(|(range, _)| *range))
        .chain(ctx.relocating_edits.iter().map(|(range, _)| *range))
        .chain(
            ctx.statement_inserts
                .iter()
                .map(|(at, _)| TextRange::empty(*at)),
        )
        .collect();
    // the other half of the `=` field rewrite: a field whose expression one of the edits
    // above rewrites is taken apart over the whole field, so the author's own text is
    // printed beside the value rather than in place of it. it comes last because it is
    // the finished edit list that says which fields those are
    let (debug_field_edits, debug_field_errors) =
        debug_field::claim_lowered(suite, &rewriting, &debug_fields_claimed);
    ctx.errors.extend(debug_field_errors);
    edited.extend(debug_field_edits.iter().map(|(range, _)| *range));
    ctx.template_edits.extend(debug_field_edits);
    authorship.finished(Author::driver("`=` field rewrite", None), &mut ctx);

    if !template_wraps.is_empty() {
        // a template in a statement the driver re-renders is rebuilt in the tree, which is
        // what that re-render reads. everywhere else the literal stays in the source and
        // the rebuild is an edit over it, so a lowering inside a field still applies
        let rerendered_spans: Vec<TextRange> = ctx
            .changed
            .iter()
            .filter_map(|&idx| original_ranges.get(idx))
            .map(|&(start, end)| {
                TextRange::new(
                    TextSize::try_from(start).unwrap_or_default(),
                    TextSize::try_from(end).unwrap_or_default(),
                )
            })
            .collect();
        // a string tag's literal stays in the source: its call is written there, as an edit
        let (in_tree, in_source): (Vec<_>, Vec<_>) = template_wraps.into_iter().partition(|wrap| {
            !wrap.tagged
                && rerendered_spans
                    .iter()
                    .any(|span| span.contains_range(wrap.range))
        });
        template_expression::rewrite_changed(&mut module, &ctx.changed, &in_tree);
        for wrap in in_source {
            let fragments = wrap.fragments();
            edited.push(wrap.range);
            ctx.template_edits.push((wrap.range, fragments));
        }
    }
    authorship.finished(Author::driver("t-string field rewrite", None), &mut ctx);

    let rerendering = super::rerender::Rerendering::new(source_ref, &tokens, &edited, &indentation);
    let mut rerendered: Vec<(TextRange, Vec<Fragment>)> = Vec::new();
    let mut rerendered_by: Vec<Vec<usize>> = Vec::new();
    for &idx in &ctx.changed {
        let (start, end) = original_ranges[idx];
        let range = TextRange::new(
            TextSize::try_from(start).unwrap_or_default(),
            TextSize::try_from(end).unwrap_or_default(),
        );
        let edits = rerendering.edits(&parsed_body[idx], &module.body[idx], range);
        let rewriters = rewritten_by.get(&idx).cloned().unwrap_or_default();
        rerendered_by.extend(std::iter::repeat_n(rewriters, edits.len()));
        rerendered.extend(edits);
    }

    let mut edits: Vec<(usize, usize, Replacement)> = Vec::new();
    for (idx, hoists) in std::mem::take(&mut hoisted_by_idx) {
        let (start, _) = original_ranges[idx];
        let line_indent = {
            let prefix = &source_ref[..start];
            let line_start = prefix.rfind('\n').map(|i| i + 1).unwrap_or(0);
            &source_ref[line_start..start]
        }
        .to_owned();
        // inserted ahead of the statement, whose source bytes (and every edit inside
        // them) stay where they are
        let mut block = String::new();
        for h in hoists {
            let rendered = render_stmt(&h).trim_end_matches('\n').to_owned();
            block.push_str(&rendered);
            block.push('\n');
            block.push_str(&line_indent);
        }
        edits.push((start, start, Replacement::generated(&block, start)));
    }
    // ruff-style first-wins dedup for sub-statement edits. sort by start; skip
    // any edit whose start is before the running cursor (overlaps a prior
    // edit) or which collides with a whole-statement splice. zero-width
    // insertions (start == end) at the cursor are allowed — they consume no
    // source bytes so multiple insertions + a deletion at the same position
    // can compose. a plain-text edit wins over anything nested inside it; a
    // template edit instead *materializes* nested edits within its `Src`
    // passthrough spans, so wide rewrites compose with inner lowerings
    // who wrote each edit, in the order they are chained below
    let withdrawn: std::collections::HashSet<usize> =
        ctx.withdrawn_text_edits.iter().copied().collect();
    let withdrawn_templates: std::collections::HashSet<usize> =
        ctx.withdrawn_template_edits.iter().copied().collect();
    let origins: Vec<Vec<usize>> = [
        (EditList::Text, ctx.text_edits.len()),
        (EditList::Template, ctx.template_edits.len()),
        (EditList::Statement, ctx.statement_inserts.len()),
        (EditList::Relocating, ctx.relocating_edits.len()),
    ]
    .into_iter()
    .flat_map(|(list, len)| (0..len).map(move |index| (list, index)))
    .filter(|&(list, index)| match list {
        EditList::Text => !withdrawn.contains(&index),
        EditList::Template => !withdrawn_templates.contains(&index),
        _ => true,
    })
    .map(|(list, index)| authorship.author_of(list, index).into_iter().collect())
    .chain(rerendered_by)
    .collect();
    let mut text_functions: HashMap<TextRange, Vec<TextFunction>> = HashMap::new();
    for function in std::mem::take(&mut ctx.text_functions) {
        text_functions
            .entry(function.range)
            .or_default()
            .push(function);
    }
    let sub_edits: Vec<(usize, usize, SubPatch)> = ctx
        .text_edits
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !withdrawn.contains(index))
        .map(|(_, (r, s))| {
            let function = text_functions
                .get(&r)
                .and_then(|functions| functions.iter().find(|function| function.text == s))
                .cloned();
            (
                usize::from(r.start()),
                usize::from(r.end()),
                SubPatch::Text(s, function),
            )
        })
        .chain(
            ctx.template_edits
                .into_iter()
                .enumerate()
                .filter(|(index, _)| !withdrawn_templates.contains(index))
                .map(|(_, (r, frags))| {
                    (
                        usize::from(r.start()),
                        usize::from(r.end()),
                        SubPatch::Template(frags),
                    )
                }),
        )
        .chain(ctx.statement_inserts.into_iter().map(|(at, frags)| {
            let at = usize::from(at);
            (at, at, SubPatch::Statement(frags))
        }))
        .chain(ctx.relocating_edits.into_iter().map(|(r, frags)| {
            (
                usize::from(r.start()),
                usize::from(r.end()),
                SubPatch::Relocating(frags),
            )
        }))
        .chain(rerendered.iter().map(|(r, frags)| {
            (
                usize::from(r.start()),
                usize::from(r.end()),
                SubPatch::Rerendered(frags.clone()),
            )
        }))
        .collect();
    let record_quote = |quoted: &str| quotes.record(quoted);
    let splice_env = SpliceEnv::new(&record_quote, &ctx.fstring_fields);
    let (spliced, lost) = splice(
        source_ref,
        sub_edits,
        origins,
        &authorship.authors,
        &splice_env,
    );
    edits.extend(spliced);
    ctx.errors.extend(lost);
    // the runtime is written once the splice is, since a forward reference no quote can hold
    // where it is written is known only as the splice writes it, and reads a helper
    if splice_env.reads_text.get() {
        ctx.runtime.insert(crate::runtime::TEXT);
    }
    if !ctx.runtime.is_empty() {
        let helpers = ctx.runtime.iter().copied();
        match config.runtime_module.as_deref() {
            Some(module) => ctx
                .required_imports
                .push(crate::runtime::import_line(module, helpers, written)),
            None => ctx
                .required_imports
                .extend(crate::runtime::inline(helpers, suite, written, written)),
        }
    }
    ctx.required_imports.extend(definitions);
    ctx.required_imports.extend(told_statement);
    // line table for the spliced body, built from the ascending edit list
    // before the descending application sort consumes it. generated lines from
    // the import prefix (top) have no source origin, and those of the epilogue
    // (bottom) the one each names
    let mut body_edits = edits.clone();
    body_edits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let body_table = crate::source_map::line_table(source_ref, &body_edits);
    let (_, body_columns) = crate::columns::edited(source_ref, &body_edits);

    // sort by start descending so prefix offsets stay valid through replace_range.
    // tie-break by end descending so wider edits (deletions) are applied before
    // zero-width insertions sharing the same start — otherwise the insertion's
    // text would land inside the deletion's range and be wiped on the next pass
    edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut out = source_ref.to_owned();
    for (start, end, repl) in edits {
        out.replace_range(start..end, repl.text());
    }
    // a builtin a lowering wrote where the module binds its name to something else is read
    // under a name of the lowering's own, bound here, ahead of everything that reads it
    let everything_written = std::iter::once(out.as_str())
        .chain(ctx.required_imports.iter().map(String::as_str))
        .chain(ctx.epilogue.iter().map(|line| line.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    let builtins = written.builtin_imports(&everything_written, config.min_version.minor);
    ctx.required_imports.splice(0..0, builtins);
    // a name the module already imports from the same place goes on its line rather than on
    // one of ours. done here and not against `required_imports` alone, because the statement
    // it joins is the module's own. a session's own imports have run already, so none of them
    // is rewritten
    let mut body_columns = body_columns;
    if !config.session && !ctx.required_imports.is_empty() {
        let before = out.clone();
        ctx.required_imports =
            merge_into_own_imports(&mut out, std::mem::take(&mut ctx.required_imports));
        if before != out {
            body_columns =
                crate::columns::compose(&crate::columns::equal_lines(&before, &out), &body_columns);
        }
    }
    // an entry may be multi-line (runtime helper defs), so the table prefix
    // counts the lines each entry emits, not the entries themselves
    let prefix_lines: usize = ctx
        .required_imports
        .iter()
        .map(|imp| crate::newline_count(imp) + 1)
        .sum();
    let mut preamble_end = 0usize;
    // lines of `out` the preamble is spliced *after*, which therefore keep their
    // own source mapping ahead of the preamble's `None`s
    let mut kept_before_preamble = 0usize;
    let mut columns = body_columns;
    if !ctx.required_imports.is_empty() {
        let mut prefix = String::new();
        for imp in &ctx.required_imports {
            prefix.push_str(imp);
            prefix.push('\n');
        }
        // a BOM, the module docstring and a `from __future__ import …` line all
        // have to stay first — the BOM is only a BOM at offset 0, a docstring
        // pushed down by the preamble stops being one (leaving the built
        // module's `__doc__` empty), and the future import is a syntax error
        // anywhere else. so splice required imports in after all three
        let at = preamble_offset(&out);
        kept_before_preamble = crate::newline_count(&out[..at]);
        preamble_end = at + prefix.len();
        // the preamble is the transpiler's own, the imports the lowering reads and what it
        // declares ahead of the module for itself — the runtime's definitions, the classes a type
        // expression is written as — so each function it defines is a helper. it goes in past a
        // BOM, partway into the first line
        let (inserted, preamble_columns) = crate::columns::edited(
            &out,
            &[(at, at, crate::functions::helper_definitions(&prefix, at))],
        );
        columns = crate::columns::compose(&preamble_columns, &columns);
        out = inserted;
    }
    let mut table: Vec<Option<u32>> = Vec::with_capacity(prefix_lines + body_table.len());
    let kept = kept_before_preamble.min(body_table.len());
    table.extend(body_table[..kept].iter().copied());
    table.extend(std::iter::repeat_n(None, prefix_lines));
    table.extend(body_table[kept..].iter().copied());
    if !ctx.epilogue.is_empty() {
        // an empty module has no lines for the epilogue to follow
        if out.is_empty() {
            columns.clear();
            table.clear();
        } else if !out.ends_with('\n') {
            out.push('\n');
        }
        for line in &ctx.epilogue {
            out.push_str(&line.text);
            out.push('\n');
        }
        columns.extend(ctx.epilogue.iter().map(|_| Vec::new()));
        table.extend(ctx.epilogue.iter().map(|line| {
            line.charged_to.map(|at| {
                u32::try_from(crate::newline_count(&source_ref[..usize::from(at)]))
                    .unwrap_or(u32::MAX)
            })
        }));
    }
    // normalise trailing newline. AST-mutation passes splice rendered
    // multi-line statements that may bring their own internal newlines;
    // EOF without `\n` after such a splice looks awkward. for pure
    // sub-statement text-edit changes we preserve the source's exact
    // end-of-file shape (matters for tests like `final a = 1` with no
    // trailing newline)
    let did_render_stmt = !ctx.changed.is_empty();
    let needs_trailing_nl = source_ref.ends_with('\n') || did_render_stmt;
    if needs_trailing_nl && !out.ends_with('\n') {
        out.push('\n');
    }
    // extension backing functions are lowered in place (so their bodies keep
    // their source ranges for sibling-pass composition); hoist them to the
    // module top now that lowering is done, so a member called before its
    // block's position still resolves
    // the columns move with their lines. a table and columns that disagree on how many lines
    // there are describe nothing the columns can be trusted for
    if columns.len() != table.len() {
        columns = vec![Vec::new(); table.len()];
    }
    let (out, lines) = extension::hoist_backing_functions(
        out,
        table.into_iter().zip(columns).collect::<Vec<_>>(),
        preamble_end,
        &ctx.extension_backing_functions,
    );
    let (table, columns) = lines.into_iter().unzip();
    PhaseZero {
        output: Cow::Owned(out),
        errors: ctx.errors,
        line_map: table,
        columns,
        functions: splice_env.functions.into_inner(),
        imports_typing_extensions: lowered_names.imports_typing_extensions(),
    }
}

/// `original` with its type markers collapsed away, as [`use_site_variance::Blanked::stripped`]
/// writes it, and its columns against `original`
fn stripped_with_columns<'s>(
    blanked: &use_site_variance::Blanked<'_>,
    original: &'s str,
) -> (Cow<'s, str>, Runs) {
    if blanked.ranges.is_empty() {
        return (Cow::Borrowed(original), crate::columns::identity(original));
    }
    let edits: Vec<(usize, usize, Replacement)> = blanked
        .ranges
        .iter()
        .map(|range| {
            let start = usize::from(range.start());
            (
                start,
                usize::from(range.end()),
                Replacement::generated(&use_site_variance::collapsed_to(original, *range), start),
            )
        })
        .collect();
    let (text, columns) = crate::columns::edited(original, &edits);
    debug_assert_eq!(
        text,
        blanked.stripped(original),
        "the columns describe the text"
    );
    (Cow::Owned(text), columns)
}

#[cfg(test)]
mod driver_tests {
    use super::*;
    use crate::Config;

    /// what [`splice`] reports lost of `edit`, made against `source`, once its first
    /// statement is rewritten by `rewrite` and re-emitted
    fn lost(source: &str, rewrite: impl FnOnce(&mut Stmt), edit: (TextRange, &str)) -> Vec<String> {
        let parsed = ruff_python_parser::parse_module(source).expect("the source parses");
        let tokens = parsed.tokens().clone();
        let module = parsed.into_syntax();
        let original = &module.body[0];
        let mut rewritten = original.clone();
        rewrite(&mut rewritten);
        let indentation = Indentation::default();
        let edited = [edit.0];
        let rerendered =
            super::super::rerender::Rerendering::new(source, &tokens, &edited, &indentation).edits(
                original,
                &rewritten,
                original.range(),
            );
        let mut sub_edits: Vec<(usize, usize, SubPatch)> = rerendered
            .into_iter()
            .map(|(range, frags)| {
                (
                    usize::from(range.start()),
                    usize::from(range.end()),
                    SubPatch::Rerendered(frags),
                )
            })
            .collect();
        sub_edits.push((
            usize::from(edit.0.start()),
            usize::from(edit.0.end()),
            SubPatch::Text(edit.1.to_owned(), None),
        ));
        let origins = vec![Vec::new(); sub_edits.len()];
        splice(
            source,
            sub_edits,
            origins,
            &[],
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        )
        .1
    }

    /// the call of `stmt`, an assignment of one
    fn assigned_call(stmt: &mut Stmt) -> &mut ruff_python_ast::ExprCall {
        let Stmt::Assign(assign) = stmt else {
            panic!("an assignment")
        };
        let Expr::Call(call) = assign.value.as_mut() else {
            panic!("a call")
        };
        call
    }

    /// a pass that rebuilds an argument prints it from the syntax tree, where `'s'` is
    /// spelled `"s"`. the edit a lowering made of `'s'` is in none of the source the
    /// statement passes through, and is refused — looking for its construct again in
    /// the output, which does not spell it the same way, would have let it go
    #[test]
    fn an_edit_in_a_construct_a_rewrite_respells_is_refused() {
        let source = "x = f('s')\n";
        let argument = TextRange::new(TextSize::new(6), TextSize::new(9));
        let errors = lost(
            source,
            |stmt| {
                let mut rebuilt = ruff_python_parser::parse_expression("\"s\"")
                    .expect("an expression")
                    .into_expr();
                super::super::rerender::forget_expr_ranges(&mut rebuilt);
                assigned_call(stmt).arguments.args[0] = rebuilt;
            },
            (argument, "S"),
        );
        assert_eq!(
            errors,
            [
                "transform conflict: an edit of `'s'` lands inside a node an AST pass rewrote and prints again, so the lowering would be lost"
            ]
        );
    }

    /// an insertion inside a node a pass rewrote lands only in source the node passes
    /// through. the callee is printed from the syntax tree, and the insertion made
    /// after the name it replaced has nowhere to go
    #[test]
    fn an_insertion_with_no_source_to_land_in_is_refused() {
        let source = "x = f(a)\n";
        let errors = lost(
            source,
            |stmt| {
                let mut callee = ruff_python_parser::parse_expression("g")
                    .expect("an expression")
                    .into_expr();
                super::super::rerender::forget_expr_ranges(&mut callee);
                *assigned_call(stmt).func = callee;
            },
            (TextRange::empty(TextSize::new(5)), "_inserted"),
        );
        assert_eq!(
            errors,
            [
                "transform conflict: text inserted at byte 5 lands inside a node an AST pass rewrote and prints again, so the lowering would be lost"
            ]
        );
    }

    /// an edit inside a node the rewritten statement kept is passed through with it
    #[test]
    fn an_edit_in_source_a_rewrite_passes_through_is_applied() {
        let source = "x = f(a)\n";
        let errors = lost(
            source,
            |stmt| {
                let mut callee = ruff_python_parser::parse_expression("g")
                    .expect("an expression")
                    .into_expr();
                super::super::rerender::forget_expr_ranges(&mut callee);
                *assigned_call(stmt).func = callee;
            },
            (TextRange::new(TextSize::new(6), TextSize::new(7)), "b"),
        );
        assert_eq!(errors, Vec::<String>::new());
    }

    /// what [`splice`] reports lost of an edit by `inserter` of `", /"` after `b` in
    /// `def f(a, b): ...`, once a template by `writer` spells `a, b)` itself
    fn lost_in_a_written_parameter_list(writer: Author, inserter: Author) -> Vec<String> {
        let source = "def f(a, b): ...\n";
        let parameters = TextRange::new(TextSize::new(6), TextSize::new(11));
        let sub_edits = vec![
            (
                6,
                11,
                SubPatch::Template(vec![Fragment::Lit("a, b)".to_owned())]),
            ),
            (10, 10, SubPatch::Text(", /".to_owned(), None)),
        ];
        assert_eq!(&source[parameters.to_std_range()], "a, b)");
        splice(
            source,
            sub_edits,
            vec![vec![0], vec![1]],
            &[writer, inserter],
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        )
        .1
    }

    fn author(lowering: Option<Lowering>, subsumes: &'static [Lowering]) -> Author {
        Author {
            name: "Pass",
            lowering,
            subsumes,
        }
    }

    /// a template that writes a construct itself prints none of the source an edit
    /// inside it was made against, so the edit is refused — whether or not the text the
    /// template writes happens to agree with it
    #[test]
    fn an_insertion_inside_a_construct_a_template_writes_is_refused() {
        let errors = lost_in_a_written_parameter_list(
            author(None, &[]),
            author(Some(Lowering::RepeatedUnderscore), &[]),
        );
        assert_eq!(
            errors,
            [
                "transform conflict: text inserted at byte 10 by `Pass` lands inside a construct `Pass` writes itself, so the lowering would be lost"
            ]
        );
    }

    /// a pass that says it writes a lowering's constructs itself takes that lowering's
    /// edits inside its own
    #[test]
    fn a_lowering_the_template_writes_itself_is_accounted_for() {
        let errors = lost_in_a_written_parameter_list(
            author(None, &[Lowering::RepeatedUnderscore]),
            author(Some(Lowering::RepeatedUnderscore), &[]),
        );
        assert_eq!(errors, Vec::<String>::new());
    }

    /// a template that passes through two runs of `abcdef`, leaving out `cd`, applies only
    /// the edits that land in one of them. an edit of `bcde` lands in neither, and is
    /// refused even though the pass that wrote it wrote the template too: passing source
    /// through is no promise to write what an edit inside it makes of that source
    #[test]
    fn an_edit_of_its_own_a_template_leaves_out_is_refused() {
        let source = "abcdef";
        let sub_edits = vec![
            (
                0,
                6,
                SubPatch::Template(vec![
                    Fragment::Src(TextRange::new(TextSize::new(0), TextSize::new(2))),
                    Fragment::Src(TextRange::new(TextSize::new(4), TextSize::new(6))),
                ]),
            ),
            (1, 5, SubPatch::Text("X".to_owned(), None)),
        ];
        let errors = splice(
            source,
            sub_edits,
            vec![vec![0], vec![0]],
            &[author(Some(Lowering::RepeatedUnderscore), &[])],
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        )
        .1;
        assert_eq!(
            errors,
            [
                "transform conflict: an edit of `bcde` by `Pass` lands inside a construct `Pass` writes itself, so the lowering would be lost"
            ]
        );
    }

    /// an edit that writes a construct itself may write some of it elsewhere, so it is asked to
    /// account for an edit inside it even when it was left out, and the edit that was printed
    /// over both writes the lowering of each
    #[test]
    fn an_edit_inside_a_lost_edit_that_writes_itself_is_refused() {
        let source = "abcdef";
        let lost = |inner_subsumes: &'static [Lowering]| {
            let sub_edits = vec![
                (0, 6, SubPatch::Text("x".to_owned(), None)),
                (1, 5, SubPatch::Text("Name".to_owned(), None)),
                (2, 4, SubPatch::Text("Y".to_owned(), None)),
            ];
            let authors = [
                author(None, &[Lowering::AnonNamedTuple, Lowering::ClassSubscript]),
                author(Some(Lowering::AnonNamedTuple), inner_subsumes),
                author(Some(Lowering::ClassSubscript), &[]),
            ];
            splice(
                source,
                sub_edits,
                vec![vec![0], vec![1], vec![2]],
                &authors,
                &SpliceEnv::new(&|_| {}, &FStringFields::default()),
            )
            .1
        };
        assert_eq!(
            lost(&[]),
            [
                "transform conflict: an edit of `cd` by `Pass` lands inside a construct `Pass` writes itself, so the lowering would be lost"
            ]
        );
        assert_eq!(lost(&[Lowering::ClassSubscript]), Vec::<String>::new());
    }

    /// a pass that passes most of a construct through may still write some of what is inside
    /// it, which it accounts for whether or not its own edit was printed
    #[test]
    fn an_edit_a_lost_wrapper_writes_itself_is_accounted_for() {
        let wrapper = SubPatch::Template(vec![
            Fragment::Lit("(".to_owned()),
            Fragment::Src(TextRange::new(TextSize::new(1), TextSize::new(5))),
            Fragment::Lit(")".to_owned()),
        ]);
        let sub_edits = vec![
            (0, 6, SubPatch::Text("x".to_owned(), None)),
            (1, 5, wrapper),
            (2, 4, SubPatch::Text("Y".to_owned(), None)),
        ];
        let authors = [
            author(None, &[Lowering::KwSubscript]),
            author(Some(Lowering::KwSubscript), &[Lowering::LiteralString]),
            author(Some(Lowering::LiteralString), &[]),
        ];
        let errors = splice(
            "abcdef",
            sub_edits,
            vec![vec![0], vec![1], vec![2]],
            &authors,
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        )
        .1;
        assert_eq!(errors, Vec::<String>::new());
    }

    /// what accounts for an edit inside a lost edit is no account of the lost edit itself
    #[test]
    fn a_lost_edit_that_accounts_for_another_is_still_refused() {
        let source = "abcdef";
        let sub_edits = vec![
            (0, 6, SubPatch::Text("x".to_owned(), None)),
            (1, 5, SubPatch::Text(String::new(), None)),
            (2, 4, SubPatch::Text("Y".to_owned(), None)),
        ];
        let authors = [
            author(None, &[Lowering::ClassSubscript]),
            author(Some(Lowering::Modifiers), &[]),
            author(Some(Lowering::ClassSubscript), &[]),
        ];
        let errors = splice(
            source,
            sub_edits,
            vec![vec![0], vec![1], vec![2]],
            &authors,
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        )
        .1;
        assert_eq!(
            errors,
            [
                "transform conflict: an edit of `bcde` by `Pass` lands inside a construct `Pass` writes itself, so the lowering would be lost"
            ]
        );
    }

    /// an edit that passes the source inside it through writes nothing in its place, so one
    /// left out is not what an edit inside it was left out for: that is the edit that was
    /// printed over both, which here writes their lowering itself
    #[test]
    fn an_edit_inside_a_lost_edit_is_left_out_for_what_was_printed() {
        let source = "abcdef";
        let sub_edits = vec![
            (
                0,
                6,
                SubPatch::Template(vec![Fragment::Lit("x".to_owned())]),
            ),
            (
                1,
                5,
                SubPatch::Template(vec![
                    Fragment::Lit("(".to_owned()),
                    Fragment::Src(TextRange::new(TextSize::new(1), TextSize::new(5))),
                    Fragment::Lit(")".to_owned()),
                ]),
            ),
            (2, 4, SubPatch::Text("Y".to_owned(), None)),
        ];
        let authors = [
            author(None, &[Lowering::RepeatedUnderscore]),
            author(Some(Lowering::RepeatedUnderscore), &[]),
        ];
        let errors = splice(
            source,
            sub_edits,
            vec![vec![0], vec![1], vec![1]],
            &authors,
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        )
        .1;
        assert_eq!(errors, Vec::<String>::new());
    }

    /// what a deletion covers is not printed at all, so nothing inside it is lost
    #[test]
    fn a_deletion_takes_the_edits_inside_it() {
        let source = "x: int? = 1\n";
        let sub_edits = vec![
            (1, 7, SubPatch::Text(String::new(), None)),
            (6, 7, SubPatch::Text(" | None".to_owned(), None)),
        ];
        let authors = [author(None, &[]), author(Some(Lowering::OptionalType), &[])];
        let errors = splice(
            source,
            sub_edits,
            vec![vec![0], vec![1]],
            &authors,
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        )
        .1;
        assert_eq!(errors, Vec::<String>::new());
    }

    #[test]
    fn double_coalesce_spliced() {
        let src = "x = None\na = x ?? x ?? \"fallback\"\n";
        let out = run_against_source(
            src,
            repeated_underscore::WrittenNames::new(src),
            &WrittenQuotes::default(),
            &Config::test_default(),
            SemanticSource::Fresh(ruff_python_ast::PythonVersion::latest_ty()),
            &RefCell::new(BTreeMap::new()),
            &call_site::SiteOrigin {
                by_source: src,
                file: "input.by".to_owned(),
                working_columns: None,
            },
        )
        .output;
        assert!(!out.contains("??"), "still has ??: {out}");
    }

    /// a docstring is only a docstring while it is the module's first statement,
    /// so anything generated ahead of one empties the built module's `__doc__`
    #[test]
    fn generated_lines_follow_the_module_docstring() {
        let src = "\"\"\"a module docstring.\"\"\"\n\nlet LIMIT = 10\n";
        let out = crate::transpile(src, &Config::test_default()).unwrap();
        assert!(
            out.starts_with("\"\"\"a module docstring.\"\"\"\n"),
            "got:\n{out}"
        );
        assert!(out.contains("from typing import Final"), "got:\n{out}");
    }

    #[test]
    fn generated_lines_follow_a_future_import_under_the_docstring() {
        let src = "\"\"\"doc.\"\"\"\nfrom __future__ import annotations\n\nlet LIMIT = 10\n";
        let out = crate::transpile(src, &Config::test_default()).unwrap();
        assert!(
            out.starts_with("\"\"\"doc.\"\"\"\nfrom __future__ import annotations\n"),
            "got:\n{out}"
        );
    }

    /// a zero-width insertion exactly at a `Src` span's end must be emitted
    /// when the following fragment is literal text — nothing else can emit it,
    /// so deferring it (the rule for adjacent passthroughs) would lose it
    #[test]
    fn end_boundary_insertion_emitted_before_literal() {
        use ruff_text_size::TextSize;
        let source = "[1]";
        let all = vec![(3usize, 3usize, SubPatch::Text(")".to_owned(), None))];
        let frags = vec![
            Fragment::Src(TextRange::new(TextSize::from(0u32), TextSize::from(3u32))),
            Fragment::Lit("Y".to_owned()),
        ];
        let mut out = Replacement::default();
        materialize_fragments(
            &mut out,
            &frags,
            source,
            &all,
            &[0],
            0,
            &mut [false],
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        );
        assert_eq!(out.text(), "[1])Y");
    }

    /// between two adjacent `Src` spans the shared boundary insertion is
    /// emitted only by the second (at its start), never twice
    #[test]
    fn shared_boundary_insertion_emitted_once() {
        use ruff_text_size::TextSize;
        let source = "[1]W";
        let all = vec![(3usize, 3usize, SubPatch::Text(")".to_owned(), None))];
        let frags = vec![
            Fragment::Src(TextRange::new(TextSize::from(0u32), TextSize::from(3u32))),
            Fragment::Src(TextRange::new(TextSize::from(3u32), TextSize::from(4u32))),
        ];
        let mut out = Replacement::default();
        materialize_fragments(
            &mut out,
            &frags,
            source,
            &all,
            &[0],
            0,
            &mut [false],
            &SpliceEnv::new(&|_| {}, &FStringFields::default()),
        );
        assert_eq!(out.text(), "[1])W");
    }
}

/// a pass that declares it writes another lowering itself
/// ([`TypeAwarePass::subsumes`]) is trusted to: the edits that lowering makes inside
/// one of the pass's own are left out of the output without an error. a declaration
/// the pass does not live up to drops the lowering in silence, so each one is shown
/// here written, by a construct of the declaring pass with the lowered construct
/// inside it, unless [`SHOWN_ELSEWHERE`](subsumed_lowerings::SHOWN_ELSEWHERE) says where
/// it is shown. a declaration with neither fails
/// `every_declared_lowering_is_shown_written`
#[cfg(test)]
mod subsumed_lowerings {
    use std::collections::HashMap;
    use std::fmt::Write as _;

    use ruff_python_ast::comparable::ComparableExpr;
    use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
    use ruff_python_ast::{Expr, Parameter, PythonVersion, Stmt, TypeParam};
    use ruff_python_parser::{parse_expression, parse_module};

    use super::{DECLARED_SUBSUMPTIONS, Lowering};
    use crate::{Config, transpile};

    /// the declared pairs shown written somewhere other than a case here, by the declaring
    /// pass's name: the test of the pass's own that shows it, or why it holds
    const SHOWN_ELSEWHERE: &[(&str, Lowering, &str)] = &[
        (
            "CallableSyntaxPass",
            Lowering::ClassSubscript,
            "a_class_subscript_inside_a_type_the_callable_lowering_writes_goes_through_the_helper",
        ),
        (
            "AnonNamedTuplePass",
            Lowering::ClassSubscript,
            "a_class_subscript_in_a_type_declared_as_a_class_is_quoted",
        ),
        (
            "TypedDictLiteralPass",
            Lowering::ClassSubscript,
            "a_class_subscript_in_a_type_declared_as_a_class_is_quoted",
        ),
        (
            "ProtocolTypePass",
            Lowering::ClassSubscript,
            "a_class_subscript_in_a_type_declared_as_a_class_is_quoted",
        ),
        (
            "CallableSyntaxPass",
            Lowering::RuntimeVariance,
            "a_type_written_in_a_callable_keeps_what_it_tells",
        ),
        (
            "GenericPolyfillPass",
            Lowering::RuntimeVariance,
            "every_place_a_type_is_written_transpiles",
        ),
        (
            "GenericPolyfillPass",
            Lowering::ClassSubscript,
            "a_class_subscript_inside_a_polyfilled_alias_goes_through_the_helper",
        ),
        (
            "GenericPolyfillPass",
            Lowering::MatchType,
            "polyfilled_match_type_lowers_to_object",
        ),
        (
            "GenericPolyfillPass",
            Lowering::SymbolicTypeOp,
            "arithmetic_type_alias_is_folded_too",
        ),
        (
            "GenericPolyfillPass",
            Lowering::TemplateType,
            "a_type_alias_hole_folds",
        ),
        (
            "GenericPolyfillPass",
            Lowering::Modifiers,
            "private_match_type_takes_the_underscore_name",
        ),
        (
            "GenericPolyfillPass",
            Lowering::VisibilityRename,
            "private_match_type_takes_the_underscore_name",
        ),
        (
            "GenericPolyfillPass",
            Lowering::TypeParameterName,
            "every_type_in_a_polyfilled_generic_is_written_lowered_at_any_depth",
        ),
        (
            "MatchTypePass",
            Lowering::TypeParameterName,
            "polyfilled_match_type_lowers_to_object",
        ),
        (
            "MatchTypePass",
            Lowering::VisibilityRename,
            "a_match_type_writes_none_of_its_cases",
        ),
        (
            "ModifiersPass",
            Lowering::StatementExpression,
            "a_declaration_takes_a_suite_bearing_value",
        ),
        (
            "ExtensionBlockPass",
            Lowering::Modifiers,
            "static_and_class_members_bind_the_class_object",
        ),
        (
            "ExtensionBlockPass",
            Lowering::ContextParams,
            "a_context_parameter_of_an_extension_member_is_filled",
        ),
        (
            "ExtensionBlockPass",
            Lowering::GenericPolyfill,
            "conditional_extension_keeps_bounds_in_marker",
        ),
        (
            "ExtensionBlockPass",
            Lowering::RepeatedUnderscore,
            "a_repeated_underscore_in_a_member_is_numbered",
        ),
        (
            "DecoratorKeyword",
            Lowering::LocalOnce,
            "a_parameter_modifier_leaves_the_overloads_as_they_were",
        ),
        (
            "DecoratorKeyword",
            Lowering::ContextParams,
            "a_parameter_modifier_leaves_the_overloads_as_they_were",
        ),
        (
            "MatchTypePass",
            Lowering::StarredIndex,
            "polyfilled_match_type_lowers_to_object",
        ),
        (
            "MatchTypePass",
            Lowering::Unpack,
            "polyfilled_match_type_lowers_to_object",
        ),
        (
            "VisibilityRenamePass",
            Lowering::Modifiers,
            "private_type_alias_polyfilled",
        ),
        ("PropertiesPass", Lowering::Modifiers, "stored_var_property"),
        (
            "SymbolicTypeOp",
            Lowering::LiteralType,
            "plain_int_addition",
        ),
        (
            "SymbolicTypeOp",
            Lowering::DynamicKeyword,
            "dynamic_operand_folds_to_any",
        ),
        ("SymbolicTypeOp", Lowering::Typeof, "typeof_operand"),
        (
            "SymbolicTypeOp",
            Lowering::Callable,
            "by construction: a fold writes the type ty computed and none of its operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::OptionalType,
            "by construction: a fold writes the type ty computed and none of its operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::JustFloat,
            "by construction: a fold writes the type ty computed and none of its operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::FloatConst,
            "by construction: a fold writes the type ty computed and none of its operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::KwSubscript,
            "a_fold_writes_none_of_its_operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::LiteralString,
            "a_fold_writes_none_of_its_operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::TemplateType,
            "a_fold_writes_none_of_its_operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::TupleLiteralType,
            "a_fold_writes_none_of_its_operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::TypedDictLiteral,
            "a_fold_writes_none_of_its_operands",
        ),
        (
            "SymbolicTypeOp",
            Lowering::TypeParameterName,
            "a_type_parameter_is_renamed_inside_a_fold",
        ),
        (
            "SymbolicTypeOp",
            Lowering::VisibilityRename,
            "a_fold_writes_none_of_its_operands",
        ),
        (
            "ParametricIsPass",
            Lowering::TypeIs,
            "a_predicate_tested_against_is_no_test",
        ),
        (
            "ParametricIsPass",
            Lowering::LiteralType,
            "protocol_int_literal_argument",
        ),
        (
            "ParametricIsPass",
            Lowering::OptionalType,
            "an_optional_target_tests_for_none_too",
        ),
        (
            "TemplateTypePass",
            Lowering::AnonNamedTuple,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TemplateTypePass",
            Lowering::KwSubscript,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TemplateTypePass",
            Lowering::Callable,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TemplateTypePass",
            Lowering::ClassSubscript,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TemplateTypePass",
            Lowering::VisibilityRename,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TemplateTypePass",
            Lowering::TypeParameterName,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TemplateTypePass",
            Lowering::OptionalType,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TemplateTypePass",
            Lowering::ProtocolType,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TemplateTypePass",
            Lowering::Typeof,
            "a_hole_is_written_as_no_type",
        ),
        (
            "TypedDictLiteralPass",
            Lowering::LiteralString,
            "by construction: a dict literal type's values are not read as type expressions, so \
             no `literal` modifier is parsed in one, and the class body prints its fields through \
             the same lowerer as the other synthesized types",
        ),
        // the runtime-union lowering runs only below 3.10, where the cases above never go
        (
            "CallableSyntaxPass",
            Lowering::RuntimeUnion,
            "a_cast_target_and_a_typevar_bound_are_spelled_out_below_310",
        ),
    ];

    /// `source`, which puts a construct of the pass named `pass` around one of each of
    /// `lowerings`, transpiles to python holding each of `written` and none of `unwritten`
    struct Case {
        pass: &'static str,
        lowerings: Vec<Lowering>,
        source: String,
        written: Vec<String>,
        unwritten: Vec<String>,
    }

    fn case(
        pass: &'static str,
        lowerings: &[Lowering],
        source: &str,
        written: &[&str],
        unwritten: &[&str],
    ) -> Case {
        Case {
            pass,
            lowerings: lowerings.to_vec(),
            source: source.to_owned(),
            written: written.iter().map(|text| (*text).to_owned()).collect(),
            unwritten: unwritten.iter().map(|text| (*text).to_owned()).collect(),
        }
    }

    /// a type each lowering writes, as basedpython and as python spell it, with the part of it
    /// that is no python
    const TYPES: &[(Lowering, &str, &str, Option<&str>)] = &[
        (Lowering::LiteralType, "1", "Literal[1]", None),
        (Lowering::JustFloat, "float", "JustFloat", None),
        (Lowering::DynamicKeyword, "dynamic", "Any", Some("dynamic")),
        (Lowering::FloatConst, "1.5", "float", Some("1.5")),
        (Lowering::OptionalType, "int?", "int | None", Some("int?")),
        (
            Lowering::Callable,
            "(int) -> str",
            "Callable[[int], str]",
            Some("(int) ->"),
        ),
        (Lowering::Typeof, "typeof y", "TypeOf[y]", Some("typeof")),
        (
            Lowering::SymbolicTypeOp,
            "1 + 1",
            "Literal[2]",
            Some("1 + 1"),
        ),
        (
            Lowering::LiteralString,
            "literal str",
            "LiteralString",
            Some("literal "),
        ),
        (
            Lowering::TemplateType,
            "f\"a{1}\"",
            "Literal[\"a1\"]",
            Some("f\""),
        ),
        (
            Lowering::TypeIs,
            "(y is int)",
            "TypeIs[int]",
            Some("y is int"),
        ),
        (
            Lowering::KwSubscript,
            "Keyworded[T=1]",
            "Keyworded[Literal[1]]",
            Some("T=1"),
        ),
        (
            Lowering::TupleLiteralType,
            "(int, \"a\")",
            "tuple[int, Literal[\"a\"]]",
            Some("(int, \"a\")"),
        ),
        (
            Lowering::Unpack,
            "Pack[*(int, A)]",
            "Pack[Unpack[tuple[int, A]]]",
            Some("[*"),
        ),
        (Lowering::VisibilityRename, "Hidden", "_Hidden", None),
        (Lowering::TopStar, "list[*]", "Top[list[Any]]", Some("[*]")),
        // a parameter of the generic class the type stands in, as it is written below 3.12
        (Lowering::TypeParameterName, "X", "_X", None),
    ];

    /// a type expression of each of `lowerings`, as `wrap` puts it inside a construct of
    /// `pass`, is printed lowered where `show` says the construct puts it
    fn leaves(
        pass: &'static str,
        lowerings: &[Lowering],
        wrap: impl Fn(&str) -> String,
        show: impl Fn(&str) -> String,
    ) -> Vec<Case> {
        TYPES
            .iter()
            .copied()
            .filter(|(lowering, ..)| lowerings.contains(lowering))
            .map(|(lowering, leaf, lowered, unwritten)| Case {
                pass,
                lowerings: vec![lowering],
                source: format!(
                    "y = 1\nclass A: ...\nprivate class Hidden: ...\nclass Keyworded[T]: ...\nclass Pack[*Ts]: ...\n{}\n",
                    if lowering == Lowering::TypeParameterName {
                        in_generic_class("Generic", &wrap(leaf))
                    } else {
                        wrap(leaf)
                    }
                ),
                written: vec![show(lowered)],
                unwritten: unwritten.map(str::to_owned).into_iter().collect(),
            })
            .collect()
    }

    /// `statement` in the body of a generic class `name`, whose type parameters are `X` and `Y`
    fn in_generic_class(name: &str, statement: &str) -> String {
        format!("class {name}[X, Y]:\n{}", indented(statement))
    }

    /// each line of `statement` one level deeper
    fn indented(statement: &str) -> String {
        indented_by("    ", statement)
    }

    /// each line of `statement` after `indent`
    fn indented_by(indent: &str, statement: &str) -> String {
        let mut indented = String::new();
        for line in statement.lines() {
            let _ = writeln!(indented, "{indent}{line}");
        }
        indented
    }

    fn check(cases: &[Case], version: PythonVersion) {
        let config = Config {
            min_version: version,
            ..Config::test_default()
        };
        let mut failures = Vec::new();
        for case in cases {
            let what = format!("`{}` around {:?}", case.pass, case.lowerings);
            let output = match transpile(&case.source, &config) {
                Ok(output) => output,
                Err(error) => {
                    failures.push(format!("{what}: refused: {error}"));
                    continue;
                }
            };
            for text in &case.written {
                if !output.contains(text.as_str()) {
                    failures.push(format!("{what}: `{text}` is missing from\n{output}"));
                }
            }
            for text in &case.unwritten {
                if output.contains(text.as_str()) {
                    failures.push(format!("{what}: `{text}` is left in\n{output}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    }

    /// `lowered` as a string annotation writes it
    fn quoted(lowered: &str) -> String {
        format!("\"{}\"", lowered.replace('"', "\\\""))
    }

    fn type_expression_cases() -> Vec<Case> {
        let mut cases = Vec::new();
        cases.extend(leaves(
            "TupleLiteralTypePass",
            super::super::callable::TYPE_EXPRESSION,
            |leaf| format!("def f(x: ({leaf}, str)) -> None: ..."),
            |lowered| format!("tuple[{lowered}, str]"),
        ));
        cases.extend(leaves(
            "CallableSyntaxPass",
            super::super::callable::TYPE_EXPRESSION,
            |leaf| format!("def f(x: ({leaf}) -> str) -> None: ..."),
            |lowered| format!("Callable[[{lowered}], str]"),
        ));
        cases.extend(leaves(
            "KwSubscriptPass",
            super::super::callable::TYPE_EXPRESSION,
            |leaf| format!("def f(x: Keyworded[T={leaf}]) -> None: ..."),
            |lowered| format!("Keyworded[{lowered}]"),
        ));
        let fields = [
            Lowering::Callable,
            Lowering::OptionalType,
            Lowering::LiteralType,
            Lowering::JustFloat,
            Lowering::DynamicKeyword,
            Lowering::FloatConst,
            Lowering::Typeof,
            Lowering::SymbolicTypeOp,
            Lowering::LiteralString,
            Lowering::TemplateType,
            Lowering::KwSubscript,
            Lowering::TypeIs,
            Lowering::VisibilityRename,
            Lowering::TypeParameterName,
            Lowering::Unpack,
            Lowering::TopStar,
        ];
        // the class is hoisted ahead of the module's own bindings, so a field reading one —
        // the `y` a `typeof` names — is written as a forward reference
        let (reads_binding, reads_none): (Vec<Lowering>, Vec<Lowering>) =
            fields.iter().partition(|lowering| {
                matches!(
                    lowering,
                    Lowering::Typeof
                        | Lowering::KwSubscript
                        | Lowering::TypeIs
                        | Lowering::VisibilityRename
                        | Lowering::TypeParameterName
                        | Lowering::Unpack
                )
            });
        cases.extend(leaves(
            "AnonNamedTuplePass",
            &reads_none,
            |leaf| format!("def f(x: (a: {leaf}, b: str)) -> None: ..."),
            |lowered| format!("a: {lowered}"),
        ));
        cases.extend(leaves(
            "AnonNamedTuplePass",
            &reads_binding,
            |leaf| format!("def f(x: (a: {leaf}, b: str)) -> None: ..."),
            |lowered| format!("a: {}", quoted(lowered)),
        ));
        cases.extend(leaves(
            "ProtocolTypePass",
            &fields,
            |leaf| format!("def f(x: protocol(a: {leaf})) -> None: ..."),
            |lowered| format!("a: {}", quoted(lowered)),
        ));
        cases.extend(leaves(
            "TypedDictLiteralPass",
            &fields,
            |leaf| format!("def f(x: {{\"a\": {leaf}}}) -> None: ..."),
            |lowered| format!("a: {}", quoted(lowered)),
        ));
        cases.push(case(
            "CallableSyntaxPass",
            &[Lowering::ProtocolType],
            "def f(x: (protocol(a: int)) -> str) -> None: ...\n",
            &["Callable[[_Protocol_"],
            &["protocol("],
        ));
        // each kind of synthesized type, nested in a construct that writes a type whole, is
        // written as its class there
        let synthesized = [
            Lowering::AnonNamedTuple,
            Lowering::ProtocolType,
            Lowering::TypedDictLiteral,
        ];
        let unwritten = ["(p: int", "protocol(n", "{\"k\""];
        cases.push(case(
            "TupleLiteralTypePass",
            &synthesized,
            "def f(x: (int, (p: int), protocol(n: int), {\"k\": int})) -> None: ...\n",
            &[
                "tuple[int, _AnonNamedTuple_",
                ", _Protocol_",
                ", _TypedDict_",
            ],
            &unwritten,
        ));
        cases.push(case(
            "KwSubscriptPass",
            &synthesized,
            "class Keyworded[T]: ...\n\n\
             def f(x: Keyworded[T=(p: int)], y: Keyworded[T=protocol(n: int)], \
             z: Keyworded[T={\"k\": int}]) -> None: ...\n",
            &[
                "x: Keyworded[_AnonNamedTuple_",
                "y: Keyworded[_Protocol_",
                "z: Keyworded[_TypedDict_",
            ],
            &unwritten,
        ));
        cases.push(case(
            "CallableSyntaxPass",
            &[Lowering::AnonNamedTuple, Lowering::TypedDictLiteral],
            "def f(x: ((p: int), {\"k\": int}) -> str) -> None: ...\n",
            &["Callable[[_AnonNamedTuple_", ", _TypedDict_"],
            &unwritten,
        ));
        cases.push(case(
            "AnonNamedTuplePass",
            &synthesized,
            "def f(x: (a: (p: int), b: protocol(n: int), c: {\"k\": int})) -> None: ...\n",
            &["a: _AnonNamedTuple_", "b: _Protocol_", "c: _TypedDict_"],
            &unwritten,
        ));
        cases.push(case(
            "ProtocolTypePass",
            &synthesized,
            "def f(x: protocol(a: (p: int); b: protocol(n: int); c: {\"k\": int})) -> None: ...\n",
            &[
                "a: \"_AnonNamedTuple_",
                "b: \"_Protocol_",
                "c: \"_TypedDict_",
            ],
            &unwritten,
        ));
        cases.push(case(
            "TypedDictLiteralPass",
            &synthesized,
            "def f(x: {\"a\": (p: int), \"b\": protocol(n: int), \"c\": {\"k\": int}}) -> None: ...\n",
            &["a: \"_AnonNamedTuple_", "b: \"_Protocol_", "c: \"_TypedDict_"],
            &unwritten,
        ));
        cases
    }

    fn whole_construct_cases() -> Vec<Case> {
        vec![
            case(
                "ParametricIsPass",
                &[Lowering::ClassSubscript],
                "def f(x: object):\n    return x is zip[int]\n",
                &["return _parametric_is(x, _by_subscript(zip, int), (1,))"],
                &[],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::ClassSubscript],
                "def f(x: object):\n    return x cast! range[int]\n",
                &["_checked_cast(x, range)"],
                &["_by_subscript(range"],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::TupleLiteralType],
                "class A[T]: ...\ndef f(x: object):\n    return x is A[(1, \"a\")]\n",
                &["_parametric_is(x, A[tuple[_by_lit(1), _by_lit(text=(97,))]], (3,))"],
                &[],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::RuntimeVariance],
                "from collections.abc import Sequence\nclass A[T]:\n    t: T\ndef f(x: object):\n    return x is A[Sequence[int]]\n",
                &["_parametric_is(x, A[Sequence[int]], (0,))"],
                &[],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::TopStar],
                "def f(x: object):\n    return x is list[*]\n",
                &["return isinstance(x, list)"],
                &["[*"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::TopStar],
                "def f(x: object):\n    return x cast? list[*]\n",
                &["return _try_cast(x, list)"],
                &["[*"],
            ),
            case(
                "GenericPolyfillPass",
                &[Lowering::KwSubscript],
                "class Pair[A, B = int]: ...\nclass C[T = Pair[int, B=str]]: ...\n",
                &["default=Pair[int, str]"],
                &["B=str"],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::KwSubscript],
                "class Pair[A, B = int]: ...\n\
                 def f(x: object):\n    return x is Pair[int, B=str]\n",
                &["Pair[int, str]"],
                &["B=str"],
            ),
            case(
                "GenericPolyfillPass",
                &[Lowering::TupleLiteralType],
                "type Pair = (int, str)\n",
                &["TypeAliasType(\"Pair\", tuple[int, str])"],
                &["(int, str)"],
            ),
            case(
                "GenericPolyfillPass",
                &[Lowering::AnonNamedTuple],
                "type Point = (x: int, y: int)\n",
                &["TypeAliasType(\"Point\", _AnonNamedTuple_"],
                &["(x: int"],
            ),
            case(
                "GenericPolyfillPass",
                &[Lowering::LiteralString],
                "class Box[T: literal str, U in (literal str, int)]: ...\n",
                &["bound=LiteralString", "TypeVar(\"_U\", LiteralString, int)"],
                &["literal "],
            ),
            case(
                "GenericPolyfillPass",
                &[Lowering::TypeIs, Lowering::Typeof],
                "y = 1\nclass Box[T: (y is int), U = list[typeof y]]: ...\n",
                &["bound=TypeIs[int]", "default=list[TypeOf[y]]"],
                &["y is int", "typeof"],
            ),
            case(
                "GenericPolyfillPass",
                &[Lowering::TopStar],
                "type Items = list[*]\nclass Box[T: dict[str, *] = dict[str, int]]: ...\n",
                &[
                    "TypeAliasType(\"Items\", Top[list[Any]])",
                    "bound=Top[dict[str, Any]]",
                ],
                &["[*"],
            ),
            case(
                "SymbolicTypeOp",
                &[Lowering::TopStar],
                "a: dict[-*, str]\n",
                &["a: Top[dict[Any, str]]"],
                &["-"],
            ),
            case(
                "ExtensionBlockPass",
                &[Lowering::TopStar],
                "extension int:\n    def held(self, xs: list[*]) -> int:\n        return 1\n",
                &["(self, xs):"],
                &["[*"],
            ),
            case(
                "GenericPolyfillPass",
                &[Lowering::VarianceStrip],
                "class Box[out T]:\n    def get(self) -> T: ...\n",
                &["covariant=True"],
                &["out T"],
            ),
            case(
                "ExtensionBlockPass",
                &[
                    Lowering::LiteralType,
                    Lowering::JustFloat,
                    Lowering::DynamicKeyword,
                    Lowering::FloatConst,
                    Lowering::OptionalType,
                    Lowering::Callable,
                ],
                "extension int:\n    def scaled(self, by: 1, f: float, d: dynamic, c: 1.5, o: int?, k: (int) -> str) -> float:\n        return 1.0\n",
                &["(self, by, f, d, c, o, k)"],
                &["dynamic", "1.5", "int?", "(int) ->"],
            ),
            case(
                "ExtensionBlockPass",
                &[
                    Lowering::AnonNamedTuple,
                    Lowering::KwSubscript,
                    Lowering::LiteralString,
                    Lowering::ProtocolType,
                    Lowering::SymbolicTypeOp,
                    Lowering::TemplateType,
                    Lowering::TupleLiteralType,
                    Lowering::TypedDictLiteral,
                    Lowering::TypeIs,
                ],
                "y = 1\nclass Keyed[T = int, R = str]: ...\nextension int:\n    \
                 def held(self, n: (a: int, b: str), k: Keyed[R=int], s: literal str, \
                 p: protocol(a: int), f: 1 + 1, t: f\"a{int}\", u: (int, \"a\")?, d: {\"k\": int}, \
                 i: list[(y is int)]) -> int:\n        return 1\n",
                &["(self, n, k, s, p, f, t, u, d, i):"],
                &[],
            ),
            case(
                "ExtensionBlockPass",
                &[Lowering::LocalOnce, Lowering::RaisesClause],
                "extension int:\n    def held(self, local x: str, once f: (once int) -> None) raises ValueError:\n        f(self)\n",
                &["(self, x, f):  #"],
                &["local ", "once ", "raises "],
            ),
            case(
                "ExtensionBlockPass",
                &[Lowering::TypeParameterName, Lowering::VisibilityRename],
                "private class Hidden: ...\nextension list[X]:\n    \
                 def held(self, x: X, y: Hidden) -> int:\n        return 1\n",
                &["(self, x, y):"],
                &[],
            ),
            case(
                "PropertiesPass",
                &[Lowering::InferredAnnotation],
                "class A:\n    var v = 0\n        get() = field\n        set(value):\n            field = value\n",
                &["self.__v: int = 0"],
                &["var v"],
            ),
            case(
                "TypeIs",
                &[Lowering::ParametricIs],
                "def f(x: object) -> x is list[int]:\n    return isinstance(x, list)\n",
                &["TypeIs[list[int]]"],
                &["is list"],
            ),
            case(
                "StatementExpressionPass",
                &[Lowering::NoneCoalesce],
                "def f(xs: list[int?]) -> None:\n    for x in xs:\n        y = x ?? continue\n        print(y)\n",
                &["continue"],
                &["??"],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::VisibilityRename],
                "private class Kept:\n    pass\n\ndef f(x: object) -> bool:\n    return x is Kept\n",
                &["isinstance(x, _Kept)"],
                &["isinstance(x, Kept)"],
            ),
            // the top of a covariant generic is its specialization by `object`
            case(
                "ParametricIsPass",
                &[Lowering::TopStar],
                "from collections.abc import Sequence\nclass A[T]:\n    t: T\ndef f(x: object):\n    return x is A[Sequence[*]]\n",
                &["_parametric_is(x, A[Sequence[object]], (0,))"],
                &["A[Sequence[*"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::TopStar],
                "def f(x: object):\n    return x cast! list[*]\n",
                &["_checked_cast(x, list)"],
                &["list[*"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::VisibilityRename],
                "private class Kept:\n    pass\n\ndef f(x: object) -> object:\n    return x cast! Kept\n",
                &["_checked_cast(x, _Kept)"],
                &["_checked_cast(x, Kept)"],
            ),
        ]
    }

    /// a checked cast and a type test build their check from the checker's reading of the
    /// target, so a lowering of the target as written is not what they print: the check
    /// spells what the target means, or, where the target has no runtime test, is the
    /// constant the checker reports
    fn type_test_target_cases() -> Vec<Case> {
        let cast = |operand: &str, target: &str| {
            format!("y = 1\n\ndef f(x: {operand}) -> object:\n    return x cast! {target}\n")
        };
        let test = |operand: &str, target: &str| {
            format!("y = 1\n\ndef f(x: {operand}) -> bool:\n    return x is {target}\n")
        };
        let mut cases = vec![
            case(
                "CheckedCastPass",
                &[Lowering::AnonNamedTuple],
                &cast("object", "(a: int, b: str)"),
                &["_checked_cast(x, _AnonNamedTuple_"],
                &["(a: int"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::Callable],
                &cast("object", "list[(int) -> str]"),
                &["_parametric_is_lenient(_by_cast_value, list[Callable[[int], str]], (0,))"],
                &["(int) ->"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::DynamicKeyword],
                &cast("object", "list[dynamic]"),
                &["_checked_cast(x, list)"],
                &["dynamic"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::FloatConst],
                &cast("object", "float.inf"),
                &["_checked_cast(x, float)"],
                &["float.inf"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::JustFloat],
                &cast("object", "float"),
                &["_checked_cast(x, float)"],
                &["cast! float"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::JustFloat],
                &cast("object", "list[float]"),
                &["_parametric_is_lenient(_by_cast_value, list[float], (0,))"],
                &["list[JustFloat]"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::LiteralType],
                &cast("object", "1 | str"),
                &["(type(_by_cast_value) is int and _by_cast_value == 1)"],
                &["Literal[1]"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::OptionalType],
                &cast("object", "int?"),
                &["(isinstance(_by_cast_value, int) or _by_cast_value is None)"],
                &["int?"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::SymbolicTypeOp],
                &cast("object", "typeof y + 1"),
                &["_by_cast_value == 2)"],
                &["typeof"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::TemplateType],
                &cast("object", "f\"a{int}b\""),
                &["_by_pattern_is(_by_cast_value, \"a(?:0|-?[1-9][0-9]*)b\")"],
                &["f\"a{int}b\""],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::TupleLiteralType],
                &cast("object", "(int, str)"),
                &["_parametric_is_lenient(_by_cast_value, tuple[int, str], (1,))"],
                &["cast! (int, str)"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::ProtocolType],
                &cast("object", "list[protocol(n: int)]"),
                &["_parametric_is_lenient(_by_cast_value, list[_Protocol_"],
                &["protocol(n"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::LiteralString],
                &cast("object", "list[literal str]"),
                &["_parametric_is_lenient(_by_cast_value, list[str], (0,))"],
                &["literal str"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::KwSubscript],
                &format!(
                    "class Keyworded[T]: ...\n\n{}",
                    cast("object", "list[Keyworded[T=1]]")
                ),
                &["_parametric_is_lenient(_by_cast_value, list[Keyworded[_by_lit(1)]], (0,))"],
                &["T=1"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::TypedDictLiteral],
                &cast("object", "{\"a\": int}"),
                &["_checked_cast(x, dict)"],
                &["{\"a\": int}"],
            ),
            case(
                "CheckedCastPass",
                &[Lowering::Typeof],
                &cast("object", "typeof y"),
                &["_by_cast_value == 1)"],
                &["typeof"],
            ),
        ];
        cases.extend([
            case(
                "ParametricIsPass",
                &[Lowering::AnonNamedTuple],
                &test("object", "(a: int, b: str)"),
                &["return False"],
                &["(a: int"],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::Callable],
                &test("object", "list[(int) -> str]"),
                &["return False"],
                &["(int) ->"],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::DynamicKeyword],
                &test("object", "list[dynamic]"),
                &["isinstance(x, list)"],
                &["dynamic"],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::JustFloat],
                &test("object", "(float, int)"),
                &["_parametric_is(x, tuple[float, int], (1,))"],
                &["JustFloat"],
            ),
            case(
                "ParametricIsPass",
                &[Lowering::Typeof],
                &test("object", "typeof y"),
                &["x == 1)"],
                &["typeof"],
            ),
        ]);
        cases
    }

    #[test]
    fn a_type_test_target_is_written_as_what_it_means() {
        check(&type_test_target_cases(), PythonVersion::PY312);
    }

    /// the passes [`type_expression_cases`] has cases for. each pass's cases are a test of their
    /// own, which runs beside the others rather than after them
    const TYPE_EXPRESSION_PASSES: &[&str] = &[
        "TupleLiteralTypePass",
        "CallableSyntaxPass",
        "AnonNamedTuplePass",
        "ProtocolTypePass",
        "TypedDictLiteralPass",
        "KwSubscriptPass",
    ];

    fn check_type_expressions_of(pass: &str) {
        let cases: Vec<Case> = type_expression_cases()
            .into_iter()
            .filter(|case| case.pass == pass)
            .collect();
        assert!(!cases.is_empty(), "no type expression case is for `{pass}`");
        check(&cases, PythonVersion::PY310);
    }

    #[test]
    fn a_type_expression_a_tuple_literal_type_moves_is_written_lowered() {
        check_type_expressions_of("TupleLiteralTypePass");
    }

    #[test]
    fn a_type_expression_a_keyword_subscript_moves_is_written_lowered() {
        check_type_expressions_of("KwSubscriptPass");
    }

    #[test]
    fn a_type_expression_a_callable_moves_is_written_lowered() {
        check_type_expressions_of("CallableSyntaxPass");
    }

    #[test]
    fn a_type_expression_an_anonymous_named_tuple_moves_is_written_lowered() {
        check_type_expressions_of("AnonNamedTuplePass");
    }

    #[test]
    fn a_type_expression_a_protocol_moves_is_written_lowered() {
        check_type_expressions_of("ProtocolTypePass");
    }

    #[test]
    fn a_type_expression_a_typed_dict_literal_moves_is_written_lowered() {
        check_type_expressions_of("TypedDictLiteralPass");
    }

    /// a case for a pass with no test of its own would never run
    #[test]
    fn every_type_expression_pass_has_a_test() {
        let mut passes: Vec<&str> = type_expression_cases()
            .iter()
            .map(|case| case.pass)
            .collect();
        passes.sort_unstable();
        passes.dedup();
        let mut tested = TYPE_EXPRESSION_PASSES.to_vec();
        tested.sort_unstable();
        assert_eq!(passes, tested);
    }

    /// what may hold a type, as basedpython and as python write it around the `HERE` it holds,
    /// and as a python whose subscripts take no star does, where that differs. a container that
    /// is a class of its own holds the type as what it declares `INNER` as
    const CONTAINERS: &[(&str, &str, Option<&str>)] = &[
        ("HERE", "HERE", None),
        ("(HERE, A)", "tuple[HERE, A]", None),
        ("(A, (A, HERE))", "tuple[A, tuple[A, HERE]]", None),
        ("(HERE,)", "tuple[HERE]", None),
        ("(*: HERE)", "tuple[HERE, ...]", None),
        (
            "(A, *: HERE)",
            "tuple[A, *tuple[HERE, ...]]",
            Some("tuple[A, Unpack[tuple[HERE, ...]]]"),
        ),
        (
            "(A, *(HERE, A))",
            "tuple[A, *tuple[HERE, A]]",
            Some("tuple[A, Unpack[tuple[HERE, A]]]"),
        ),
        ("list[HERE]", "list[HERE]", None),
        ("dict[str, (A, HERE)]", "dict[str, tuple[A, HERE]]", None),
        (
            "Pack[A, *(HERE, A)]",
            "Pack[A, *tuple[HERE, A]]",
            Some("Pack[A, Unpack[tuple[HERE, A]]]"),
        ),
        ("Keyed[R=HERE]", "Keyed[int, HERE]", None),
        ("Keyed[R=(A, HERE)]", "Keyed[int, tuple[A, HERE]]", None),
        ("(list[HERE])?", "list[HERE] | None", None),
        ("(A, (A, HERE)?)", "tuple[A, tuple[A, HERE] | None]", None),
        (
            "Callable[(A, HERE), A]?",
            "Callable[[A, HERE], A] | None",
            None,
        ),
        ("(HERE | A)", "HERE | A", None),
        ("(HERE or A)", "HERE | A", None),
        ("((A, HERE) | A)", "tuple[A, HERE] | A", None),
        ("(HERE & A)", "Intersection[HERE, A]", None),
        ("(not HERE)", "Not[HERE]", None),
        ("((HERE) -> A)", "Callable[[HERE], A]", None),
        ("(((A, HERE)) -> A)", "Callable[[tuple[A, HERE]], A]", None),
        ("((A) -> list[HERE])", "Callable[[A], list[HERE]]", None),
        ("((INNER: (A, HERE)) -> A)", "tuple[A, HERE]", None),
        ("Callable[[HERE], A]", "Callable[[HERE], A]", None),
        ("Callable[(A, HERE), A]", "Callable[[A, HERE], A]", None),
        (
            "Annotated[(A, HERE), y]",
            "Annotated[tuple[A, HERE], y]",
            None,
        ),
        ("(@meta (A, HERE))", "Annotated[tuple[A, HERE], meta]", None),
        ("(INNER: (A, HERE), m: A)", "tuple[A, HERE]", None),
        ("protocol(INNER: (A, HERE))", "tuple[A, HERE]", None),
        ("{\"INNER\": (A, HERE)}", "tuple[A, HERE]", None),
        ("((y is (A, HERE)) | A)", "TypeIs[tuple[A, HERE]] | A", None),
        ("list[(y is list[HERE])]", "list[TypeIs[list[HERE]]]", None),
        // a value inside a type, holding a type
        (
            "Annotated[A, list[(A, HERE)]]",
            "Annotated[A, list[tuple[A, HERE]]]",
            None,
        ),
        (
            "(A, Renamed[A, [list[(A, HERE)], (1, \"a\")]])",
            "tuple[A, Renamed[A, [list[tuple[A, HERE]], (1, \"a\")]]]",
            None,
        ),
        (
            "(@meta(list[(A, HERE)]) A)",
            "Annotated[A, meta(list[tuple[A, HERE]])]",
            None,
        ),
        (
            "Renamed[A, (HERE) -> A]",
            "Renamed[A, Callable[[HERE], A]]",
            None,
        ),
        (
            "(typeof list[(A, HERE)], A)",
            "tuple[TypeOf[list[tuple[A, HERE]]], A]",
            None,
        ),
    ];

    /// what writes a type whole, by the pass that does, as basedpython and as python write it
    /// around the `HERE` it writes, in what it declares `OUTER` as. one that is a class of its
    /// own, declared at module scope, reads a type parameter from there
    const WRITERS: &[(&str, &str, &str)] = &[
        (
            "TupleLiteralTypePass",
            "def f(OUTER: (HERE, A)): ...",
            "tuple[HERE, A]",
        ),
        (
            "CallableSyntaxPass",
            "def f(OUTER: (HERE) -> A): ...",
            "Callable[[HERE], A]",
        ),
        (
            "CallableSyntaxPass",
            "def f(OUTER: list[HERE] & A): ...",
            "Intersection[list[HERE], A]",
        ),
        (
            "KwSubscriptPass",
            "def f(OUTER: Keyed[R=HERE]): ...",
            "Keyed[int, HERE]",
        ),
        (
            "AnonNamedTuplePass",
            "def f(x: (OUTER: HERE, m: A)): ...",
            "HERE",
        ),
        (
            "ProtocolTypePass",
            "def f(x: protocol(OUTER: HERE)): ...",
            "HERE",
        ),
        (
            "ProtocolTypePass",
            "def f(x: protocol(def n(self, OUTER: HERE) -> A)): ...",
            "HERE",
        ),
        (
            "TypedDictLiteralPass",
            "def f(x: {\"OUTER\": HERE}): ...",
            "HERE",
        ),
        (
            "GenericPolyfillPass",
            "type OUTER[Q] = list[HERE]",
            "list[HERE]",
        ),
        (
            "GenericPolyfillPass",
            "def f[OUTER: list[HERE]](q: OUTER): ...",
            "list[HERE]",
        ),
        (
            "GenericPolyfillPass",
            "def f[OUTER in (list[HERE], A)](q: OUTER): ...",
            "list[HERE]",
        ),
        (
            "GenericPolyfillPass",
            "class D[OUTER = list[HERE]]: ...",
            "list[HERE]",
        ),
    ];

    /// the parts of a construct that a pass declaring a lowering copies rather than writes, by
    /// the pass, each holding the value `COPIED`
    const COPIERS: &[(&str, &str)] = &[
        (
            "ExtensionBlockPass",
            "extension int:\n    let OUTER: object\n        get():\n            return COPIED",
        ),
        (
            "ExtensionBlockPass",
            "extension int:\n    let OUTER: object\n        get() = COPIED",
        ),
        (
            "ExtensionBlockPass",
            "extension int:\n    let OUTER: object\n        get(): return COPIED",
        ),
        (
            "ExtensionBlockPass",
            "extension int:\n    let OUTER: object\n        get():\n            if y:\n                return 1\n            return COPIED",
        ),
        (
            "ExtensionBlockPass",
            "extension int:\n    def OUTER(self):\n        return COPIED",
        ),
        (
            "ExtensionBlockPass",
            "extension int:\n    def OUTER(self): return COPIED",
        ),
        (
            "ExtensionBlockPass",
            "extension int:\n    @meta(COPIED)\n    def OUTER(self): ...",
        ),
        (
            "PropertiesPass",
            "class D:\n    let OUTER: object\n        get():\n            return COPIED",
        ),
        (
            "PropertiesPass",
            "class D:\n    let OUTER: object\n        get() = COPIED",
        ),
        (
            "PropertiesPass",
            "class D:\n    var OUTER: object = COPIED\n        get() = field\n        set(v):\n            field = v",
        ),
        (
            "PropertiesPass",
            "class D:\n    var OUTER: object = 1\n        get() = field\n        set(v):\n            field = COPIED",
        ),
        ("ModifiersPass", "private let OUTER: object = COPIED"),
        (
            "ModifiersPass",
            "class D:\n    class let OUTER: object = COPIED",
        ),
        (
            "DecoratorKeyword",
            "decorator def OUTER(fn: object, a: object = meta(COPIED)):\n    return fn",
        ),
        (
            "DecoratorKeyword",
            "decorator def OUTER(fn: object, a: object = 1):\n    print(COPIED)\n    return fn",
        ),
        ("CheckedCastPass", "OUTER = meta(COPIED) cast! int"),
        ("ParametricIsPass", "OUTER = meta(COPIED) is list[int]"),
        ("StatementExpressionPass", "OUTER = if y: COPIED\nelse: 1"),
        (
            "StatementExpressionPass",
            "def OUTER():\n    z = meta(COPIED) ?? return 1",
        ),
        (
            "VisibilityRenamePass",
            "private def OUTER(a: object = meta(COPIED)): ...",
        ),
        (
            "TypeIs",
            "def OUTER(a: object, b: object = meta(COPIED)) -> a is list[int]: ...",
        ),
        (
            "GenericPolyfillPass",
            "class OUTER[Q](Based[Q], keyword=COPIED): ...",
        ),
        (
            "GenericPolyfillPass",
            "def OUTER[Q](q: Q, a: object = meta(COPIED)): ...",
        ),
    ];

    /// the passes that declare a lowering and neither write a type nor copy any part of what they
    /// replace, with what they write
    const NEITHER: &[(&str, &str)] = &[
        ("SymbolicTypeOp", "the type the operation folds to"),
        ("TemplateTypePass", "the `str` the template stands for"),
        ("MatchTypePass", "the `object` a match type is at runtime"),
    ];

    /// `expr` and every expression inside it, and inside every string in it
    fn expressions(expr: &Expr) -> Vec<Expr> {
        struct Collect(Vec<Expr>);
        impl<'ast> Visitor<'ast> for Collect {
            fn visit_expr(&mut self, expr: &'ast Expr) {
                self.0.push(expr.clone());
                if let Expr::StringLiteral(string) = expr
                    && let Ok(parsed) = parse_expression(string.value.to_str())
                {
                    self.visit_expr(&parsed.into_expr());
                }
                walk_expr(self, expr);
            }
        }
        let mut collect = Collect(Vec::new());
        collect.visit_expr(expr);
        collect.0
    }

    /// what each name `python` declares is declared as: the annotation of a variable or
    /// parameter, the value of a variable or alias, the bound and default of a type parameter
    fn declarations(python: &str) -> HashMap<String, Vec<Expr>> {
        #[derive(Default)]
        struct Declarations(HashMap<String, Vec<Expr>>);
        impl Declarations {
            fn declare(&mut self, name: &str, what: Option<&Expr>) {
                if let Some(what) = what {
                    self.0
                        .entry(name.trim_start_matches('_').to_owned())
                        .or_default()
                        .extend(expressions(what));
                }
            }
        }
        impl<'ast> Visitor<'ast> for Declarations {
            fn visit_stmt(&mut self, stmt: &'ast Stmt) {
                match stmt {
                    Stmt::AnnAssign(assign) => {
                        if let Expr::Name(name) = assign.target.as_ref() {
                            self.declare(&name.id, Some(&assign.annotation));
                            self.declare(&name.id, assign.value.as_deref());
                        }
                    }
                    Stmt::Assign(assign) => {
                        if let [Expr::Name(name)] = assign.targets.as_slice() {
                            self.declare(&name.id, Some(&assign.value));
                        }
                    }
                    Stmt::TypeAlias(alias) => {
                        if let Expr::Name(name) = alias.name.as_ref() {
                            self.declare(&name.id, Some(&alias.value));
                        }
                    }
                    _ => {}
                }
                walk_stmt(self, stmt);
            }

            fn visit_parameter(&mut self, parameter: &'ast Parameter) {
                self.declare(&parameter.name, parameter.annotation.as_deref());
            }

            fn visit_type_param(&mut self, param: &'ast TypeParam) {
                if let TypeParam::TypeVar(variable) = param {
                    self.declare(&variable.name, variable.bound.as_deref());
                }
                self.declare(&param.name().id, param.default());
            }
        }
        let mut declarations = Declarations::default();
        let module = parse_module(python).expect("the python does not parse");
        for stmt in module.suite() {
            declarations.visit_stmt(stmt);
        }
        declarations.0
    }

    /// a type as basedpython and as python write it, and in a class hoisted to module scope
    #[derive(Clone)]
    #[expect(clippy::struct_excessive_bools)]
    struct Leaf {
        ty: String,
        lowered: String,
        hoisted: String,
        /// whether a `literal` modifier is written in it
        modified: bool,
        /// whether it reads the type parameter `X` of a generic class around it
        generic: bool,
        /// whether a `typeof` is in it
        typeof_: bool,
        /// whether a fold is in it
        fold: bool,
        /// whether a type only the checker's answer spells is in it: a fold, a template literal
        /// type, a `literal str`
        spelled_by_the_checker: bool,
    }

    /// what a type parameter of the generic class `GENERIC` is written as where it stands, and
    /// where it is read from module scope
    fn type_parameter(name: &str, version: PythonVersion) -> (String, String) {
        if version < PythonVersion::PY312 {
            (format!("_{name}"), format!("_{name}"))
        } else {
            let index = usize::from(name == "Y");
            (name.to_owned(), format!("GENERIC.__type_params__[{index}]"))
        }
    }

    /// each type of [`TYPES`]
    fn one_type(version: PythonVersion) -> Vec<Leaf> {
        TYPES
            .iter()
            .map(|&(lowering, ty, lowered, _)| {
                let generic = lowering == Lowering::TypeParameterName;
                let (lowered, hoisted) = if generic {
                    type_parameter(ty, version)
                } else if lowering == Lowering::Unpack && version >= PythonVersion::PY311 {
                    let starred = "Pack[*tuple[int, A]]";
                    (starred.to_owned(), starred.to_owned())
                } else {
                    (lowered.to_owned(), lowered.to_owned())
                };
                Leaf {
                    ty: format!("({ty})"),
                    lowered,
                    hoisted,
                    modified: lowering == Lowering::LiteralString,
                    generic,
                    typeof_: lowering == Lowering::Typeof,
                    fold: lowering == Lowering::SymbolicTypeOp,
                    spelled_by_the_checker: matches!(
                        lowering,
                        Lowering::SymbolicTypeOp | Lowering::TemplateType | Lowering::LiteralString
                    ),
                }
            })
            .collect()
    }

    /// each type of [`TYPES`], broken over lines, with a comment in it
    fn broken_over_lines(version: PythonVersion) -> Vec<Leaf> {
        one_type(version)
            .into_iter()
            .map(|leaf| Leaf {
                ty: format!(
                    "(\n        {}  # why, \"and ) how\n        | A \\\n        | A2)",
                    leaf.ty
                ),
                lowered: format!("{} | A | A2", leaf.lowered),
                hoisted: format!("{} | A | A2", leaf.hoisted),
                ..leaf
            })
            .collect()
    }

    /// two types beside each other: each type of [`TYPES`] after the one before it, and beside a
    /// fold and a type parameter, which other passes write where they stand
    fn side_by_side(version: PythonVersion) -> Vec<Leaf> {
        let leaves = one_type(version);
        let of = |wanted: Lowering| {
            TYPES
                .iter()
                .position(|(lowering, ..)| *lowering == wanted)
                .map(|index| leaves[index].clone())
                .expect("a type of every lowering")
        };
        let beside = |first: &Leaf, second: &Leaf| Leaf {
            ty: format!("dict[{}, {}]", first.ty, second.ty),
            lowered: format!("dict[{}, {}]", first.lowered, second.lowered),
            hoisted: format!("dict[{}, {}]", first.hoisted, second.hoisted),
            modified: first.modified || second.modified,
            generic: first.generic || second.generic,
            typeof_: first.typeof_ || second.typeof_,
            fold: first.fold || second.fold,
            spelled_by_the_checker: first.spelled_by_the_checker || second.spelled_by_the_checker,
        };
        let fold = of(Lowering::SymbolicTypeOp);
        let parameter = of(Lowering::TypeParameterName);
        let mut pairs = Vec::new();
        for (index, leaf) in leaves.iter().enumerate() {
            let before = &leaves[(index + leaves.len() - 1) % leaves.len()];
            pairs.push(beside(leaf, before));
            pairs.push(beside(&fold, leaf));
            pairs.push(beside(leaf, &parameter));
        }
        pairs
    }

    /// a type inside a container inside a construct that writes it whole
    struct Nested {
        pass: &'static str,
        container: &'static str,
        /// the statement that writes it
        source: String,
        /// the name it is declared as the type of, or as part of it
        name: String,
        /// the python it is
        written: String,
    }

    fn every_nesting(pass: &'static str, version: PythonVersion, leaves: &[Leaf]) -> Vec<Nested> {
        let mut nested = Vec::new();
        for &(writer_pass, writer, wrapped) in WRITERS {
            if writer_pass != pass {
                continue;
            }
            for &(container, held, without_star) in CONTAINERS {
                let held = match without_star {
                    Some(without_star) if version < PythonVersion::PY311 => without_star,
                    _ => held,
                };
                for leaf in leaves {
                    // a dict literal type's values, what a star unpacks and the parameters of a
                    // protocol's method are not read as type expressions, so no modifier and no
                    // decorated type is parsed in one
                    let read_as_value = ["{\"", "*(", "protocol(def"];
                    if read_as_value.iter().any(|held| {
                        (leaf.modified || container.contains('@')) && writer.contains(held)
                            || leaf.modified && container.contains(held)
                    }) {
                        continue;
                    }
                    // the `typeof` fold re-emits a statement it changes, where a fold beside it is
                    // refused. the passes that write a `typeof` themselves leave it nothing to
                    // change
                    let typeof_ = leaf.typeof_ || container.contains("typeof");
                    if typeof_
                        && leaf.fold
                        && !matches!(pass, "TupleLiteralTypePass" | "CallableSyntaxPass")
                    {
                        continue;
                    }
                    // the checker does not read the types of a callable type written as a value,
                    // so a type only its answer spells is not known inside one
                    if leaf.spelled_by_the_checker && container == "Renamed[A, (HERE) -> A]" {
                        continue;
                    }
                    let number = nested.len();
                    let inner = container.contains("INNER");
                    // a class the container is, or the writer around it
                    let hoisted = inner || wrapped == "HERE";
                    let held = held.replace(
                        "HERE",
                        if hoisted {
                            &leaf.hoisted
                        } else {
                            &leaf.lowered
                        },
                    );
                    let generic = format!("Generic{number}");
                    let statement = writer
                        .replace("HERE", &container.replace("HERE", &leaf.ty))
                        .replace("OUTER", &format!("o{number}"))
                        .replace("INNER", &format!("i{number}"));
                    nested.push(Nested {
                        pass,
                        container,
                        source: if leaf.generic {
                            in_generic_class(&generic, &statement)
                        } else {
                            statement
                        },
                        name: format!("{}{number}", if inner { "i" } else { "o" }),
                        written: if inner {
                            held
                        } else {
                            wrapped.replace("HERE", &held)
                        }
                        .replace("GENERIC", &generic),
                    });
                }
            }
        }
        nested
    }

    const PRELUDE: &str = "from typing import Annotated, Annotated as Renamed, Callable\n\
        y = 1\n\
        X: type = int\n\
        def meta(x: object): return x\n\
        class A: ...\n\
        class A2: ...\n\
        private class Hidden: ...\n\
        class Based[T]: ...\n\
        class Keyworded[T]: ...\n\
        class Keyed[T = int, R = str]: ...\n\
        class Pack[*Ts]: ...\n";

    /// what is wrong with how each of `nested` is written at `version`
    fn written_wrong(nested: &[Nested], version: PythonVersion) -> Vec<String> {
        let config = Config {
            min_version: version,
            ..Config::test_default()
        };
        let mut source = PRELUDE.to_owned();
        for Nested { source: stmt, .. } in nested {
            let _ = writeln!(source, "{stmt}");
        }
        let output = match (transpile(&source, &config), nested) {
            (Ok(output), _) => output,
            (Err(error), [nested]) => {
                return vec![format!(
                    "`{}` at {version}: `{}` is refused: {error}",
                    nested.pass, nested.source
                )];
            }
            // the ones that are refused are found by halves
            (Err(_), _) => {
                let (first, rest) = nested.split_at(nested.len() / 2);
                let mut failures = written_wrong(first, version);
                failures.extend(written_wrong(rest, version));
                return failures;
            }
        };
        let declared = declarations(&output);
        nested
            .iter()
            .filter_map(|nested| {
                let written = parse_expression(&nested.written)
                    .expect("no python type")
                    .into_expr();
                let written = ComparableExpr::from(&written);
                let found = declared.get(&nested.name).is_some_and(|declared| {
                    declared
                        .iter()
                        .any(|expr| ComparableExpr::from(expr) == written)
                });
                (!found).then(|| {
                    format!(
                        "`{}` at {version}: `{}` is missing for `{}`",
                        nested.pass, nested.written, nested.source
                    )
                })
            })
            .collect()
    }

    fn check_every_nesting(pass: &'static str) {
        type Leaves = fn(PythonVersion) -> Vec<Leaf>;
        let everywhere = [
            PythonVersion::PY310,
            PythonVersion::PY311,
            PythonVersion::PY312,
            PythonVersion::PY313,
            PythonVersion::PY314,
        ];
        let either_side = [PythonVersion::PY310, PythonVersion::PY313];
        let kinds: [(Leaves, &[PythonVersion]); 3] = [
            (one_type, &everywhere),
            (broken_over_lines, &either_side),
            (side_by_side, &either_side),
        ];
        let mut failures = Vec::new();
        for (leaves, versions) in kinds {
            for &version in versions {
                let nested = every_nesting(pass, version, &leaves(version));
                assert!(!nested.is_empty(), "no writer is of `{pass}`");
                // one container's at a time, as what stands for a type in one may be written whole
                // inside what stands for it in another
                for nested in nested.chunk_by(|a, b| a.container == b.container) {
                    failures.extend(written_wrong(nested, version));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} wrong\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    /// what binds a name `X` or `Y` nearer a type than the generic class whose type parameters
    /// they are, around the `HERE` that reads them, and what `X` is written as there
    const SHADOWS: &[(&str, &str)] = &[
        ("class X: ...\nHERE", "X"),
        ("X = int\nHERE", "X"),
        ("X: type = int\nHERE", "X"),
        ("import typing as X\nHERE", "X"),
        ("from typing import Any as X\nHERE", "X"),
        ("def X(): ...\nHERE", "X"),
        ("for X in (int,): ...\nHERE", "X"),
        ("with z as X: ...\nHERE", "X"),
        ("try: ...\nexcept Exception as X: ...\nHERE", "X"),
        ("match z:\n    case X: ...\nHERE", "X"),
        ("print(X := int)\nHERE", "X"),
        ("X = int\ndel X\nHERE", "X"),
        ("global X\nHERE", "X"),
        (
            "X = int\ndef g():\n    nonlocal X\n    X = str\n    HERE",
            "X",
        ),
        ("def g(X: object):\n    HERE", "X"),
        ("def g[X: int](x: X):\n    HERE", "_X_1"),
        (
            "class K:\n    X = int\n    def g(self):\n        HERE",
            "_X",
        ),
    ];

    /// below 3.12 a name is written as the type parameter it reads, whatever else is spelled
    /// like it
    fn check_every_shadow(pass: &'static str) {
        let version = PythonVersion::PY311;
        let mut nested = Vec::new();
        for &(writer_pass, writer, wrapped) in WRITERS {
            if writer_pass != pass {
                continue;
            }
            let values = "Annotated[Y, (lambda X: X)(3), [X for X in (1,)], {X: 1 for X in (1,)}]";
            let cases = SHADOWS
                .iter()
                .map(|&(shadow, x)| (shadow, "(X, Y)", format!("tuple[{x}, _Y]")))
                .chain([
                    ("HERE", values, values.replacen("[Y,", "[_Y,", 1)),
                    // a class's own names are read in its body, and in nothing nested in it. a
                    // bound, constraint or default is declared ahead of the class, and reads them
                    // through it
                    (
                        "class K:\n    X = int\n    HERE",
                        "(X, Y)",
                        if writer.contains("\n    OUTER") {
                            "tuple[_X, _Y]".to_owned()
                        } else if ["[OUTER: ", "[OUTER in ", "[OUTER = "]
                            .iter()
                            .any(|list| writer.contains(list))
                        {
                            "tuple[K.X, _Y]".to_owned()
                        } else {
                            "tuple[X, _Y]".to_owned()
                        },
                    ),
                ]);
            for (shadow, ty, lowered) in cases {
                let number = nested.len();
                let statement = writer
                    .replace("HERE", ty)
                    .replace("OUTER", &format!("o{number}"));
                let body: Vec<String> = shadow
                    .lines()
                    .map(|line| match line.strip_suffix("HERE") {
                        Some(indent) => indented_by(indent, &statement),
                        None => format!("{line}\n"),
                    })
                    .collect();
                let method = format!("def m[Z](self, z: Z):\n{}", indented(&body.concat()));
                nested.push(Nested {
                    pass,
                    container: "",
                    source: in_generic_class(&format!("Generic{number}"), &method),
                    name: format!("o{number}"),
                    written: wrapped.replace("HERE", &lowered),
                });
            }
        }
        let failures: Vec<String> = nested
            .iter()
            .flat_map(|nested| written_wrong(std::slice::from_ref(nested), version))
            .collect();
        assert!(
            failures.is_empty(),
            "{} of {} wrong\n{}",
            failures.len(),
            nested.len(),
            failures.join("\n")
        );
    }

    /// a polyfilled bound, constraint or default of a generic in a class body is declared ahead of the class,
    /// and reads a name of the class through it, in whatever holds it
    #[test]
    fn a_class_level_name_in_a_polyfilled_bound_is_read_through_its_class() {
        let pass = "GenericPolyfillPass";
        let mut failures = Vec::new();
        for version in [
            PythonVersion::PY310,
            PythonVersion::PY311,
            PythonVersion::PY312,
        ] {
            let mut nested = Vec::new();
            for &(writer_pass, writer, wrapped) in WRITERS {
                // a generic's own list, which a default makes the polyfill write at 3.12 too
                if writer_pass != pass || writer.starts_with("type ") {
                    continue;
                }
                if version == PythonVersion::PY312 && !writer.contains(" = ") {
                    continue;
                }
                for &(container, held, without_star) in CONTAINERS {
                    // a class of its own holds its names in strings python never reads
                    if container.contains("INNER") {
                        continue;
                    }
                    let held = match without_star {
                        Some(without_star) if version < PythonVersion::PY311 => without_star,
                        _ => held,
                    };
                    let number = nested.len();
                    let read = format!("K{number}.In");
                    let statement = writer
                        .replace("HERE", &container.replace("HERE", "In"))
                        .replace("OUTER", &format!("o{number}"));
                    nested.push(Nested {
                        pass,
                        container,
                        source: format!(
                            "class K{number}:\n    class In: ...\n{}",
                            indented(&statement)
                        ),
                        name: format!("o{number}"),
                        written: wrapped.replace("HERE", &held.replace("HERE", &read)),
                    });
                }
            }
            assert!(!nested.is_empty(), "no writer is of `{pass}`");
            failures.extend(written_wrong(&nested, version));
        }
        assert!(
            failures.is_empty(),
            "{} wrong\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    /// a pass that copies a part of a construct it replaces leaves what lowers inside that part
    /// to be applied there, whatever it declares of the rest
    fn check_every_copied_part(pass: &'static str) {
        let mut failures = Vec::new();
        for version in [PythonVersion::PY310, PythonVersion::PY313] {
            let config = Config {
                min_version: version,
                ..Config::test_default()
            };
            for &(copier, construct) in COPIERS {
                if copier != pass {
                    continue;
                }
                for leaf in one_type(version) {
                    if leaf.generic {
                        continue;
                    }
                    let source = format!(
                        "{PRELUDE}{}\n",
                        construct
                            .replace("COPIED", &format!("[list[(A, {})], \"copied\"]", leaf.ty))
                            .replace("OUTER", "outer")
                    );
                    let expected = format!("[list[tuple[A, {}]], \"copied\"]", leaf.lowered);
                    let expected = parse_expression(&expected).expect("no python").into_expr();
                    let expected = ComparableExpr::from(&expected);
                    let output = match transpile(&source, &config) {
                        Ok(output) => output,
                        Err(error) => {
                            failures.push(format!(
                                "`{pass}` at {version}: `{}` in `{construct}` is refused: {error}",
                                leaf.ty
                            ));
                            continue;
                        }
                    };
                    if !all_expressions(&output)
                        .iter()
                        .any(|expr| ComparableExpr::from(expr) == expected)
                    {
                        failures.push(format!(
                            "`{pass}` at {version}: `{}` in `{construct}` is written wrong",
                            leaf.ty
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} wrong\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    /// every expression of `python`
    fn all_expressions(python: &str) -> Vec<Expr> {
        struct Collect(Vec<Expr>);
        impl<'ast> Visitor<'ast> for Collect {
            fn visit_expr(&mut self, expr: &'ast Expr) {
                self.0.push(expr.clone());
                walk_expr(self, expr);
            }
        }
        let mut collect = Collect(Vec::new());
        let module = parse_module(python).expect("the python does not parse");
        for stmt in module.suite() {
            collect.visit_stmt(stmt);
        }
        collect.0
    }

    // a pass that writes a type whole writes every type inside it, whatever holds it there: the
    // declaration that it does is what lets the edit of another pass inside go unwritten. each
    // pass's nestings are a test of their own, which runs beside the others

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn every_type_in_a_tuple_literal_type_is_written_lowered_at_any_depth() {
        check_every_nesting("TupleLiteralTypePass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn every_type_in_a_callable_is_written_lowered_at_any_depth() {
        check_every_nesting("CallableSyntaxPass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn every_type_in_a_keyword_subscript_is_written_lowered_at_any_depth() {
        check_every_nesting("KwSubscriptPass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn every_type_in_an_anonymous_named_tuple_is_written_lowered_at_any_depth() {
        check_every_nesting("AnonNamedTuplePass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn every_type_in_a_protocol_is_written_lowered_at_any_depth() {
        check_every_nesting("ProtocolTypePass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn every_type_in_a_typed_dict_literal_is_written_lowered_at_any_depth() {
        check_every_nesting("TypedDictLiteralPass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn every_type_in_a_polyfilled_generic_is_written_lowered_at_any_depth() {
        check_every_nesting("GenericPolyfillPass");
    }

    #[test]
    fn a_shadowed_name_in_a_tuple_literal_type_is_left() {
        check_every_shadow("TupleLiteralTypePass");
    }

    #[test]
    fn a_shadowed_name_in_a_callable_is_left() {
        check_every_shadow("CallableSyntaxPass");
    }

    #[test]
    fn a_shadowed_name_in_a_keyword_subscript_is_left() {
        check_every_shadow("KwSubscriptPass");
    }

    #[test]
    fn a_shadowed_name_in_an_anonymous_named_tuple_is_left() {
        check_every_shadow("AnonNamedTuplePass");
    }

    #[test]
    fn a_shadowed_name_in_a_protocol_is_left() {
        check_every_shadow("ProtocolTypePass");
    }

    #[test]
    fn a_shadowed_name_in_a_typed_dict_literal_is_left() {
        check_every_shadow("TypedDictLiteralPass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn a_shadowed_name_in_a_polyfilled_generic_is_left() {
        check_every_shadow("GenericPolyfillPass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn a_copied_part_of_an_extension_is_lowered() {
        check_every_copied_part("ExtensionBlockPass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn a_copied_part_of_a_property_is_lowered() {
        check_every_copied_part("PropertiesPass");
    }

    #[test]
    #[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
    fn a_copied_part_of_every_other_construct_is_lowered() {
        for pass in [
            "ModifiersPass",
            "DecoratorKeyword",
            "CheckedCastPass",
            "ParametricIsPass",
            "StatementExpressionPass",
            "VisibilityRenamePass",
            "TypeIs",
            "GenericPolyfillPass",
        ] {
            check_every_copied_part(pass);
        }
    }

    /// every pass that declares a lowering writes the types it declares it writes, which
    /// [`WRITERS`] has, and copies parts of the construct it replaces, which [`COPIERS`] has, or
    /// does neither
    #[test]
    fn every_pass_declaring_a_lowering_is_audited() {
        DECLARED_SUBSUMPTIONS.with(|declared| declared.borrow_mut().clear());
        transpile("x = 1\n", &Config::test_default()).expect("transpile failed");
        let declared = DECLARED_SUBSUMPTIONS.with(std::cell::RefCell::take);
        for (pass, lowerings) in declared {
            let audited = WRITERS.iter().any(|(writer, ..)| *writer == pass)
                || COPIERS.iter().any(|(copier, _)| *copier == pass);
            let neither = NEITHER.iter().any(|(neither, _)| *neither == pass);
            assert!(
                lowerings.is_empty() || audited != neither,
                "`{pass}` declares {lowerings:?}"
            );
        }
    }

    #[test]
    fn a_construct_a_pass_writes_whole_is_written_lowered() {
        check(&whole_construct_cases(), PythonVersion::PY310);
    }

    /// every lowering a pass declares it writes has a case above or an entry in
    /// [`SHOWN_ELSEWHERE`], so a declaration added later fails here until something shows
    /// it written — and an entry whose declaration is gone fails too
    #[test]
    fn every_declared_lowering_is_shown_written() {
        DECLARED_SUBSUMPTIONS.with(|declared| declared.borrow_mut().clear());
        transpile("x = 1\n", &Config::test_default()).expect("transpile failed");
        let declared = DECLARED_SUBSUMPTIONS.with(std::cell::RefCell::take);
        let cases: Vec<Case> = type_expression_cases()
            .into_iter()
            .chain(whole_construct_cases())
            .chain(type_test_target_cases())
            .collect();

        let mut failures = Vec::new();
        for &(pass, lowerings) in &declared {
            for lowering in lowerings {
                let in_a_case = cases
                    .iter()
                    .any(|case| case.pass == pass && case.lowerings.contains(lowering));
                let elsewhere = SHOWN_ELSEWHERE
                    .iter()
                    .any(|(shown, shown_lowering, _)| *shown == pass && shown_lowering == lowering);
                if !in_a_case && !elsewhere {
                    failures.push(format!(
                        "`{pass}` declares it writes {lowering:?}, and nothing shows it"
                    ));
                }
            }
        }
        for (pass, lowering, _) in SHOWN_ELSEWHERE {
            if !declared
                .iter()
                .any(|(name, lowerings)| name == pass && lowerings.contains(lowering))
            {
                failures.push(format!(
                    "`{pass}` no longer declares {lowering:?}, which `SHOWN_ELSEWHERE` lists"
                ));
            }
        }
        for case in &cases {
            if !declared.iter().any(|(name, lowerings)| {
                *name == case.pass
                    && case
                        .lowerings
                        .iter()
                        .all(|lowering| lowerings.contains(lowering))
            }) {
                failures.push(format!(
                    "a case shows `{}` writing {:?}, which it does not declare",
                    case.pass, case.lowerings
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
