//! This module walks the AST and collects a set of "semantic tokens" for a file
//! or a range within a file. Each semantic token provides a "token type" and zero
//! or more "modifiers". This information can be used by an editor to provide
//! color coding based on semantic meaning.
//!
//! Visual Studio has a very useful debugger that allows you to inspect the
//! semantic tokens for any given position in the code. Not only is this useful
//! to debug our semantic highlighting, it also allows easy comparison with
//! how Pylance (or other LSPs) highlight a certain token. You can open the scope inspector,
//! with the Command Palette (Command/Ctrl+Shift+P), then select the
//!  `Developer: Inspect Editor Tokens and Scopes` command.
//!
//! Current limitations and areas for future improvement:
//!
//! TODO: Need to handle semantic tokens within quoted annotations.
//!
//! TODO: Properties (or perhaps more generally, descriptor objects?) should be
//! classified as property tokens rather than just variables.
//!
//! TODO: Special forms like `Protocol` and `TypedDict` should probably be classified
//! as class tokens, but they are currently classified as variables.
//!
//! TODO: Type aliases (including those defined with the Python 3.12 "type" statement)
//! do not currently have a dedicated semantic token type, but they maybe should.
//!
//! TODO: Additional token modifiers might be added (e.g. for static methods,
//! abstract methods and classes).

use crate::Db;
use crate::injection::injections;
use bitflags::bitflags;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::helpers::{
    callable_raises_clause_spans, consumed_keywords, if_let_keyword_range,
    negated_narrowing_predicate, parameter_modifiers, raises_clause_spans, return_guards,
    word_token_ranges,
};
use ruff_python_ast::script::ScriptTag;
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::visitor::source_order::{
    SourceOrderVisitor, TraversalSignal, walk_arguments, walk_elif_else_clause, walk_expr,
    walk_stmt,
};
use ruff_python_ast::{
    self as ast, AnyNodeRef, AnyStringFlags, ArgOrKeyword, BytesLiteral, Expr,
    InterpolatedStringElement, Stmt, StringLiteral, TypeParam,
};
use ruff_python_literal::format::FormatSpec;
use ruff_python_literal::mini_language::FormatSpecComponent;
use ruff_python_literal::strftime;
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};
use std::ops::Deref;
use toml_parser::decoder::ScalarKind;
use toml_parser::parser::{Event, EventKind};
use ty_module_resolver::{KnownModule, file_to_module};
use ty_project::script_tag;
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind, ParameterDefinitionNodeKind};
use ty_python_core::scope::ScopeKind;
use ty_python_semantic::{
    HasDefinition, HasType, ImportAliasResolution, ResolvedDefinition, SemanticModel,
    definitions_for_attribute, definitions_for_imported_symbol,
    types::format::{SpecLanguage, spec_language},
    types::ide_support::{
        CallArgumentForm, call_argument_forms, definition_for_name,
        static_member_type_for_attribute,
    },
    types::{KnownInstanceType, MethodDecorator, SpecialFormType, Type, TypeVarKind},
};

/// Semantic token types supported by the language server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SemanticTokenType {
    // This enum must be kept in sync with the SemanticTokenType below.
    Namespace,
    Class,
    Parameter,
    SelfParameter,
    ClsParameter,
    Variable,
    Property,
    Function,
    Method,
    Keyword,
    String,
    Number,
    Decorator,
    BuiltinConstant,
    TypeParameter,
    // New variants must be appended, never inserted: a token type's position in
    // this enum is the index the LSP wire format sends for it, and the client
    // resolves that index against the legend `all` produces.
    /// Only produced for django templates, which have comments of their own.
    Comment,
    /// Only produced for django templates, whose `|`, `:` and delimiters have no
    /// python counterpart worth colouring.
    Operator,
    Regexp,
    /// basedpython: only produced for code reported as unreachable, when the client asks for
    /// every character of it to carry a token: a bracket, a comma, a colon or a dot, which is not
    /// an operator
    Punctuation,
}

impl SemanticTokenType {
    /// Returns all supported semantic token types as enum variants.
    pub const fn all() -> [SemanticTokenType; 19] {
        [
            SemanticTokenType::Namespace,
            SemanticTokenType::Class,
            SemanticTokenType::Parameter,
            SemanticTokenType::SelfParameter,
            SemanticTokenType::ClsParameter,
            SemanticTokenType::Variable,
            SemanticTokenType::Property,
            SemanticTokenType::Function,
            SemanticTokenType::Method,
            SemanticTokenType::Keyword,
            SemanticTokenType::String,
            SemanticTokenType::Number,
            SemanticTokenType::Decorator,
            SemanticTokenType::BuiltinConstant,
            SemanticTokenType::TypeParameter,
            SemanticTokenType::Comment,
            SemanticTokenType::Operator,
            SemanticTokenType::Regexp,
            SemanticTokenType::Punctuation,
        ]
    }

    /// Converts this semantic token type to its LSP string representation.
    /// Some of these are standardized terms in the LSP specification,
    /// while others are specific to the ty language server. It's important
    /// to use the standardized ones where possible because clients can
    /// use these for standardized color coding and syntax highlighting.
    /// For details, refer to this LSP specification:
    /// <https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#semanticTokenTypes>
    pub const fn as_lsp_concept(&self) -> &'static str {
        match self {
            SemanticTokenType::Namespace => "namespace",
            SemanticTokenType::Class => "class",
            SemanticTokenType::Parameter => "parameter",
            SemanticTokenType::SelfParameter => "selfParameter",
            SemanticTokenType::ClsParameter => "clsParameter",
            SemanticTokenType::Variable => "variable",
            SemanticTokenType::Property => "property",
            SemanticTokenType::Function => "function",
            SemanticTokenType::Method => "method",
            SemanticTokenType::Keyword => "keyword",
            SemanticTokenType::String => "string",
            SemanticTokenType::Number => "number",
            SemanticTokenType::Decorator => "decorator",
            SemanticTokenType::BuiltinConstant => "builtinConstant",
            SemanticTokenType::TypeParameter => "typeParameter",
            SemanticTokenType::Comment => "comment",
            SemanticTokenType::Operator => "operator",
            SemanticTokenType::Regexp => "regexp",
            SemanticTokenType::Punctuation => "punctuation",
        }
    }
}

bitflags! {
    /// Semantic token modifiers using bit flags.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct SemanticTokenModifier: u32 {
        const DEFINITION = 1 << 0;
        const READONLY = 1 << 1;
        const ASYNC = 1 << 2;
        const DOCUMENTATION = 1 << 3;
        /// the name is the language's own rather than the project's: in a
        /// python or basedpython file, one the `builtins` module defines
        /// (`print`, `len`, `str`); in a django template, a builtin tag or
        /// filter rather than one the project registered
        const DEFAULT_LIBRARY = 1 << 4;
        /// The name is bound in the scope of a function, a lambda or a
        /// comprehension: a parameter or a local, as against a module global or
        /// a class attribute. An editor colours these per name — "rainbow"
        /// highlighting — which only reads well for names that live and die with
        /// one call.
        const FUNCTION_SCOPE = 1 << 5;
        /// the token is part of a type expression: an annotation — a
        /// parameter's, a variable's, or what a function returns or raises —
        /// a type alias's value, a type parameter's bound or default, or an
        /// argument the checker reads as a type (`cast(list[int], x)`)
        const ANNOTATION = 1 << 6;
        /// the name is a dunder, `__name__` or `__init__`: one the language
        /// gives a meaning of its own
        const DUNDER = 1 << 7;
        /// the name of a keyword argument in a call: `scale` in
        /// `cart.total(scale=2.0)`. its token type is `parameter`
        const KEYWORD_ARGUMENT = 1 << 8;
        /// the token lies in code reported as unreachable, where the client asked for every
        /// token there to say so; see [`mark_unreachable_code`]
        const UNREACHABLE = 1 << 9;
        /// the token is an escape sequence inside a string literal, `\n` in `"a\nb"`
        const ESCAPE_SEQUENCE = 1 << 10;
    }
}

impl SemanticTokenModifier {
    /// Returns all supported token modifiers for LSP capabilities.
    /// Some of these are standardized terms in the LSP specification,
    /// while others may be specific to the ty language server. It's
    /// important to use the standardized ones where possible because
    /// clients can use these for standardized color coding and syntax
    /// highlighting. For details, refer to this LSP specification:
    /// <https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#semanticTokenModifiers>
    /// New modifiers must be appended, never inserted: a modifier's bit position
    /// is the index the LSP wire format sends for it.
    pub fn all_names() -> Vec<&'static str> {
        vec![
            "definition",
            "readonly",
            "async",
            "documentation",
            "defaultLibrary",
            "functionScope",
            "annotation",
            "dunder",
            "keywordArgument",
            "unreachable",
            "escapeSequence",
        ]
    }
}

/// `tokens`, the semantic tokens of `file` (in `range`, when given), with every one inside a
/// range of unreachable code marked [`SemanticTokenModifier::UNREACHABLE`], and a token of its own
/// added, marked the same, for every part of that code in `range` no token covered: a keyword
/// such as `return`, an operator, a bracket, a comma, a comment
///
/// the ranges are [`unreachable_code`](crate::unreachable_code)'s, the very ranges of the
/// unreachable-code hints, so an editor that fades the code those hints report rather than
/// greying it can fade every character of it in its own colours: it finds the tokens it colours
/// by their type, and the fading by the modifier
pub fn mark_unreachable_code(
    db: &dyn Db,
    file: ruff_db::files::File,
    tokens: &[SemanticToken],
    range: Option<TextRange>,
) -> Vec<SemanticToken> {
    let unreachable = crate::unreachable_code(db, file);
    if unreachable.ranges().is_empty() {
        return tokens.to_vec();
    }

    // a token is marked by the whole of the code it lies in: a range request answers every
    // token that overlaps the range, and one that sticks out of it is no less unreachable
    let mut marked: Vec<SemanticToken> = tokens
        .iter()
        .map(|token| SemanticToken {
            modifiers: if unreachable.contains(token.range) {
                token.modifiers | SemanticTokenModifier::UNREACHABLE
            } else {
                token.modifiers
            },
            ..token.clone()
        })
        .collect();

    let regions = unreachable
        .ranges()
        .iter()
        .filter_map(|unreachable| match range {
            Some(range) => unreachable
                .intersect(range)
                .filter(|range| !range.is_empty()),
            None => Some(*unreachable),
        });
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let lexed = parsed.tokens(db);
    for region in regions {
        let first = lexed.partition_point(|token| token.end() <= region.start());
        for token in &lexed[first..] {
            if token.start() >= region.end() {
                break;
            }
            let Some(token_type) = unreachable_filler_type(token.kind()) else {
                continue;
            };
            let Some(part) = token.range().intersect(region) else {
                continue;
            };
            // the parts of the token no semantic token covers already
            let covering = tokens.partition_point(|covered| covered.range.end() <= part.start());
            let mut start = part.start();
            for covered in &tokens[covering..] {
                if covered.range.start() >= part.end() {
                    break;
                }
                if covered.range.start() > start {
                    marked.push(SemanticToken {
                        range: TextRange::new(start, covered.range.start()),
                        token_type,
                        modifiers: SemanticTokenModifier::UNREACHABLE,
                    });
                }
                start = start.max(covered.range.end());
            }
            if start < part.end() {
                marked.push(SemanticToken {
                    range: TextRange::new(start, part.end()),
                    token_type,
                    modifiers: SemanticTokenModifier::UNREACHABLE,
                });
            }
        }
    }
    marked.sort_by_key(|token| (token.range.start(), token.range.end()));
    marked
}

/// the type a token of unreachable code that has no semantic token is given: what it is spelled
/// as. `None` for one with no characters to fade, a newline or an indent
fn unreachable_filler_type(kind: TokenKind) -> Option<SemanticTokenType> {
    Some(match kind {
        TokenKind::Newline
        | TokenKind::NonLogicalNewline
        | TokenKind::Indent
        | TokenKind::Dedent
        | TokenKind::EndOfFile
        | TokenKind::Unknown => return None,
        TokenKind::Comment => SemanticTokenType::Comment,
        TokenKind::Identifier => SemanticTokenType::Variable,
        TokenKind::Int | TokenKind::Float | TokenKind::Complex => SemanticTokenType::Number,
        TokenKind::True | TokenKind::False | TokenKind::None | TokenKind::Ellipsis => {
            SemanticTokenType::BuiltinConstant
        }
        kind if kind.is_keyword() => SemanticTokenType::Keyword,
        TokenKind::Lpar
        | TokenKind::Rpar
        | TokenKind::Lsqb
        | TokenKind::Rsqb
        | TokenKind::Lbrace
        | TokenKind::Rbrace
        | TokenKind::Comma
        | TokenKind::Colon
        | TokenKind::Semi
        | TokenKind::Dot => SemanticTokenType::Punctuation,
        // basedpython's own operators, which `is_operator` does not name
        TokenKind::Question
        | TokenKind::DoubleQuestion
        | TokenKind::QuestionDot
        | TokenKind::Exclamation => SemanticTokenType::Operator,
        kind if kind.is_operator() => SemanticTokenType::Operator,
        TokenKind::String
        | TokenKind::FStringStart
        | TokenKind::FStringMiddle
        | TokenKind::FStringEnd
        | TokenKind::TStringStart
        | TokenKind::TStringMiddle
        | TokenKind::TStringEnd => SemanticTokenType::String,
        // a keyword or an operator, matched above, or an ipython escape command, `%time`, which
        // is faded with the rest
        _ => SemanticTokenType::Operator,
    })
}

/// A semantic token with its position and classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticToken {
    pub range: TextRange,
    pub token_type: SemanticTokenType,
    pub modifiers: SemanticTokenModifier,
}

impl Ranged for SemanticToken {
    fn range(&self) -> TextRange {
        self.range
    }
}

/// The result of semantic tokenization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticTokens {
    tokens: Vec<SemanticToken>,
}

impl SemanticTokens {
    /// Create a new `SemanticTokens` instance.
    pub(crate) fn new(tokens: Vec<SemanticToken>) -> Self {
        Self { tokens }
    }
}

impl Deref for SemanticTokens {
    type Target = [SemanticToken];

    fn deref(&self) -> &Self::Target {
        &self.tokens
    }
}

/// What the client does with the fragments of another language a file holds,
/// which is what decides whether they are still strings here.
///
/// Not something this crate can work out for itself: `by/injections` is a
/// request a client either makes or does not, and the answer changes what the
/// tokens should say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fragments {
    /// The client asks for the injections and paints each fragment in the
    /// language it names. A `string` token over the same characters would be
    /// drawn on top of that, hiding the result, so the fragment gets none.
    Injected,

    /// The client does not inject, so nothing else is going to paint the
    /// fragment and it keeps the token every other string gets.
    Strings,
}

/// Generates semantic tokens for a Python file within the specified range.
/// Pass None to get tokens for the entire file.
pub fn semantic_tokens(
    db: &dyn Db,
    file: ProgramFile<'_>,
    range: Option<TextRange>,
    fragments: Fragments,
) -> SemanticTokens {
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let model = SemanticModel::new(db, file);
    let source = source_text(db, file.file(db));

    let mut injected: Vec<_> = match fragments {
        Fragments::Injected => injections(db, file)
            .iter()
            .flat_map(|injection| injection.ranges.iter().copied())
            .collect(),
        Fragments::Strings => Vec::new(),
    };
    // `holds_injection` looks a literal up by where it starts
    injected.sort_unstable_by_key(Ranged::start);
    let mut visitor = SemanticTokenVisitor::new(&model, &source, range, injected);
    visitor.expecting_docstring = true;
    visitor.visit_body(parsed.suite());

    if let Some(tag) = script_tag(db, file.file(db)) {
        let insertion = visitor
            .tokens
            .partition_point(|token| token.start() < tag.start());
        visitor
            .tokens
            .splice(insertion..insertion, script_metadata_tokens(tag, range));
    }

    SemanticTokens::new(visitor.tokens)
}

/// Highlights embedded TOML without treating its Python comment prefixes as TOML content.
fn script_metadata_tokens(tag: &ScriptTag, range: Option<TextRange>) -> Vec<SemanticToken> {
    let metadata = tag.metadata();
    let tokens = toml_parser::Source::new(metadata).lex().collect::<Vec<_>>();
    let mut semantic_tokens = Vec::new();
    let mut in_table_header = false;

    toml_parser::parser::parse_document(
        &tokens,
        &mut |event: Event| {
            let span = event.span();
            let Some(text) = metadata.get(span.start()..span.end()) else {
                return;
            };

            let token_type = match event.kind() {
                EventKind::StdTableOpen | EventKind::ArrayTableOpen => {
                    in_table_header = true;
                    SemanticTokenType::Operator
                }
                EventKind::StdTableClose | EventKind::ArrayTableClose => {
                    in_table_header = false;
                    SemanticTokenType::Operator
                }
                EventKind::InlineTableOpen
                | EventKind::InlineTableClose
                | EventKind::ArrayOpen
                | EventKind::ArrayClose
                | EventKind::KeySep
                | EventKind::KeyValSep
                | EventKind::ValueSep => SemanticTokenType::Operator,
                EventKind::SimpleKey if in_table_header => SemanticTokenType::Namespace,
                EventKind::SimpleKey => SemanticTokenType::Variable,
                EventKind::Scalar => {
                    let scalar = toml_parser::Raw::new_unchecked(text, event.encoding(), span);

                    match scalar.decode_scalar(&mut (), &mut ()) {
                        ScalarKind::String => SemanticTokenType::String,
                        ScalarKind::Boolean(_) => SemanticTokenType::BuiltinConstant,
                        ScalarKind::DateTime => SemanticTokenType::Regexp,
                        ScalarKind::Float | ScalarKind::Integer(_) => SemanticTokenType::Number,
                    }
                }
                EventKind::Newline => {
                    in_table_header = false;
                    return;
                }
                _ => return,
            };

            let Ok(mut offset) = TextSize::try_from(span.start()) else {
                return;
            };

            // Multiline TOML values are interrupted by Python comment prefixes in the source.
            // Highlight each metadata line separately so those prefixes remain comments.
            for line in text.split_inclusive('\n') {
                let content = line.strip_suffix('\n').unwrap_or(line);
                let token_range = tag
                    .source_map()
                    .map_range(TextRange::at(offset, content.text_len()));
                offset += line.text_len();

                if token_range.is_empty()
                    || range.is_some_and(|requested| {
                        token_range
                            .intersect(requested)
                            .is_none_or(TextRange::is_empty)
                    })
                {
                    continue;
                }

                semantic_tokens.push(SemanticToken {
                    range: token_range,
                    token_type,
                    modifiers: SemanticTokenModifier::empty(),
                });
            }
        },
        &mut (),
    );

    semantic_tokens
}

/// basedpython's callable-type parameter modifiers, written ahead of the parameter
/// they modify: `context`, and the lifetime modifiers that borrow it.
const CALLABLE_PARAMETER_MODIFIERS: &[&str] = &["context", "local", "once"];

/// basedpython's `some`, written after a parameter's colon and ahead of the bound
/// it makes that parameter's type an anonymous type parameter over.
const SOME_BINDER: &[&str] = &["some"];

/// The keyword introducing a basedpython match type, written where an ordinary type
/// alias's value would start.
const MATCH_TYPE: &[&str] = &["match"];

/// The keyword introducing one case of a basedpython match type.
const MATCH_TYPE_CASE: &[&str] = &["case"];

/// The keyword introducing a basedpython narrowing return annotation, written
/// between the `->` and the places it asserts.
const ASSERTS_RETURN: &[&str] = &["asserts"];

/// The keywords a basedpython type-parameter declaration writes ahead of its
/// name — `reified`, then the variance keywords.
const TYPE_PARAM_MODIFIERS: &[&str] = &["reified", "in", "out"];

/// The keyword introducing a type mapping, written between a type parameter's name
/// and the mapping it ranges over.
const TYPE_MAPPING: &[&str] = &["in"];

/// The visibility keywords a type alias carries, `private` and `public`. `type` itself is
/// python's own soft keyword, highlighted lexically like every other one.
const TYPE_ALIAS_VISIBILITY: &[&str] = &["private", "public"];

/// The keyword introducing an inline protocol type, written ahead of its members.
const INLINE_PROTOCOL: &[&str] = &["protocol"];

/// the keyword of a read-only inline protocol member, `protocol(let a: int)`
const INLINE_PROTOCOL_LET: &[&str] = &["let"];

/// basedpython's postfix `await`, written after the awaited expression.
const POSTFIX_AWAIT: &[&str] = &["await"];

/// The re-exporting spelling of `import`, written between a `from` import's
/// module and its names.
const EXPORT_IMPORT: &[&str] = &["export"];

/// The keyword of an import that runs where it is written, ahead of its `import`
/// or `from`.
const EAGER_IMPORT: &[&str] = &["eager"];

/// The keywords that introduce an accessor inside a basedpython property
/// construct. They are consumed by the parser: the members it synthesizes are
/// ranged onto the accessor bodies, not onto the headers.
const ACCESSOR_KEYWORDS: &[&str] = &["get", "set", "field", "late"];

/// One member of a property construct, and which part of the source it stands
/// for. Only a setter can declare a name in its header.
#[derive(Debug, Clone, Copy, PartialEq)]
enum AccessorPiece {
    Getter,
    Setter,
    Backing,
}

/// A part of a property member that stands for source text of its own.
enum AccessorContent<'a> {
    Statement(&'a Stmt),
    Annotation(&'a Expr),
    Value(&'a Expr),
}

impl Ranged for AccessorContent<'_> {
    fn range(&self) -> TextRange {
        match self {
            AccessorContent::Statement(statement) => statement.range(),
            AccessorContent::Annotation(expr) | AccessorContent::Value(expr) => expr.range(),
        }
    }
}

/// The value a property's backing declaration stores, which for a property
/// written `var x: int = 0` is the initialiser from the construct's head.
fn property_backing_value(statement: &Stmt) -> Option<&Expr> {
    match statement {
        Stmt::AnnAssign(assignment) => assignment.value.as_deref(),
        Stmt::Assign(assignment) => Some(&assignment.value),
        _ => None,
    }
}

/// The parts of a property member that stand for the accessor it was built from,
/// in source order.
///
/// Anything ranged outside the member is the construct's head reaching it a second
/// time — the declared type on a backing declaration or on a setter's parameter —
/// and anything with an empty range is synthesized outright, as in the pass-through
/// accessors a `var` gets for free.
fn accessor_content(statement: &Stmt) -> Vec<AccessorContent<'_>> {
    let accessor = statement.range();
    let mut content: Vec<AccessorContent<'_>> = match statement {
        Stmt::FunctionDef(function) => function
            .body
            .iter()
            .map(AccessorContent::Statement)
            .collect(),
        Stmt::AnnAssign(assignment) => [
            Some(AccessorContent::Annotation(&assignment.annotation)),
            assignment.value.as_deref().map(AccessorContent::Value),
        ]
        .into_iter()
        .flatten()
        .collect(),
        Stmt::Assign(assignment) => vec![AccessorContent::Value(&assignment.value)],
        _ => Vec::new(),
    };
    content.retain(|node| !node.range().is_empty() && accessor.contains_range(node.range()));
    content.sort_by_key(Ranged::start);
    content
}

/// The name a place is rooted at — `self` in `self.data`.
/// how a format spec clause is coloured: the counts read as numbers, the fill
/// as the character it is, and the flags and presentation type as the operators
/// of the mini-language
///
/// the `0` of `{x:06}` is a fill, not a count — it is the shorthand that writes
/// `0=` before the width — so it is coloured as the character it pads with
fn format_spec_token_type(component: FormatSpecComponent) -> SemanticTokenType {
    match component {
        FormatSpecComponent::Fill | FormatSpecComponent::Zero => SemanticTokenType::String,
        FormatSpecComponent::Width | FormatSpecComponent::Precision => SemanticTokenType::Number,
        FormatSpecComponent::Conversion
        | FormatSpecComponent::Align
        | FormatSpecComponent::Sign
        | FormatSpecComponent::AlternateForm
        | FormatSpecComponent::Grouping
        | FormatSpecComponent::Type => SemanticTokenType::Keyword,
    }
}

fn place_root(place: &Expr) -> Option<&ast::ExprName> {
    match place {
        Expr::Name(name) => Some(name),
        Expr::Attribute(attribute) => place_root(&attribute.value),
        _ => None,
    }
}

/// True when `func` came from basedpython's `init(...)` shorthand, which the
/// parser expands to a `__init__` function named over the `init` keyword itself.
fn is_init_method(func: &ast::StmtFunctionDef) -> bool {
    func.decorator_list.iter().any(|decorator| {
        matches!(&decorator.expression, Expr::Name(name) if name.id.as_str() == "__init_method__")
    })
}

/// Splits a basedpython declaration's annotation into the range of the keyword
/// it was written with and the type the user actually spelled, if any.
///
/// The parser models `sentinel A`, `let x = 5`, `newtype Foo = int` and the
/// modifier declarations as an annotated assignment whose annotation is a
/// synthetic marker spanning the keyword text. A declaration that also carries a
/// type keeps it under the marker — `let x: T = v` parses as `x: __let__[T] = v`
/// — so the marker is the subscripted value there rather than the annotation
/// itself. Synthetic markers are the only `Name`s with an
/// [`Invalid`](ast::ExprContext::Invalid) context, since they name a keyword
/// rather than anything at runtime.
fn declaration_keyword(annotation: &Expr) -> Option<(TextRange, Option<&Expr>)> {
    match annotation {
        Expr::Name(marker) if marker.ctx.is_invalid() => Some((marker.range(), None)),
        Expr::Subscript(subscript) => match subscript.value.as_ref() {
            Expr::Name(marker) if marker.ctx.is_invalid() => {
                Some((marker.range(), Some(subscript.slice.as_ref())))
            }
            _ => None,
        },
        _ => None,
    }
}

/// AST visitor that collects semantic tokens.
#[expect(clippy::struct_excessive_bools)]
struct SemanticTokenVisitor<'db> {
    model: &'db SemanticModel<'db>,
    /// Source text the visited ranges index into. Empty when the visited AST is
    /// not backed by the file's own text (a string annotation's sub-AST), in
    /// which case [`Self::keyword_range`] leaves ranges untrimmed.
    source: &'db str,
    /// basedpython keyword sugar that reuses ordinary identifiers (`super`,
    /// `dynamic`, `constraints`) is only keyword-highlighted in basedpython
    /// files, mirroring how ty only resolves it there.
    is_basedpython: bool,
    tokens: Vec<SemanticToken>,
    in_class_scope: bool,
    in_type_form: bool,
    /// basedpython: whether the pattern being visited belongs to a match type, whose
    /// captures bind type variables rather than values.
    in_match_type: bool,
    in_target_creating_definition: bool,
    in_docstring: bool,
    expecting_docstring: bool,
    range_filter: Option<TextRange>,
    /// the language the format spec being visited is written in, when the
    /// value's type says which. its clauses are classified individually rather
    /// than as one string
    in_format_spec: Option<SpecLanguage>,
    /// basedpython: the places a narrowing return annotation names, each with the
    /// classification of the parameter it refers to. Only set while the annotation
    /// is being visited.
    guard_places: Vec<(TextRange, SemanticTokenType)>,
    /// Where this file holds a fragment of another language, sorted by where
    /// each range starts.
    ///
    /// A string literal that holds one gets no `string` token, because an editor
    /// injecting that language paints the fragment in it and a `string` token
    /// over the top would hide the result — the whole point of reporting the
    /// injection is that the fragment stops being read as a string.
    ///
    /// Empty unless the client said it paints the fragments itself, because a
    /// client that never asks for the injections has nothing to paint them with
    /// and dropping the token would leave the fragment plain text. See
    /// [`Fragments`].
    injected: Vec<TextRange>,
}

impl<'db> SemanticTokenVisitor<'db> {
    /// Whether a fragment of another language sits inside `content`.
    ///
    /// A fragment's ranges are always inside the literal that holds them, so
    /// containment is the test — and a fragment may be reported as several
    /// ranges of one literal, because a dedented triple-quoted string's text is
    /// what survives its indentation. That is why the search starts rather than
    /// stops at the first range that could be inside: one dedented block
    /// contributes a range per line.
    fn holds_injection(&self, content: TextRange) -> bool {
        let from = self
            .injected
            .partition_point(|range| range.start() < content.start());
        self.injected[from..]
            .iter()
            .take_while(|range| range.start() <= content.end())
            .any(|range| content.contains_range(*range))
    }

    fn new(
        model: &'db SemanticModel<'db>,
        source: &'db str,
        range_filter: Option<TextRange>,
        injected: Vec<TextRange>,
    ) -> Self {
        Self {
            model,
            source,
            is_basedpython: model.file().source_type(model.db()).is_basedpython(),
            injected,
            tokens: Vec::new(),
            in_class_scope: false,
            in_match_type: false,
            in_target_creating_definition: false,
            in_type_form: false,
            in_docstring: false,
            in_format_spec: None,
            range_filter,
            expecting_docstring: false,
            guard_places: Vec::new(),
        }
    }

    /// Narrows a synthetic node's range to the surface keyword text it stands
    /// for. The parser gives a basedpython modifier's synthetic decorator a
    /// range spanning the keyword *plus* the whitespace up to the `def`/`class`
    /// it modifies, which must not be highlighted.
    fn keyword_range(&self, range: TextRange) -> TextRange {
        let Some(text) = self.source.get(range.start().into()..range.end().into()) else {
            return range;
        };
        TextRange::at(range.start(), text.trim_end().text_len())
    }

    /// The `for` of an `implements ... for ...` declaration, which sits between
    /// the last interface and the first pattern and has no node of its own.
    fn for_keyword_range(&self, after: TextSize, before: TextSize) -> Option<TextRange> {
        let between = self.source.get(usize::from(after)..usize::from(before))?;
        let offset = between.find("for")?;
        let start = after + TextSize::try_from(offset).ok()?;
        Some(TextRange::at(start, TextSize::from(3)))
    }

    /// True when `name` resolves to no binding, i.e. it is a bare keyword rather
    /// than a user-defined symbol shadowing one.
    fn is_unbound(&self, name: &ast::ExprName) -> bool {
        definition_for_name(self.model, name, ImportAliasResolution::ResolveAliases).is_none()
    }

    /// True when this identifier is a basedpython keyword rather than a
    /// reference, matching the conditions under which the language gives it
    /// keyword meaning.
    fn is_keyword_name(&self, name: &ast::ExprName) -> bool {
        if !self.is_basedpython {
            return false;
        }

        match name.id.as_str() {
            // every load of a bare `super` is the keyword — `super.f` and
            // `super[T].f` alike lower through it, and a `super` that is read
            // rather than bound can never be anything else
            "super" => name.ctx.is_load(),
            // only the unshadowed keyword denotes the dynamic type, and only in
            // a type expression; elsewhere `dynamic` is an ordinary identifier
            "dynamic" => self.in_type_form && self.is_unbound(name),
            // a type argument left out, which no binding of the name takes over in a type. a call
            // may leave one out as well, `pair[_, str](1, "a")`
            "_" => self.in_type_form || (name.ctx.is_load() && self.is_unbound(name)),
            _ => false,
        }
    }

    /// basedpython: highlight every keyword the parser consumed without leaving
    /// an AST node, written between `start` and `end`.
    fn add_consumed_keywords(&mut self, start: TextSize, end: TextSize, keywords: &[&str]) {
        if start > end {
            return;
        }
        let source = self.source;
        for keyword in consumed_keywords(source, TextRange::new(start, end), keywords) {
            self.add_token(
                keyword,
                SemanticTokenType::Keyword,
                SemanticTokenModifier::empty(),
            );
        }
    }

    /// A name a pattern binds. basedpython's match types match on *types*, so a capture
    /// there declares a type variable the case body is written in terms of.
    fn add_capture_token(&mut self, name: &ast::Identifier) {
        let (token_type, modifiers) = if self.in_match_type {
            (
                SemanticTokenType::TypeParameter,
                SemanticTokenModifier::DEFINITION,
            )
        } else {
            (
                SemanticTokenType::Variable,
                self.binding_scope_modifiers(name),
            )
        };
        self.add_token(name.range(), token_type, modifiers);
    }

    /// basedpython: highlight the `let` of an `if let <pattern> := <subject>:`
    /// clause. Only the pattern reaches the AST, so the keyword is recovered from
    /// the source between the clause keyword and the pattern
    fn add_if_let_keyword(&mut self, clause_start: TextSize, pattern: Option<&ast::Pattern>) {
        if let Some(pattern) = pattern
            && let Some(keyword) = if_let_keyword_range(self.source, clause_start, pattern)
        {
            self.add_token(
                keyword,
                SemanticTokenType::Keyword,
                SemanticTokenModifier::empty(),
            );
        }
    }

    /// emit one token per clause of a format spec, in written order
    ///
    /// returns `false` when the run is not a spec this can make sense of — an
    /// unparsable one, or a fragment either side of a nested replacement
    /// field — and the caller should fall back to a single `String` token
    fn add_format_spec_tokens(
        &mut self,
        literal: &ast::InterpolatedStringLiteralElement,
        language: SpecLanguage,
        flags: AnyStringFlags,
    ) -> bool {
        let range = literal.range();
        let Some(text) = self
            .source
            .get(range.start().to_usize()..range.end().to_usize())
        else {
            return false;
        };
        let spans: Vec<(std::ops::Range<usize>, SemanticTokenType)> = match language {
            // every `%` run is a directive, however well the platform renders it
            SpecLanguage::Strftime => strftime::directives(text)
                .into_iter()
                .map(|directive| (directive.span, SemanticTokenType::Keyword))
                .collect(),
            SpecLanguage::MiniLanguage(_) => {
                let Ok((FormatSpec::Static(_), spans)) = FormatSpec::parse_spanned(text) else {
                    return false;
                };
                spans
                    .iter()
                    .map(|(component, span)| (span, format_spec_token_type(component)))
                    .collect()
            }
        };
        let offset = |at: usize| range.start() + TextSize::try_from(at).unwrap_or_default();
        let mut written = 0;
        for (span, token_type) in &spans {
            // a strftime spec's text between directives is string text, escapes included
            if language == SpecLanguage::Strftime && written < span.start {
                self.highlight_string(TextRange::new(offset(written), offset(span.start)), flags);
            }
            self.add_token(
                TextRange::new(offset(span.start), offset(span.end)),
                *token_type,
                SemanticTokenModifier::empty(),
            );
            written = span.end;
        }
        if language == SpecLanguage::Strftime && !spans.is_empty() && written < text.len() {
            self.highlight_string(TextRange::new(offset(written), range.end()), flags);
        }
        !spans.is_empty()
    }

    fn highlight_string(&mut self, range: TextRange, flags: AnyStringFlags) {
        if self
            .range_filter
            .is_some_and(|filter| range.intersect(filter).is_none())
        {
            return;
        }

        let mut modifiers = SemanticTokenModifier::empty();
        modifiers.set(SemanticTokenModifier::DOCUMENTATION, self.in_docstring);

        let mut start = range.start();
        // a string annotation's sub-AST has no source to find escapes in, see `source`
        if self.source.get(range.to_std_range()).is_some() {
            for escape in ruff_python_parser::escape_sequence_ranges(self.source, range, flags) {
                self.add_token(
                    TextRange::new(start, escape.start()),
                    SemanticTokenType::String,
                    modifiers,
                );
                self.add_token(
                    escape,
                    SemanticTokenType::String,
                    modifiers | SemanticTokenModifier::ESCAPE_SEQUENCE,
                );
                start = escape.end();
            }
        }

        self.add_token(
            TextRange::new(start, range.end()),
            SemanticTokenType::String,
            modifiers,
        );
    }

    fn visit_interpolated_elements(
        &mut self,
        elements: &ast::InterpolatedStringElements,
        flags: AnyStringFlags,
    ) {
        for element in elements {
            if !self.enter_node(element.into()).is_traverse() {
                continue;
            }

            match element {
                InterpolatedStringElement::Literal(literal) => {
                    // inside a format spec the literal text is a language of its
                    // own, worth more than one flat `String` token
                    if let Some(language) = self.in_format_spec
                        && self.add_format_spec_tokens(literal, language, flags)
                    {
                        continue;
                    }
                    self.highlight_string(literal.range(), flags);
                }
                InterpolatedStringElement::Interpolation(field) => {
                    // the format spec's own elements are told apart from the field's
                    // expression, which is ordinary code even when the field is nested
                    // inside a spec
                    let outer = self.in_format_spec.take();
                    self.visit_expr(&field.expression);
                    if let Some(spec) = &field.format_spec {
                        // which language the spec is in is decided by the value's
                        // `__format__`, so the type has to be asked
                        let env = &self.model.program_environment();
                        self.in_format_spec = field
                            .expression
                            .inferred_type(self.model)
                            .and_then(|ty| spec_language(self.model.db(), env, ty));
                        self.visit_interpolated_elements(&spec.elements, flags);
                    }
                    self.in_format_spec = outer;
                }
            }
        }
    }

    fn add_token(
        &mut self,
        ranged: impl Ranged,
        token_type: SemanticTokenType,
        mut modifiers: SemanticTokenModifier,
    ) {
        let range = ranged.range();

        if range.is_empty() {
            return;
        }

        if self.in_type_form {
            modifiers |= SemanticTokenModifier::ANNOTATION;
        }
        if matches!(
            token_type,
            SemanticTokenType::Variable
                | SemanticTokenType::Property
                | SemanticTokenType::Function
                | SemanticTokenType::Method
                | SemanticTokenType::Class
                | SemanticTokenType::Parameter
        ) && self.source.get(range.to_std_range()).is_some_and(is_dunder)
        {
            modifiers |= SemanticTokenModifier::DUNDER;
        }

        // Only emit tokens that intersect with the range filter, if one is specified
        if let Some(range_filter) = self.range_filter {
            // Only include ranges that have a non-empty overlap. Adjacent ranges
            // should be excluded.
            if range
                .intersect(range_filter)
                .is_none_or(TextRange::is_empty)
            {
                return;
            }
        }

        // Debug assertion to ensure tokens are added in file order
        debug_assert!(
            self.tokens
                .last()
                .is_none_or(|last| last.start() <= range.start()),
            "Tokens must be added in file order: previous token ends at {:?}, new token starts at {:?}",
            self.tokens.last().map(SemanticToken::start),
            range.start()
        );

        self.tokens.push(SemanticToken {
            range,
            token_type,
            modifiers,
        });
    }

    fn is_constant_name(name: &str) -> bool {
        name.chars()
            .all(|c| c.is_uppercase() || c == '_' || c.is_numeric())
            && name.len() > 1
    }

    fn classify_name(
        &self,
        name: &ast::ExprName,
    ) -> Option<(SemanticTokenType, SemanticTokenModifier)> {
        // First try to classify the token based on its definition kind.
        let definition = definition_for_name(
            self.model,
            name,
            ty_python_semantic::ImportAliasResolution::ResolveAliases,
        );

        let name_str = name.id.as_str();
        let (token_type, mut modifiers) = definition
            .and_then(|definition| self.classify_from_definition(definition, name_str))
            .or_else(|| {
                // Fall back to type-based classification.
                let ty = name.inferred_type(self.model).unwrap_or(Type::unknown());
                self.classify_from_type_and_name_str(ty, name_str)
            })?;

        if self.binds_in_function_scope(name, definition) {
            modifiers |= SemanticTokenModifier::FUNCTION_SCOPE;
        }
        if definition.is_some_and(|definition| self.is_builtin(definition)) {
            modifiers |= SemanticTokenModifier::DEFAULT_LIBRARY;
        }
        Some((token_type, modifiers))
    }

    /// whether `definition` is one of the `builtins` module's, which a name reaches without an
    /// import
    fn is_builtin(&self, definition: Definition<'db>) -> bool {
        let db = self.model.db();
        file_to_module(db, definition.program_file(db).resolver_file(db))
            .is_some_and(|module| module.is_known(db, KnownModule::Builtins))
    }

    /// Whether `name` is bound in a function's, a lambda's or a comprehension's
    /// scope, given the definition it resolves to. See
    /// [`SemanticTokenModifier::FUNCTION_SCOPE`].
    fn binds_in_function_scope(
        &self,
        name: &ast::ExprName,
        resolved: Option<Definition<'db>>,
    ) -> bool {
        let db = self.model.db();
        let binding = match resolved {
            // resolved through an import to where another module defines it: the
            // name here is bound by the import, which is the scope it lives in
            Some(definition) if definition.program_file(db) != self.model.program_file() => {
                definition_for_name(
                    self.model,
                    name,
                    ty_python_semantic::ImportAliasResolution::PreserveAliases,
                )
            }
            resolved => resolved,
        };
        binding.is_some_and(|definition| self.is_function_scoped(definition))
    }

    /// Whether `definition` binds its name in a function's, a lambda's or a
    /// comprehension's scope.
    fn is_function_scoped(&self, definition: Definition<'db>) -> bool {
        let db = self.model.db();
        match definition.scope(db).scope(db).kind() {
            ScopeKind::Function | ScopeKind::Lambda => true,
            // an assignment expression in a comprehension binds in the scope around
            // the comprehension, which at the top of a module is the module's
            ScopeKind::Comprehension => {
                !matches!(definition.kind(db), DefinitionKind::NamedExpression(_))
                    || !definition.place(db).as_symbol().is_some_and(|symbol| {
                        ty_python_core::semantic_index(db, definition.program_file(db))
                            .symbol_resolves_to_global_scope(symbol, definition.file_scope(db))
                    })
            }
            ScopeKind::Module | ScopeKind::Class | ScopeKind::TypeParams | ScopeKind::TypeAlias => {
                false
            }
        }
    }

    /// The modifiers of the name a binding statement introduces without an
    /// expression of its own — an `except ... as` name, a pattern's capture —
    /// read off the definitions the semantic index keys on `node`.
    fn binding_scope_modifiers<'a>(
        &self,
        node: impl Into<ast::AnyNodeRef<'a>>,
    ) -> SemanticTokenModifier {
        let db = self.model.db();
        let index = ty_python_core::semantic_index(db, self.model.program_file());
        let in_function = index
            .try_definitions(db, node.into())
            .and_then(|definitions| definitions.first().copied())
            .is_some_and(|definition| self.is_function_scoped(definition));
        if in_function {
            SemanticTokenModifier::FUNCTION_SCOPE
        } else {
            SemanticTokenModifier::empty()
        }
    }

    fn classify_from_definition(
        &self,
        definition: Definition,
        name_str: &str,
    ) -> Option<(SemanticTokenType, SemanticTokenModifier)> {
        let mut modifiers = SemanticTokenModifier::empty();
        let db = self.model.db();
        let model = SemanticModel::new(db, definition.program_file(db));

        if model.is_type_alias_definition(definition) {
            return Some((SemanticTokenType::Class, modifiers));
        }

        match definition.kind(db) {
            DefinitionKind::Function(_) => {
                // a method is a `def` made in a class body, wherever it is used
                // from: `field` called in a dataclass's body is the function
                // `dataclasses` defines
                if definition.scope(db).scope(db).kind() == ScopeKind::Class {
                    Some((SemanticTokenType::Method, modifiers))
                } else {
                    Some((SemanticTokenType::Function, modifiers))
                }
            }
            DefinitionKind::Class(_) => Some((SemanticTokenType::Class, modifiers)),
            // basedpython: a match type's captures are type variables too — the case body
            // is written in terms of them
            DefinitionKind::TypeVar(_)
            | DefinitionKind::ParamSpec(_)
            | DefinitionKind::TypeVarTuple(_)
            | DefinitionKind::TypeMatchCapture(_) => {
                Some((SemanticTokenType::TypeParameter, modifiers))
            }
            DefinitionKind::Parameter(ParameterDefinitionNodeKind::Parameter(parameter, _)) => {
                let parsed = parsed_module(db, definition.python_file(db));
                let ty = parameter.node(&parsed.load(db)).inferred_type(&model);

                if let Some(ty) = ty {
                    let type_var = match ty {
                        Type::TypeVar(type_var) => Some((type_var, false)),
                        Type::SubclassOf(subclass_of) => {
                            subclass_of.into_type_var().map(|var| (var, true))
                        }
                        _ => None,
                    };

                    if let Some((type_var, is_cls)) = type_var
                        && matches!(
                            type_var.typevar(db).kind(db),
                            TypeVarKind::TypingSelf { .. }
                        )
                    {
                        let kind = if is_cls {
                            SemanticTokenType::ClsParameter
                        } else {
                            SemanticTokenType::SelfParameter
                        };

                        return Some((kind, modifiers));
                    }
                }

                Some((SemanticTokenType::Parameter, modifiers))
            }
            DefinitionKind::Parameter(_) => Some((SemanticTokenType::Parameter, modifiers)),
            DefinitionKind::Import(_)
            | DefinitionKind::ImportFrom(_)
            | DefinitionKind::StarImport(_) => {
                // For imports, return None to fall back to type-based classification
                // This allows imported names to be classified based on what they actually are
                // (e.g., imported classes as Class, imported functions as Function, etc.)
                None
            }
            kind => {
                // For other definition kinds (assignments, etc.), apply constant naming convention
                if Self::is_constant_name(name_str) {
                    modifiers |= SemanticTokenModifier::READONLY;
                }

                let value_ty = match kind {
                    DefinitionKind::Assignment(assignment) => {
                        let parsed = parsed_module(db, definition.python_file(db)).load(db);
                        assignment.value(&parsed).inferred_type(&model)
                    }
                    _ => None,
                };

                if let Some(value_ty) = value_ty {
                    if matches!(value_ty, Type::KnownInstance(KnownInstanceType::TypeVar(_))) {
                        modifiers.remove(SemanticTokenModifier::READONLY);
                        return Some((SemanticTokenType::TypeParameter, modifiers));
                    }

                    if value_ty.is_class_literal()
                        || value_ty.is_subclass_of()
                        || value_ty.is_generic_alias()
                    {
                        return Some((SemanticTokenType::Class, modifiers));
                    }
                }

                Some((SemanticTokenType::Variable, modifiers))
            }
        }
    }

    fn classify_type_alias_from_resolved_definitions(
        &self,
        definitions: &[ResolvedDefinition<'db>],
    ) -> Option<(SemanticTokenType, SemanticTokenModifier)> {
        if definitions.is_empty() {
            return None;
        }

        if !definitions.iter().all(|resolved| {
            resolved
                .definition()
                .is_some_and(|definition| self.model.is_type_alias_definition(definition))
        }) {
            return None;
        }

        Some((SemanticTokenType::Class, SemanticTokenModifier::empty()))
    }

    fn classify_from_type_and_name_str(
        &self,
        ty: Type,
        name_str: &str,
    ) -> Option<(SemanticTokenType, SemanticTokenModifier)> {
        if ty.is_unknown() {
            return None;
        }

        let mut modifiers = SemanticTokenModifier::empty();

        if let Some(classification) = self.classify_type_form_expr(ty) {
            return Some(classification);
        }

        Some(match ty {
            Type::ClassLiteral(_) => (SemanticTokenType::Class, modifiers),
            Type::TypeVar(_) => (SemanticTokenType::TypeParameter, modifiers),
            Type::KnownInstance(KnownInstanceType::TypeVar(_)) => {
                (SemanticTokenType::TypeParameter, modifiers)
            }
            Type::FunctionLiteral(_) => {
                // Check if this is a method based on current scope
                if self.in_class_scope {
                    (SemanticTokenType::Method, modifiers)
                } else {
                    (SemanticTokenType::Function, modifiers)
                }
            }
            Type::BoundMethod(_) => (SemanticTokenType::Method, modifiers),
            Type::ModuleLiteral(_) => (SemanticTokenType::Namespace, modifiers),
            _ => {
                // Check for constant naming convention
                if Self::is_constant_name(name_str) {
                    modifiers |= SemanticTokenModifier::READONLY;
                }
                // For other types (variables, modules, etc.), assume variable
                (SemanticTokenType::Variable, modifiers)
            }
        })
    }

    fn classify_type_form_expr(
        &self,
        ty: Type,
    ) -> Option<(SemanticTokenType, SemanticTokenModifier)> {
        if !self.in_type_form {
            return None;
        }

        // In type-form contexts, these types all denote class-like type expressions that should be
        // highlighted like `int` in `x: int`, even if their inferred type is instance-shaped.
        match ty {
            Type::ClassLiteral(_)
            | Type::GenericAlias(_)
            | Type::SubclassOf(_)
            | Type::NominalInstance(_)
            | Type::ProtocolInstance(_) => {
                Some((SemanticTokenType::Class, SemanticTokenModifier::empty()))
            }
            _ => None,
        }
    }

    fn classify_from_type_for_attribute(
        &self,
        ty: Type,
        attr_name: &ast::Identifier,
    ) -> Option<(SemanticTokenType, SemanticTokenModifier)> {
        enum UnifiedTokenType {
            None,
            /// All types have the same semantic token type
            Uniform(SemanticTokenType),
            /// The elements have different semantic token types
            Fallback,
        }

        impl UnifiedTokenType {
            fn add(&mut self, ty: SemanticTokenType) {
                *self = match self {
                    Self::None => Self::Uniform(ty),
                    Self::Uniform(current) if *current == ty => Self::Uniform(ty),
                    Self::Uniform(_) | Self::Fallback => Self::Fallback,
                }
            }

            fn into_semantic_token_type(self) -> Option<SemanticTokenType> {
                match self {
                    UnifiedTokenType::None | UnifiedTokenType::Fallback => None,
                    UnifiedTokenType::Uniform(ty) => Some(ty),
                }
            }
        }

        if ty.is_unknown() {
            return None;
        }

        let db = self.model.db();
        let attr_name_str = attr_name.id.as_str();
        let mut modifiers = SemanticTokenModifier::empty();

        if let Some(classification) = self.classify_type_form_expr(ty) {
            return Some(classification);
        }

        let elements = if let Some(union) = ty.as_union() {
            union.elements(db)
        } else {
            std::slice::from_ref(&ty)
        };

        let mut token_type = UnifiedTokenType::None;
        let mut all_properties_are_readonly = true;

        for element in elements {
            // Classify based on the inferred type of the attribute
            match element {
                Type::ClassLiteral(_) => {
                    token_type.add(SemanticTokenType::Class);
                }
                Type::FunctionLiteral(_) => {
                    // This is a function accessed as an attribute, likely a method
                    token_type.add(SemanticTokenType::Method);
                }
                Type::BoundMethod(_) | Type::KnownBoundMethod(_) => {
                    // Method bound to an instance
                    token_type.add(SemanticTokenType::Method);
                }
                Type::Callable(callable) if callable.is_method_like(db) => {
                    token_type.add(SemanticTokenType::Method);
                }
                Type::ModuleLiteral(_) => {
                    // Module accessed as an attribute (e.g., from os import path)
                    token_type.add(SemanticTokenType::Namespace);
                }
                Type::PropertyInstance(property) => {
                    token_type.add(SemanticTokenType::Property);
                    all_properties_are_readonly &= property.setter(db).is_none();
                }
                _ => {
                    token_type = UnifiedTokenType::Fallback;
                }
            }
        }

        if let Some(uniform) = token_type.into_semantic_token_type() {
            if uniform == SemanticTokenType::Property && all_properties_are_readonly {
                modifiers |= SemanticTokenModifier::READONLY;
            }
            return Some((uniform, modifiers));
        }

        // Check for constant naming convention
        if Self::is_constant_name(attr_name_str) {
            modifiers |= SemanticTokenModifier::READONLY;
        }

        // For other types (variables, constants, etc.), classify as variable
        // Should this always be property?
        Some((SemanticTokenType::Variable, modifiers))
    }

    fn classify_parameter(
        &self,
        param: &ast::Parameter,
        is_first: bool,
        func: &ast::StmtFunctionDef,
    ) -> SemanticTokenType {
        // `init(...)` takes its receiver implicitly: the lowering injects `self`
        // unless the first parameter is literally named `self`, so any other
        // first parameter is an ordinary one.
        if is_first && is_init_method(func) && param.name.as_str() != "self" {
            return SemanticTokenType::Parameter;
        }

        if is_first && self.in_class_scope {
            let method_decorator = func
                .inferred_type(self.model)
                .and_then(Type::as_function_literal)
                .and_then(|function_ty| {
                    MethodDecorator::try_from_fn_type(self.model.db(), function_ty)
                })
                .unwrap_or_default();

            match method_decorator {
                MethodDecorator::StaticMethod => SemanticTokenType::Parameter,
                MethodDecorator::ClassMethod => SemanticTokenType::ClsParameter,
                MethodDecorator::None => SemanticTokenType::SelfParameter,
            }
        } else {
            SemanticTokenType::Parameter
        }
    }

    /// basedpython: the places `func`'s narrowing return annotation names that are
    /// its own parameters, with the classification each parameter takes.
    ///
    /// `def f(a: object) -> asserts a` and `def f(a) -> a is int` both name a place
    /// in a position where it is *not* in scope — the annotation is evaluated where
    /// the function is defined, so the name resolves to nothing and has no inferred
    /// type. It refers to the parameter, exactly as the narrowing itself reads it
    /// (a place that is not a parameter is an ordinary reference to the enclosing
    /// scope, which resolves on its own).
    fn guard_place_classifications(
        &self,
        func: &ast::StmtFunctionDef,
    ) -> Vec<(TextRange, SemanticTokenType)> {
        let Some(guards) = return_guards(func) else {
            return Vec::new();
        };

        // `a is T else a is not U` names its place on both sides
        let negated_place = match func.returns.as_deref() {
            Some(ast::Expr::PredicateElse(predicate)) => {
                negated_narrowing_predicate(&predicate.when_false)
                    .map(ast::ExprCompare::first_operand)
            }
            _ => None,
        };
        guards
            .iter()
            .map(|guard| guard.place)
            .chain(negated_place)
            .filter_map(|place| {
                let root = place_root(place)?;
                let (index, parameter) = func
                    .parameters
                    .iter()
                    .enumerate()
                    .find(|(_, parameter)| parameter.name().id == root.id)?;
                Some((
                    root.range(),
                    self.classify_parameter(parameter.as_parameter(), index == 0, func),
                ))
            })
            .collect()
    }

    /// The classification of `name` as a place named by the enclosing narrowing
    /// return annotation, if it is one.
    fn guard_place_classification(&self, name: &ast::ExprName) -> Option<SemanticTokenType> {
        self.guard_places
            .iter()
            .find(|(range, _)| *range == name.range())
            .map(|(_, token_type)| *token_type)
    }

    fn classify_function_definition(&self, func: &ast::StmtFunctionDef) -> SemanticTokenType {
        if !self.in_class_scope {
            return SemanticTokenType::Function;
        }

        if matches!(
            func.inferred_type(self.model),
            Some(Type::PropertyInstance(_))
        ) {
            SemanticTokenType::Property
        } else {
            SemanticTokenType::Method
        }
    }

    fn add_dotted_name_tokens(&mut self, name: &ast::Identifier, token_type: SemanticTokenType) {
        let name_str = name.id.as_str();
        let name_start = name.start();

        // Split the dotted name and calculate positions for each part
        let mut current_offset = TextSize::default();
        for part in name_str.split('.') {
            if !part.is_empty() {
                self.add_token(
                    TextRange::at(name_start + current_offset, part.text_len()),
                    token_type,
                    SemanticTokenModifier::empty(),
                );
            }
            // Move past this part and the dot
            current_offset += part.text_len() + '.'.text_len();
        }
    }

    fn classify_from_alias_type(
        &self,
        ty: Type,
        local_name: &ast::Identifier,
    ) -> Option<(SemanticTokenType, SemanticTokenModifier)> {
        self.classify_from_type_and_name_str(ty, local_name.id.as_str())
    }

    // Visit parameters for a function or lambda expression and classify
    // them as parameters, selfParameter, or clsParameter as appropriate.
    fn visit_parameters(
        &mut self,
        parameters: &ast::Parameters,
        func: Option<&ast::StmtFunctionDef>,
    ) {
        for (param_index, any_param) in parameters.iter_source_order().enumerate() {
            let parameter = any_param.as_parameter();

            let token_type = match any_param {
                // For non-variadic parameters in function defs, preserve self/cls classification.
                ast::AnyParameterRef::NonVariadic(_) => func
                    .map_or(SemanticTokenType::Parameter, |func| {
                        self.classify_parameter(parameter, param_index == 0, func)
                    }),
                ast::AnyParameterRef::Variadic(_) => SemanticTokenType::Parameter,
            };

            // basedpython lifetime modifiers — `local` / `once` are consumed
            // without an AST field, so they are recovered from the keyword run
            // between the parameter start and its name
            let lifetime_modifiers = parameter_modifiers(self.source, parameter);

            // basedpython `context` parameter modifier — the keyword text sits
            // between the parameter start and the modifiers that follow it
            if parameter.is_context && parameter.range().start() < parameter.name.range().start() {
                let context_end = lifetime_modifiers
                    .strip_ranges
                    .first()
                    .map_or(parameter.name.range().start(), Ranged::start);
                self.add_token(
                    self.keyword_range(TextRange::new(parameter.range().start(), context_end)),
                    SemanticTokenType::Keyword,
                    SemanticTokenModifier::empty(),
                );
            }

            // a strip range covers the keyword plus the whitespace up to the token
            // it modifies, which must not be highlighted
            for modifier in &lifetime_modifiers.strip_ranges {
                self.add_token(
                    self.keyword_range(*modifier),
                    SemanticTokenType::Keyword,
                    SemanticTokenModifier::empty(),
                );
            }

            // a parameter is always bound in the scope of the function or lambda
            // that declares it
            self.add_token(
                parameter.name.range(),
                token_type,
                SemanticTokenModifier::DEFINITION | SemanticTokenModifier::FUNCTION_SCOPE,
            );

            // Handle parameter type annotations
            if let Some(annotation) = &parameter.annotation {
                // basedpython `some T` — the binder sits between the parameter's name and the
                // bound, and the annotation now points at the synthesized hole rather than at
                // the written text, so the keyword has to be recovered from the source
                if parameter.is_some {
                    self.add_consumed_keywords(
                        parameter.name.range().end(),
                        annotation.range().start(),
                        SOME_BINDER,
                    );
                }
                // the repointed annotation is a reference to the hole, so highlighting it
                // would classify the written bound as a type parameter. the hole still
                // carries the bound expression, at the same range
                match parameter
                    .is_some
                    .then(|| func?.type_params.as_ref())
                    .flatten()
                    .and_then(|type_params| {
                        type_params.iter().find_map(|type_param| {
                            let type_var = type_param.as_type_var()?;
                            (type_var.is_some_hole && type_var.name.id == parameter.name.id)
                                .then_some(type_var.bound.as_deref()?)
                        })
                    }) {
                    Some(bound) => self.visit_annotation(bound),
                    None => self.visit_annotation(annotation),
                }
            }

            if let Some(default) = any_param.default() {
                self.visit_expr(default);
            }
        }
    }

    /// Walks a class body, taking each basedpython property construct as a unit.
    ///
    /// A property is parsed into several members that are all ranged back onto the
    /// one construct, so they are neither in source order nor each other's
    /// disjoint spans — walking them as ordinary statements would emit tokens
    /// backwards.
    fn visit_class_body(&mut self, body: &[Stmt]) {
        let mut members = body.iter().peekable();
        while let Some(statement) = members.next() {
            let Some(construct) = statement
                .as_function_def_stmt()
                .and_then(ast::StmtFunctionDef::property_construct_range)
                .filter(|construct| construct.contains_range(statement.range()))
            else {
                self.visit_stmt(statement);
                continue;
            };

            // the getter leads the group; the backing declaration and the setter
            // follow it, inside the same construct
            let mut group = vec![(statement, AccessorPiece::Getter)];
            while let Some(member) = members
                .next_if(|member| construct.contains_range(member.range()))
                .map(|member| {
                    let piece = if member.is_function_def_stmt() {
                        AccessorPiece::Setter
                    } else {
                        AccessorPiece::Backing
                    };
                    (member, piece)
                })
            {
                group.push(member);
            }

            self.visit_property_construct(&group, construct);
        }
    }

    /// basedpython: emits the tokens of one property construct in source order.
    ///
    /// The construct's head (`var x: int`) is written once but reaches the AST
    /// several times — as the getter's name and return annotation, as the setter's
    /// name and parameter annotation, and as the backing declaration's type — so it
    /// is emitted from the getter alone. What remains of each member is the
    /// accessor it was built from, whose header keywords the parser consumed and
    /// whose body is ordinary source.
    fn visit_property_construct(&mut self, group: &[(&Stmt, AccessorPiece)], construct: TextRange) {
        let Some(getter) = group
            .first()
            .and_then(|(statement, _)| statement.as_function_def_stmt())
        else {
            return;
        };

        // accessors are written below the head, so the first one bounds it
        let head = TextRange::new(
            construct.start(),
            group
                .iter()
                .filter(|(statement, _)| !statement.range().is_empty())
                .map(|(statement, _)| statement.range().start())
                .min()
                .unwrap_or(construct.end()),
        );

        // `var` / `let` and any modifier keywords ahead of the name, as one token
        // like every other basedpython declaration prefix
        self.add_token(
            self.keyword_range(TextRange::new(construct.start(), getter.name.start())),
            SemanticTokenType::Keyword,
            SemanticTokenModifier::empty(),
        );
        self.add_token(
            getter.name.range(),
            SemanticTokenType::Property,
            SemanticTokenModifier::DEFINITION,
        );
        let mut cursor = getter.name.end();

        if let Some(returns) = getter
            .returns
            .as_deref()
            .filter(|returns| !returns.range().is_empty() && head.contains_range(returns.range()))
        {
            self.visit_annotation(returns);
            cursor = returns.end();
        }

        // the property's own initialiser is written in the head but carried by the
        // backing declaration, which stores it
        for initialiser in group.iter().filter_map(|(statement, _)| {
            property_backing_value(statement).filter(|value| head.contains_range(value.range()))
        }) {
            self.visit_value_expression(initialiser);
            cursor = initialiser.end();
        }

        let mut pieces: Vec<(&Stmt, AccessorPiece)> = group
            .iter()
            .copied()
            .filter(|(statement, _)| !statement.range().is_empty())
            .collect();
        pieces.sort_by_key(|(statement, _)| statement.range().start());

        for (statement, piece) in pieces {
            let content = accessor_content(statement);
            // `get` / `set` / `field` / `late`, plus the name a setter binds
            self.add_accessor_header(
                cursor,
                content.first().map_or(statement.end(), Ranged::start),
                piece == AccessorPiece::Setter,
            );
            // an accessor body is a function body: what it names is not a member of
            // the class the construct is written in
            let prev_in_class = self.in_class_scope;
            self.in_class_scope = self.in_class_scope && piece == AccessorPiece::Backing;
            for node in content {
                match node {
                    AccessorContent::Statement(statement) => self.visit_stmt(statement),
                    AccessorContent::Annotation(annotation) => self.visit_annotation(annotation),
                    AccessorContent::Value(value) => self.visit_value_expression(value),
                }
            }
            self.in_class_scope = prev_in_class;
            cursor = statement.end();
        }
    }

    /// basedpython: highlights an accessor's header, which the synthesized members
    /// keep no node for. Every name there is one of the [`ACCESSOR_KEYWORDS`],
    /// except the parameter a setter binds.
    fn add_accessor_header(&mut self, start: TextSize, end: TextSize, binds_parameter: bool) {
        if start > end {
            return;
        }
        let source = self.source;
        for name in word_token_ranges(source, TextRange::new(start, end)) {
            let classification = if ACCESSOR_KEYWORDS.contains(&&source[name]) {
                Some((SemanticTokenType::Keyword, SemanticTokenModifier::empty()))
            } else if binds_parameter {
                Some((
                    SemanticTokenType::Parameter,
                    SemanticTokenModifier::DEFINITION | SemanticTokenModifier::FUNCTION_SCOPE,
                ))
            } else {
                None
            };
            if let Some((token_type, modifiers)) = classification {
                self.add_token(name, token_type, modifiers);
            }
        }
    }

    /// basedpython: visits a callable type — `(int) -> str`, or the signature of an
    /// inline protocol's method member, whose first parameter is its receiver.
    ///
    /// A parameter's `local` / `once` modifier is consumed by the parser, leaving the
    /// field ranged from the type onwards, so each keyword is recovered from the gap
    /// ahead of the field it modifies.
    fn visit_callable_type(&mut self, callable: &ast::ExprCallableType, receiver_first: bool) {
        let mut gap_start = callable.start();
        // a generic callable type's list, `[T]` in `[T](t: T) -> T`
        if let Some(type_params) = callable.type_params() {
            self.visit_type_params(type_params);
            gap_start = type_params.end();
        }
        if let Some(receiver) = callable.receiver.as_deref() {
            self.visit_expr(receiver);
            gap_start = receiver.end();
        }
        for (index, arg) in callable.args.iter().enumerate() {
            self.add_consumed_keywords(gap_start, arg.start(), CALLABLE_PARAMETER_MODIFIERS);
            let label_type = if receiver_first && index == 0 {
                SemanticTokenType::SelfParameter
            } else {
                SemanticTokenType::Parameter
            };
            self.visit_parameter_field(arg, label_type);
            gap_start = arg.end();
        }
        self.visit_expr(&callable.returns);
        if let Some(raises) = callable.raises() {
            if let Some(spans) = callable_raises_clause_spans(self.source, callable) {
                self.add_token(
                    spans.keyword,
                    SemanticTokenType::Keyword,
                    SemanticTokenModifier::empty(),
                );
            }
            self.visit_expr(raises);
        }
    }

    /// basedpython: visits one field of a callable type's parameter list or of an
    /// inline protocol.
    ///
    /// A field may name itself (`(count: int) -> None`, `protocol(a: int)`). The name
    /// labels a parameter or a member rather than binding anything, so the parser
    /// gives it [`Invalid`](ast::ExprContext::Invalid) context and nothing resolves
    /// it; everything else is an ordinary type.
    fn visit_parameter_field(&mut self, field: &Expr, label_type: SemanticTokenType) {
        let (label, ty) = match field {
            Expr::Named(named) => (named.target.as_ref(), Some(named.value.as_ref())),
            Expr::Name(name) if name.ctx.is_invalid() => (field, None),
            _ => (field, None),
        };
        let labelled = match label {
            Expr::Name(name) => name.ctx.is_invalid(),
            // a variadic field labels itself under the star (`*args: int`)
            Expr::Starred(starred) => starred
                .value
                .as_name_expr()
                .is_some_and(|name| name.ctx.is_invalid()),
            _ => false,
        };

        if !labelled {
            self.visit_annotation(field);
            return;
        }

        // the anonymous `*: *Ts` labels itself with the empty name marker, so its
        // label spans the bare star and there is no name under it to colour —
        // just as there is none in the `*: T` it is the starred spelling of
        let anonymous = matches!(
            label,
            Expr::Starred(starred)
                if starred
                    .value
                    .as_name_expr()
                    .is_some_and(|name| name.id.is_empty())
        );
        if !anonymous {
            self.add_token(label.range(), label_type, SemanticTokenModifier::DEFINITION);
        }
        if let Some(ty) = ty {
            self.visit_annotation(ty);
        }
    }

    fn visit_expr_with_type_form(&mut self, expr: &Expr, in_type_form: bool) {
        let prev_in_type_form = self.in_type_form;
        self.in_type_form = in_type_form;
        self.visit_expr(expr);
        self.in_type_form = prev_in_type_form;
    }

    fn visit_value_expression(&mut self, expr: &Expr) {
        self.visit_expr_with_type_form(expr, false);
    }

    fn visit_annotated_arguments(&mut self, slice: &Expr) {
        let ast::Expr::Tuple(tuple) = slice else {
            self.visit_annotation(slice);
            return;
        };

        let Some((annotation, metadata)) = tuple.elts.split_first() else {
            self.visit_annotation(slice);
            return;
        };

        self.visit_annotation(annotation);

        for metadata_element in metadata {
            self.visit_value_expression(metadata_element);
        }
    }
}

/// whether `name` is a dunder: `__name__`, `__init__`
fn is_dunder(name: &str) -> bool {
    name.len() > 4
        && name.starts_with("__")
        && name.ends_with("__")
        && name[2..name.len() - 2]
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_')
}

/// The body statements that stand for source text of their own.
///
/// basedpython's `init(...)` shorthand prepends a synthesized
/// `self.<name>: <ann> = <name>` for every `let` parameter, each anchored back
/// on the parameter it came from. That text belongs to the signature — already
/// tokenized by the parameter walk, and positioned *before* the body — so
/// visiting these would emit tokens out of file order.
fn source_ordered_body(func: &ast::StmtFunctionDef) -> &[ast::Stmt] {
    let parameters_end = func.parameters.end();
    let synthesized = func
        .body
        .iter()
        .take_while(|stmt| stmt.start() < parameters_end)
        .count();
    &func.body[synthesized..]
}

impl SourceOrderVisitor<'_> for SemanticTokenVisitor<'_> {
    fn enter_node(&mut self, node: AnyNodeRef<'_>) -> TraversalSignal {
        // If we have a range filter and this node doesn't intersect, skip it
        // and all its children as an optimization
        if let Some(range_filter) = self.range_filter {
            if node.range().intersect(range_filter).is_none() {
                return TraversalSignal::Skip;
            }
        }
        TraversalSignal::Traverse
    }

    fn visit_elif_else_clause(&mut self, elif_else_clause: &ast::ElifElseClause) {
        self.add_if_let_keyword(
            elif_else_clause.start(),
            elif_else_clause.pattern.as_deref(),
        );
        walk_elif_else_clause(self, elif_else_clause);
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        let expecting_docstring = self.expecting_docstring;
        // A string following an assignment can document it, even if the assignment
        // itself is outside the requested range.
        self.expecting_docstring = matches!(stmt, ast::Stmt::Assign(_) | ast::Stmt::AnnAssign(_));
        match stmt {
            // These branches bypass `walk_stmt` and its range check.
            ast::Stmt::Assign(_)
            | ast::Stmt::AnnAssign(_)
            | ast::Stmt::FunctionDef(_)
            | ast::Stmt::ClassDef(_)
            | ast::Stmt::ImportFrom(_)
                if !self.enter_node(stmt.into()).is_traverse() => {}
            ast::Stmt::FunctionDef(func) => {
                // basedpython: a trailing lambda block's single synthetic
                // decorator carries the *called* expression — source the reader
                // sees as an ordinary call, so it highlights as one
                if func.is_trailing_lambda {
                    for decorator in &func.decorator_list {
                        self.visit_expr(&decorator.expression);
                    }
                } else {
                    // Visit decorator expressions
                    for decorator in &func.decorator_list {
                        self.visit_decorator(decorator);
                    }
                }

                // basedpython `init(...)` is parsed as a `__init__` function whose
                // name range *is* the `init` keyword, already emitted as a keyword
                // token by the synthetic `__init_method__` decorator above.
                if !is_init_method(func) {
                    // Function name
                    let mut modifiers = SemanticTokenModifier::DEFINITION;
                    if func.is_async {
                        modifiers |= SemanticTokenModifier::ASYNC;
                    }
                    // a `def` nested in a function binds a local, as an
                    // assignment there would
                    if self.is_function_scoped(func.definition(self.model)) {
                        modifiers |= SemanticTokenModifier::FUNCTION_SCOPE;
                    }
                    self.add_token(
                        func.name.range(),
                        self.classify_function_definition(func),
                        modifiers,
                    );
                }

                // Type parameters (Python 3.12+ syntax)
                if let Some(type_params) = &func.type_params {
                    for type_param in &type_params.type_params {
                        // basedpython: a `some` hole was never written in a `[...]` list — it
                        // was synthesized from a parameter annotation, and its name is that
                        // parameter's. highlighting it would emit a token over the parameter,
                        // out of file order
                        if type_param
                            .as_type_var()
                            .is_some_and(|type_var| type_var.is_some_hole)
                        {
                            continue;
                        }
                        self.visit_type_param(type_param);
                    }
                }

                self.visit_parameters(&func.parameters, Some(func));

                // Handle return type annotation
                if let Some(returns) = &func.returns {
                    // basedpython `-> asserts x`: the keyword is recorded by
                    // `is_asserts_return` alone, so its text is recovered from the
                    // gap between the signature and the asserted places
                    if func.is_asserts_return {
                        self.add_consumed_keywords(
                            func.parameters.end(),
                            returns.start(),
                            ASSERTS_RETURN,
                        );
                    }
                    // a place the annotation narrows is a parameter of this
                    // function, which the annotation's own scope cannot resolve
                    self.guard_places = self.guard_place_classifications(func);
                    self.visit_annotation(returns);
                    self.guard_places.clear();
                }

                // basedpython `raises T` — the keyword text sits between the
                // signature and the declared exception set, which is a type form
                if let Some(raises) = func.raises.as_deref() {
                    if let Some(spans) = raises_clause_spans(self.source, func) {
                        self.add_token(
                            spans.keyword,
                            SemanticTokenType::Keyword,
                            SemanticTokenModifier::empty(),
                        );
                    }
                    self.visit_annotation(raises);
                }

                // Clear the in_class_scope flag so inner functions
                // are not treated as methods
                let prev_in_class = self.in_class_scope;

                self.in_class_scope = false;
                self.expecting_docstring = true;
                self.visit_body(source_ordered_body(func));
                self.expecting_docstring = false;
                self.in_class_scope = prev_in_class;
            }
            ast::Stmt::ClassDef(class) => {
                // Visit decorator expressions
                for decorator in &class.decorator_list {
                    self.visit_decorator(decorator);
                }

                // class name, a local when the class is declared in a function
                let mut modifiers = SemanticTokenModifier::DEFINITION;
                if self.is_function_scoped(class.definition(self.model)) {
                    modifiers |= SemanticTokenModifier::FUNCTION_SCOPE;
                }
                self.add_token(class.name.range(), SemanticTokenType::Class, modifiers);

                // Type parameters (Python 3.12+ syntax)
                if let Some(type_params) = &class.type_params {
                    for type_param in &type_params.type_params {
                        self.visit_type_param(type_param);
                    }
                }

                // Handle base classes and type annotations in inheritance
                if let Some(arguments) = &class.arguments {
                    walk_arguments(self, arguments);
                }

                let prev_in_class = self.in_class_scope;
                self.in_class_scope = true;
                self.expecting_docstring = true;
                self.visit_class_body(&class.body);
                self.expecting_docstring = false;
                self.in_class_scope = prev_in_class;
            }
            ast::Stmt::TypeAlias(type_alias) => {
                // basedpython `private type X = int` and `public type X = int`, in either
                // order — the modifiers are recorded by `is_private` and `is_public` alone,
                // ahead of the name
                if type_alias.is_private || type_alias.is_public {
                    self.add_consumed_keywords(
                        type_alias.range().start(),
                        type_alias.name.range().start(),
                        TYPE_ALIAS_VISIBILITY,
                    );
                }

                // Type alias name
                self.add_token(
                    type_alias.name.range(),
                    SemanticTokenType::Class,
                    SemanticTokenModifier::DEFINITION,
                );

                // Type parameters (Python 3.12+ syntax)
                if let Some(type_params) = &type_alias.type_params {
                    for type_param in &type_params.type_params {
                        self.visit_type_param(type_param);
                    }
                }

                // basedpython `type X = match S: case ...` — the subject stands where an
                // ordinary alias's value does, and both `match` and `case` are consumed by
                // the parser, so each is recovered from the source ahead of what it
                // introduces
                if !type_alias.cases.is_empty() {
                    let match_start = type_alias
                        .type_params
                        .as_deref()
                        .map_or_else(|| type_alias.name.end(), Ranged::end);
                    self.add_consumed_keywords(
                        match_start,
                        type_alias.value.range().start(),
                        MATCH_TYPE,
                    );
                }

                self.visit_annotation(&type_alias.value);

                let prev_in_match_type = self.in_match_type;
                self.in_match_type = true;
                for case in &type_alias.cases {
                    self.add_consumed_keywords(
                        case.range().start(),
                        case.pattern.range().start(),
                        MATCH_TYPE_CASE,
                    );
                    self.visit_pattern(&case.pattern);
                    if let Some(guard) = &case.guard {
                        self.visit_expr(guard);
                    }
                    // a case body is a single type expression, not a suite of statements
                    for statement in &case.body {
                        match statement {
                            ast::Stmt::Expr(ast::StmtExpr { value, .. }) => {
                                self.visit_annotation(value);
                            }
                            _ => self.visit_stmt(statement),
                        }
                    }
                }
                self.in_match_type = prev_in_match_type;
            }
            ast::Stmt::Import(import) => {
                if import.is_eager {
                    self.add_consumed_keywords(
                        import.start(),
                        import.names.first().map_or(import.end(), Ranged::start),
                        EAGER_IMPORT,
                    );
                }
                for alias in &import.names {
                    if alias.is_resource {
                        // basedpython: `import "data/config.yaml" as config`. the
                        // path is a string and is highlighted as one — it names no
                        // module, and its range covers the quotes, which the
                        // dotted-name split below does not account for. what it
                        // binds is a value rather than a namespace
                        self.add_token(
                            alias.name.range(),
                            SemanticTokenType::String,
                            SemanticTokenModifier::empty(),
                        );
                        if let Some(asname) = &alias.asname {
                            self.add_token(
                                asname.range(),
                                SemanticTokenType::Variable,
                                SemanticTokenModifier::empty(),
                            );
                        }
                        continue;
                    }

                    // Create separate tokens for each part of a dotted module name
                    self.add_dotted_name_tokens(&alias.name, SemanticTokenType::Namespace);

                    if let Some(asname) = &alias.asname {
                        self.add_token(
                            asname.range(),
                            SemanticTokenType::Namespace,
                            SemanticTokenModifier::empty(),
                        );
                    }
                }
            }
            ast::Stmt::ImportFrom(import) => {
                if import.is_eager {
                    // the scan ends ahead of the module so one *named* `eager` isn't
                    // highlighted as the keyword
                    self.add_consumed_keywords(
                        import.start(),
                        import
                            .module
                            .as_ref()
                            .map(Ranged::start)
                            .or_else(|| import.names.first().map(Ranged::start))
                            .unwrap_or(import.end()),
                        EAGER_IMPORT,
                    );
                }
                if let Some(module) = &import.module {
                    // Create separate tokens for each part of a dotted module name
                    self.add_dotted_name_tokens(module, SemanticTokenType::Namespace);
                }
                if import.is_export {
                    // the keyword sits between the module and the names, and the
                    // scan starts past the module so one *named* `export` isn't
                    // highlighted as the keyword
                    self.add_consumed_keywords(
                        import
                            .module
                            .as_ref()
                            .map_or_else(|| import.start(), Ranged::end),
                        import.names.first().map_or(import.end(), Ranged::start),
                        EXPORT_IMPORT,
                    );
                }
                for alias in &import.names {
                    let classification = self
                        .classify_type_alias_from_resolved_definitions(
                            &definitions_for_imported_symbol(
                                self.model,
                                import,
                                alias.name.as_str(),
                                ImportAliasResolution::ResolveAliases,
                            ),
                        )
                        .or_else(|| {
                            let ty = alias.inferred_type(self.model).unwrap_or(Type::unknown());
                            self.classify_from_alias_type(ty, &alias.name)
                        });

                    if let Some((token_type, modifiers)) = classification {
                        // Add token for the imported name (Y in "from X import Y" or "from X import Y as Z")
                        self.add_token(&alias.name, token_type, modifiers);

                        // For aliased imports (from X import Y as Z), also add a token for the alias Z
                        if let Some(asname) = &alias.asname {
                            self.add_token(asname, token_type, modifiers);
                        }
                    }
                }
            }
            ast::Stmt::Nonlocal(nonlocal_stmt) => {
                // Handle nonlocal statements - classify identifiers as variables,
                // which a `nonlocal` always finds in an enclosing function
                for identifier in &nonlocal_stmt.names {
                    self.add_token(
                        identifier.range(),
                        SemanticTokenType::Variable,
                        SemanticTokenModifier::FUNCTION_SCOPE,
                    );
                }
            }
            ast::Stmt::Global(global_stmt) => {
                // Handle global statements - classify identifiers as variables
                for identifier in &global_stmt.names {
                    self.add_token(
                        identifier.range(),
                        SemanticTokenType::Variable,
                        SemanticTokenModifier::empty(),
                    );
                }
            }
            ast::Stmt::Assign(assignment) => {
                // basedpython: a decorator may be written above a binding
                for decorator in &assignment.decorator_list {
                    self.visit_decorator(decorator);
                }

                self.in_target_creating_definition = true;
                for element in &assignment.targets {
                    self.visit_expr(element);
                }
                self.in_target_creating_definition = false;

                self.visit_expr(&assignment.value);
            }
            ast::Stmt::AnnAssign(assignment) => {
                // basedpython: a decorator may be written above a binding
                for decorator in &assignment.decorator_list {
                    self.visit_decorator(decorator);
                }

                // a basedpython declaration keyword is mostly written ahead of
                // its target (`final x: float`), and is then emitted before it
                // rather than in annotation position, where the marker standing
                // in for it sits. `final` is also a type form, written in the
                // annotation (`x: final float`), and is emitted there: tokens are
                // added in the order they are written
                let declaration = declaration_keyword(&assignment.annotation);
                let keyword = declaration.map(|(keyword, _)| self.keyword_range(keyword));
                let ahead_of_target =
                    |keyword: &TextRange| keyword.start() < assignment.target.start();
                if let Some(keyword) = keyword.filter(ahead_of_target) {
                    self.add_token(
                        keyword,
                        SemanticTokenType::Keyword,
                        SemanticTokenModifier::empty(),
                    );
                }

                self.in_target_creating_definition = true;
                self.visit_expr(&assignment.target);
                self.in_target_creating_definition = false;

                if let Some(keyword) = keyword.filter(|keyword| !ahead_of_target(keyword)) {
                    self.add_token(
                        keyword,
                        SemanticTokenType::Keyword,
                        SemanticTokenModifier::empty(),
                    );
                }

                match declaration {
                    // only the type the user actually spelled is an annotation;
                    // the marker itself is keyword text
                    Some((_, annotation)) => {
                        if let Some(annotation) = annotation {
                            self.visit_annotation(annotation);
                        }
                    }
                    None => self.visit_annotation(&assignment.annotation),
                }

                if let Some(value) = &assignment.value {
                    // PEP 613 alias values are type forms even though they appear as annotated
                    // assignments rather than dedicated `type` statements.
                    if self.model.is_type_alias_annotation(&assignment.annotation) {
                        self.visit_annotation(value);
                    } else {
                        self.visit_expr(value);
                    }
                }
            }
            ast::Stmt::For(for_stmt) => {
                self.in_target_creating_definition = true;
                self.visit_expr(&for_stmt.target);
                self.in_target_creating_definition = false;

                self.visit_expr(&for_stmt.iter);
                self.visit_body(&for_stmt.body);
                self.visit_body(&for_stmt.orelse);
            }
            ast::Stmt::With(with_stmt) => {
                for item in &with_stmt.items {
                    self.visit_expr(&item.context_expr);
                    if let Some(expr) = &item.optional_vars {
                        self.in_target_creating_definition = true;
                        self.visit_expr(expr);
                        self.in_target_creating_definition = false;
                    }
                }

                self.visit_body(&with_stmt.body);
            }
            ast::Stmt::Try(try_stmt) => {
                self.visit_body(&try_stmt.body);
                for handler in &try_stmt.handlers {
                    match handler {
                        ast::ExceptHandler::ExceptHandler(except_handler) => {
                            if let Some(expr) = &except_handler.type_ {
                                self.visit_expr(expr);
                            }
                            if let Some(name) = &except_handler.name {
                                self.add_token(
                                    name.range(),
                                    SemanticTokenType::Variable,
                                    SemanticTokenModifier::DEFINITION
                                        | self.binding_scope_modifiers(except_handler),
                                );
                            }
                            self.visit_body(&except_handler.body);
                        }
                    }
                }
                self.visit_body(&try_stmt.orelse);
                self.visit_body(&try_stmt.finalbody);
            }
            ast::Stmt::Expr(expr) => {
                // basedpython: an `implements A for ".*"` declaration is stored as
                // a call to a synthetic marker, so neither of its keywords has a
                // node to highlight from, and the marker itself must not be
                // highlighted as the name it is not
                if self.is_basedpython
                    && let Some(declaration) =
                        ruff_python_ast::helpers::implements_declaration_expression(&expr.value)
                {
                    self.add_token(
                        declaration.keyword_range,
                        SemanticTokenType::Keyword,
                        SemanticTokenModifier::empty(),
                    );
                    for interface in declaration.interfaces {
                        self.visit_expr(interface);
                    }
                    if let (Some(last), Some(first)) =
                        (declaration.interfaces.last(), declaration.patterns.first())
                        && let Some(range) =
                            self.for_keyword_range(last.range().end(), first.range().start())
                    {
                        self.add_token(
                            range,
                            SemanticTokenType::Keyword,
                            SemanticTokenModifier::empty(),
                        );
                    }
                    for pattern in declaration.patterns {
                        self.visit_expr(pattern);
                    }
                    return;
                }
                if expecting_docstring && expr.value.is_string_literal_expr() {
                    self.in_docstring = true;
                }
                walk_stmt(self, stmt);
                self.in_docstring = false;
            }
            ast::Stmt::If(if_stmt) => {
                self.add_if_let_keyword(if_stmt.start(), if_stmt.pattern.as_deref());
                walk_stmt(self, stmt);
            }
            // basedpython: the `let` of a destructuring statement is read from
            // the source the same way an `if let` clause's is
            ast::Stmt::Let(let_stmt) => {
                self.add_if_let_keyword(let_stmt.start(), Some(&let_stmt.pattern));
                walk_stmt(self, stmt);
            }
            _ => {
                // For all other statement types, let the default visitor handle them
                walk_stmt(self, stmt);
            }
        }
    }

    /// Visit an annotation or other expression that should be interpreted as a type form.
    fn visit_annotation(&mut self, expr: &'_ Expr) {
        self.visit_expr_with_type_form(expr, true);
    }

    fn visit_expr(&mut self, expr: &Expr) {
        match expr {
            ast::Expr::Name(name) if self.is_keyword_name(name) => {
                self.add_token(
                    name,
                    SemanticTokenType::Keyword,
                    SemanticTokenModifier::empty(),
                );
            }
            ast::Expr::Name(name) => {
                // a place named by a narrowing return annotation classifies as the
                // parameter it refers to, which no binding in this scope resolves
                if let Some(token_type) = self.guard_place_classification(name) {
                    self.add_token(name, token_type, SemanticTokenModifier::FUNCTION_SCOPE);
                } else if let Some((token_type, mut modifiers)) = self.classify_name(name) {
                    if self.in_target_creating_definition && name.ctx.is_store() {
                        modifiers |= SemanticTokenModifier::DEFINITION;
                    }
                    self.add_token(name, token_type, modifiers);
                }
                walk_expr(self, expr);
            }
            // basedpython `typeof X`: a subscript whose synthetic `value` node
            // spans the `typeof` keyword. The operand is a value expression —
            // `typeof` yields *its* type — so it is not a type form itself.
            ast::Expr::Subscript(subscript) if subscript.is_typeof => {
                self.add_token(
                    subscript.value.range(),
                    SemanticTokenType::Keyword,
                    SemanticTokenModifier::empty(),
                );
                self.visit_value_expression(&subscript.slice);
            }
            // basedpython `(local int) -> None`: a parameter's `local` / `once`
            // modifier is consumed by the parser, leaving the element ranged from
            // the type onwards, so each keyword is recovered from the gap ahead of
            // the element it modifies
            ast::Expr::CallableType(callable) => self.visit_callable_type(callable, false),
            // basedpython `protocol(a: int; def f(self) -> int)`: an inline protocol
            // names its members with synthetic labels rather than bindings, so they
            // are classified as the members they declare
            ast::Expr::ProtocolType(protocol) => {
                self.add_consumed_keywords(
                    protocol.start(),
                    protocol
                        .members
                        .first()
                        .map_or(protocol.end(), Ranged::start),
                    INLINE_PROTOCOL,
                );
                for member in &protocol.members {
                    match member {
                        Expr::ProtocolMethod(method) => {
                            self.add_token(
                                method.name.range(),
                                SemanticTokenType::Method,
                                SemanticTokenModifier::DEFINITION,
                            );
                            // a method member binds its first parameter to the
                            // receiver, exactly as a method in a class body does
                            match method.signature.as_ref() {
                                Expr::CallableType(signature) => {
                                    self.visit_callable_type(signature, true);
                                }
                                signature => self.visit_annotation(signature),
                            }
                        }
                        // a data member declares a member of the protocol, not a
                        // parameter
                        member => {
                            if let Expr::Named(named) = member
                                && named.is_let
                            {
                                self.add_consumed_keywords(
                                    named.start(),
                                    named.target.start(),
                                    INLINE_PROTOCOL_LET,
                                );
                            }
                            self.visit_parameter_field(member, SemanticTokenType::Variable);
                        }
                    }
                }
            }
            // basedpython writes a use-site variance keyword as a marker standing in
            // for the type it qualifies (`list[out int]`), the same shape a
            // declaration keyword takes in annotation position
            ast::Expr::Subscript(subscript)
                if subscript
                    .value
                    .as_name_expr()
                    .is_some_and(|marker| marker.ctx.is_invalid()) =>
            {
                self.add_token(
                    self.keyword_range(subscript.value.range()),
                    SemanticTokenType::Keyword,
                    SemanticTokenModifier::empty(),
                );
                self.visit_annotation(&subscript.slice);
            }
            // basedpython `x.await` — the keyword trails the awaited expression
            // rather than introducing it
            ast::Expr::Await(await_expr) if await_expr.end() > await_expr.value.end() => {
                self.visit_expr(&await_expr.value);
                self.add_consumed_keywords(await_expr.value.end(), await_expr.end(), POSTFIX_AWAIT);
            }
            // basedpython `pair.0` — a tuple member. The index lexes as a float, so
            // the attribute's identifier is ranged over the dot as well; only the
            // digits are the member, and they are an index rather than a name
            ast::Expr::Attribute(attr)
                if !attr.attr.is_empty()
                    && attr.attr.id.chars().all(|digit| digit.is_ascii_digit()) =>
            {
                self.visit_expr(&attr.value);
                self.add_token(
                    TextRange::at(
                        attr.attr.end() - attr.attr.id.as_str().text_len(),
                        attr.attr.id.as_str().text_len(),
                    ),
                    SemanticTokenType::Number,
                    SemanticTokenModifier::empty(),
                );
            }
            // basedpython: a `field` read inside a property accessor, which the
            // parser rewrote to the backing attribute. The receiver it synthesized
            // has no source of its own, so the keyword is all there is to highlight
            ast::Expr::Attribute(attr)
                if attr.value.range().is_empty()
                    && self
                        .source
                        .get(attr.attr.start().into()..attr.attr.end().into())
                        == Some("field") =>
            {
                self.add_token(
                    attr.attr.range(),
                    SemanticTokenType::Keyword,
                    SemanticTokenModifier::empty(),
                );
            }
            ast::Expr::Attribute(attr) => {
                // Visit the base expression first (e.g., 'os' in 'os.path')
                self.visit_expr(&attr.value);

                // Then add token for the attribute name (e.g., 'path' in 'os.path')
                let classification = self
                    .classify_type_alias_from_resolved_definitions(&definitions_for_attribute(
                        self.model, attr,
                    ))
                    .or_else(|| {
                        let ty = static_member_type_for_attribute(self.model, attr).unwrap_or_else(
                            || expr.inferred_type(self.model).unwrap_or(Type::unknown()),
                        );
                        self.classify_from_type_for_attribute(ty, &attr.attr)
                    });

                if let Some((token_type, modifiers)) = classification {
                    self.add_token(&attr.attr, token_type, modifiers);
                }
            }
            ast::Expr::NumberLiteral(_) => {
                self.add_token(
                    expr.range(),
                    SemanticTokenType::Number,
                    SemanticTokenModifier::empty(),
                );
            }
            ast::Expr::BooleanLiteral(_) => {
                self.add_token(
                    expr.range(),
                    SemanticTokenType::BuiltinConstant,
                    SemanticTokenModifier::empty(),
                );
            }
            ast::Expr::NoneLiteral(_) => {
                self.add_token(
                    expr.range(),
                    SemanticTokenType::BuiltinConstant,
                    SemanticTokenModifier::empty(),
                );
            }
            ast::Expr::Lambda(lambda) => {
                // Handle lambda parameters
                if let Some(parameters) = &lambda.parameters {
                    self.visit_parameters(parameters, None);
                }

                // Visit the lambda body
                self.visit_expr(&lambda.body);
            }

            // basedpython: a parameter list given as a type argument or a type parameter's
            // default, `W[(str, context level: str)]`, keeps its modifiers ahead of the
            // elements they modify, where no node covers them
            ast::Expr::Tuple(tuple)
                if (0..tuple.elts.len())
                    .any(|index| !tuple.parameter_modifiers(index).is_empty()) =>
            {
                let mut gap_start = tuple.start();
                for element in &tuple.elts {
                    self.add_consumed_keywords(
                        gap_start,
                        element.start(),
                        CALLABLE_PARAMETER_MODIFIERS,
                    );
                    self.visit_expr(element);
                    gap_start = element.end();
                }
            }
            ast::Expr::Named(named) => {
                let prev_in_target = self.in_target_creating_definition;
                self.in_target_creating_definition = true;
                self.visit_expr(&named.target);
                self.in_target_creating_definition = prev_in_target;

                self.visit_expr(&named.value);
            }
            ast::Expr::StringLiteral(string_expr) => {
                // Highlight the sub-AST of a string annotation
                if let Some((sub_ast, sub_model)) = self.model.enter_string_annotation(string_expr)
                {
                    // the sub-AST's ranges index into the string's contents, not
                    // this file's text, so it gets no source to trim against
                    // and no injections either: a fragment of another language
                    // is a fact about this file's text, which the sub-AST is not
                    let mut sub_visitor =
                        SemanticTokenVisitor::new(&sub_model, "", self.range_filter, Vec::new());
                    sub_visitor.visit_expr(sub_ast.expr());
                    self.tokens.extend(sub_visitor.tokens);
                } else {
                    walk_expr(self, expr);
                }
            }
            ast::Expr::Subscript(subscript)
                if matches!(
                    subscript.value.inferred_type(self.model),
                    Some(Type::SpecialForm(SpecialFormType::Annotated))
                ) =>
            {
                self.visit_expr(subscript.value.as_ref());
                self.visit_annotated_arguments(subscript.slice.as_ref());
            }
            // `<value> cast <type>` and its `cast!` / `cast?` forms. The parser lowers all
            // three to a synthesized `cast(<type>, <value>)` whose `func` is an `ExprName`
            // covering the keyword's own range, so the generic `Call` arm below would try to
            // resolve it as a reference to `typing.cast` — which isn't in scope, leaving the
            // keyword untokenized. Report the keyword instead. `args` is `[type, value]`, but
            // `value` precedes the keyword in source and `add_token` requires file order, so
            // emit value first.
            ast::Expr::Call(call)
                if call.cast_kind.is_some() && matches!(&*call.arguments.args, [_, _]) =>
            {
                let [type_expr, value_expr] = &*call.arguments.args else {
                    unreachable!("guarded by the `matches!` above")
                };
                self.visit_expr(value_expr);
                self.add_token(
                    call.func.as_ref(),
                    SemanticTokenType::Keyword,
                    SemanticTokenModifier::empty(),
                );
                self.visit_annotation(type_expr);
            }
            ast::Expr::Call(call) => {
                self.visit_expr(call.func.as_ref());

                // Determine whether each argument should be considered a type form or a value
                // based on the position.
                let argument_forms = call_argument_forms(self.model, call);
                for (argument, form) in call.arguments.iter_source_order().zip(argument_forms) {
                    if let ArgOrKeyword::Keyword(ast::Keyword {
                        arg: Some(name), ..
                    }) = argument
                    {
                        self.add_token(
                            name.range(),
                            SemanticTokenType::Parameter,
                            SemanticTokenModifier::KEYWORD_ARGUMENT,
                        );
                    }
                    match form {
                        CallArgumentForm::Type => self.visit_annotation(argument.value()),
                        CallArgumentForm::Unknown | CallArgumentForm::Value => match argument {
                            ArgOrKeyword::Arg(argument) => self.visit_expr(argument),
                            ArgOrKeyword::Keyword(keyword) => self.visit_keyword(keyword),
                        },
                    }
                }
            }
            _ => {
                // For all other expression types, let the default visitor handle them
                walk_expr(self, expr);
            }
        }
    }

    fn visit_string_literal(&mut self, string_literal: &StringLiteral) {
        // a literal holding a fragment of another language is that language's,
        // not a string; see `injected`
        if self.holds_injection(string_literal.content_range()) {
            return;
        }
        self.highlight_string(string_literal.range(), string_literal.flags.into());
    }

    fn visit_bytes_literal(&mut self, bytes_literal: &BytesLiteral) {
        self.highlight_string(bytes_literal.range(), bytes_literal.flags.into());
    }

    fn visit_f_string(&mut self, string: &ast::FString) {
        self.visit_interpolated_elements(&string.elements, string.flags.into());
    }

    fn visit_t_string(&mut self, string: &ast::TString) {
        self.visit_interpolated_elements(&string.elements, string.flags.into());
    }

    /// Visit decorators, handling simple name decorators vs complex expressions
    fn visit_decorator(&mut self, decorator: &ast::Decorator) {
        // The parser models every basedpython modifier keyword (`final`, `static`,
        // `decorator`, `init`, …) as a synthetic decorator over the keyword text.
        // These carry an `Invalid` context because they are keywords, not
        // references to a runtime name — so highlight them as such.
        if let ast::Expr::Name(name) = &decorator.expression
            && name.ctx.is_invalid()
        {
            self.add_token(
                self.keyword_range(name.range()),
                SemanticTokenType::Keyword,
                SemanticTokenModifier::empty(),
            );
            return;
        }

        match &decorator.expression {
            ast::Expr::Name(name) => {
                // Simple decorator like @staticmethod - use Decorator token type
                self.add_token(
                    name.range(),
                    SemanticTokenType::Decorator,
                    SemanticTokenModifier::empty(),
                );
            }
            _ => {
                // Complex decorator like @app.route("/path") - use normal expression rules
                self.visit_expr(&decorator.expression);
            }
        }
    }

    fn visit_type_param(&mut self, type_param: &TypeParam) {
        // basedpython declares reification and variance ahead of the name
        // (`def f[reified out T]`), and the keywords are consumed — the
        // parameter's own range covers them
        self.add_consumed_keywords(
            type_param.range().start(),
            type_param.name().range().start(),
            TYPE_PARAM_MODIFIERS,
        );

        // Emit token for the type parameter name
        let name_range = type_param.name().range();
        self.add_token(
            name_range,
            SemanticTokenType::TypeParameter,
            SemanticTokenModifier::DEFINITION,
        );

        // Visit bound expression (for TypeVar)
        // TODO: We don't call `walk_type_param` here, because, as of today (20th Oct 2025),
        // `walk_type_param` calls `visit_expr` instead of `visit_annotation`.
        match type_param {
            TypeParam::TypeVar(type_var) => {
                if let Some(bound) = &type_var.bound {
                    // basedpython spells a constrained type var `T in (int, str)`; the `in`
                    // sits between the name and the mapping and is consumed by the parser
                    if self.is_basedpython && type_var.is_type_mapping {
                        self.add_consumed_keywords(
                            type_var.name.range().end(),
                            bound.range().start(),
                            TYPE_MAPPING,
                        );
                    }
                    self.visit_annotation(bound);
                }
                if let Some(default) = &type_var.default {
                    self.visit_annotation(default);
                }
            }
            // basedpython is the only dialect that bounds a pack (`*Ts: int`,
            // `**Kwargs: **{"a": int}`); python's grammar has no such position
            TypeParam::ParamSpec(param_spec) => {
                if let Some(bound) = &param_spec.bound {
                    self.visit_annotation(bound);
                }
                if let Some(default) = &param_spec.default {
                    self.visit_annotation(default);
                }
            }
            TypeParam::TypeVarTuple(type_var_tuple) => {
                if let Some(bound) = &type_var_tuple.bound {
                    self.visit_annotation(bound);
                }
                if let Some(default) = &type_var_tuple.default {
                    self.visit_annotation(default);
                }
            }
        }
    }

    fn visit_except_handler(&mut self, except_handler: &ast::ExceptHandler) {
        match except_handler {
            ast::ExceptHandler::ExceptHandler(handler) => {
                // Visit the exception type expression if present
                if let Some(type_expr) = &handler.type_ {
                    self.visit_expr(type_expr);
                }

                // Handle the exception variable name (after "as")
                if let Some(name) = &handler.name {
                    self.add_token(
                        name.range(),
                        SemanticTokenType::Variable,
                        self.binding_scope_modifiers(handler),
                    );
                }

                // Visit the handler body
                self.visit_body(&handler.body);
            }
        }
    }

    fn visit_pattern(&mut self, pattern: &ast::Pattern) {
        match pattern {
            ast::Pattern::MatchAs(pattern_as) => {
                // Visit the nested pattern first to maintain source order
                if let Some(nested_pattern) = &pattern_as.pattern {
                    self.visit_pattern(nested_pattern);
                }

                // Now add the "as" variable name token
                if let Some(name) = &pattern_as.name {
                    self.add_capture_token(name);
                }
            }
            ast::Pattern::MatchMapping(mapping) => {
                // `**rest` can appear before, between, or after the key-pattern pairs.
                // The parser preserves source order but reports a syntax error if
                // a pair follows `**rest`.
                for item in &mapping.items {
                    match item {
                        ast::MappingPatternItem::KeyPatternPair { key, pattern } => {
                            self.visit_expr(key);
                            self.visit_pattern(pattern);
                        }
                        ast::MappingPatternItem::Rest(name) => self.add_capture_token(name),
                    }
                }
            }
            ast::Pattern::MatchStar(pattern_star) => {
                // Just the one ident here
                if let Some(rest_name) = &pattern_star.name {
                    self.add_capture_token(rest_name);
                }
            }
            _ => {
                // For all other pattern types, use the default walker
                ruff_python_ast::visitor::source_order::walk_pattern(self, pattern);
            }
        }
    }

    fn visit_comprehension(&mut self, comp: &ast::Comprehension) {
        self.in_target_creating_definition = true;
        self.visit_expr(&comp.target);
        self.in_target_creating_definition = false;

        self.visit_expr(&comp.iter);
        for if_clause in &comp.ifs {
            self.visit_expr(if_clause);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use insta::assert_snapshot;
    use ruff_db::{
        files::{File, system_path_to_file},
        system::{DbWithWritableSystem, SystemPath, SystemPathBuf},
    };
    use ty_project::ProjectMetadata;

    #[test]
    fn semantic_tokens_basic() {
        let test = SemanticTokenTest::new("def foo(): pass");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#""foo" @ 4..7: Function [definition]"#);
    }

    #[test]
    fn script_metadata_highlights_toml_in_source_order() {
        let source = r#"before = 1
# /// script
# requires-python = ">=3.12"
# dependencies = ["httpx", "attrs"]
# [tool.uv]
# enabled = true
# disabled = false
# retries = 2
# "quoted-key" = { nested = "value" }
# [[tool.packages]]
# name = "example"
# ///
after = 2
"#;
        let test = SemanticTokenTest::new(source);
        let tokens = test.highlight_file();
        let source = ruff_db::source::source_text(&test.db, test.file);
        let highlighted: Vec<_> = tokens
            .iter()
            .map(|token| (&source[token.range()], token.token_type))
            .collect();

        assert_eq!(
            highlighted,
            vec![
                ("before", SemanticTokenType::Variable),
                ("1", SemanticTokenType::Number),
                ("requires-python", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("\">=3.12\"", SemanticTokenType::String),
                ("dependencies", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("[", SemanticTokenType::Operator),
                ("\"httpx\"", SemanticTokenType::String),
                (",", SemanticTokenType::Operator),
                ("\"attrs\"", SemanticTokenType::String),
                ("]", SemanticTokenType::Operator),
                ("[", SemanticTokenType::Operator),
                ("tool", SemanticTokenType::Namespace),
                (".", SemanticTokenType::Operator),
                ("uv", SemanticTokenType::Namespace),
                ("]", SemanticTokenType::Operator),
                ("enabled", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("true", SemanticTokenType::BuiltinConstant),
                ("disabled", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("false", SemanticTokenType::BuiltinConstant),
                ("retries", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("2", SemanticTokenType::Number),
                ("\"quoted-key\"", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("{", SemanticTokenType::Operator),
                ("nested", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("\"value\"", SemanticTokenType::String),
                ("}", SemanticTokenType::Operator),
                ("[[", SemanticTokenType::Operator),
                ("tool", SemanticTokenType::Namespace),
                (".", SemanticTokenType::Operator),
                ("packages", SemanticTokenType::Namespace),
                ("]]", SemanticTokenType::Operator),
                ("name", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("\"example\"", SemanticTokenType::String),
                ("after", SemanticTokenType::Variable),
                ("2", SemanticTokenType::Number),
            ]
        );
    }

    #[test]
    fn script_metadata_distinguishes_numeric_and_datetime_values() {
        let source = r#"# /// script
# integer = 42
# hexadecimal = 0xff
# float = 1.5
# infinity = +inf
# not-a-number = nan
# date = 2026-08-14
# time = 08:15:30
# datetime = 2026-08-14T08:15:30
# offset-datetime = 2026-08-14T08:15:30Z
# ///
"#;
        let test = SemanticTokenTest::new(source);
        let tokens = test.highlight_file();
        let source = ruff_db::source::source_text(&test.db, test.file);
        let values: Vec<_> = tokens
            .iter()
            .filter(|token| {
                matches!(
                    token.token_type,
                    SemanticTokenType::Number | SemanticTokenType::Regexp
                )
            })
            .map(|token| (&source[token.range()], token.token_type))
            .collect();

        assert_eq!(
            values,
            vec![
                ("42", SemanticTokenType::Number),
                ("0xff", SemanticTokenType::Number),
                ("1.5", SemanticTokenType::Number),
                ("+inf", SemanticTokenType::Number),
                ("nan", SemanticTokenType::Number),
                ("2026-08-14", SemanticTokenType::Regexp),
                ("08:15:30", SemanticTokenType::Regexp),
                ("2026-08-14T08:15:30", SemanticTokenType::Regexp),
                ("2026-08-14T08:15:30Z", SemanticTokenType::Regexp),
            ]
        );
    }

    #[test]
    fn script_metadata_multiline_strings_exclude_comment_prefixes() {
        let source = r#"# /// script
# description = """
# first
#
# last
# """
# ///
"#;
        let test = SemanticTokenTest::new(source);
        let tokens = test.highlight_file();
        let source = ruff_db::source::source_text(&test.db, test.file);
        let highlighted: Vec<_> = tokens
            .iter()
            .map(|token| (&source[token.range()], token.token_type))
            .collect();

        assert_eq!(
            highlighted,
            vec![
                ("description", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("\"\"\"", SemanticTokenType::String),
                ("first", SemanticTokenType::String),
                ("last", SemanticTokenType::String),
                ("\"\"\"", SemanticTokenType::String),
            ]
        );
    }

    #[test]
    fn script_metadata_inside_statement_remains_in_source_order() {
        let source = r#"value = (
    1
# /// script
# dependencies = ["httpx"]
# ///
    + 2
)
"#;
        let test = SemanticTokenTest::new(source);
        let tokens = test.highlight_file();
        let source = ruff_db::source::source_text(&test.db, test.file);
        let highlighted: Vec<_> = tokens
            .iter()
            .map(|token| (&source[token.range()], token.token_type))
            .collect();

        assert_eq!(
            highlighted,
            vec![
                ("value", SemanticTokenType::Variable),
                ("1", SemanticTokenType::Number),
                ("dependencies", SemanticTokenType::Variable),
                ("=", SemanticTokenType::Operator),
                ("[", SemanticTokenType::Operator),
                ("\"httpx\"", SemanticTokenType::String),
                ("]", SemanticTokenType::Operator),
                ("2", SemanticTokenType::Number),
            ]
        );
    }

    #[test]
    fn script_metadata_respects_requested_token_range() {
        let source = r#"# /// script
# dependencies = ["httpx"]
# ///
value = 1
"#;
        let test = SemanticTokenTest::new(source);
        let range = TextRange::at(
            r"# /// script
# dependencies = ["
                .text_len(),
            "\"httpx\"".text_len(),
        );
        let tokens = test.highlight_range(range);

        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].range(), range);
        assert_eq!(tokens[0].token_type, SemanticTokenType::String);
    }

    #[test]
    fn semantic_tokens_class() {
        let test = SemanticTokenTest::new("class MyClass: pass");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#""MyClass" @ 6..13: Class [definition]"#);
    }

    #[test]
    fn semantic_tokens_class_args() {
        // This used to cause a panic because of an incorrect
        // insertion-order when visiting arguments inside
        // class definitions.
        let test = SemanticTokenTest::new("class Foo(m=x, m)");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#""Foo" @ 6..9: Class [definition]"#);
    }

    #[test]
    fn semantic_tokens_annotated_metadata() {
        let test = SemanticTokenTest::new(
            "
from typing import Annotated

class Metadata:
    field = 1

def f(x: Annotated[int, Metadata.field]): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "Annotated" @ 20..29: Variable
        "Metadata" @ 37..45: Class [definition]
        "field" @ 51..56: Variable [definition]
        "1" @ 59..60: Number
        "f" @ 66..67: Function [definition]
        "x" @ 68..69: Parameter [definition]
        "Annotated" @ 71..80: Variable
        "int" @ 81..84: Class
        "Metadata" @ 86..94: Class
        "field" @ 95..100: Variable
        "#);
    }

    #[test]
    fn semantic_tokens_match_class_pattern_keyword_before_positional() {
        // Regression test for https://github.com/astral-sh/ty/issues/2417
        // This used to cause a panic because keyword patterns and positional
        // patterns in a match class were not visited in source order.
        let test = SemanticTokenTest::new(
            "
import ast
def f(x: ast.AST):
    match x:
        case ast.Attribute(value=ast.Name(id), attr):
            pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "ast" @ 8..11: Namespace
        "f" @ 16..17: Function [definition]
        "x" @ 18..19: Parameter [definition]
        "ast" @ 21..24: Namespace
        "AST" @ 25..28: Class
        "x" @ 41..42: Parameter
        "ast" @ 57..60: Namespace
        "Attribute" @ 61..70: Class
        "ast" @ 77..80: Namespace
        "Name" @ 81..85: Class
        "id" @ 86..88: Variable
        "attr" @ 91..95: Variable
        "#);
    }

    /// A string holding a fragment of another language gets no `string` token
    /// from a client that paints the fragment itself.
    ///
    /// An editor that injects the language paints the fragment in it, and a
    /// `string` token covering the same characters is drawn over the top of that
    /// — so reporting both is reporting the injection and then hiding it. The
    /// surrounding strings still get theirs.
    #[test]
    fn semantic_tokens_skip_a_string_holding_another_language() {
        let test = SemanticTokenTest::new_by(
            "
# language=html
page = \"<div>hi</div>\"
plain = \"not html\"
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "page" @ 17..21: Variable [definition]
        "plain" @ 40..45: Variable [definition]
        "\"not html\"" @ 48..58: String
        "#);
    }

    /// The same file, for a client that does not inject: every string keeps its
    /// token.
    ///
    /// Dropping it is only right when something else is going to paint the
    /// fragment. A client that never asks for the injections has nothing to
    /// paint it with, and would be left with the fragment as unhighlighted
    /// text — worse than calling it a string, which is at least what it is.
    #[test]
    fn a_client_that_does_not_inject_keeps_every_string_token() {
        let test = SemanticTokenTest::new_by(
            "
# language=html
page = \"<div>hi</div>\"
plain = \"not html\"
",
        );

        let tokens = test.highlight_file_without_injection();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "page" @ 17..21: Variable [definition]
        "\"<div>hi</div>\"" @ 24..39: String
        "plain" @ 40..45: Variable [definition]
        "\"not html\"" @ 48..58: String
        "#);
    }

    /// A dedented triple-quoted string reaches the token pass as one range per
    /// line, and the literal that holds them all is still one string.
    ///
    /// `holds_injection` searches by where a range starts, so a fragment made of
    /// several ranges is the case where stopping at the first candidate would be
    /// wrong.
    #[test]
    fn semantic_tokens_skip_a_dedented_string_holding_another_language() {
        let test = SemanticTokenTest::new_by(
            "
def render():
    # language=html
    page = \"\"\"
    <div>
    asdf
    </div>
    \"\"\"
    plain = \"not html\"
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "render" @ 5..11: Function [definition]
        "page" @ 39..43: Variable [definition]
        "plain" @ 92..97: Variable [definition]
        "\"not html\"" @ 100..110: String
        "#);
    }

    #[test]
    fn semantic_tokens_match_mapping_pattern_rest_before_keys() {
        let test = SemanticTokenTest::new(
            "
def f(x):
    match x:
        case {**rest, 'key': value}:
            pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 5..6: Function [definition]
        "x" @ 7..8: Parameter [definition]
        "x" @ 21..22: Parameter
        "rest" @ 40..44: Variable
        "'key'" @ 46..51: String
        "value" @ 53..58: Variable
        "#);
    }

    #[test]
    fn semantic_tokens_variables() {
        let test = SemanticTokenTest::new(
            "
x = 42
y = 'hello'
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 1..2: Variable [definition]
        "42" @ 5..7: Number
        "y" @ 8..9: Variable [definition]
        "'hello'" @ 12..19: String
        "#);
    }

    #[test]
    fn semantic_tokens_legacy_typevar() {
        let test = SemanticTokenTest::new(
            r#"
from typing import Generic, TypeVar

KT = TypeVar("KT")

class Box(Generic[KT]):
    value: KT
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "Generic" @ 20..27: Variable
        "TypeVar" @ 29..36: Class
        "KT" @ 38..40: TypeParameter [definition]
        "TypeVar" @ 43..50: Class
        "\"KT\"" @ 51..55: String
        "Box" @ 64..67: Class [definition]
        "Generic" @ 68..75: Variable
        "KT" @ 76..78: TypeParameter
        "value" @ 86..91: Variable [definition]
        "KT" @ 93..95: TypeParameter
        "#);
    }

    #[test]
    fn semantic_tokens_legacy_paramspec() {
        let test = SemanticTokenTest::new(
            r#"
from typing import Callable, ParamSpec

P = ParamSpec("P")

def decorator(func: Callable[P, int]) -> Callable[P, str]: ...
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "Callable" @ 20..28: Variable
        "ParamSpec" @ 30..39: Class
        "P" @ 41..42: TypeParameter [definition]
        "ParamSpec" @ 45..54: Class
        "\"P\"" @ 55..58: String
        "decorator" @ 65..74: Function [definition]
        "func" @ 75..79: Parameter [definition]
        "Callable" @ 81..89: Class
        "P" @ 90..91: TypeParameter
        "int" @ 93..96: Class
        "Callable" @ 102..110: Class
        "P" @ 111..112: TypeParameter
        "str" @ 114..117: Class
        "#);
    }

    #[test]
    fn semantic_tokens_walrus() {
        let test = SemanticTokenTest::new(
            "
if x := 42:
    y = 'hello'
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 4..5: Variable [definition]
        "42" @ 9..11: Number
        "y" @ 17..18: Variable [definition]
        "'hello'" @ 21..28: String
        "#);
    }

    #[test]
    fn semantic_tokens_self_parameter() {
        let test = SemanticTokenTest::new(
            "
class MyClass:
    def method(self, x):
        self.x = 10

    def method_unidiomatic_self(self2):
        print(self2.x))
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "method" @ 24..30: Method [definition]
        "self" @ 31..35: SelfParameter [definition]
        "x" @ 37..38: Parameter [definition]
        "self" @ 49..53: SelfParameter
        "x" @ 54..55: Variable
        "10" @ 58..60: Number
        "method_unidiomatic_self" @ 70..93: Method [definition]
        "self2" @ 94..99: SelfParameter [definition]
        "print" @ 110..115: Function
        "self2" @ 116..121: SelfParameter
        "x" @ 122..123: Variable
        "#);
    }

    #[test]
    fn semantic_tokens_cls_parameter() {
        let test = SemanticTokenTest::new(
            "
class MyClass:
    @classmethod
    def method(cls, x): print(cls)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "classmethod" @ 21..32: Decorator
        "method" @ 41..47: Method [definition]
        "cls" @ 48..51: ClsParameter [definition]
        "x" @ 53..54: Parameter [definition]
        "print" @ 57..62: Function
        "cls" @ 63..66: ClsParameter
        "#);
    }

    #[test]
    fn semantic_tokens_staticmethod_parameter() {
        let test = SemanticTokenTest::new(
            "
class MyClass:
    @staticmethod
    def method(x, y): pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "staticmethod" @ 21..33: Decorator
        "method" @ 42..48: Method [definition]
        "x" @ 49..50: Parameter [definition]
        "y" @ 52..53: Parameter [definition]
        "#);
    }

    #[test]
    fn semantic_tokens_aliased_staticmethod_parameter() {
        let test = SemanticTokenTest::new(
            "
sm = staticmethod

class MyClass:
    @sm
    def method(x, y): pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "sm" @ 1..3: Class [definition]
        "staticmethod" @ 6..18: Class
        "MyClass" @ 26..33: Class [definition]
        "sm" @ 40..42: Decorator
        "method" @ 51..57: Method [definition]
        "x" @ 58..59: Parameter [definition]
        "y" @ 61..62: Parameter [definition]
        "#);
    }

    #[test]
    fn semantic_tokens_aliased_classmethod_parameter() {
        let test = SemanticTokenTest::new(
            "
cm = classmethod

class MyClass:
    @cm
    def method(cls, x): pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "cm" @ 1..3: Class [definition]
        "classmethod" @ 6..17: Class
        "MyClass" @ 25..32: Class [definition]
        "cm" @ 39..41: Decorator
        "method" @ 50..56: Method [definition]
        "cls" @ 57..60: ClsParameter [definition]
        "x" @ 62..63: Parameter [definition]
        "#);
    }

    #[test]
    fn semantic_tokens_custom_self_cls_names() {
        let test = SemanticTokenTest::new(
            "
class MyClass:
    def method(instance, x): pass
    @classmethod
    def other(klass, y): print(klass)
    def complex_method(instance, posonly, /, regular, *args, kwonly, **kwargs): pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "method" @ 24..30: Method [definition]
        "instance" @ 31..39: SelfParameter [definition]
        "x" @ 41..42: Parameter [definition]
        "classmethod" @ 55..66: Decorator
        "other" @ 75..80: Method [definition]
        "klass" @ 81..86: ClsParameter [definition]
        "y" @ 88..89: Parameter [definition]
        "print" @ 92..97: Function
        "klass" @ 98..103: ClsParameter
        "complex_method" @ 113..127: Method [definition]
        "instance" @ 128..136: SelfParameter [definition]
        "posonly" @ 138..145: Parameter [definition]
        "regular" @ 150..157: Parameter [definition]
        "args" @ 160..164: Parameter [definition]
        "kwonly" @ 166..172: Parameter [definition]
        "kwargs" @ 176..182: Parameter [definition]
        "#);
    }

    #[test]
    fn semantic_tokens_modifiers() {
        let test = SemanticTokenTest::new(
            "
class MyClass:
    CONSTANT = 42
    async def method(self): pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "CONSTANT" @ 20..28: Variable [definition, readonly]
        "42" @ 31..33: Number
        "method" @ 48..54: Method [definition, async]
        "self" @ 55..59: SelfParameter [definition]
        "#);
    }

    #[test]
    fn semantic_classification_vs_heuristic() {
        let test = SemanticTokenTest::new(
            "
import sys
class MyClass:
    pass

def my_function():
    return 42

x = MyClass()
y = my_function()
z = sys.version
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "sys" @ 8..11: Namespace
        "MyClass" @ 18..25: Class [definition]
        "my_function" @ 41..52: Function [definition]
        "42" @ 67..69: Number
        "x" @ 71..72: Variable [definition]
        "MyClass" @ 75..82: Class
        "y" @ 85..86: Variable [definition]
        "my_function" @ 89..100: Function
        "z" @ 103..104: Variable [definition]
        "sys" @ 107..110: Namespace
        "version" @ 111..118: Variable
        "#);
    }

    #[test]
    fn builtin_constants() {
        let test = SemanticTokenTest::new(
            "
x = True
y = False
z = None
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 1..2: Variable [definition]
        "True" @ 5..9: BuiltinConstant
        "y" @ 10..11: Variable [definition]
        "False" @ 14..19: BuiltinConstant
        "z" @ 20..21: Variable [definition]
        "None" @ 24..28: BuiltinConstant
        "#);
    }

    #[test]
    fn builtin_constants_in_expressions() {
        let test = SemanticTokenTest::new(
            "
def check(value):
    if value is None:
        return False
    return True

result = check(None)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "check" @ 5..10: Function [definition]
        "value" @ 11..16: Parameter [definition]
        "value" @ 26..31: Parameter
        "None" @ 35..39: BuiltinConstant
        "False" @ 56..61: BuiltinConstant
        "True" @ 73..77: BuiltinConstant
        "result" @ 79..85: Variable [definition]
        "check" @ 88..93: Function
        "None" @ 94..98: BuiltinConstant
        "#);
    }

    #[test]
    fn builtin_types() {
        let test = SemanticTokenTest::new(
            r#"
            type U = str | int

            class Test:
                a: int
                b: bool
                c: str
                d: float
                e: list[int]
                f: list[float]
                g: int | float
                h: U
            "#,
        );

        assert_snapshot!(test.to_snapshot(&test.highlight_file()), @r#"
        "U" @ 6..7: Class [definition]
        "str" @ 10..13: Class
        "int" @ 16..19: Class
        "Test" @ 27..31: Class [definition]
        "a" @ 37..38: Variable [definition]
        "int" @ 40..43: Class
        "b" @ 48..49: Variable [definition]
        "bool" @ 51..55: Class
        "c" @ 60..61: Variable [definition]
        "str" @ 63..66: Class
        "d" @ 71..72: Variable [definition]
        "float" @ 74..79: Class
        "e" @ 84..85: Variable [definition]
        "list" @ 87..91: Class
        "int" @ 92..95: Class
        "f" @ 101..102: Variable [definition]
        "list" @ 104..108: Class
        "float" @ 109..114: Class
        "g" @ 120..121: Variable [definition]
        "int" @ 123..126: Class
        "float" @ 129..134: Class
        "h" @ 139..140: Variable [definition]
        "U" @ 142..143: Class
        "#);
    }

    #[test]
    fn semantic_tokens_range() {
        let test = SemanticTokenTest::new(
            "
def function1():
    x = 42
    return x

def function2():
    y = \"hello\"
    z = True
    return y + z
",
        );

        let full_tokens = test.highlight_file();

        // Get the range that covers only the second function
        // Hardcoded offsets: function2 starts at position 42, source ends at position 108
        let range = TextRange::new(TextSize::from(42u32), TextSize::from(108u32));

        let range_tokens = test.highlight_range(range);

        // Range-based tokens should have fewer tokens than full scan
        // (should exclude tokens from function1)
        assert!(range_tokens.len() < full_tokens.len());

        // Test both full tokens and range tokens with snapshots
        assert_snapshot!(test.to_snapshot(&full_tokens), @r#"
        "function1" @ 5..14: Function [definition]
        "x" @ 22..23: Variable [definition]
        "42" @ 26..28: Number
        "x" @ 40..41: Variable
        "function2" @ 47..56: Function [definition]
        "y" @ 64..65: Variable [definition]
        "\"hello\"" @ 68..75: String
        "z" @ 80..81: Variable [definition]
        "True" @ 84..88: BuiltinConstant
        "y" @ 100..101: Variable
        "z" @ 104..105: Variable
        "#);

        assert_snapshot!(test.to_snapshot(&range_tokens), @r#"
        "function2" @ 47..56: Function [definition]
        "y" @ 64..65: Variable [definition]
        "\"hello\"" @ 68..75: String
        "z" @ 80..81: Variable [definition]
        "True" @ 84..88: BuiltinConstant
        "y" @ 100..101: Variable
        "z" @ 104..105: Variable
        "#);

        // Verify that no tokens from range_tokens have ranges outside the requested range
        for token in range_tokens.iter() {
            assert!(
                range.contains_range(token.range()),
                "Token at {:?} is outside requested range {:?}",
                token.range(),
                range
            );
        }
    }

    #[test]
    fn semantic_tokens_range_after_assignment() {
        let docstring = r#""Attribute documentation.""#;
        for assignment in ["x = 1\n", "x: int = 1\n"] {
            let test = SemanticTokenTest::new(&format!("{assignment}{docstring}"));
            let range = TextRange::at(assignment.text_len(), docstring.text_len());
            let tokens = test.highlight_range(range);
            assert_eq!(tokens.len(), 1);
            assert!(
                tokens[0]
                    .modifiers
                    .contains(SemanticTokenModifier::DOCUMENTATION)
            );
        }
    }

    /// When a token starts right at where the requested range ends,
    /// don't include it in the semantic tokens.
    #[test]
    fn semantic_tokens_range_excludes_boundary_tokens() {
        let test = SemanticTokenTest::new(
            "
x = 1
y = 2
z = 3
",
        );

        // Range [6..13) starts where "1" ends and ends where "z" starts.
        // Expected: only "y" @ 7..8 and "2" @ 11..12 (non-empty overlap with target range).
        // Not included: "1" @ 5..6 and "z" @ 13..14 (adjacent, but not overlapping at offsets 6 and 13).
        let range = TextRange::new(TextSize::from(6), TextSize::from(13));

        let range_tokens = test.highlight_range(range);

        assert_snapshot!(test.to_snapshot(&range_tokens), @r#"
        "y" @ 7..8: Variable [definition]
        "2" @ 11..12: Number
        "#);
    }

    #[test]
    fn dotted_module_names() {
        let test = SemanticTokenTest::new(
            "
import os.path
import sys.version_info
from urllib.parse import urlparse
from collections.abc import Mapping
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "os" @ 8..10: Namespace
        "path" @ 11..15: Namespace
        "sys" @ 23..26: Namespace
        "version_info" @ 27..39: Namespace
        "urllib" @ 45..51: Namespace
        "parse" @ 52..57: Namespace
        "urlparse" @ 65..73: Function
        "collections" @ 79..90: Namespace
        "abc" @ 91..94: Namespace
        "Mapping" @ 102..109: Class
        "#);
    }

    #[test]
    fn module_type_classification() {
        let test = SemanticTokenTest::new(
            "
import os
import sys
from collections import defaultdict

# os and sys should be classified as namespace/module types
x = os
y = sys
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "os" @ 8..10: Namespace
        "sys" @ 18..21: Namespace
        "collections" @ 27..38: Namespace
        "defaultdict" @ 46..57: Class
        "x" @ 119..120: Variable [definition]
        "os" @ 123..125: Namespace
        "y" @ 126..127: Variable [definition]
        "sys" @ 130..133: Namespace
        "#);
    }

    #[test]
    fn import_classification() {
        let test = SemanticTokenTest::new(
            "
from os import path
from collections import defaultdict, OrderedDict, Counter
from typing import List, Dict, Optional
from mymodule import CONSTANT, my_function, MyClass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "os" @ 6..8: Namespace
        "path" @ 16..20: Namespace
        "collections" @ 26..37: Namespace
        "defaultdict" @ 45..56: Class
        "OrderedDict" @ 58..69: Class
        "Counter" @ 71..78: Class
        "typing" @ 84..90: Namespace
        "List" @ 98..102: Variable
        "Dict" @ 104..108: Variable
        "Optional" @ 110..118: Variable
        "mymodule" @ 124..132: Namespace
        "#);
    }

    #[test]
    fn str_annotation() {
        let test = SemanticTokenTest::new(
            r#"
x: int = 1
y: "int" = 1
z = "int"
w1: "int | str" = "hello"
w2: "int | sr" = "hello"
w3: "int | " = "hello"
w4: "float"
w5: "float
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 1..2: Variable [definition]
        "int" @ 4..7: Class
        "1" @ 10..11: Number
        "y" @ 12..13: Variable [definition]
        "int" @ 16..19: Class
        "1" @ 23..24: Number
        "z" @ 25..26: Variable [definition]
        "\"int\"" @ 29..34: String
        "w1" @ 35..37: Variable [definition]
        "int" @ 40..43: Class
        "str" @ 46..49: Class
        "\"hello\"" @ 53..60: String
        "w2" @ 61..63: Variable [definition]
        "int" @ 66..69: Class
        "\"hello\"" @ 78..85: String
        "w3" @ 86..88: Variable [definition]
        "\"int | \"" @ 90..98: String
        "\"hello\"" @ 101..108: String
        "w4" @ 109..111: Variable [definition]
        "float" @ 114..119: Class
        "w5" @ 121..123: Variable [definition]
        "float" @ 126..131: Class
        "#);
    }

    #[test]
    fn str_annotation_nested() {
        let test = SemanticTokenTest::new(
            r#"
x: int
y: "int"
z: "'int'"
w: """'"int"'"""

a: list[int | str] | None
b: list["int | str"] | None
c: "list[int | str] | None"
d: "list[int | str]" | "None"
e: 'list["int | str"] | "None"'
f: """'list["int | str"]' | 'None'"""
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 1..2: Variable [definition]
        "int" @ 4..7: Class
        "y" @ 8..9: Variable [definition]
        "int" @ 12..15: Class
        "z" @ 17..18: Variable [definition]
        "int" @ 22..25: Class
        "w" @ 28..29: Variable [definition]
        "\"int\"" @ 35..40: String
        "a" @ 46..47: Variable [definition]
        "list" @ 49..53: Class
        "int" @ 54..57: Class
        "str" @ 60..63: Class
        "None" @ 67..71: BuiltinConstant
        "b" @ 72..73: Variable [definition]
        "list" @ 75..79: Class
        "int" @ 81..84: Class
        "str" @ 87..90: Class
        "None" @ 95..99: BuiltinConstant
        "c" @ 100..101: Variable [definition]
        "list" @ 104..108: Class
        "int" @ 109..112: Class
        "str" @ 115..118: Class
        "None" @ 122..126: BuiltinConstant
        "d" @ 128..129: Variable [definition]
        "list" @ 132..136: Class
        "int" @ 137..140: Class
        "str" @ 143..146: Class
        "None" @ 152..156: BuiltinConstant
        "e" @ 158..159: Variable [definition]
        "list" @ 162..166: Class
        "int" @ 168..171: Class
        "str" @ 174..177: Class
        "None" @ 183..187: BuiltinConstant
        "f" @ 190..191: Variable [definition]
        "list" @ 197..201: Class
        "\"int | str\"" @ 202..213: String
        "None" @ 219..223: BuiltinConstant
        "#);
    }

    #[test]
    fn attribute_classification() {
        let test = SemanticTokenTest::new(
            "
import os
import sys
from collections import defaultdict

class MyClass:
    CONSTANT = 42

    def method(self):
        return \"hello\"

    @property
    def prop(self):
        return self.CONSTANT

obj = MyClass()

# Test various attribute accesses
x = os.path              # path should be namespace (module)
y = obj.method           # method should be method (bound method)
z = obj.CONSTANT         # CONSTANT should be variable with readonly modifier
w = obj.prop             # prop should be property
v = MyClass.method       # method should be method (function)
u = MyClass.__name__     # __name__ should resolve on the class object
t = MyClass.prop          # prop should be property on the class itself
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "os" @ 8..10: Namespace
        "sys" @ 18..21: Namespace
        "collections" @ 27..38: Namespace
        "defaultdict" @ 46..57: Class
        "MyClass" @ 65..72: Class [definition]
        "CONSTANT" @ 78..86: Variable [definition, readonly]
        "42" @ 89..91: Number
        "method" @ 101..107: Method [definition]
        "self" @ 108..112: SelfParameter [definition]
        "\"hello\"" @ 130..137: String
        "property" @ 144..152: Decorator
        "prop" @ 161..165: Property [definition]
        "self" @ 166..170: SelfParameter [definition]
        "self" @ 188..192: SelfParameter
        "CONSTANT" @ 193..201: Variable [readonly]
        "obj" @ 203..206: Variable [definition]
        "MyClass" @ 209..216: Class
        "x" @ 254..255: Variable [definition]
        "os" @ 258..260: Namespace
        "path" @ 261..265: Namespace
        "y" @ 315..316: Variable [definition]
        "obj" @ 319..322: Variable
        "method" @ 323..329: Method
        "z" @ 381..382: Variable [definition]
        "obj" @ 385..388: Variable
        "CONSTANT" @ 389..397: Variable [readonly]
        "w" @ 459..460: Variable [definition]
        "obj" @ 463..466: Variable
        "prop" @ 467..471: Property [readonly]
        "v" @ 510..511: Variable [definition]
        "MyClass" @ 514..521: Class
        "method" @ 522..528: Method
        "u" @ 572..573: Variable [definition]
        "MyClass" @ 576..583: Class
        "__name__" @ 584..592: Variable
        "t" @ 643..644: Variable [definition]
        "MyClass" @ 647..654: Class
        "prop" @ 655..659: Property [readonly]
        "#);
    }

    #[test]
    fn decorated_method_attribute_classification() {
        let test = SemanticTokenTest::new(
            r#"
from collections.abc import Callable
from typing import Self

def decorate[**P, R](function: Callable[P, R]) -> Callable[P, R]:
    return function

class C:
    callback: Callable[[], None] = lambda: None

    @decorate
    def instance_method(self) -> Self:
        return self

    def plain_method(self) -> Self:
        return self

    @classmethod
    @decorate
    def class_method(cls) -> None: ...

    @staticmethod
    @decorate
    def static_method() -> None: ...

c = C()
c.instance_method().plain_method().instance_method()
c.class_method()
c.static_method()
c.callback()
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "collections" @ 6..17: Namespace
        "abc" @ 18..21: Namespace
        "Callable" @ 29..37: Variable
        "typing" @ 43..49: Namespace
        "Self" @ 57..61: Variable
        "decorate" @ 67..75: Function [definition]
        "P" @ 78..79: TypeParameter [definition]
        "R" @ 81..82: TypeParameter [definition]
        "function" @ 84..92: Parameter [definition]
        "Callable" @ 94..102: Class
        "P" @ 103..104: TypeParameter
        "R" @ 106..107: TypeParameter
        "Callable" @ 113..121: Class
        "P" @ 122..123: TypeParameter
        "R" @ 125..126: TypeParameter
        "function" @ 140..148: Parameter
        "C" @ 156..157: Class [definition]
        "callback" @ 163..171: Variable [definition]
        "Callable" @ 173..181: Class
        "None" @ 186..190: BuiltinConstant
        "None" @ 202..206: BuiltinConstant
        "decorate" @ 213..221: Decorator
        "instance_method" @ 230..245: Method [definition]
        "self" @ 246..250: SelfParameter [definition]
        "Self" @ 255..259: Variable
        "self" @ 276..280: SelfParameter
        "plain_method" @ 290..302: Method [definition]
        "self" @ 303..307: SelfParameter [definition]
        "Self" @ 312..316: Variable
        "self" @ 333..337: SelfParameter
        "classmethod" @ 344..355: Decorator
        "decorate" @ 361..369: Decorator
        "class_method" @ 378..390: Method [definition]
        "cls" @ 391..394: SelfParameter [definition]
        "None" @ 399..403: BuiltinConstant
        "staticmethod" @ 415..427: Decorator
        "decorate" @ 433..441: Decorator
        "static_method" @ 450..463: Method [definition]
        "None" @ 469..473: BuiltinConstant
        "c" @ 480..481: Variable [definition]
        "C" @ 484..485: Class
        "c" @ 488..489: Variable
        "instance_method" @ 490..505: Method
        "plain_method" @ 508..520: Method
        "instance_method" @ 523..538: Method
        "c" @ 541..542: Variable
        "class_method" @ 543..555: Method
        "c" @ 558..559: Variable
        "static_method" @ 560..573: Method
        "c" @ 576..577: Variable
        "callback" @ 578..586: Variable
        "#);
    }

    #[test]
    fn property_with_return_annotation() {
        let test = SemanticTokenTest::new(
            "
class Foo:
    @property
    def prop(self) -> int:
        return 4

foo = Foo()
w = foo.prop
x = Foo.prop
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "Foo" @ 7..10: Class [definition]
        "property" @ 17..25: Decorator
        "prop" @ 34..38: Property [definition]
        "self" @ 39..43: SelfParameter [definition]
        "int" @ 48..51: Class
        "4" @ 68..69: Number
        "foo" @ 71..74: Variable [definition]
        "Foo" @ 77..80: Class
        "w" @ 83..84: Variable [definition]
        "foo" @ 87..90: Variable
        "prop" @ 91..95: Property [readonly]
        "x" @ 96..97: Variable [definition]
        "Foo" @ 100..103: Class
        "prop" @ 104..108: Property [readonly]
        "#);
    }

    #[test]
    fn property_readonly_modifier() {
        // Verify that the readonly modifier is set for getter-only properties
        // and NOT set for properties that also have a setter.
        let test = SemanticTokenTest::new(
            "
class Config:
    @property
    def read_only(self) -> str:
        return 'value'

    @property
    def read_write(self) -> int:
        return self._x

    @read_write.setter
    def read_write(self, value: int) -> None:
        self._x = value

cfg = Config()
a = cfg.read_only
b = cfg.read_write
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "Config" @ 7..13: Class [definition]
        "property" @ 20..28: Decorator
        "read_only" @ 37..46: Property [definition]
        "self" @ 47..51: SelfParameter [definition]
        "str" @ 56..59: Class
        "'value'" @ 76..83: String
        "property" @ 90..98: Decorator
        "read_write" @ 107..117: Property [definition]
        "self" @ 118..122: SelfParameter [definition]
        "int" @ 127..130: Class
        "self" @ 147..151: SelfParameter
        "_x" @ 152..154: Variable
        "read_write" @ 161..171: Method
        "setter" @ 172..178: Method
        "read_write" @ 187..197: Property [definition]
        "self" @ 198..202: SelfParameter [definition]
        "value" @ 204..209: Parameter [definition]
        "int" @ 211..214: Class
        "None" @ 219..223: BuiltinConstant
        "self" @ 233..237: SelfParameter
        "_x" @ 238..240: Variable
        "value" @ 243..248: Parameter
        "cfg" @ 250..253: Variable [definition]
        "Config" @ 256..262: Class
        "a" @ 265..266: Variable [definition]
        "cfg" @ 269..272: Variable
        "read_only" @ 273..282: Property [readonly]
        "b" @ 283..284: Variable [definition]
        "cfg" @ 287..290: Variable
        "read_write" @ 291..301: Property
        "#);
    }

    #[test]
    fn property_union_with_non_property_falls_back() {
        let test = SemanticTokenTest::new(
            "
class WithProperty:
    @property
    def value(self) -> int:
        return 1

class WithAttribute:
    value = 2

def f(obj: WithProperty | WithAttribute):
    return obj.value
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "WithProperty" @ 7..19: Class [definition]
        "property" @ 26..34: Decorator
        "value" @ 43..48: Property [definition]
        "self" @ 49..53: SelfParameter [definition]
        "int" @ 58..61: Class
        "1" @ 78..79: Number
        "WithAttribute" @ 87..100: Class [definition]
        "value" @ 106..111: Variable [definition]
        "2" @ 114..115: Number
        "f" @ 121..122: Function [definition]
        "obj" @ 123..126: Parameter [definition]
        "WithProperty" @ 128..140: Class
        "WithAttribute" @ 143..156: Class
        "obj" @ 170..173: Parameter
        "value" @ 174..179: Variable
        "#);
    }

    #[test]
    fn property_union_readonly_only_if_all_variants_are_readonly() {
        let test = SemanticTokenTest::new(
            "
from random import random

class ReadOnly:
    @property
    def value(self) -> int:
        return 1

class ReadWrite:
    @property
    def value(self) -> int:
        return self._value

    @value.setter
    def value(self, new_value: int) -> None:
        self._value = new_value

obj = ReadOnly() if random() else ReadWrite()
x = obj.value
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "random" @ 6..12: Namespace
        "random" @ 20..26: Method
        "ReadOnly" @ 34..42: Class [definition]
        "property" @ 49..57: Decorator
        "value" @ 66..71: Property [definition]
        "self" @ 72..76: SelfParameter [definition]
        "int" @ 81..84: Class
        "1" @ 101..102: Number
        "ReadWrite" @ 110..119: Class [definition]
        "property" @ 126..134: Decorator
        "value" @ 143..148: Property [definition]
        "self" @ 149..153: SelfParameter [definition]
        "int" @ 158..161: Class
        "self" @ 178..182: SelfParameter
        "_value" @ 183..189: Variable
        "value" @ 196..201: Method
        "setter" @ 202..208: Method
        "value" @ 217..222: Property [definition]
        "self" @ 223..227: SelfParameter [definition]
        "new_value" @ 229..238: Parameter [definition]
        "int" @ 240..243: Class
        "None" @ 248..252: BuiltinConstant
        "self" @ 262..266: SelfParameter
        "_value" @ 267..273: Variable
        "new_value" @ 276..285: Parameter
        "obj" @ 287..290: Variable [definition]
        "ReadOnly" @ 293..301: Class
        "random" @ 307..313: Variable
        "ReadWrite" @ 321..330: Class
        "x" @ 333..334: Variable [definition]
        "obj" @ 337..340: Variable
        "value" @ 341..346: Property
        "#);
    }

    #[test]
    fn attribute_fallback_classification() {
        let test = SemanticTokenTest::new(
            "
class MyClass:
    some_attr = \"value\"

obj = MyClass()
# Test attribute that might not have detailed semantic info
x = obj.some_attr        # Should fall back to variable, not property
y = obj.unknown_attr     # Should fall back to variable
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "some_attr" @ 20..29: Variable [definition]
        "\"value\"" @ 32..39: String
        "obj" @ 41..44: Variable [definition]
        "MyClass" @ 47..54: Class
        "x" @ 117..118: Variable [definition]
        "obj" @ 121..124: Variable
        "some_attr" @ 125..134: Variable
        "y" @ 187..188: Variable [definition]
        "obj" @ 191..194: Variable
        "#);
    }

    #[test]
    fn attribute_on_union_1() {
        let test = SemanticTokenTest::new(
            "
from random import random

class Foo:
    CONSTANT = 42

    def method(self):
        return \"hello\"

    @property
    def prop(self) -> str:
        return \"hello\"

class Bar:
    CONSTANT = 24

    def method(self, x: int = 1) -> int:
        return 42

    @property
    def prop(self) -> int:
        return self.CONSTANT


foobar = Foo() if random() else Bar()
y = foobar.method                                # method should be method (bound method)
z = foobar.CONSTANT                              # CONSTANT should be variable with readonly modifier
w = foobar.prop                                  # prop should be property
foobar_cls = Foo if random() else Bar
v = foobar_cls.method                            # method should be method (function)
x = foobar_cls.prop                              # prop should be property
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "random" @ 6..12: Namespace
        "random" @ 20..26: Method
        "Foo" @ 34..37: Class [definition]
        "CONSTANT" @ 43..51: Variable [definition, readonly]
        "42" @ 54..56: Number
        "method" @ 66..72: Method [definition]
        "self" @ 73..77: SelfParameter [definition]
        "\"hello\"" @ 95..102: String
        "property" @ 109..117: Decorator
        "prop" @ 126..130: Property [definition]
        "self" @ 131..135: SelfParameter [definition]
        "str" @ 140..143: Class
        "\"hello\"" @ 160..167: String
        "Bar" @ 175..178: Class [definition]
        "CONSTANT" @ 184..192: Variable [definition, readonly]
        "24" @ 195..197: Number
        "method" @ 207..213: Method [definition]
        "self" @ 214..218: SelfParameter [definition]
        "x" @ 220..221: Parameter [definition]
        "int" @ 223..226: Class
        "1" @ 229..230: Number
        "int" @ 235..238: Class
        "42" @ 255..257: Number
        "property" @ 264..272: Decorator
        "prop" @ 281..285: Property [definition]
        "self" @ 286..290: SelfParameter [definition]
        "int" @ 295..298: Class
        "self" @ 315..319: SelfParameter
        "CONSTANT" @ 320..328: Variable [readonly]
        "foobar" @ 331..337: Variable [definition]
        "Foo" @ 340..343: Class
        "random" @ 349..355: Variable
        "Bar" @ 363..366: Class
        "y" @ 369..370: Variable [definition]
        "foobar" @ 373..379: Variable
        "method" @ 380..386: Method
        "z" @ 459..460: Variable [definition]
        "foobar" @ 463..469: Variable
        "CONSTANT" @ 470..478: Variable [readonly]
        "w" @ 561..562: Variable [definition]
        "foobar" @ 565..571: Variable
        "prop" @ 572..576: Property [readonly]
        "foobar_cls" @ 636..646: Variable [definition]
        "Foo" @ 649..652: Class
        "random" @ 656..662: Variable
        "Bar" @ 670..673: Class
        "v" @ 674..675: Variable [definition]
        "foobar_cls" @ 678..688: Variable
        "method" @ 689..695: Method
        "x" @ 760..761: Variable [definition]
        "foobar_cls" @ 764..774: Variable
        "prop" @ 775..779: Property [readonly]
        "#);
    }

    #[test]
    fn attribute_on_union_2() {
        let test = SemanticTokenTest::new(
            "
from random import random

# There is also this way to create union types:
class Baz:
    if random():
        CONSTANT = 42

        def method(self) -> int:
            return 42

        @property
        def prop(self) -> int:
            return 42
    else:
        CONSTANT = \"hello\"

        def method(self) -> str:
            return \"hello\"

        @property
        def prop(self) -> str:
            return \"hello\"

baz = Baz()
s = baz.method      # method should be bound method
t = baz.CONSTANT    # CONSTANT should be variable with readonly
r = baz.prop        # prop should be property
q = Baz.prop        # prop should be property on the class as well
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "random" @ 6..12: Namespace
        "random" @ 20..26: Method
        "Baz" @ 82..85: Class [definition]
        "random" @ 94..100: Variable
        "CONSTANT" @ 112..120: Variable [definition, readonly]
        "42" @ 123..125: Number
        "method" @ 139..145: Method [definition]
        "self" @ 146..150: SelfParameter [definition]
        "int" @ 155..158: Class
        "42" @ 179..181: Number
        "property" @ 192..200: Decorator
        "prop" @ 213..217: Property [definition]
        "self" @ 218..222: SelfParameter [definition]
        "int" @ 227..230: Class
        "42" @ 251..253: Number
        "CONSTANT" @ 272..280: Variable [definition, readonly]
        "\"hello\"" @ 283..290: String
        "method" @ 304..310: Method [definition]
        "self" @ 311..315: SelfParameter [definition]
        "str" @ 320..323: Class
        "\"hello\"" @ 344..351: String
        "property" @ 362..370: Decorator
        "prop" @ 383..387: Property [definition]
        "self" @ 388..392: SelfParameter [definition]
        "str" @ 397..400: Class
        "\"hello\"" @ 421..428: String
        "baz" @ 430..433: Variable [definition]
        "Baz" @ 436..439: Class
        "s" @ 442..443: Variable [definition]
        "baz" @ 446..449: Variable
        "method" @ 450..456: Method
        "t" @ 494..495: Variable [definition]
        "baz" @ 498..501: Variable
        "CONSTANT" @ 502..510: Variable [readonly]
        "r" @ 558..559: Variable [definition]
        "baz" @ 562..565: Variable
        "prop" @ 566..570: Property [readonly]
        "q" @ 604..605: Variable [definition]
        "Baz" @ 608..611: Class
        "prop" @ 612..616: Property [readonly]
        "#);
    }

    #[test]
    fn attribute_on_union_3() {
        // This is a test where the unions are not actually composed of the same elements,
        // so the regular fallback logic should apply.
        let test = SemanticTokenTest::new(
            "
from random import random

class Baz:
    if random():
        CONSTANT = 42

        def method(self) -> int:
            return 42

        @property
        def prop(self) -> int:
            return 42
    else:
        def CONSTANT(self):
            return \"hello\"

        @property
        def method(self) -> str:
            return \"hello\"

        prop: str = \"hello\"

baz = Baz()
s = baz.method
t = baz.CONSTANT
r = baz.prop
q = Baz.prop
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "random" @ 6..12: Namespace
        "random" @ 20..26: Method
        "Baz" @ 34..37: Class [definition]
        "random" @ 46..52: Variable
        "CONSTANT" @ 64..72: Variable [definition, readonly]
        "42" @ 75..77: Number
        "method" @ 91..97: Method [definition]
        "self" @ 98..102: SelfParameter [definition]
        "int" @ 107..110: Class
        "42" @ 131..133: Number
        "property" @ 144..152: Decorator
        "prop" @ 165..169: Property [definition]
        "self" @ 170..174: SelfParameter [definition]
        "int" @ 179..182: Class
        "42" @ 203..205: Number
        "CONSTANT" @ 228..236: Method [definition]
        "self" @ 237..241: SelfParameter [definition]
        "\"hello\"" @ 263..270: String
        "property" @ 281..289: Decorator
        "method" @ 302..308: Property [definition]
        "self" @ 309..313: SelfParameter [definition]
        "str" @ 318..321: Class
        "\"hello\"" @ 342..349: String
        "prop" @ 359..363: Method [definition]
        "str" @ 365..368: Class
        "\"hello\"" @ 371..378: String
        "baz" @ 380..383: Variable [definition]
        "Baz" @ 386..389: Class
        "s" @ 392..393: Variable [definition]
        "baz" @ 396..399: Variable
        "method" @ 400..406: Variable
        "t" @ 407..408: Variable [definition]
        "baz" @ 411..414: Variable
        "CONSTANT" @ 415..423: Variable [readonly]
        "r" @ 424..425: Variable [definition]
        "baz" @ 428..431: Variable
        "prop" @ 432..436: Variable
        "q" @ 437..438: Variable [definition]
        "Baz" @ 441..444: Class
        "prop" @ 445..449: Variable
        "#);
    }

    #[test]
    fn constant_name_detection() {
        let test = SemanticTokenTest::new(
            "
class MyClass:
    UPPER_CASE = 42
    lower_case = 24
    MixedCase = 12
    A = 1

obj = MyClass()
x = obj.UPPER_CASE    # Should have readonly modifier
y = obj.lower_case    # Should not have readonly modifier
z = obj.MixedCase     # Should not have readonly modifier
w = obj.A             # Should not have readonly modifier (length == 1)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "UPPER_CASE" @ 20..30: Variable [definition, readonly]
        "42" @ 33..35: Number
        "lower_case" @ 40..50: Variable [definition]
        "24" @ 53..55: Number
        "MixedCase" @ 60..69: Variable [definition]
        "12" @ 72..74: Number
        "A" @ 79..80: Variable [definition]
        "1" @ 83..84: Number
        "obj" @ 86..89: Variable [definition]
        "MyClass" @ 92..99: Class
        "x" @ 102..103: Variable [definition]
        "obj" @ 106..109: Variable
        "UPPER_CASE" @ 110..120: Variable [readonly]
        "y" @ 156..157: Variable [definition]
        "obj" @ 160..163: Variable
        "lower_case" @ 164..174: Variable
        "z" @ 214..215: Variable [definition]
        "obj" @ 218..221: Variable
        "MixedCase" @ 222..231: Variable
        "w" @ 272..273: Variable [definition]
        "obj" @ 276..279: Variable
        "A" @ 280..281: Variable
        "#);
    }

    #[test]
    fn type_annotations() {
        let test = SemanticTokenTest::new(
            r#"
from typing import List, Optional

def function_with_annotations(param1: int, param2: str) -> Optional[List[str]]:
    pass

x: int = 42
y: Optional[str] = None
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "List" @ 20..24: Variable
        "Optional" @ 26..34: Variable
        "function_with_annotations" @ 40..65: Function [definition]
        "param1" @ 66..72: Parameter [definition]
        "int" @ 74..77: Class
        "param2" @ 79..85: Parameter [definition]
        "str" @ 87..90: Class
        "Optional" @ 95..103: Variable
        "List" @ 104..108: Variable
        "str" @ 109..112: Class
        "x" @ 126..127: Variable [definition]
        "int" @ 129..132: Class
        "42" @ 135..137: Number
        "y" @ 138..139: Variable [definition]
        "Optional" @ 141..149: Variable
        "str" @ 150..153: Class
        "None" @ 157..161: BuiltinConstant
        "#);
    }

    #[test]
    fn type_alias_values_use_type_form_highlighting() {
        let test = SemanticTokenTest::new(
            r#"
from typing import IO, TypeAlias

def takes_file(x: IO[str]) -> None: ...

type NewStyle = IO[str]
LegacyStyle: TypeAlias = IO[str]
"#,
        );

        let tokens = test.highlight_file();
        let source = ruff_db::source::source_text(&test.db, test.file);
        let io_ranges: Vec<_> = source
            .match_indices("IO")
            .skip(1)
            .map(|(offset, _)| {
                TextRange::at(
                    TextSize::from(
                        u32::try_from(offset).expect("source offset to fit into TextSize"),
                    ),
                    "IO".text_len(),
                )
            })
            .collect();

        assert_eq!(
            io_ranges.len(),
            3,
            "expected annotation and alias RHS `IO` uses"
        );

        for io_range in io_ranges {
            let token = tokens
                .iter()
                .find(|token| token.range == io_range)
                .expect("semantic token for `IO` type-form use");
            assert_eq!(token.token_type, SemanticTokenType::Class);
        }
    }

    #[test]
    fn type_alias_classified_consistently() {
        let test = SemanticTokenTest::new(
            "
from typing import TypeAlias

type NewAlias = int
OldAlias: TypeAlias = int
def f(x: NewAlias, y: OldAlias): ...

marker = TypeAlias
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "TypeAlias" @ 20..29: Variable
        "NewAlias" @ 36..44: Class [definition]
        "int" @ 47..50: Class
        "OldAlias" @ 51..59: Class [definition]
        "TypeAlias" @ 61..70: Variable
        "int" @ 73..76: Class
        "f" @ 81..82: Function [definition]
        "x" @ 83..84: Parameter [definition]
        "NewAlias" @ 86..94: Class
        "y" @ 96..97: Parameter [definition]
        "OldAlias" @ 99..107: Class
        "marker" @ 115..121: Variable [definition]
        "TypeAlias" @ 124..133: Variable
        "#);
    }

    #[test]
    fn imported_type_aliases_classified_consistently() {
        let mut test = SemanticTokenTest::new(
            "
from aliases import OldAlias
import aliases

aliases.OldAlias
",
        );
        test.db
            .write_file(
                SystemPath::new("src/aliases.py"),
                "
from typing import TypeAlias

OldAlias: TypeAlias = int | str
",
            )
            .expect("writing to the memory file system should succeed");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "aliases" @ 6..13: Namespace
        "OldAlias" @ 21..29: Class
        "aliases" @ 37..44: Namespace
        "aliases" @ 46..53: Namespace
        "OldAlias" @ 54..62: Class
        "#);
    }

    #[test]
    fn generic_class_members_in_annotations() {
        let test = SemanticTokenTest::new(
            r#"
import os
from os import PathLike

x1: os.PathLike
x2: os.PathLike[str]

y1: PathLike
y2: PathLike[str]

z1 = os.PathLike
z2 = os.PathLike[str]
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "os" @ 8..10: Namespace
        "os" @ 16..18: Namespace
        "PathLike" @ 26..34: Class
        "x1" @ 36..38: Variable [definition]
        "os" @ 40..42: Namespace
        "PathLike" @ 43..51: Class
        "x2" @ 52..54: Variable [definition]
        "os" @ 56..58: Namespace
        "PathLike" @ 59..67: Class
        "str" @ 68..71: Class
        "y1" @ 74..76: Variable [definition]
        "PathLike" @ 78..86: Class
        "y2" @ 87..89: Variable [definition]
        "PathLike" @ 91..99: Class
        "str" @ 100..103: Class
        "z1" @ 106..108: Class [definition]
        "os" @ 111..113: Namespace
        "PathLike" @ 114..122: Class
        "z2" @ 123..125: Class [definition]
        "os" @ 128..130: Namespace
        "PathLike" @ 131..139: Class
        "str" @ 140..143: Class
        "#);
    }

    #[test]
    fn generic_class_members_in_cast() {
        let test = SemanticTokenTest::new(
            r#"
import os
import typing
from os import PathLike
from typing import cast

x1 = cast(os.PathLike[str], "")
x2 = cast(PathLike[str], "")
x3 = typing.cast(os.PathLike[str], "")
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "os" @ 8..10: Namespace
        "typing" @ 18..24: Namespace
        "os" @ 30..32: Namespace
        "PathLike" @ 40..48: Class
        "typing" @ 54..60: Namespace
        "cast" @ 68..72: Function
        "x1" @ 74..76: Variable [definition]
        "cast" @ 79..83: Function
        "os" @ 84..86: Namespace
        "PathLike" @ 87..95: Class
        "str" @ 96..99: Class
        "\"\"" @ 102..104: String
        "x2" @ 106..108: Variable [definition]
        "cast" @ 111..115: Function
        "PathLike" @ 116..124: Class
        "str" @ 125..128: Class
        "\"\"" @ 131..133: String
        "x3" @ 135..137: Variable [definition]
        "typing" @ 140..146: Namespace
        "cast" @ 147..151: Method
        "os" @ 152..154: Namespace
        "PathLike" @ 155..163: Class
        "str" @ 164..167: Class
        "\"\"" @ 170..172: String
        "#);
    }

    #[test]
    fn generic_class_members_in_assert_type() {
        let test = SemanticTokenTest::new(
            r#"
import os
import typing
from os import PathLike
from typing import assert_type

x1 = assert_type("", os.PathLike[str])
x2 = assert_type("", PathLike[str])
x3 = typing.assert_type("", os.PathLike[str])
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "os" @ 8..10: Namespace
        "typing" @ 18..24: Namespace
        "os" @ 30..32: Namespace
        "PathLike" @ 40..48: Class
        "typing" @ 54..60: Namespace
        "assert_type" @ 68..79: Function
        "x1" @ 81..83: Variable [definition]
        "assert_type" @ 86..97: Function
        "\"\"" @ 98..100: String
        "os" @ 102..104: Namespace
        "PathLike" @ 105..113: Class
        "str" @ 114..117: Class
        "x2" @ 120..122: Variable [definition]
        "assert_type" @ 125..136: Function
        "\"\"" @ 137..139: String
        "PathLike" @ 141..149: Class
        "str" @ 150..153: Class
        "x3" @ 156..158: Variable [definition]
        "typing" @ 161..167: Namespace
        "assert_type" @ 168..179: Method
        "\"\"" @ 180..182: String
        "os" @ 184..186: Namespace
        "PathLike" @ 187..195: Class
        "str" @ 196..199: Class
        "#);
    }

    #[test]
    fn generic_class_members_in_type_form_keyword_arguments() {
        let test = SemanticTokenTest::new(
            r#"
import os
from os import PathLike
from typing import assert_type, cast

x1 = cast(typ=os.PathLike[str], val="")
x2 = cast(val="", typ=PathLike[str])
x3 = assert_type(type=os.PathLike[str], value="")
x4 = assert_type(value="", type=PathLike[str])
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "os" @ 8..10: Namespace
        "os" @ 16..18: Namespace
        "PathLike" @ 26..34: Class
        "typing" @ 40..46: Namespace
        "assert_type" @ 54..65: Function
        "cast" @ 67..71: Function
        "x1" @ 73..75: Variable [definition]
        "cast" @ 78..82: Function
        "typ" @ 83..86: Parameter
        "os" @ 87..89: Namespace
        "PathLike" @ 90..98: Class
        "str" @ 99..102: Class
        "val" @ 105..108: Parameter
        "\"\"" @ 109..111: String
        "x2" @ 113..115: Variable [definition]
        "cast" @ 118..122: Function
        "val" @ 123..126: Parameter
        "\"\"" @ 127..129: String
        "typ" @ 131..134: Parameter
        "PathLike" @ 135..143: Class
        "str" @ 144..147: Class
        "x3" @ 150..152: Variable [definition]
        "assert_type" @ 155..166: Function
        "type" @ 167..171: Parameter
        "os" @ 172..174: Namespace
        "PathLike" @ 175..183: Class
        "str" @ 184..187: Class
        "value" @ 190..195: Parameter
        "\"\"" @ 196..198: String
        "x4" @ 200..202: Variable [definition]
        "assert_type" @ 205..216: Function
        "value" @ 217..222: Parameter
        "\"\"" @ 223..225: String
        "type" @ 227..231: Parameter
        "PathLike" @ 232..240: Class
        "str" @ 241..244: Class
        "#);
    }

    #[test]
    fn semantic_tokens_ignore_failed_bindings_for_type_form_arguments() {
        let test = SemanticTokenTest::new(
            r#"
from typing import cast

flag = bool(input())
def g(x):
    return x

x = ""
f = cast if flag else g
f(int, x)
"#,
        );

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "cast" @ 20..24: Function
        "flag" @ 26..30: Variable [definition]
        "bool" @ 33..37: Class
        "input" @ 38..43: Function
        "g" @ 51..52: Function [definition]
        "x" @ 53..54: Parameter [definition]
        "x" @ 68..69: Parameter
        "x" @ 71..72: Variable [definition]
        "\"\"" @ 75..77: String
        "f" @ 78..79: Variable [definition]
        "cast" @ 82..86: Function
        "flag" @ 90..94: Variable
        "g" @ 100..101: Function
        "f" @ 102..103: Variable
        "int" @ 104..107: Class
        "x" @ 109..110: Variable
        "#);
    }

    #[test]
    fn function_docstring_classification() {
        let test = SemanticTokenTest::new(
            r#"
def my_function(param1: int, param2: str) -> bool:
    """Example function

    Args:
        param1: The first parameter.
        param2: The second parameter.

    Returns:
        The return value. True for success, False otherwise.

    """

    x = "hello"
    def other_func(): pass

    """unrelated string"""

    return False
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "my_function" @ 5..16: Function [definition]
        "param1" @ 17..23: Parameter [definition]
        "int" @ 25..28: Class
        "param2" @ 30..36: Parameter [definition]
        "str" @ 38..41: Class
        "bool" @ 46..50: Class
        "\"\"\"Example function\n\n    Args:\n        param1: The first parameter.\n        param2: The second parameter.\n\n    Returns:\n        The return value. True for success, False otherwise.\n\n    \"\"\"" @ 56..245: String [documentation]
        "x" @ 251..252: Variable [definition]
        "\"hello\"" @ 255..262: String
        "other_func" @ 271..281: Function [definition]
        "\"\"\"unrelated string\"\"\"" @ 295..317: String
        "False" @ 330..335: BuiltinConstant
        "#);
    }

    #[test]
    fn class_docstring_classification() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    """Example class

    What a good class wowwee
    """

    def __init__(self): pass

    """unrelated string"""

    x: str = "hello"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "\"\"\"Example class\n\n    What a good class wowwee\n    \"\"\"" @ 20..74: String [documentation]
        "__init__" @ 84..92: Method [definition]
        "self" @ 93..97: SelfParameter [definition]
        "\"\"\"unrelated string\"\"\"" @ 110..132: String
        "x" @ 138..139: Variable [definition]
        "str" @ 141..144: Class
        "\"hello\"" @ 147..154: String
        "#);
    }

    #[test]
    fn module_docstring_classification() {
        let test = SemanticTokenTest::new(
            r#"
"""Example module

What a good module wooo
"""

def my_func(): pass

"""unrelated string"""

x: str = "hello"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "\"\"\"Example module\n\nWhat a good module wooo\n\"\"\"" @ 1..47: String [documentation]
        "my_func" @ 53..60: Function [definition]
        "\"\"\"unrelated string\"\"\"" @ 70..92: String
        "x" @ 94..95: Variable [definition]
        "str" @ 97..100: Class
        "\"hello\"" @ 103..110: String
        "#);
    }

    #[test]
    fn attribute_docstring_classification() {
        let test = SemanticTokenTest::new(
            r#"
important_value: str = "wow"
"""This is the most important value

Don't trust the other guy
"""

x = "unrelated string"

other_value: int = 2
"""This is such an import value omg

Trust me
"""
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "important_value" @ 1..16: Variable [definition]
        "str" @ 18..21: Class
        "\"wow\"" @ 24..29: String
        "\"\"\"This is the most important value\n\nDon't trust the other guy\n\"\"\"" @ 30..96: String [documentation]
        "x" @ 98..99: Variable [definition]
        "\"unrelated string\"" @ 102..120: String
        "other_value" @ 122..133: Variable [definition]
        "int" @ 135..138: Class
        "2" @ 141..142: Number
        "\"\"\"This is such an import value omg\n\nTrust me\n\"\"\"" @ 143..192: String [documentation]
        "#);
    }

    #[test]
    fn attribute_docstring_classification_spill() {
        let test = SemanticTokenTest::new(
            r#"
if True:
    x = 1
"this shouldn't be a docstring but also it doesn't matter much"
"""
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "True" @ 4..8: BuiltinConstant
        "x" @ 14..15: Variable [definition]
        "1" @ 18..19: Number
        "\"this shouldn't be a docstring but also it doesn't matter much\"" @ 20..83: String [documentation]
        "\"\"\"\n" @ 84..88: String
        "#);
    }

    #[test]
    fn docstring_classification_concat() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    """wow cool docs""" """and docs"""

def my_func():
    """wow cool docs""" """and docs"""

x = 1
"""wow cool docs""" """and docs"""
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "\"\"\"wow cool docs\"\"\"" @ 20..39: String [documentation]
        "\"\"\"and docs\"\"\"" @ 40..54: String [documentation]
        "my_func" @ 60..67: Function [definition]
        "\"\"\"wow cool docs\"\"\"" @ 75..94: String [documentation]
        "\"\"\"and docs\"\"\"" @ 95..109: String [documentation]
        "x" @ 111..112: Variable [definition]
        "1" @ 115..116: Number
        "\"\"\"wow cool docs\"\"\"" @ 117..136: String [documentation]
        "\"\"\"and docs\"\"\"" @ 137..151: String [documentation]
        "#);
    }

    #[test]
    fn docstring_classification_concat_parens() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    (
        """wow cool docs"""
        """and docs"""
    )

def my_func():
    (
        """wow cool docs"""
        """and docs"""
    )

x = 1
(
    """wow cool docs"""
    """and docs"""
)
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "\"\"\"wow cool docs\"\"\"" @ 30..49: String [documentation]
        "\"\"\"and docs\"\"\"" @ 58..72: String [documentation]
        "my_func" @ 84..91: Function [definition]
        "\"\"\"wow cool docs\"\"\"" @ 109..128: String [documentation]
        "\"\"\"and docs\"\"\"" @ 137..151: String [documentation]
        "x" @ 159..160: Variable [definition]
        "1" @ 163..164: Number
        "\"\"\"wow cool docs\"\"\"" @ 171..190: String [documentation]
        "\"\"\"and docs\"\"\"" @ 195..209: String [documentation]
        "#);
    }

    #[test]
    fn docstring_classification_concat_parens_commented_nextline() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    (
        """wow cool docs"""
        # and a comment that shouldn't be included
        """and docs"""
    )

def my_func():
    (
        """wow cool docs"""
        # and a comment that shouldn't be included
        """and docs"""
    )

x = 1
(
    """wow cool docs"""
    # and a comment that shouldn't be included
    """and docs"""
)
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "\"\"\"wow cool docs\"\"\"" @ 30..49: String [documentation]
        "\"\"\"and docs\"\"\"" @ 109..123: String [documentation]
        "my_func" @ 135..142: Function [definition]
        "\"\"\"wow cool docs\"\"\"" @ 160..179: String [documentation]
        "\"\"\"and docs\"\"\"" @ 239..253: String [documentation]
        "x" @ 261..262: Variable [definition]
        "1" @ 265..266: Number
        "\"\"\"wow cool docs\"\"\"" @ 273..292: String [documentation]
        "\"\"\"and docs\"\"\"" @ 344..358: String [documentation]
        "#);
    }

    #[test]
    fn docstring_classification_concat_commented_nextline() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    """wow cool docs"""
    # and a comment that shouldn't be included
    """and docs"""

def my_func():
    """wow cool docs"""
    # and a comment that shouldn't be included
    """and docs"""

x = 1
"""wow cool docs"""
# and a comment that shouldn't be included
"""and docs"""
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "\"\"\"wow cool docs\"\"\"" @ 20..39: String [documentation]
        "\"\"\"and docs\"\"\"" @ 91..105: String
        "my_func" @ 111..118: Function [definition]
        "\"\"\"wow cool docs\"\"\"" @ 126..145: String [documentation]
        "\"\"\"and docs\"\"\"" @ 197..211: String
        "x" @ 213..214: Variable [definition]
        "1" @ 217..218: Number
        "\"\"\"wow cool docs\"\"\"" @ 219..238: String [documentation]
        "\"\"\"and docs\"\"\"" @ 282..296: String
        "#);
    }

    #[test]
    fn docstring_classification_concat_commented_sameline() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    """wow cool docs""" # and a comment
    """and docs"""      # that shouldn't be included

def my_func():
    """wow cool docs""" # and a comment
    """and docs"""      # that shouldn't be included

x = 1
"""wow cool docs""" # and a comment
"""and docs"""      # that shouldn't be included
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "\"\"\"wow cool docs\"\"\"" @ 20..39: String [documentation]
        "\"\"\"and docs\"\"\"" @ 60..74: String
        "my_func" @ 114..121: Function [definition]
        "\"\"\"wow cool docs\"\"\"" @ 129..148: String [documentation]
        "\"\"\"and docs\"\"\"" @ 169..183: String
        "x" @ 219..220: Variable [definition]
        "1" @ 223..224: Number
        "\"\"\"wow cool docs\"\"\"" @ 225..244: String [documentation]
        "\"\"\"and docs\"\"\"" @ 261..275: String
        "#);
    }

    #[test]
    fn docstring_classification_concat_slashed() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    """wow cool docs""" \
    """and docs"""

def my_func():
    """wow cool docs""" \
    """and docs"""

x = 1
"""wow cool docs""" \
"""and docs"""
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "\"\"\"wow cool docs\"\"\"" @ 20..39: String [documentation]
        "\"\"\"and docs\"\"\"" @ 46..60: String [documentation]
        "my_func" @ 66..73: Function [definition]
        "\"\"\"wow cool docs\"\"\"" @ 81..100: String [documentation]
        "\"\"\"and docs\"\"\"" @ 107..121: String [documentation]
        "x" @ 123..124: Variable [definition]
        "1" @ 127..128: Number
        "\"\"\"wow cool docs\"\"\"" @ 129..148: String [documentation]
        "\"\"\"and docs\"\"\"" @ 151..165: String [documentation]
        "#);
    }

    #[test]
    fn docstring_classification_plus() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    "wow cool docs" + "and docs"

def my_func():
    "wow cool docs" + "and docs"

x = 1
"wow cool docs" + "and docs"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "\"wow cool docs\"" @ 20..35: String
        "\"and docs\"" @ 38..48: String
        "my_func" @ 54..61: Function [definition]
        "\"wow cool docs\"" @ 69..84: String
        "\"and docs\"" @ 87..97: String
        "x" @ 99..100: Variable [definition]
        "1" @ 103..104: Number
        "\"wow cool docs\"" @ 105..120: String
        "\"and docs\"" @ 123..133: String
        "#);
    }

    #[test]
    fn class_attribute_docstring_classification() {
        let test = SemanticTokenTest::new(
            r#"
class MyClass:
    important_value: str = "wow"
    """This is the most important value

    Don't trust the other guy
    """

    x = "unrelated string"

    other_value: int = 2
    """This is such an import value omg

    Trust me
    """
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "important_value" @ 20..35: Variable [definition]
        "str" @ 37..40: Class
        "\"wow\"" @ 43..48: String
        "\"\"\"This is the most important value\n\n    Don't trust the other guy\n    \"\"\"" @ 53..127: String [documentation]
        "x" @ 133..134: Variable [definition]
        "\"unrelated string\"" @ 137..155: String
        "other_value" @ 161..172: Variable [definition]
        "int" @ 174..177: Class
        "2" @ 180..181: Number
        "\"\"\"This is such an import value omg\n\n    Trust me\n    \"\"\"" @ 186..243: String [documentation]
        "#);
    }

    #[test]
    fn debug_int_classification() {
        let test = SemanticTokenTest::new(
            "
x: int = 42
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 1..2: Variable [definition]
        "int" @ 4..7: Class
        "42" @ 10..12: Number
        "#);
    }

    #[test]
    fn debug_user_defined_type_classification() {
        let test = SemanticTokenTest::new(
            "
class MyClass:
    pass

x: MyClass = MyClass()
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyClass" @ 7..14: Class [definition]
        "x" @ 26..27: Variable [definition]
        "MyClass" @ 29..36: Class
        "MyClass" @ 39..46: Class
        "#);
    }

    #[test]
    fn type_annotation_vs_variable_classification() {
        let test = SemanticTokenTest::new(
            "
from typing import List, Optional

class MyClass:
    pass

def test_function(param: int, other: MyClass) -> Optional[List[str]]:
    # Variable assignments - should be Variable tokens
    x: int = 42
    y: MyClass = MyClass()
    z: List[str] = [\"hello\"]

    # Type annotations should be Class tokens:
    # int, MyClass, Optional, List, str
    return None
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "List" @ 20..24: Variable
        "Optional" @ 26..34: Variable
        "MyClass" @ 42..49: Class [definition]
        "test_function" @ 65..78: Function [definition]
        "param" @ 79..84: Parameter [definition]
        "int" @ 86..89: Class
        "other" @ 91..96: Parameter [definition]
        "MyClass" @ 98..105: Class
        "Optional" @ 110..118: Variable
        "List" @ 119..123: Variable
        "str" @ 124..127: Class
        "x" @ 190..191: Variable [definition]
        "int" @ 193..196: Class
        "42" @ 199..201: Number
        "y" @ 206..207: Variable [definition]
        "MyClass" @ 209..216: Class
        "MyClass" @ 219..226: Class
        "z" @ 233..234: Variable [definition]
        "List" @ 236..240: Variable
        "str" @ 241..244: Class
        "\"hello\"" @ 249..256: String
        "None" @ 357..361: BuiltinConstant
        "#);
    }

    #[test]
    fn protocol_types_in_annotations() {
        let test = SemanticTokenTest::new(
            "
from typing import Protocol

class MyProtocol(Protocol):
    def method(self) -> int: ...

def test_function(param: MyProtocol) -> None:
    pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "Protocol" @ 20..28: Variable
        "MyProtocol" @ 36..46: Class [definition]
        "Protocol" @ 47..55: Variable
        "method" @ 66..72: Method [definition]
        "self" @ 73..77: SelfParameter [definition]
        "int" @ 82..85: Class
        "test_function" @ 96..109: Function [definition]
        "param" @ 110..115: Parameter [definition]
        "MyProtocol" @ 117..127: Class
        "None" @ 132..136: BuiltinConstant
        "#);
    }

    #[test]
    fn protocol_type_annotation_vs_value_context() {
        let test = SemanticTokenTest::new(
            "
from typing import Protocol

class MyProtocol(Protocol):
    def method(self) -> int: ...

# Value context - MyProtocol is still a class literal, so should be Class
my_protocol_var = MyProtocol

# Type annotation context - should be Class
def test_function(param: MyProtocol) -> MyProtocol:
    return param
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "Protocol" @ 20..28: Variable
        "MyProtocol" @ 36..46: Class [definition]
        "Protocol" @ 47..55: Variable
        "method" @ 66..72: Method [definition]
        "self" @ 73..77: SelfParameter [definition]
        "int" @ 82..85: Class
        "my_protocol_var" @ 166..181: Class [definition]
        "MyProtocol" @ 184..194: Class
        "test_function" @ 244..257: Function [definition]
        "param" @ 258..263: Parameter [definition]
        "MyProtocol" @ 265..275: Class
        "MyProtocol" @ 280..290: Class
        "param" @ 303..308: Parameter
        "#);
    }

    #[test]
    fn type_alias_type_of() {
        let test = SemanticTokenTest::new(
            "
class Test[T]: ...

my_type_alias = Test[str]  # TODO: `my_type_alias` should be classified as a Class

def test_function(param: my_type_alias): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "Test" @ 7..11: Class [definition]
        "T" @ 12..13: TypeParameter [definition]
        "my_type_alias" @ 21..34: Class [definition]
        "Test" @ 37..41: Class
        "str" @ 42..45: Class
        "test_function" @ 109..122: Function [definition]
        "param" @ 123..128: Parameter [definition]
        "my_type_alias" @ 130..143: Class
        "#);
    }

    #[test]
    fn type_alias_to_generic_alias() {
        let test = SemanticTokenTest::new(
            "
my_type_alias = type[str]

def test_function(param: my_type_alias): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "my_type_alias" @ 1..14: Variable [definition]
        "type" @ 17..21: Class
        "str" @ 22..25: Class
        "test_function" @ 32..45: Function [definition]
        "param" @ 46..51: Parameter [definition]
        "my_type_alias" @ 53..66: Variable
        "#);
    }

    #[test]
    fn type_parameters_pep695() {
        let test = SemanticTokenTest::new(
            "
# Test Python 3.12 PEP 695 type parameter syntax

# Generic function with TypeVar
def func[T](x: T) -> T:
    return x

# Generic function with TypeVarTuple
def func_tuple[*Ts](args: tuple[*Ts]) -> tuple[*Ts]:
    return args

# Generic function with ParamSpec
def func_paramspec[**P](func: Callable[P, int]) -> Callable[P, str]:
    def wrapper(*args: P.args, **kwargs: P.kwargs) -> str:
        return str(func(*args, **kwargs))
    return wrapper

# Generic class with multiple type parameters
class Container[T, U]:
    def __init__(self, value1: T, value2: U):
        self.value1: T = value1
        self.value2: U = value2

    def get_first(self) -> T:
        return self.value1

    def get_second(self) -> U:
        return self.value2

# Generic class with bounds and defaults
class BoundedContainer[T: int, U = str]:
    def process(self, x: T, y: U) -> tuple[T, U]:
        return (x, y)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "func" @ 87..91: Function [definition]
        "T" @ 92..93: TypeParameter [definition]
        "x" @ 95..96: Parameter [definition]
        "T" @ 98..99: TypeParameter
        "T" @ 104..105: TypeParameter
        "x" @ 118..119: Parameter
        "func_tuple" @ 162..172: Function [definition]
        "Ts" @ 174..176: TypeParameter [definition]
        "args" @ 178..182: Parameter [definition]
        "tuple" @ 184..189: Class
        "Ts" @ 191..193: TypeParameter
        "tuple" @ 199..204: Class
        "Ts" @ 206..208: TypeParameter
        "args" @ 222..226: Parameter
        "func_paramspec" @ 266..280: Function [definition]
        "P" @ 283..284: TypeParameter [definition]
        "func" @ 286..290: Parameter [definition]
        "P" @ 301..302: TypeParameter
        "int" @ 304..307: Class
        "P" @ 322..323: TypeParameter
        "str" @ 325..328: Class
        "wrapper" @ 339..346: Function [definition]
        "args" @ 348..352: Parameter [definition]
        "P" @ 354..355: TypeParameter
        "args" @ 356..360: Property [readonly]
        "kwargs" @ 364..370: Parameter [definition]
        "P" @ 372..373: TypeParameter
        "kwargs" @ 374..380: Property [readonly]
        "str" @ 385..388: Class
        "str" @ 405..408: Class
        "func" @ 409..413: Parameter
        "args" @ 415..419: Parameter
        "kwargs" @ 423..429: Parameter
        "wrapper" @ 443..450: Function
        "Container" @ 504..513: Class [definition]
        "T" @ 514..515: TypeParameter [definition]
        "U" @ 517..518: TypeParameter [definition]
        "__init__" @ 529..537: Method [definition]
        "self" @ 538..542: SelfParameter [definition]
        "value1" @ 544..550: Parameter [definition]
        "T" @ 552..553: TypeParameter
        "value2" @ 555..561: Parameter [definition]
        "U" @ 563..564: TypeParameter
        "self" @ 575..579: SelfParameter
        "value1" @ 580..586: Variable
        "T" @ 588..589: TypeParameter
        "value1" @ 592..598: Parameter
        "self" @ 607..611: SelfParameter
        "value2" @ 612..618: Variable
        "U" @ 620..621: TypeParameter
        "value2" @ 624..630: Parameter
        "get_first" @ 640..649: Method [definition]
        "self" @ 650..654: SelfParameter [definition]
        "T" @ 659..660: TypeParameter
        "self" @ 677..681: SelfParameter
        "value1" @ 682..688: Variable
        "get_second" @ 698..708: Method [definition]
        "self" @ 709..713: SelfParameter [definition]
        "U" @ 718..719: TypeParameter
        "self" @ 736..740: SelfParameter
        "value2" @ 741..747: Variable
        "BoundedContainer" @ 796..812: Class [definition]
        "T" @ 813..814: TypeParameter [definition]
        "int" @ 816..819: Class
        "U" @ 821..822: TypeParameter [definition]
        "str" @ 825..828: Class
        "process" @ 839..846: Method [definition]
        "self" @ 847..851: SelfParameter [definition]
        "x" @ 853..854: Parameter [definition]
        "T" @ 856..857: TypeParameter
        "y" @ 859..860: Parameter [definition]
        "U" @ 862..863: TypeParameter
        "tuple" @ 868..873: Class
        "T" @ 874..875: TypeParameter
        "U" @ 877..878: TypeParameter
        "x" @ 897..898: Parameter
        "y" @ 900..901: Parameter
        "#);
    }

    #[test]
    fn type_parameters_usage_in_function_body() {
        let test = SemanticTokenTest::new(
            "
def generic_function[T](value: T) -> T:
    # Type parameter T should be recognized here too
    result: T = value
    temp = result  # This could potentially be T as well
    return result
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "generic_function" @ 5..21: Function [definition]
        "T" @ 22..23: TypeParameter [definition]
        "value" @ 25..30: Parameter [definition]
        "T" @ 32..33: TypeParameter
        "T" @ 38..39: TypeParameter
        "result" @ 98..104: Variable [definition]
        "T" @ 106..107: TypeParameter
        "value" @ 110..115: Parameter
        "temp" @ 120..124: Variable [definition]
        "result" @ 127..133: Variable
        "result" @ 184..190: Variable
        "#);
    }

    #[test]
    fn decorator_classification() {
        let test = SemanticTokenTest::new(
            r#"
class App:
    def route(self, path):
        pass

app = App()

@staticmethod
@property
@app.route("/path")
def my_function():
    pass

@dataclass
class MyClass:
    pass
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "App" @ 7..10: Class [definition]
        "route" @ 20..25: Method [definition]
        "self" @ 26..30: SelfParameter [definition]
        "path" @ 32..36: Parameter [definition]
        "app" @ 53..56: Variable [definition]
        "App" @ 59..62: Class
        "staticmethod" @ 67..79: Decorator
        "property" @ 81..89: Decorator
        "app" @ 91..94: Variable
        "route" @ 95..100: Method
        "\"/path\"" @ 101..108: String
        "my_function" @ 114..125: Function [definition]
        "dataclass" @ 140..149: Decorator
        "MyClass" @ 156..163: Class [definition]
        "#);
    }

    #[test]
    fn constant_variations() {
        let test = SemanticTokenTest::new(
            r#"
A = 1
AB = 1
ABC = 1
A1 = 1
AB1 = 1
ABC1 = 1
A_B = 1
A1_B = 1
A_B1 = 1
A_1 = 1
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 1..2: Variable [definition]
        "1" @ 5..6: Number
        "AB" @ 7..9: Variable [definition, readonly]
        "1" @ 12..13: Number
        "ABC" @ 14..17: Variable [definition, readonly]
        "1" @ 20..21: Number
        "A1" @ 22..24: Variable [definition, readonly]
        "1" @ 27..28: Number
        "AB1" @ 29..32: Variable [definition, readonly]
        "1" @ 35..36: Number
        "ABC1" @ 37..41: Variable [definition, readonly]
        "1" @ 44..45: Number
        "A_B" @ 46..49: Variable [definition, readonly]
        "1" @ 52..53: Number
        "A1_B" @ 54..58: Variable [definition, readonly]
        "1" @ 61..62: Number
        "A_B1" @ 63..67: Variable [definition, readonly]
        "1" @ 70..71: Number
        "A_1" @ 72..75: Variable [definition, readonly]
        "1" @ 78..79: Number
        "#);
    }

    #[test]
    fn string_escapes() {
        let test = SemanticTokenTest::new(
            r#"
"""é\n\t"""
x = "\\n\"\1234\xff\u1234\U0001F600\N{SNOWMAN}"
y = b"\x00\u1234" rb"\n"
z = r"\n" "\q\n"
"a\
b"
"#,
        );

        assert_snapshot!(test.to_snapshot(&test.highlight_file()), @r#"
        "\"\"\"é" @ 1..6: String [documentation]
        "\\n" @ 6..8: String [documentation, escapeSequence]
        "\\t" @ 8..10: String [documentation, escapeSequence]
        "\"\"\"" @ 10..13: String [documentation]
        "x" @ 14..15: Variable [definition]
        "\"" @ 18..19: String
        "\\\\" @ 19..21: String [escapeSequence]
        "n" @ 21..22: String
        "\\\"" @ 22..24: String [escapeSequence]
        "\\123" @ 24..28: String [escapeSequence]
        "4" @ 28..29: String
        "\\xff" @ 29..33: String [escapeSequence]
        "\\u1234" @ 33..39: String [escapeSequence]
        "\\U0001F600" @ 39..49: String [escapeSequence]
        "\\N{SNOWMAN}" @ 49..60: String [escapeSequence]
        "\"" @ 60..61: String
        "y" @ 62..63: Variable [definition]
        "b\"" @ 66..68: String
        "\\x00" @ 68..72: String [escapeSequence]
        "\\u1234\"" @ 72..79: String
        "rb\"\\n\"" @ 80..86: String
        "z" @ 87..88: Variable [definition]
        "r\"\\n\"" @ 91..96: String
        "\"\\q" @ 97..100: String
        "\\n" @ 100..102: String [escapeSequence]
        "\"" @ 102..103: String
        "\"a" @ 104..106: String [documentation]
        "\\\n" @ 106..108: String [documentation, escapeSequence]
        "b\"" @ 108..110: String [documentation]
        "#);
    }

    #[test]
    fn interpolated_string_escapes() {
        let test = SemanticTokenTest::new(
            r#"
x = 3
f"\n{x:\t>4}"
t"\n{x}"
rf"\n{f'\t{x}'}\n"
"#,
        );

        assert_snapshot!(test.to_snapshot(&test.highlight_file()), @r#"
        "x" @ 1..2: Variable [definition]
        "3" @ 5..6: Number
        "\\n" @ 9..11: String [escapeSequence]
        "x" @ 12..13: Variable
        "\\t" @ 14..16: String [escapeSequence]
        ">4" @ 16..18: String
        "\\n" @ 23..25: String [escapeSequence]
        "x" @ 26..27: Variable
        "\\n" @ 33..35: String
        "\\t" @ 38..40: String [escapeSequence]
        "x" @ 41..42: Variable
        "\\n" @ 45..47: String
        "#);
    }

    #[test]
    fn malformed_escapes() {
        let test = SemanticTokenTest::new(
            r#"x = "\x\n"
y = "\u1é\t\x"
z = "\N{unfinished\\n""#,
        );

        assert_snapshot!(test.to_snapshot(&test.highlight_file()), @r#"
        "x" @ 0..1: Variable [definition]
        "\"\\x" @ 4..7: String
        "\\n" @ 7..9: String [escapeSequence]
        "\"" @ 9..10: String
        "y" @ 11..12: Variable [definition]
        "\"\\u1é" @ 15..21: String
        "\\t" @ 21..23: String [escapeSequence]
        "\\x\"" @ 23..26: String
        "z" @ 27..28: Variable [definition]
        "\"\\N{unfinished" @ 31..45: String
        "\\\\" @ 45..47: String [escapeSequence]
        "n\"" @ 47..49: String
        "#);
    }

    #[test]
    fn range_inside_escape() {
        let test = SemanticTokenTest::new(r#"x = "é\u0041""#);
        let tokens = test.highlight_range(TextRange::new(10.into(), 11.into()));

        assert_snapshot!(test.to_snapshot(&tokens), @r#""\\u0041" @ 7..13: String [escapeSequence]"#);
    }

    #[test]
    fn implicitly_concatenated_strings() {
        let test = SemanticTokenTest::new(
            r#"x = "hello" "world"
y = ("multi"
     "line"
     "string")
z = 'single' "mixed" 'quotes'"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 0..1: Variable [definition]
        "\"hello\"" @ 4..11: String
        "\"world\"" @ 12..19: String
        "y" @ 20..21: Variable [definition]
        "\"multi\"" @ 25..32: String
        "\"line\"" @ 38..44: String
        "\"string\"" @ 50..58: String
        "z" @ 60..61: Variable [definition]
        "'single'" @ 64..72: String
        "\"mixed\"" @ 73..80: String
        "'quotes'" @ 81..89: String
        "#);
    }

    #[test]
    fn bytes_literals() {
        let test = SemanticTokenTest::new(
            r#"x = b"hello" b"world"
y = (b"multi"
     b"line"
     b"bytes")
z = b'single' b"mixed" b'quotes'"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 0..1: Variable [definition]
        "b\"hello\"" @ 4..12: String
        "b\"world\"" @ 13..21: String
        "y" @ 22..23: Variable [definition]
        "b\"multi\"" @ 27..35: String
        "b\"line\"" @ 41..48: String
        "b\"bytes\"" @ 54..62: String
        "z" @ 64..65: Variable [definition]
        "b'single'" @ 68..77: String
        "b\"mixed\"" @ 78..86: String
        "b'quotes'" @ 87..96: String
        "#);
    }

    #[test]
    fn mixed_string_and_bytes_literals() {
        let test = SemanticTokenTest::new(
            r#"# Test mixed string and bytes literals
string_concat = "hello" "world"
bytes_concat = b"hello" b"world"
mixed_quotes_str = 'single' "double" 'single'
mixed_quotes_bytes = b'single' b"double" b'single'
regular_string = "just a string"
regular_bytes = b"just bytes""#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "string_concat" @ 39..52: Variable [definition]
        "\"hello\"" @ 55..62: String
        "\"world\"" @ 63..70: String
        "bytes_concat" @ 71..83: Variable [definition]
        "b\"hello\"" @ 86..94: String
        "b\"world\"" @ 95..103: String
        "mixed_quotes_str" @ 104..120: Variable [definition]
        "'single'" @ 123..131: String
        "\"double\"" @ 132..140: String
        "'single'" @ 141..149: String
        "mixed_quotes_bytes" @ 150..168: Variable [definition]
        "b'single'" @ 171..180: String
        "b\"double\"" @ 181..190: String
        "b'single'" @ 191..200: String
        "regular_string" @ 201..215: Variable [definition]
        "\"just a string\"" @ 218..233: String
        "regular_bytes" @ 234..247: Variable [definition]
        "b\"just bytes\"" @ 250..263: String
        "#);
    }

    #[test]
    fn fstring_with_mixed_literals() {
        let test = SemanticTokenTest::new(
            r#"
# Test f-strings with various literal types
name = "Alice"
data = b"hello"
value = 42

# F-string with string literals, expressions, and other literals
result = f"Hello {name}! Value: {value}, Data: {data!r}"

# F-string with concatenated string and bytes literals
mixed = f"prefix" + b"suffix"

# Complex f-string with nested expressions
complex_fstring = f"User: {name.upper()}, Count: {len(data)}, Hex: {value:x}"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "name" @ 45..49: Variable [definition]
        "\"Alice\"" @ 52..59: String
        "data" @ 60..64: Variable [definition]
        "b\"hello\"" @ 67..75: String
        "value" @ 76..81: Variable [definition]
        "42" @ 84..86: Number
        "result" @ 153..159: Variable [definition]
        "Hello " @ 164..170: String
        "name" @ 171..175: Variable
        "! Value: " @ 176..185: String
        "value" @ 186..191: Variable
        ", Data: " @ 192..200: String
        "data" @ 201..205: Variable
        "mixed" @ 266..271: Variable [definition]
        "prefix" @ 276..282: String
        "b\"suffix\"" @ 286..295: String
        "complex_fstring" @ 340..355: Variable [definition]
        "User: " @ 360..366: String
        "name" @ 367..371: Variable
        "upper" @ 372..377: Method
        ", Count: " @ 380..389: String
        "len" @ 390..393: Function
        "data" @ 394..398: Variable
        ", Hex: " @ 400..407: String
        "value" @ 408..413: Variable
        "x" @ 414..415: Keyword
        "#);
    }

    #[test]
    fn template_literal_type_holes_are_types() {
        let test = SemanticTokenTest::new_by(
            r#"
def route(path: f"/{str}", version: f"v{int}") -> f"{str}-ok":
    return f"{path}-ok"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "route" @ 5..10: Function [definition]
        "path" @ 11..15: Parameter [definition]
        "/" @ 19..20: String
        "str" @ 21..24: Class
        "version" @ 28..35: Parameter [definition]
        "v" @ 39..40: String
        "int" @ 41..44: Class
        "str" @ 54..57: Class
        "-ok" @ 58..61: String
        "path" @ 78..82: Parameter
        "-ok" @ 83..86: String
        "#);
    }

    /// each clause of the spec is coloured for what it is — the `0` among them is
    /// the fill the padding is written with, not one of the counts
    #[test]
    fn fstring_format_spec_clauses() {
        let test = SemanticTokenTest::new(
            r#"
value = 42
f"{value:*^+#08_.3f}"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r##"
        "value" @ 1..6: Variable [definition]
        "42" @ 9..11: Number
        "value" @ 15..20: Variable
        "*" @ 21..22: String
        "^" @ 22..23: Keyword
        "+" @ 23..24: Keyword
        "#" @ 24..25: Keyword
        "0" @ 25..26: String
        "8" @ 26..27: Number
        "_" @ 27..28: Keyword
        ".3" @ 28..30: Number
        "f" @ 30..31: Keyword
        "##);
    }

    #[test]
    fn fstring_format_spec_around_a_nested_field() {
        let test = SemanticTokenTest::new(
            r#"
value = 42
width = 8
f"{value:>{width}.3f}"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "value" @ 1..6: Variable [definition]
        "42" @ 9..11: Number
        "width" @ 12..17: Variable [definition]
        "8" @ 20..21: Number
        "value" @ 25..30: Variable
        ">" @ 31..32: Keyword
        "width" @ 33..38: Variable
        ".3" @ 39..41: Number
        "f" @ 41..42: Keyword
        "#);
    }

    #[test]
    fn fstring_strftime_directives() {
        let test = SemanticTokenTest::new(
            r#"
import datetime
f"{datetime.date.today():%Y-%m-%d %H:%M}"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "datetime" @ 8..16: Namespace
        "datetime" @ 20..28: Namespace
        "date" @ 29..33: Class
        "today" @ 34..39: Method
        "%Y" @ 42..44: Keyword
        "-" @ 44..45: String
        "%m" @ 45..47: Keyword
        "-" @ 47..48: String
        "%d" @ 48..50: Keyword
        " " @ 50..51: String
        "%H" @ 51..53: Keyword
        ":" @ 53..54: String
        "%M" @ 54..56: Keyword
        "#);
    }

    /// the text between directives is string text, escapes included
    #[test]
    fn fstring_strftime_text_between_directives() {
        let test = SemanticTokenTest::new(
            r#"
import datetime
f"{datetime.date.today():%Y\t%m h}"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "datetime" @ 8..16: Namespace
        "datetime" @ 20..28: Namespace
        "date" @ 29..33: Class
        "today" @ 34..39: Method
        "%Y" @ 42..44: Keyword
        "\\t" @ 44..46: String [escapeSequence]
        "%m" @ 46..48: Keyword
        " h" @ 48..50: String
        "#);
    }

    #[test]
    fn fstring_spec_of_an_unknown_language_stays_a_string() {
        let test = SemanticTokenTest::new(
            r#"
class Opaque:
    def __format__(self, spec: str, /) -> str: ...

f"{Opaque():whatever}"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "Opaque" @ 7..13: Class [definition]
        "__format__" @ 23..33: Method [definition]
        "self" @ 34..38: SelfParameter [definition]
        "spec" @ 40..44: Parameter [definition]
        "str" @ 46..49: Class
        "str" @ 57..60: Class
        "Opaque" @ 70..76: Class
        "whatever" @ 79..87: String
        "#);
    }

    #[test]
    fn tstring_with_mixed_literals() {
        let test = SemanticTokenTest::new(
            r#"
# Test t-strings with various literal types
name = "Alice"
value = 42

# T-string with string literals and expressions
result = t"Hello {name}! Value: {value}"

# Complex t-string with nested expressions
complex_tstring = t"User: {name.upper()}, Count: {len(name)}"
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "name" @ 45..49: Variable [definition]
        "\"Alice\"" @ 52..59: String
        "value" @ 60..65: Variable [definition]
        "42" @ 68..70: Number
        "result" @ 120..126: Variable [definition]
        "Hello " @ 131..137: String
        "name" @ 138..142: Variable
        "! Value: " @ 143..152: String
        "value" @ 153..158: Variable
        "complex_tstring" @ 205..220: Variable [definition]
        "User: " @ 225..231: String
        "name" @ 232..236: Variable
        "upper" @ 237..242: Method
        ", Count: " @ 245..254: String
        "len" @ 255..258: Function
        "name" @ 259..263: Variable
        "#);
    }

    #[test]
    fn nonlocal_and_global_statements() {
        let test = SemanticTokenTest::new(
            r#"
x = "global_value"
y = "another_global"

def outer():
    x = "outer_value"
    z = "outer_local"

    def inner():
        nonlocal x, z  # These should be variable tokens
        global y       # This should be a variable token
        x = "modified"
        y = "modified_global"
        z = "modified_local"

        def deeper():
            nonlocal x    # Variable token
            global y, x   # Both should be variable tokens
            return x + y

        return deeper

    return inner
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 1..2: Variable [definition]
        "\"global_value\"" @ 5..19: String
        "y" @ 20..21: Variable [definition]
        "\"another_global\"" @ 24..40: String
        "outer" @ 46..51: Function [definition]
        "x" @ 59..60: Variable [definition]
        "\"outer_value\"" @ 63..76: String
        "z" @ 81..82: Variable [definition]
        "\"outer_local\"" @ 85..98: String
        "inner" @ 108..113: Function [definition]
        "x" @ 134..135: Variable
        "z" @ 137..138: Variable
        "y" @ 189..190: Variable
        "x" @ 239..240: Variable [definition]
        "\"modified\"" @ 243..253: String
        "y" @ 262..263: Variable [definition]
        "\"modified_global\"" @ 266..283: String
        "z" @ 292..293: Variable [definition]
        "\"modified_local\"" @ 296..312: String
        "deeper" @ 326..332: Function [definition]
        "x" @ 357..358: Variable
        "y" @ 398..399: Variable
        "x" @ 401..402: Variable
        "x" @ 457..458: Variable
        "y" @ 461..462: Variable
        "deeper" @ 479..485: Function
        "inner" @ 498..503: Function
        "#);
    }

    #[test]
    fn nonlocal_global_edge_cases() {
        let test = SemanticTokenTest::new(
            r#"
# Single variable statements
def test():
    global x
    nonlocal y

    # Multiple variables in one statement
    global a, b, c
    nonlocal d, e, f

    return x + y + a + b + c + d + e + f
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "test" @ 34..38: Function [definition]
        "x" @ 53..54: Variable
        "y" @ 68..69: Variable
        "a" @ 124..125: Variable
        "b" @ 127..128: Variable
        "c" @ 130..131: Variable
        "d" @ 145..146: Variable
        "e" @ 148..149: Variable
        "f" @ 151..152: Variable
        "#);
    }

    #[test]
    fn pattern_matching() {
        let test = SemanticTokenTest::new(
            r#"
def process_data(data):
    match data:
        case {"name": name, "age": age, **rest} as person:
            print(f"Person {name}, age {age}, extra: {rest}")
            return person
        case [first, *remaining] as sequence:
            print(f"First: {first}, remaining: {remaining}")
            return sequence
        case value as fallback:
            print(f"Fallback: {fallback}")
            return fallback
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "process_data" @ 5..17: Function [definition]
        "data" @ 18..22: Parameter [definition]
        "data" @ 35..39: Parameter
        "\"name\"" @ 55..61: String
        "name" @ 63..67: Variable
        "\"age\"" @ 69..74: String
        "age" @ 76..79: Variable
        "rest" @ 83..87: Variable
        "person" @ 92..98: Variable
        "print" @ 112..117: Function
        "Person " @ 120..127: String
        "name" @ 128..132: Variable
        ", age " @ 133..139: String
        "age" @ 140..143: Variable
        ", extra: " @ 144..153: String
        "rest" @ 154..158: Variable
        "person" @ 181..187: Variable
        "first" @ 202..207: Variable
        "remaining" @ 210..219: Variable
        "sequence" @ 224..232: Variable
        "print" @ 246..251: Function
        "First: " @ 254..261: String
        "first" @ 262..267: Variable
        ", remaining: " @ 268..281: String
        "remaining" @ 282..291: Variable
        "sequence" @ 314..322: Variable
        "value" @ 336..341: Variable
        "fallback" @ 345..353: Variable
        "print" @ 367..372: Function
        "Fallback: " @ 375..385: String
        "fallback" @ 386..394: Variable
        "fallback" @ 417..425: Variable
        "#);
    }

    #[test]
    fn exception_handlers() {
        let test = SemanticTokenTest::new(
            r#"
try:
    x = 1 / 0
except ValueError as ve:
    print(ve)
except (TypeError, RuntimeError) as re:
    print(re)
except Exception as e:
    print(e)
finally:
    pass
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 10..11: Variable [definition]
        "1" @ 14..15: Number
        "0" @ 18..19: Number
        "ValueError" @ 27..37: Class
        "ve" @ 41..43: Variable [definition]
        "print" @ 49..54: Function
        "ve" @ 55..57: Variable
        "TypeError" @ 67..76: Class
        "RuntimeError" @ 78..90: Class
        "re" @ 95..97: Variable [definition]
        "print" @ 103..108: Function
        "re" @ 109..111: Variable
        "Exception" @ 120..129: Class
        "e" @ 133..134: Variable [definition]
        "print" @ 140..145: Function
        "e" @ 146..147: Variable
        "#);
    }

    #[test]
    fn self_attribute_expression() {
        let test = SemanticTokenTest::new(
            r#"
from typing import Self


class C:
    def __init__(self: Self):
        self.annotated: int = 1
        self.non_annotated = 1
        self.x.test()
        self.x()
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "Self" @ 20..24: Variable
        "C" @ 33..34: Class [definition]
        "__init__" @ 44..52: Method [definition]
        "self" @ 53..57: SelfParameter [definition]
        "Self" @ 59..63: Variable
        "self" @ 74..78: SelfParameter
        "annotated" @ 79..88: Variable
        "int" @ 90..93: Class
        "1" @ 96..97: Number
        "self" @ 106..110: SelfParameter
        "non_annotated" @ 111..124: Variable
        "1" @ 127..128: Number
        "self" @ 137..141: SelfParameter
        "self" @ 159..163: SelfParameter
        "#);
    }

    /// A parameter, and a name a function binds, are marked as living in the function;
    /// a module global is not, even where a function reads it, and neither is a class
    /// attribute.
    #[test]
    fn function_scope_marks_parameters_and_locals() {
        let test = SemanticTokenTest::new(
            r#"
limit = 10

class Box:
    size = 1

def clamp(value: int) -> int:
    result = min(value, limit)
    return result
"#,
        );

        let tokens = test.highlight_file();

        assert_eq!(
            test.function_scoped_names(&tokens),
            ["value@48", "result@72", "value@85", "result@110"]
        );
    }

    /// a `def` or a class nested in a function binds a local, so its name is marked where
    /// it is declared as well as where it is used; a module's are not
    #[test]
    fn function_scope_marks_nested_definitions() {
        let test = SemanticTokenTest::new(
            r#"
def outer():
    def inner():
        pass

    class Local:
        pass

    return inner, Local
"#,
        );

        let tokens = test.highlight_file();

        assert_eq!(
            test.function_scoped_names(&tokens),
            ["inner@22", "Local@55", "inner@87", "Local@94"]
        );
    }

    /// a function is a method where it is defined in a class body, not where it is used:
    /// `field` called in a dataclass's body is the function `dataclasses` defines
    #[test]
    fn a_function_used_in_a_class_body_is_a_function() {
        let test = SemanticTokenTest::new(
            r#"
from dataclasses import dataclass, field

@dataclass
class P:
    x: list[int] = field(default_factory=list)

    def m(self) -> None: ...

    alias = m
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "dataclasses" @ 6..17: Namespace
        "dataclass" @ 25..34: Function
        "field" @ 36..41: Function
        "dataclass" @ 44..53: Decorator
        "P" @ 60..61: Class [definition]
        "x" @ 67..68: Variable [definition]
        "list" @ 70..74: Class
        "int" @ 75..78: Class
        "field" @ 82..87: Function
        "default_factory" @ 88..103: Parameter
        "list" @ 104..108: Class
        "m" @ 119..120: Method [definition]
        "self" @ 121..125: SelfParameter [definition]
        "None" @ 130..134: BuiltinConstant
        "alias" @ 145..150: Variable [definition]
        "m" @ 153..154: Method
        "#);
    }

    /// A lambda's parameters and a comprehension's variables are the lambda's and the
    /// comprehension's own, wherever they are written.
    #[test]
    fn function_scope_marks_lambda_parameters_and_comprehension_variables() {
        let test = SemanticTokenTest::new(
            r#"
double = lambda n: n * 2
squares = [k * k for k in range(3)]
"#,
        );

        let tokens = test.highlight_file();

        assert_eq!(
            test.function_scoped_names(&tokens),
            ["n@17", "n@20", "k@37", "k@41", "k@47"]
        );
    }

    /// The names a statement binds without an expression of its own — an `except ...
    /// as` and a pattern's capture — are local where the statement is in a function and
    /// global where it is not.
    #[test]
    fn function_scope_follows_where_a_handler_or_pattern_binds() {
        let test = SemanticTokenTest::new(
            r#"
try:
    pass
except ValueError as outer:
    pass

def f(subject: object):
    try:
        pass
    except ValueError as inner:
        pass
    match subject:
        case [first, *rest]:
            pass
"#,
        );

        let tokens = test.highlight_file();

        assert_eq!(
            test.function_scoped_names(&tokens),
            [
                "subject@59",
                "inner@124",
                "subject@154",
                "first@177",
                "rest@185"
            ]
        );
    }

    /// An assignment expression in a comprehension binds in the scope around the
    /// comprehension (PEP 572), which at the top of a module is the module's. A
    /// `nonlocal` name is the enclosing function's, and a `global` one is not a local.
    #[test]
    fn function_scope_follows_assignment_expressions_global_and_nonlocal() {
        let test = SemanticTokenTest::new(
            r#"
total = 0
found = [last := x for x in range(3)]

def outer():
    count = 0
    def inner():
        nonlocal count
        global total
        count = total
        total = count
        count = total
"#,
        );

        let tokens = test.highlight_file();

        assert_eq!(
            test.function_scoped_names(&tokens),
            [
                "x@28",
                "x@34",
                "count@67",
                "inner@85",
                "count@111",
                "count@146",
                "count@176",
                "count@190",
            ]
        );
    }

    /// a name the `builtins` module defines is the language's own; one a module the program
    /// imports is not, even one from the standard library
    #[test]
    fn default_library_marks_builtins() {
        let test = SemanticTokenTest::new(
            r#"
import os

def count(items: list[str]) -> int:
    print(os.sep)
    return len(items)
"#,
        );

        let tokens = test.highlight_file();

        assert_eq!(
            test.names_with(&tokens, SemanticTokenModifier::DEFAULT_LIBRARY),
            ["list@29", "str@34", "int@43", "print@52", "len@77"]
        );
    }

    /// every token of a type expression is marked: an annotation, a type alias's value, and an
    /// argument the checker reads as a type. a default value is not one
    #[test]
    fn annotation_marks_type_expressions() {
        let test = SemanticTokenTest::new(
            r#"
from typing import cast

def scale(value: float = 1.0) -> list[float]:
    total: float = cast(float, value)
    return [total]
"#,
        );

        let tokens = test.highlight_file();

        assert_eq!(
            test.names_with(&tokens, SemanticTokenModifier::ANNOTATION),
            ["float@43", "list@59", "float@64", "float@83", "float@96"]
        );
    }

    /// a dunder is marked where it is defined and where it is read; a name that only starts with
    /// underscores is not one
    #[test]
    fn dunder_marks_dunder_names() {
        let test = SemanticTokenTest::new(
            r#"
class Box:
    def __init__(self) -> None:
        self.__size = 0

print(__name__)
"#,
        );

        let tokens = test.highlight_file();

        assert_eq!(
            test.names_with(&tokens, SemanticTokenModifier::DUNDER),
            ["__init__@20", "__name__@75"]
        );
    }

    /// the name a keyword argument is passed by is a `parameter` token marked
    /// `keywordArgument`, whichever argument it is among, including one the checker reads as a
    /// type
    #[test]
    fn keyword_argument_names() {
        let test = SemanticTokenTest::new(
            r#"
from typing import TypeVar

def f(*args, scale=1, **kwargs): ...

f(1, scale=2, extra=3)
T = TypeVar("T", bound=int)
"#,
        );

        let tokens = test.highlight_file();
        let source = ruff_db::source::source_text(&test.db, test.file);

        assert_eq!(
            tokens
                .iter()
                .filter(|token| token
                    .modifiers
                    .contains(SemanticTokenModifier::KEYWORD_ARGUMENT))
                .map(|token| format!(
                    "{}@{} {:?}",
                    &source[token.range()],
                    u32::from(token.start()),
                    token.token_type
                ))
                .collect::<Vec<_>>(),
            [
                "scale@72 Parameter",
                "extra@81 Parameter",
                "bound@107 Parameter"
            ]
        );
    }

    #[test]
    fn augmented_assignment() {
        let test = SemanticTokenTest::new(
            r#"
x = 0
x += 1
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "x" @ 1..2: Variable [definition]
        "0" @ 5..6: Number
        "x" @ 7..8: Variable
        "1" @ 12..13: Number
        "#);
    }

    #[test]
    fn type_alias() {
        let test = SemanticTokenTest::new("type MyList[T] = list[T]");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "MyList" @ 5..11: Class [definition]
        "T" @ 12..13: TypeParameter [definition]
        "list" @ 17..21: Class
        "T" @ 22..23: TypeParameter
        "#);
    }

    #[test]
    fn for_stmt() {
        let test = SemanticTokenTest::new(
            r#"
for item in []:
    print(item)
else:
    print(0)
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "item" @ 5..9: Variable [definition]
        "print" @ 21..26: Function
        "item" @ 27..31: Variable
        "print" @ 43..48: Function
        "0" @ 49..50: Number
        "#);
    }

    #[test]
    fn with_stmt() {
        let test = SemanticTokenTest::new(
            r#"
with open("file.txt") as f:
    f.read()
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "open" @ 6..10: Function
        "\"file.txt\"" @ 11..21: String
        "f" @ 26..27: Variable [definition]
        "f" @ 33..34: Variable
        "read" @ 35..39: Method
        "#);
    }

    #[test]
    fn comprehensions() {
        let test = SemanticTokenTest::new(
            r#"
list_comp = [x for x in range(10) if x % 2 == 0]
set_comp = {x for x in range(10)}
dict_comp = {k: v for k, v in zip(["a", "b"], [1, 2])}
generator = (x for x in range(10))
"#,
        );

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "list_comp" @ 1..10: Variable [definition]
        "x" @ 14..15: Variable
        "x" @ 20..21: Variable [definition]
        "range" @ 25..30: Class
        "10" @ 31..33: Number
        "x" @ 38..39: Variable
        "2" @ 42..43: Number
        "0" @ 47..48: Number
        "set_comp" @ 50..58: Variable [definition]
        "x" @ 62..63: Variable
        "x" @ 68..69: Variable [definition]
        "range" @ 73..78: Class
        "10" @ 79..81: Number
        "dict_comp" @ 84..93: Variable [definition]
        "k" @ 97..98: Variable
        "v" @ 100..101: Variable
        "k" @ 106..107: Variable [definition]
        "v" @ 109..110: Variable [definition]
        "zip" @ 114..117: Class
        "\"a\"" @ 119..122: String
        "\"b\"" @ 124..127: String
        "1" @ 131..132: Number
        "2" @ 134..135: Number
        "generator" @ 139..148: Variable [definition]
        "x" @ 152..153: Variable
        "x" @ 158..159: Variable [definition]
        "range" @ 163..168: Class
        "10" @ 169..171: Number
        "#);
    }

    /// Regression test for <https://github.com/astral-sh/ty/issues/1406>
    #[test]
    fn invalid_kwargs() {
        let test = SemanticTokenTest::new(
            r#"
def foo(self, **key, value=10):
    return
"#,
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "foo" @ 5..8: Function [definition]
        "self" @ 9..13: Parameter [definition]
        "key" @ 17..20: Parameter [definition]
        "value" @ 22..27: Parameter [definition]
        "10" @ 28..30: Number
        "#);
    }

    #[test]
    fn import_as() {
        let test = SemanticTokenTest::new(
            r#"
            import pathlib as path
            from pathlib import Path
            "#,
        );

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "pathlib" @ 8..15: Namespace
        "path" @ 19..23: Namespace
        "pathlib" @ 29..36: Namespace
        "Path" @ 44..48: Class
        "#);
    }

    #[test]
    fn import_from_as() {
        // Test that both the imported name and its alias get highlighted
        // See: https://github.com/astral-sh/ty/issues/2547
        let test = SemanticTokenTest::new(
            r#"
from pathlib import Path as P
from collections.abc import Set as AbstractSet
"#,
        );

        let tokens = test.highlight_file();
        // Both the imported name and the alias should get the same highlighting
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "pathlib" @ 6..13: Namespace
        "Path" @ 21..25: Class
        "P" @ 29..30: Class
        "collections" @ 36..47: Namespace
        "abc" @ 48..51: Namespace
        "Set" @ 59..62: Class
        "AbstractSet" @ 66..77: Class
        "#);
    }

    #[test]
    fn unresolved_names_do_not_receive_semantic_tokens() {
        let test = SemanticTokenTest::new(
            r#"
def f():
    missing()
"#,
        );

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @r#""f" @ 5..6: Function [definition]"#);
    }

    #[test]
    fn private_builtin_helpers_do_not_receive_semantic_tokens() {
        // Private helpers excluded from implicit builtin lookup must remain unresolved for IDE
        // highlighting instead of receiving tokens from their typeshed definitions.
        let test = SemanticTokenTest::new("_T_co\n_P\n");

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @"");
    }

    #[test]
    fn unresolved_attributes_do_not_receive_semantic_tokens() {
        let test = SemanticTokenTest::new(
            r#"
class C: ...

def f(c: C):
    c.missing()
"#,
        );

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "C" @ 7..8: Class [definition]
        "f" @ 19..20: Function [definition]
        "c" @ 21..22: Parameter [definition]
        "C" @ 24..25: Class
        "c" @ 32..33: Parameter
        "#);
    }

    #[test]
    fn unresolved_imported_names_do_not_receive_semantic_tokens() {
        let test = SemanticTokenTest::new(
            r#"
from pathlib import Missing as Alias
"#,
        );

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @r#""pathlib" @ 6..13: Namespace"#);
    }

    #[test]
    fn semantic_tokens_static_resource_import() {
        // the path is a string, not a dotted module name: highlighting it as a
        // namespace would both miscolour it and land the tokens a byte early,
        // since the name's range covers the quotes and its text does not
        let test = SemanticTokenTest::new_by(
            "
import \"data/config.yaml\" as config

print(config)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "\"data/config.yaml\"" @ 8..26: String
        "config" @ 30..36: Variable
        "print" @ 38..43: Function
        "#);
    }

    #[test]
    fn semantic_tokens_trailing_lambda_callee() {
        // the block's callee rides on a synthetic decorator, but it is written
        // as an ordinary call — highlighting it as a decorator would colour it
        // unlike the same name anywhere else
        let test = SemanticTokenTest::new_by(
            "
class C:
    def m(self, fn: () -> None): ...

def f(fn: () -> None): ...

f:
    print(\"hi\")

C().m:
    print(\"hi\")

a = f:
    print(\"hi\")
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "C" @ 7..8: Class [definition]
        "m" @ 18..19: Method [definition]
        "self" @ 20..24: SelfParameter [definition]
        "fn" @ 26..28: Parameter [definition]
        "None" @ 36..40: BuiltinConstant
        "f" @ 52..53: Function [definition]
        "fn" @ 54..56: Parameter [definition]
        "None" @ 64..68: BuiltinConstant
        "f" @ 76..77: Function
        "print" @ 83..88: Function
        "\"hi\"" @ 89..93: String
        "C" @ 96..97: Class
        "m" @ 100..101: Method
        "print" @ 107..112: Function
        "\"hi\"" @ 113..117: String
        "a" @ 120..121: Variable [definition]
        "f" @ 124..125: Function
        "print" @ 131..136: Function
        "\"hi\"" @ 137..141: String
        "#);
    }

    #[test]
    fn semantic_tokens_init_shorthand() {
        let test = SemanticTokenTest::new_by(
            "
class A:
    init(a: int)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "init" @ 14..18: Keyword
        "a" @ 19..20: Parameter [definition]
        "int" @ 22..25: Class
        "#);
    }

    #[test]
    fn semantic_tokens_init_shorthand_with_a_modifier() {
        let test = SemanticTokenTest::new_by(
            "
class A:
    private init(a: int)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "private" @ 14..21: Keyword
        "init" @ 22..26: Keyword
        "a" @ 27..28: Parameter [definition]
        "int" @ 30..33: Class
        "#);
    }

    #[test]
    fn semantic_tokens_init_let_parameter() {
        // a `let` parameter is promoted to a `self.a` assignment synthesised
        // into the body; the synthetic nodes carry the parameter's ranges and
        // must not produce a second, overlapping set of tokens
        let test = SemanticTokenTest::new_by(
            "
class A:
    init(self, let a: int)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "init" @ 14..18: Keyword
        "self" @ 19..23: SelfParameter [definition]
        "a" @ 29..30: Parameter [definition]
        "int" @ 32..35: Class
        "#);
    }

    #[test]
    fn semantic_tokens_soft_keyword_parameter_after_a_modifier() {
        // a soft keyword after a parameter's modifiers is the parameter's name
        let test = SemanticTokenTest::new_by(
            "
class A:
    init(let cast: int, var match: int)

def f(local type: int, once lazy: int): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "init" @ 14..18: Keyword
        "cast" @ 23..27: Parameter [definition]
        "int" @ 29..32: Class
        "match" @ 38..43: Parameter [definition]
        "int" @ 45..48: Class
        "f" @ 55..56: Function [definition]
        "local" @ 57..62: Keyword
        "type" @ 63..67: Parameter [definition]
        "int" @ 69..72: Class
        "once" @ 74..78: Keyword
        "lazy" @ 79..83: Parameter [definition]
        "int" @ 85..88: Class
        "#);
    }

    #[test]
    fn semantic_tokens_callable_type_context_parameter() {
        // `context` on a callable type's parameter is a keyword, as on a `def`'s,
        // while a type named `context` stays a type
        let test = SemanticTokenTest::new_by(
            "
class context: ...

f: (int, context once body: () -> None, context level: str) -> None
g: (context) -> None
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "context" @ 7..14: Class [definition]
        "f" @ 21..22: Variable [definition]
        "int" @ 25..28: Class
        "context" @ 30..37: Keyword
        "once" @ 38..42: Keyword
        "body" @ 43..47: Parameter [definition]
        "None" @ 55..59: BuiltinConstant
        "context" @ 61..68: Keyword
        "level" @ 69..74: Parameter [definition]
        "str" @ 76..79: Class
        "None" @ 84..88: BuiltinConstant
        "g" @ 89..90: Variable [definition]
        "context" @ 93..100: Class
        "None" @ 105..109: BuiltinConstant
        "#);
    }

    #[test]
    fn semantic_tokens_parameter_list_modifiers() {
        // a parameter list given as a type argument or a type parameter's default keeps
        // its modifiers, which are keywords as on a callable type's parameters
        let test = SemanticTokenTest::new_by(
            "
class W[P: (*: *, **: *) = (str, context level: str)]: ...

x: W[(local f: int, once g: int)]
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "W" @ 7..8: Class [definition]
        "P" @ 9..10: TypeParameter [definition]
        "str" @ 29..32: Class
        "context" @ 34..41: Keyword
        "str" @ 49..52: Class
        "x" @ 61..62: Variable [definition]
        "W" @ 64..65: Class
        "local" @ 67..72: Keyword
        "int" @ 76..79: Class
        "once" @ 81..85: Keyword
        "int" @ 89..92: Class
        "#);
    }

    #[test]
    fn semantic_tokens_soft_keyword_after_a_callable_type_modifier() {
        // a soft keyword after a callable-type parameter's modifier is the type it
        // borrows, while `local cast int` stays a cast of `local`
        let test = SemanticTokenTest::new_by(
            "
def f(make: (local type[int], once str) -> None): ...

local = 1
x = (local cast int)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 5..6: Function [definition]
        "make" @ 7..11: Parameter [definition]
        "local" @ 14..19: Keyword
        "type" @ 20..24: Class
        "int" @ 25..28: Class
        "once" @ 31..35: Keyword
        "str" @ 36..39: Class
        "None" @ 44..48: BuiltinConstant
        "local" @ 56..61: Variable [definition]
        "1" @ 64..65: Number
        "x" @ 66..67: Variable [definition]
        "local" @ 71..76: Variable
        "cast" @ 77..81: Keyword
        "int" @ 82..85: Class
        "#);
    }

    #[test]
    fn semantic_tokens_soft_keyword_after_a_declaration_keyword() {
        // a soft keyword after `protocol`, `newtype` or `enum class` is the name the
        // declaration introduces
        let test = SemanticTokenTest::new_by(
            "
protocol match:
    x: int

newtype lazy = int

enum class case:
    case A
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "protocol" @ 1..9: Keyword
        "match" @ 10..15: Class [definition]
        "x" @ 21..22: Variable [definition]
        "int" @ 24..27: Class
        "newtype" @ 29..36: Keyword
        "lazy" @ 37..41: Variable [definition]
        "int" @ 44..47: Class
        "enum class" @ 49..59: Keyword
        "case" @ 60..64: Class [definition]
        "case" @ 70..74: Keyword
        "A" @ 75..76: Class [definition]
        "#);
    }

    #[test]
    fn semantic_tokens_super_keyword() {
        let test = SemanticTokenTest::new_by(
            "
class B:
    def foo(self): ...

class A(B):
    def foo(self):
        super.foo
        super[B].foo
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "B" @ 7..8: Class [definition]
        "foo" @ 18..21: Method [definition]
        "self" @ 22..26: SelfParameter [definition]
        "A" @ 40..41: Class [definition]
        "B" @ 42..43: Class
        "foo" @ 54..57: Method [definition]
        "self" @ 58..62: SelfParameter [definition]
        "super" @ 73..78: Keyword
        "foo" @ 79..82: Method
        "super" @ 91..96: Keyword
        "B" @ 97..98: Class
        "foo" @ 100..103: Method
        "#);
    }

    #[test]
    fn semantic_tokens_super_shadowed_is_not_a_keyword() {
        // `super` bound as a parameter is a reference, not the keyword — only a
        // *load* of an unbound `super` lowers through the keyword
        let test = SemanticTokenTest::new_by(
            "
class A:
    def foo(self, super: int):
        self.super
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "foo" @ 18..21: Method [definition]
        "self" @ 22..26: SelfParameter [definition]
        "super" @ 28..33: Parameter [definition]
        "int" @ 35..38: Class
        "self" @ 49..53: SelfParameter
        "#);
    }

    /// a forwarded parameter pack is a starred reference to the type parameter, not an
    /// attribute of it
    #[test]
    fn semantic_tokens_forwarded_parameter_pack() {
        let test =
            SemanticTokenTest::new_by("def f[P: (*: *, **: *)](*args: *P, **kwargs: **P): ...\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 4..5: Function [definition]
        "P" @ 6..7: TypeParameter [definition]
        "args" @ 25..29: Parameter [definition]
        "P" @ 32..33: TypeParameter
        "kwargs" @ 37..43: Parameter [definition]
        "P" @ 47..48: TypeParameter
        "#);
    }

    /// the anonymous spelling of the same thing has no name under its star, so
    /// the star itself is not coloured as a parameter
    #[test]
    fn semantic_tokens_anonymous_forwarded_pack() {
        let test = SemanticTokenTest::new_by("def f[*Ts](fn: (*: *Ts) -> None): ...\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 4..5: Function [definition]
        "Ts" @ 7..9: TypeParameter [definition]
        "fn" @ 11..13: Parameter [definition]
        "Ts" @ 20..22: TypeParameter
        "None" @ 27..31: BuiltinConstant
        "#);
    }

    #[test]
    fn semantic_tokens_type_mapping_keyword() {
        let test = SemanticTokenTest::new_by("def f[T in (int, str)](): ...\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 4..5: Function [definition]
        "T" @ 6..7: TypeParameter [definition]
        "in" @ 8..10: Keyword
        "int" @ 12..15: Class
        "str" @ 17..20: Class
        "#);
    }

    #[test]
    fn semantic_tokens_decorator_modifier() {
        let test = SemanticTokenTest::new_by("decorator def foo(fn: object): ...\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "decorator" @ 0..9: Keyword
        "foo" @ 14..17: Function [definition]
        "fn" @ 18..20: Parameter [definition]
        "object" @ 22..28: Class
        "#);
    }

    #[test]
    fn semantic_tokens_modifier_keywords() {
        // every modifier keyword reaches the visitor as a synthetic decorator,
        // so they all highlight as keywords without being enumerated
        let test = SemanticTokenTest::new_by(
            "
final class A:
    static def foo(): ...

abstract class B:
    abstract def bar(self): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "final" @ 1..6: Keyword
        "A" @ 13..14: Class [definition]
        "static" @ 20..26: Keyword
        "foo" @ 31..34: Method [definition]
        "abstract" @ 43..51: Keyword
        "B" @ 58..59: Class [definition]
        "abstract" @ 65..73: Keyword
        "bar" @ 78..81: Method [definition]
        "self" @ 82..86: SelfParameter [definition]
        "#);
    }

    #[test]
    fn semantic_tokens_enum_case_keywords() {
        // `enum class` highlights through its wide `enum_def` marker; each `case`
        // line highlights through the keyword range carried on its first
        // variant's marker (a second variant on the same line shares it and
        // emits no `case` token)
        let test = SemanticTokenTest::new_by(
            "
enum class Color:
    case Red, Green
    case Circle(radius: int)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "enum class" @ 1..11: Keyword
        "Color" @ 12..17: Class [definition]
        "case" @ 23..27: Keyword
        "Red" @ 28..31: Class [definition]
        "Green" @ 33..38: Class [definition]
        "case" @ 43..47: Keyword
        "Circle" @ 48..54: Class [definition]
        "radius" @ 55..61: Variable [definition]
        "int" @ 63..66: Class
        "#);
    }

    #[test]
    fn semantic_tokens_build_stamps() {
        // `build` highlights through its `build_def` marker like any other
        // keyword the parser models as a synthetic decorator. the class name the
        // parser synthesizes spans nothing, so it contributes no second token
        // over the same text
        let test = SemanticTokenTest::new_by(
            "
build:
    GIT_SHA: str
    GIT_DIRTY: bool
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "build" @ 1..6: Keyword
        "GIT_SHA" @ 12..19: Variable [definition, readonly]
        "str" @ 21..24: Class
        "GIT_DIRTY" @ 29..38: Variable [definition, readonly]
        "bool" @ 40..44: Class
        "#);
    }

    #[test]
    fn semantic_tokens_conformance_extension() {
        // the `extension` keyword highlights through its `extension_def` marker,
        // and the conformance list rides in the class's argument list — so its
        // interfaces highlight as the classes they name
        let test = SemanticTokenTest::new_by(
            "
protocol Show:
    def show(self) -> str

extension str(Show):
    override def show(self) -> str:
        return self
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "protocol" @ 1..9: Keyword
        "Show" @ 10..14: Class [definition]
        "show" @ 24..28: Method [definition]
        "self" @ 29..33: SelfParameter [definition]
        "str" @ 38..41: Class
        "extension" @ 43..52: Keyword
        "str" @ 53..56: Class [definition]
        "Show" @ 57..61: Class
        "override" @ 68..76: Keyword
        "show" @ 81..85: Method [definition]
        "self" @ 86..90: SelfParameter [definition]
        "str" @ 95..98: Class
        "self" @ 115..119: SelfParameter
        "#);
    }

    #[test]
    fn semantic_tokens_implements_declaration() {
        // `implements` and the `for` of its clause are stored as a call to a
        // synthetic marker, so neither has a node to highlight from — and the
        // marker itself must not be highlighted as the name it is not
        let test = SemanticTokenTest::new_by(
            "
protocol Show:
    def show(self) -> str

implements Show

implements Show for \".*\", \"!.base\"
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "protocol" @ 1..9: Keyword
        "Show" @ 10..14: Class [definition]
        "show" @ 24..28: Method [definition]
        "self" @ 29..33: SelfParameter [definition]
        "str" @ 38..41: Class
        "implements" @ 43..53: Keyword
        "Show" @ 54..58: Class
        "implements" @ 60..70: Keyword
        "Show" @ 71..75: Class
        "for" @ 76..79: Keyword
        "\".*\"" @ 80..84: String
        "\"!.base\"" @ 86..94: String
        "#);
    }

    #[test]
    fn semantic_tokens_dynamic_keyword() {
        let test = SemanticTokenTest::new_by(
            "
a: dynamic
b: list[dynamic]
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "a" @ 1..2: Variable [definition]
        "dynamic" @ 4..11: Keyword
        "b" @ 12..13: Variable [definition]
        "list" @ 15..19: Class
        "dynamic" @ 20..27: Keyword
        "#);
    }

    #[test]
    fn semantic_tokens_type_hole_of_a_call() {
        let test = SemanticTokenTest::new_by(
            "
dict[str, _]({\"a\": 1})
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "dict" @ 1..5: Class
        "str" @ 6..9: Class
        "_" @ 11..12: Keyword
        "\"a\"" @ 15..18: String
        "1" @ 20..21: Number
        "#);
    }

    #[test]
    fn semantic_tokens_type_holes_and_runs() {
        let test = SemanticTokenTest::new_by(
            "
a: dict[str, _] = {}
b: tuple[int, *=str]
c: (*: *dynamic) -> int
_ = 1
print(_)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "a" @ 1..2: Variable [definition]
        "dict" @ 4..8: Class
        "str" @ 9..12: Class
        "_" @ 14..15: Keyword
        "b" @ 22..23: Variable [definition]
        "tuple" @ 25..30: Class
        "int" @ 31..34: Class
        "str" @ 38..41: Class
        "c" @ 43..44: Variable [definition]
        "dynamic" @ 51..58: Keyword
        "int" @ 63..66: Class
        "_" @ 67..68: Variable [definition]
        "1" @ 71..72: Number
        "print" @ 73..78: Function
        "_" @ 79..80: Variable
        "#);
    }

    #[test]
    fn semantic_tokens_dynamic_only_in_type_form() {
        // `dynamic` denotes the dynamic type only in a type expression; in value
        // position it is an ordinary (here unresolved) identifier
        let test = SemanticTokenTest::new_by(
            "
a: dynamic
print(dynamic)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "a" @ 1..2: Variable [definition]
        "dynamic" @ 4..11: Keyword
        "print" @ 12..17: Function
        "#);
    }

    #[test]
    fn semantic_tokens_dynamic_shadowed_is_not_a_keyword() {
        // a binding named `dynamic` keeps its own identity, mirroring the
        // lowering, which leaves a shadowed `dynamic` annotation alone
        let test = SemanticTokenTest::new_by(
            "
dynamic = int
a: dynamic
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "dynamic" @ 1..8: Class [definition]
        "int" @ 11..14: Class
        "a" @ 15..16: Variable [definition]
        "dynamic" @ 18..25: Class
        "#);
    }

    #[test]
    fn semantic_tokens_sentinel_keyword() {
        let test = SemanticTokenTest::new_by("sentinel A\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "sentinel" @ 0..8: Keyword
        "A" @ 9..10: Variable [definition]
        "#);
    }

    #[test]
    fn semantic_tokens_export_import_keyword() {
        let test = SemanticTokenTest::new_by(
            "
from a export b
from . export c
from x import y
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "a" @ 6..7: Namespace
        "export" @ 8..14: Keyword
        "export" @ 24..30: Keyword
        "x" @ 38..39: Namespace
        "#);
    }

    #[test]
    fn semantic_tokens_eager_import_keyword() {
        let test = SemanticTokenTest::new_by("eager import a\neager from eager import b\n");

        assert_snapshot!(test.to_snapshot(&test.highlight_file()), @r#"
        "eager" @ 0..5: Keyword
        "a" @ 13..14: Namespace
        "eager" @ 15..20: Keyword
        "eager" @ 26..31: Namespace
        "#);
    }

    /// a module literally named `export` is a namespace, not the keyword
    #[test]
    fn semantic_tokens_module_named_export() {
        let test = SemanticTokenTest::new_by("from export export b\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "export" @ 5..11: Namespace
        "export" @ 12..18: Keyword
        "#);
    }

    #[test]
    fn semantic_tokens_if_let_keyword() {
        // the `let` of a pattern-matching clause is a keyword; the pattern and
        // subject keep their ordinary highlighting
        let test = SemanticTokenTest::new_by(
            "
v: int | str = 1
if let int(n) := v:
    pass
elif let str(s) := v:
    pass
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "v" @ 1..2: Variable [definition]
        "int" @ 4..7: Class
        "str" @ 10..13: Class
        "1" @ 16..17: Number
        "let" @ 21..24: Keyword
        "int" @ 25..28: Class
        "n" @ 29..30: Variable
        "v" @ 35..36: Variable
        "let" @ 52..55: Keyword
        "str" @ 56..59: Class
        "s" @ 60..61: Variable
        "v" @ 66..67: Variable
        "#);
    }

    #[test]
    fn semantic_tokens_raises_keyword() {
        // `raises` is highlighted on its own — not the parentheses that may wrap
        // the declared exception set, which is itself a type form
        let test = SemanticTokenTest::new_by(
            "
def f() raises TypeError: ...

def g() -> int raises TypeError | ValueError: ...

def h() -> int raises (
    TypeError
): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 5..6: Function [definition]
        "raises" @ 9..15: Keyword
        "TypeError" @ 16..25: Class
        "g" @ 36..37: Function [definition]
        "int" @ 43..46: Class
        "raises" @ 47..53: Keyword
        "TypeError" @ 54..63: Class
        "ValueError" @ 66..76: Class
        "h" @ 87..88: Function [definition]
        "int" @ 94..97: Class
        "raises" @ 98..104: Keyword
        "TypeError" @ 111..120: Class
        "#);
    }

    #[test]
    fn semantic_tokens_callable_raises_keyword() {
        let test = SemanticTokenTest::new_by(
            "
def f(callback: (int) -> str raises (ValueError | KeyError)): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 5..6: Function [definition]
        "callback" @ 7..15: Parameter [definition]
        "int" @ 18..21: Class
        "str" @ 26..29: Class
        "raises" @ 30..36: Keyword
        "ValueError" @ 38..48: Class
        "KeyError" @ 51..59: Class
        "#);
    }

    #[test]
    fn semantic_tokens_predicate_else_names_the_parameter_on_both_sides() {
        let test = SemanticTokenTest::new_by(
            "
def f(value: object) -> value is OSError else value is not FileNotFoundError: ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 5..6: Function [definition]
        "value" @ 7..12: Parameter [definition]
        "object" @ 14..20: Class
        "value" @ 25..30: Parameter
        "OSError" @ 34..41: Class
        "value" @ 47..52: Parameter
        "FileNotFoundError" @ 60..77: Class
        "#);
    }

    #[test]
    fn semantic_tokens_context_keyword() {
        // `context` declarations highlight through the annotation-marker rule;
        // the parameter modifier is carried by `is_context` and highlighted
        // from the span ahead of the parameter name
        let test = SemanticTokenTest::new_by(
            "
context s = \"x\"
context let t = \"y\"

def f(a: int, context b: str): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "context" @ 1..8: Keyword
        "s" @ 9..10: Variable [definition]
        "\"x\"" @ 13..16: String
        "context let" @ 17..28: Keyword
        "t" @ 29..30: Variable [definition]
        "\"y\"" @ 33..36: String
        "f" @ 42..43: Function [definition]
        "a" @ 44..45: Parameter [definition]
        "int" @ 47..50: Class
        "context" @ 52..59: Keyword
        "b" @ 60..61: Parameter [definition]
        "str" @ 63..66: Class
        "#);
    }

    #[test]
    fn semantic_tokens_lifetime_modifier_keywords() {
        // `local` / `once` carry no AST field, on a parameter or on a
        // callable-type parameter; both are recovered from the source ahead of
        // what they modify. a parameter or callable field *named* `local` is not
        // a modifier and keeps its own classification
        let test = SemanticTokenTest::new_by(
            "
def f(once fn: (local int) -> None):
    fn(1)

def g(local a: int, once local b: str, local): ...

def h(fn: int.(local str, once int) -> None): ...

def i(fn: (local: int) -> None, g: (int, once bool) -> None): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 5..6: Function [definition]
        "once" @ 7..11: Keyword
        "fn" @ 12..14: Parameter [definition]
        "local" @ 17..22: Keyword
        "int" @ 23..26: Class
        "None" @ 31..35: BuiltinConstant
        "fn" @ 42..44: Parameter
        "1" @ 45..46: Number
        "g" @ 53..54: Function [definition]
        "local" @ 55..60: Keyword
        "a" @ 61..62: Parameter [definition]
        "int" @ 64..67: Class
        "once" @ 69..73: Keyword
        "local" @ 74..79: Keyword
        "b" @ 80..81: Parameter [definition]
        "str" @ 83..86: Class
        "local" @ 88..93: Parameter [definition]
        "h" @ 105..106: Function [definition]
        "fn" @ 107..109: Parameter [definition]
        "int" @ 111..114: Class
        "local" @ 116..121: Keyword
        "str" @ 122..125: Class
        "once" @ 127..131: Keyword
        "int" @ 132..135: Class
        "None" @ 140..144: BuiltinConstant
        "i" @ 156..157: Function [definition]
        "fn" @ 158..160: Parameter [definition]
        "local" @ 163..168: Parameter [definition]
        "int" @ 170..173: Class
        "None" @ 178..182: BuiltinConstant
        "g" @ 184..185: Parameter [definition]
        "int" @ 188..191: Class
        "once" @ 193..197: Keyword
        "bool" @ 198..202: Class
        "None" @ 207..211: BuiltinConstant
        "#);
    }

    #[test]
    fn semantic_tokens_lifetime_modifiers_in_protocol_method() {
        // an inline protocol's method signature is an `ExprCallableType` too, so
        // its parameters' modifiers highlight through the same rule — and a
        // parameter *named* `local` still does not
        let test = SemanticTokenTest::new_by(
            "def f(x: protocol(def m(self, local a: int, local: str) -> None)): ...\n",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 4..5: Function [definition]
        "x" @ 6..7: Parameter [definition]
        "protocol" @ 9..17: Keyword
        "m" @ 22..23: Method [definition]
        "self" @ 24..28: SelfParameter [definition]
        "local" @ 30..35: Keyword
        "a" @ 36..37: Parameter [definition]
        "int" @ 39..42: Class
        "local" @ 44..49: Parameter [definition]
        "str" @ 51..54: Class
        "None" @ 59..63: BuiltinConstant
        "#);
    }

    #[test]
    fn semantic_tokens_context_and_lifetime_modifiers() {
        // `context` and the lifetime modifiers stack on one parameter, each
        // highlighted as its own keyword
        let test = SemanticTokenTest::new_by("def f(context once fn: () -> None): ...\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 4..5: Function [definition]
        "context" @ 6..13: Keyword
        "once" @ 14..18: Keyword
        "fn" @ 19..21: Parameter [definition]
        "None" @ 29..33: BuiltinConstant
        "#);
    }

    #[test]
    fn semantic_tokens_asserts_return_keyword() {
        // an `asserts` return annotation records only the flag, so the keyword is
        // recovered from between the signature and the asserted places; the `is`
        // predicate form has no keyword of its own. each place classifies as the
        // parameter it names, which the annotation's own scope cannot resolve
        let test = SemanticTokenTest::new_by(
            "
def f(a: object) -> asserts a: ...

def g(a: object) -> asserts not a: ...

def h(a: object) -> a is int: ...

def i(a: object, b: object) -> asserts a is int and b: ...

def j(a: object) -> asserts a is not int: ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 5..6: Function [definition]
        "a" @ 7..8: Parameter [definition]
        "object" @ 10..16: Class
        "asserts" @ 21..28: Keyword
        "a" @ 29..30: Parameter
        "g" @ 41..42: Function [definition]
        "a" @ 43..44: Parameter [definition]
        "object" @ 46..52: Class
        "asserts" @ 57..64: Keyword
        "a" @ 69..70: Parameter
        "h" @ 81..82: Function [definition]
        "a" @ 83..84: Parameter [definition]
        "object" @ 86..92: Class
        "a" @ 97..98: Parameter
        "int" @ 102..105: Class
        "i" @ 116..117: Function [definition]
        "a" @ 118..119: Parameter [definition]
        "object" @ 121..127: Class
        "b" @ 129..130: Parameter [definition]
        "object" @ 132..138: Class
        "asserts" @ 143..150: Keyword
        "a" @ 151..152: Parameter
        "int" @ 156..159: Class
        "b" @ 164..165: Parameter
        "j" @ 176..177: Function [definition]
        "a" @ 178..179: Parameter [definition]
        "object" @ 181..187: Class
        "asserts" @ 192..199: Keyword
        "a" @ 200..201: Parameter
        "int" @ 209..212: Class
        "#);
    }

    #[test]
    fn semantic_tokens_asserts_return_attribute_place() {
        // a place may be an attribute chain rooted at a parameter — the root
        // classifies as the receiver it is; the segments below it are ordinary
        // attribute classification, which has no type to work from here
        let test = SemanticTokenTest::new_by(
            "
class A:
    data: object

    def f(self) -> asserts self.data is int: ...

def g(a: A) -> asserts a.data is int: ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "data" @ 14..18: Variable [definition]
        "object" @ 20..26: Class
        "f" @ 36..37: Method [definition]
        "self" @ 38..42: SelfParameter [definition]
        "asserts" @ 47..54: Keyword
        "self" @ 55..59: SelfParameter
        "int" @ 68..71: Class
        "g" @ 82..83: Function [definition]
        "a" @ 84..85: Parameter [definition]
        "A" @ 87..88: Class
        "asserts" @ 93..100: Keyword
        "a" @ 101..102: Parameter
        "int" @ 111..114: Class
        "#);
    }

    #[test]
    fn semantic_tokens_property_accessors() {
        // a property construct is parsed into a getter, a backing declaration and
        // a setter, all ranged back onto the one construct, so the members are not
        // in source order and several of their nodes are synthetic
        let test = SemanticTokenTest::new_by(
            "
class A:
    var x: int
        field = 10
        get():
            print(field)
            return 10
        set(value):
            print(value)
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "var" @ 14..17: Keyword
        "x" @ 18..19: Property [definition]
        "int" @ 21..24: Class
        "field" @ 33..38: Keyword
        "10" @ 41..43: Number
        "get" @ 52..55: Keyword
        "print" @ 71..76: Function
        "field" @ 77..82: Keyword
        "10" @ 103..105: Number
        "set" @ 114..117: Keyword
        "value" @ 118..123: Parameter [definition]
        "print" @ 138..143: Function
        "value" @ 144..149: Parameter
        "#);
    }

    #[test]
    fn semantic_tokens_property_accessor_variants() {
        // the head's initialiser is stored by the backing declaration, an
        // expression accessor has no block, `late field` carries its own type, and
        // the modifier prefix is one keyword token like every other declaration
        let test = SemanticTokenTest::new_by(
            "
class B:
    var count: int = 0
        field
        get() = field * 2
        set(v):
            field = v

class C(B):
    final override var name: str
        late field: str
        get():
            return field

    static let total: int
        get():
            return 1
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "B" @ 7..8: Class [definition]
        "var" @ 14..17: Keyword
        "count" @ 18..23: Property [definition]
        "int" @ 25..28: Class
        "0" @ 31..32: Number
        "field" @ 41..46: Keyword
        "get" @ 55..58: Keyword
        "field" @ 63..68: Keyword
        "2" @ 71..72: Number
        "set" @ 81..84: Keyword
        "v" @ 85..86: Parameter [definition]
        "field" @ 101..106: Keyword
        "v" @ 109..110: Parameter
        "C" @ 118..119: Class [definition]
        "B" @ 120..121: Class
        "final override var" @ 128..146: Keyword
        "name" @ 147..151: Property [definition]
        "str" @ 153..156: Class
        "late" @ 165..169: Keyword
        "field" @ 170..175: Keyword
        "str" @ 177..180: Class
        "get" @ 189..192: Keyword
        "field" @ 215..220: Keyword
        "static let" @ 226..236: Keyword
        "total" @ 237..242: Property [definition]
        "int" @ 244..247: Class
        "get" @ 256..259: Keyword
        "1" @ 282..283: Number
        "#);
    }

    #[test]
    fn semantic_tokens_variance_keywords() {
        // variance is written ahead of a type parameter and, at a use site, as a
        // marker standing in for the argument it qualifies
        let test = SemanticTokenTest::new_by(
            "
class Source[out T]: ...

class Both[in out T]: ...

def read(data: list[out int], sink: Both[in str]) -> None: ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "Source" @ 7..13: Class [definition]
        "out" @ 14..17: Keyword
        "T" @ 18..19: TypeParameter [definition]
        "Both" @ 33..37: Class [definition]
        "in" @ 38..40: Keyword
        "out" @ 41..44: Keyword
        "T" @ 45..46: TypeParameter [definition]
        "read" @ 58..62: Function [definition]
        "data" @ 63..67: Parameter [definition]
        "list" @ 69..73: Class
        "out" @ 74..77: Keyword
        "int" @ 78..81: Class
        "sink" @ 84..88: Parameter [definition]
        "Both" @ 90..94: Class
        "in" @ 95..97: Keyword
        "str" @ 98..101: Class
        "None" @ 107..111: BuiltinConstant
        "#);
    }

    #[test]
    fn semantic_tokens_some_parameter() {
        // `some` is consumed by the parser: the annotation it prefixes is repointed at the
        // synthesized hole, so the keyword survives only in the source between the parameter's
        // name and the bound
        let test = SemanticTokenTest::new_by(
            "
def echo(s: some str) -> s: ...

def several(a: some int, b: some str) -> a: ...

def plain(s: str) -> str: ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "echo" @ 5..9: Function [definition]
        "s" @ 10..11: Parameter [definition]
        "some" @ 13..17: Keyword
        "str" @ 18..21: Class
        "s" @ 26..27: TypeParameter
        "several" @ 38..45: Function [definition]
        "a" @ 46..47: Parameter [definition]
        "some" @ 49..53: Keyword
        "int" @ 54..57: Class
        "b" @ 59..60: Parameter [definition]
        "some" @ 62..66: Keyword
        "str" @ 67..70: Class
        "a" @ 75..76: TypeParameter
        "plain" @ 87..92: Function [definition]
        "s" @ 93..94: Parameter [definition]
        "str" @ 96..99: Class
        "str" @ 104..107: Class
        "#);
    }

    #[test]
    fn semantic_tokens_match_type() {
        // a match type's `match` and `case` sit in an expression position, where nothing
        // outside basedpython spells a keyword, and its case bodies are type expressions
        let test = SemanticTokenTest::new_by(
            "
type NDTuple[T, *Shape: int] = match *Shape:
    case ():
        T
    case (Dim, *Rest):
        (NDTuple[T, *Rest],) * Dim

type Plain[T] = list[T]
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "NDTuple" @ 6..13: Class [definition]
        "T" @ 14..15: TypeParameter [definition]
        "Shape" @ 18..23: TypeParameter [definition]
        "int" @ 25..28: Class
        "match" @ 32..37: Keyword
        "Shape" @ 39..44: TypeParameter
        "case" @ 50..54: Keyword
        "T" @ 67..68: TypeParameter
        "case" @ 73..77: Keyword
        "Dim" @ 79..82: TypeParameter [definition]
        "Rest" @ 85..89: TypeParameter [definition]
        "NDTuple" @ 101..108: Class
        "T" @ 109..110: TypeParameter
        "Rest" @ 113..117: TypeParameter
        "Dim" @ 123..126: TypeParameter
        "Plain" @ 133..138: Class [definition]
        "T" @ 139..140: TypeParameter [definition]
        "list" @ 144..148: Class
        "T" @ 149..150: TypeParameter
        "#);
    }

    #[test]
    fn semantic_tokens_reified_type_param() {
        // `reified` is consumed by the parser like the variance keywords, and
        // stacks ahead of them; it modifies a pack the same way it modifies a
        // plain type parameter
        let test = SemanticTokenTest::new_by(
            "
def plain[reified T]() -> None: ...

def variadic[reified *Ts]() -> None: ...

def pack[reified **Kwargs]() -> None: ...

def both[reified in out T]() -> None: ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "plain" @ 5..10: Function [definition]
        "reified" @ 11..18: Keyword
        "T" @ 19..20: TypeParameter [definition]
        "None" @ 27..31: BuiltinConstant
        "variadic" @ 42..50: Function [definition]
        "reified" @ 51..58: Keyword
        "Ts" @ 60..62: TypeParameter [definition]
        "None" @ 69..73: BuiltinConstant
        "pack" @ 84..88: Function [definition]
        "reified" @ 89..96: Keyword
        "Kwargs" @ 99..105: TypeParameter [definition]
        "None" @ 112..116: BuiltinConstant
        "both" @ 127..131: Function [definition]
        "reified" @ 132..139: Keyword
        "in" @ 140..142: Keyword
        "out" @ 143..146: Keyword
        "T" @ 147..148: TypeParameter [definition]
        "None" @ 155..159: BuiltinConstant
        "#);
    }

    #[test]
    fn semantic_tokens_generic_callable_type() {
        // a generic callable type declares its type parameters as a function's list does, and
        // each read of one inside the callable is the parameter it binds
        let test = SemanticTokenTest::new_by("f: [T: int](t: T) -> list[T]\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 0..1: Variable [definition]
        "T" @ 4..5: TypeParameter [definition]
        "int" @ 7..10: Class
        "t" @ 12..13: Parameter [definition]
        "T" @ 15..16: TypeParameter
        "list" @ 21..25: Class
        "T" @ 26..27: TypeParameter
        "#);
    }

    #[test]
    fn semantic_tokens_private_type_alias() {
        // the modifier is recorded by `is_private` alone; `type` is python's own
        // soft keyword and stays lexical
        let test = SemanticTokenTest::new_by("private type Alias = int\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "private" @ 0..7: Keyword
        "Alias" @ 13..18: Class [definition]
        "int" @ 21..24: Class
        "#);
    }

    #[test]
    fn semantic_tokens_public_type_alias() {
        let test = SemanticTokenTest::new_by("public private type Alias = int\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "public" @ 0..6: Keyword
        "private" @ 7..14: Keyword
        "Alias" @ 20..25: Class [definition]
        "int" @ 28..31: Class
        "#);
    }

    #[test]
    fn semantic_tokens_inline_protocol_members() {
        // an inline protocol labels its members rather than binding them, so
        // nothing resolves them; a method's parameters are labels too
        let test = SemanticTokenTest::new_by(
            "def f(x: protocol(a: int; def m(self, count: str) -> None)) -> None: ...\n",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 4..5: Function [definition]
        "x" @ 6..7: Parameter [definition]
        "protocol" @ 9..17: Keyword
        "a" @ 18..19: Variable [definition]
        "int" @ 21..24: Class
        "m" @ 30..31: Method [definition]
        "self" @ 32..36: SelfParameter [definition]
        "count" @ 38..43: Parameter [definition]
        "str" @ 45..48: Class
        "None" @ 53..57: BuiltinConstant
        "None" @ 63..67: BuiltinConstant
        "#);
    }

    #[test]
    fn semantic_tokens_inline_protocol_let_member() {
        let test = SemanticTokenTest::new_by("def f(x: protocol(let a: int; b: str)): ...\n");

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 4..5: Function [definition]
        "x" @ 6..7: Parameter [definition]
        "protocol" @ 9..17: Keyword
        "let" @ 18..21: Keyword
        "a" @ 22..23: Variable [definition]
        "int" @ 25..28: Class
        "b" @ 30..31: Variable [definition]
        "str" @ 33..36: Class
        "#);
    }

    #[test]
    fn semantic_tokens_postfix_await() {
        // `x.await` trails the keyword rather than introducing it
        let test = SemanticTokenTest::new_by(
            "
async def f() -> int: ...

async def g() -> int:
    return f().await
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 11..12: Function [definition, async]
        "int" @ 18..21: Class
        "g" @ 38..39: Function [definition, async]
        "int" @ 45..48: Class
        "f" @ 61..62: Function
        "await" @ 65..70: Keyword
        "#);
    }

    #[test]
    fn semantic_tokens_tuple_member_index() {
        // `pair.0` lexes its index as a float, so the attribute's identifier covers
        // the dot; only the digits are the member, and they are an index
        let test = SemanticTokenTest::new_by(
            "
pair = (1, 2)
first = pair.0
second = pair.10
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "pair" @ 1..5: Variable [definition]
        "1" @ 9..10: Number
        "2" @ 12..13: Number
        "first" @ 15..20: Variable [definition]
        "pair" @ 23..27: Variable
        "0" @ 28..29: Number
        "second" @ 30..36: Variable [definition]
        "pair" @ 39..43: Variable
        "10" @ 44..46: Number
        "#);
    }

    #[test]
    fn semantic_tokens_declaration_keywords() {
        // `sentinel` is one of a family of declaration keywords the parser models
        // as an annotation marker; they all highlight through the same rule
        let test = SemanticTokenTest::new_by(
            "
let a = 5
let b: int = 5
newtype Foo = int
final c: str = \"x\"
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "let" @ 1..4: Keyword
        "a" @ 5..6: Variable [definition]
        "5" @ 9..10: Number
        "let" @ 11..14: Keyword
        "b" @ 15..16: Variable [definition]
        "int" @ 18..21: Class
        "5" @ 24..25: Number
        "newtype" @ 26..33: Keyword
        "Foo" @ 34..37: Variable [definition]
        "int" @ 40..43: Class
        "final" @ 44..49: Keyword
        "c" @ 50..51: Variable [definition]
        "str" @ 53..56: Class
        "\"x\"" @ 59..62: String
        "#);
    }

    #[test]
    fn semantic_tokens_final_type_form_in_an_annotation() {
        // `final` written in the annotation is a type form, not a declaration
        // keyword ahead of the target, and is highlighted where it is written
        let test = SemanticTokenTest::new_by(
            "
class A:
    x: final float = 2.0
    y: list[final float] = []
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "x" @ 14..15: Variable [definition]
        "final" @ 17..22: Keyword
        "float" @ 23..28: Class
        "2.0" @ 31..34: Number
        "y" @ 39..40: Variable [definition]
        "list" @ 42..46: Class
        "final" @ 47..52: Keyword
        "float" @ 53..58: Class
        "#);
    }

    #[test]
    fn semantic_tokens_class_variable_keywords() {
        // `class var x: T` / `class let x: T` declare through the same marker,
        // whose range spans the whole keyword prefix — the `class` included
        let test = SemanticTokenTest::new_by(
            "
class A:
    class count = 0
    class var total: int = 0
    class let ORIGIN: int = 0
    class let limit = 0
    class var seen = 0
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "class" @ 14..19: Keyword
        "count" @ 20..25: Variable [definition]
        "0" @ 28..29: Number
        "class var" @ 34..43: Keyword
        "total" @ 44..49: Variable [definition]
        "int" @ 51..54: Class
        "0" @ 57..58: Number
        "class let" @ 63..72: Keyword
        "ORIGIN" @ 73..79: Variable [definition, readonly]
        "int" @ 81..84: Class
        "0" @ 87..88: Number
        "class let" @ 93..102: Keyword
        "limit" @ 103..108: Variable [definition]
        "0" @ 111..112: Number
        "class var" @ 117..126: Keyword
        "seen" @ 127..131: Variable [definition]
        "0" @ 134..135: Number
        "#);
    }

    #[test]
    fn semantic_tokens_loop_escape_statement_expression() {
        // `break` and `continue` stand where a value is expected, and highlight
        // as the keywords they are
        let test = SemanticTokenTest::new_by(
            "
def f(rows: list[int]) -> None:
    for row in rows:
        one = row ?? continue
        two = row ?? break
",
        );

        let tokens = test.highlight_file();

        // the escapes are hard keywords, which the editor's own grammar colours;
        // what matters here is that standing in a value position does not make
        // the visitor read one as a name
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "f" @ 5..6: Function [definition]
        "rows" @ 7..11: Parameter [definition]
        "list" @ 13..17: Class
        "int" @ 18..21: Class
        "None" @ 27..31: BuiltinConstant
        "row" @ 41..44: Variable [definition]
        "rows" @ 48..52: Parameter
        "one" @ 62..65: Variable [definition]
        "row" @ 68..71: Variable
        "two" @ 92..95: Variable [definition]
        "row" @ 98..101: Variable
        "#);
    }

    #[test]
    fn semantic_tokens_var_keyword() {
        // `var` declares through the modifier markers — untyped through the bare
        // one, typed through the subscripted one — so both forms highlight
        let test = SemanticTokenTest::new_by(
            "
var a = 5
var b: int = 5
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "var" @ 1..4: Keyword
        "a" @ 5..6: Variable [definition]
        "5" @ 9..10: Number
        "var" @ 11..14: Keyword
        "b" @ 15..16: Variable [definition]
        "int" @ 18..21: Class
        "5" @ 24..25: Number
        "#);
    }

    #[test]
    fn semantic_tokens_visibility_keywords() {
        // `protected` reaches the visitor the same way every other modifier does
        // — as a synthetic decorator on a `def`, and as the annotation marker on
        // a declaration
        let test = SemanticTokenTest::new_by(
            "
class A:
    protected step: int = 2
    protected def helper(self): ...
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "A" @ 7..8: Class [definition]
        "protected" @ 14..23: Keyword
        "step" @ 24..28: Variable [definition]
        "int" @ 30..33: Class
        "2" @ 36..37: Number
        "protected" @ 42..51: Keyword
        "helper" @ 56..62: Method [definition]
        "self" @ 63..67: SelfParameter [definition]
        "#);
    }

    #[test]
    fn semantic_tokens_modifier_annotation_keywords() {
        // the modifiers that carry no type meaning still declare a type, and it
        // is highlighted like any other annotation
        let test = SemanticTokenTest::new_by(
            "
override x: int = 1
abstract y: str
private override z: bytes = b\"\"
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "override" @ 1..9: Keyword
        "x" @ 10..11: Variable [definition]
        "int" @ 13..16: Class
        "1" @ 19..20: Number
        "abstract" @ 21..29: Keyword
        "y" @ 30..31: Variable [definition]
        "str" @ 33..36: Class
        "private override" @ 37..53: Keyword
        "z" @ 54..55: Variable [definition]
        "bytes" @ 57..62: Class
        "b\"\"" @ 65..68: String
        "#);
    }

    #[test]
    fn semantic_tokens_typeof_keyword() {
        let test = SemanticTokenTest::new_by(
            "
b: int = 1
a: typeof b
c: typeof b.real
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "b" @ 1..2: Variable [definition]
        "int" @ 4..7: Class
        "1" @ 10..11: Number
        "a" @ 12..13: Variable [definition]
        "typeof" @ 15..21: Keyword
        "b" @ 22..23: Variable
        "c" @ 24..25: Variable [definition]
        "typeof" @ 27..33: Keyword
        "b" @ 34..35: Variable
        "real" @ 36..40: Variable
        "#);
    }

    #[test]
    fn semantic_tokens_keywords_are_plain_python_in_py_files() {
        // the keyword sugar that reuses ordinary identifiers has no meaning in a
        // `.py` file, and must keep resolving as plain Python there
        let test = SemanticTokenTest::new(
            "
a: dynamic
class A:
    def foo(self):
        super.foo
",
        );

        let tokens = test.highlight_file();

        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "a" @ 1..2: Variable [definition]
        "A" @ 18..19: Class [definition]
        "foo" @ 29..32: Method [definition]
        "self" @ 33..37: SelfParameter [definition]
        "super" @ 48..53: Class
        "#);
    }

    /// A `let` parameter makes `init(...)` synthesize a `self.<name> = <name>`
    /// body statement anchored back on the parameter's own text. The parameter
    /// walk already covers that text, so the synthesized statement must not be
    /// visited again — tokens have to come out in file order.
    #[test]
    fn init_let_parameter_keeps_file_order() {
        let test = SemanticTokenTest::new_by(
            r#"
class B:
    init(self, let a: int = 1)

    let x: int = 1

class C(B):
    override x: int = 2
"#,
        );

        let tokens = test.highlight_file();
        assert!(
            tokens.iter().is_sorted_by_key(SemanticToken::start),
            "tokens must be sorted: {tokens:?}"
        );
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "B" @ 7..8: Class [definition]
        "init" @ 14..18: Keyword
        "self" @ 19..23: SelfParameter [definition]
        "a" @ 29..30: Parameter [definition]
        "int" @ 32..35: Class
        "1" @ 38..39: Number
        "let" @ 46..49: Keyword
        "x" @ 50..51: Variable [definition]
        "int" @ 53..56: Class
        "1" @ 59..60: Number
        "C" @ 68..69: Class [definition]
        "B" @ 70..71: Class
        "override" @ 78..86: Keyword
        "x" @ 87..88: Variable [definition]
        "int" @ 90..93: Class
        "2" @ 96..97: Number
        "#);
    }

    /// The infix `cast` keyword is lowered to a synthesized `cast(<type>, <value>)` call whose
    /// `func` is an `ExprName` sitting on the keyword's own range. It must be reported as a
    /// keyword, not resolved as if it were a reference to `typing.cast`.
    ///
    /// `cast!` and `cast?` are two tokens each, and the suffix need not be adjacent — the keyword
    /// span has to reach it either way, or the suffix goes unhighlighted.
    #[test]
    fn infix_cast_keyword() {
        let test = SemanticTokenTest::new_by(
            r#"
a = 1 cast int
b = 1 cast? int
c = 1 cast ? int
d = 1 cast! int
e = 1 cast ! int
"#,
        );

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "a" @ 1..2: Variable [definition]
        "1" @ 5..6: Number
        "cast" @ 7..11: Keyword
        "int" @ 12..15: Class
        "b" @ 16..17: Variable [definition]
        "1" @ 20..21: Number
        "cast?" @ 22..27: Keyword
        "int" @ 28..31: Class
        "c" @ 32..33: Variable [definition]
        "1" @ 36..37: Number
        "cast ?" @ 38..44: Keyword
        "int" @ 45..48: Class
        "d" @ 49..50: Variable [definition]
        "1" @ 53..54: Number
        "cast!" @ 55..60: Keyword
        "int" @ 61..64: Class
        "e" @ 65..66: Variable [definition]
        "1" @ 69..70: Number
        "cast !" @ 71..77: Keyword
        "int" @ 78..81: Class
        "#);
    }

    /// A real `typing.cast(...)` call is *not* the keyword form (it has no `cast_kind`) and must keep
    /// resolving as a function reference.
    #[test]
    fn cast_call_is_not_the_keyword() {
        let test = SemanticTokenTest::new_by(
            r#"
from typing import cast

x = cast(int, "")
"#,
        );

        let tokens = test.highlight_file();
        assert_snapshot!(test.to_snapshot(&tokens), @r#"
        "typing" @ 6..12: Namespace
        "cast" @ 20..24: Function
        "x" @ 26..27: Variable [definition]
        "cast" @ 30..34: Function
        "int" @ 35..38: Class
        "\"\"" @ 40..42: String
        "#);
    }

    struct SemanticTokenTest {
        db: ty_project::TestDb,
        file: File,
    }

    impl SemanticTokenTest {
        fn new(source: &str) -> Self {
            Self::with_path(source, "src/main.py")
        }

        /// A basedpython file. `is_basedpython` is derived from the `.by` extension.
        fn new_by(source: &str) -> Self {
            Self::with_path(source, "src/main.by")
        }

        fn with_path(source: &str, path: &str) -> Self {
            let mut db =
                ty_project::TestDb::new(ProjectMetadata::new("test", SystemPathBuf::from("/")));

            let path = SystemPath::new(path);
            db.write_file(path, ruff_python_trivia::textwrap::dedent(source))
                .expect("Write to memory file system to always succeed");

            let file = system_path_to_file(&db, path).expect("newly written file to existing");

            Self { db, file }
        }

        /// Get semantic tokens for the entire file, as a client that injects
        /// the languages a file names gets them
        fn highlight_file(&self) -> SemanticTokens {
            self.highlight(None, Fragments::Injected)
        }

        /// Get semantic tokens for the entire file, as a client that does not
        /// inject gets them
        fn highlight_file_without_injection(&self) -> SemanticTokens {
            self.highlight(None, Fragments::Strings)
        }

        /// Get semantic tokens for a specific range in the file
        fn highlight_range(&self, range: TextRange) -> SemanticTokens {
            self.highlight(Some(range), Fragments::Injected)
        }

        fn highlight(&self, range: Option<TextRange>, fragments: Fragments) -> SemanticTokens {
            semantic_tokens(
                &self.db,
                ProgramFile::new(
                    &self.db,
                    self.file,
                    self.db.program_environment().program(&self.db),
                ),
                range,
                fragments,
            )
        }

        /// The tokens marked `functionScope`, each as its text and start offset.
        fn function_scoped_names(&self, tokens: &SemanticTokens) -> Vec<String> {
            self.names_with(tokens, SemanticTokenModifier::FUNCTION_SCOPE)
        }

        /// the tokens marked with `modifier`, each as its text and start offset
        fn names_with(
            &self,
            tokens: &SemanticTokens,
            modifier: SemanticTokenModifier,
        ) -> Vec<String> {
            let source = ruff_db::source::source_text(&self.db, self.file);
            tokens
                .iter()
                .filter(|token| token.modifiers.contains(modifier))
                .map(|token| format!("{}@{}", &source[token.range()], u32::from(token.start())))
                .collect()
        }

        /// Helper function to convert semantic tokens to a snapshot-friendly text format
        fn to_snapshot(&self, tokens: &SemanticTokens) -> String {
            use std::fmt::Write;
            let source = ruff_db::source::source_text(&self.db, self.file);
            let mut result = String::new();

            for token in tokens.iter() {
                let token_text = &source[token.range()];
                // `functionScope` is left out: it is on every parameter and local, and the
                // tests that are about it say so with `function_scoped_names`
                let mut mods = Vec::new();
                if token.modifiers.contains(SemanticTokenModifier::DEFINITION) {
                    mods.push("definition");
                }
                if token.modifiers.contains(SemanticTokenModifier::READONLY) {
                    mods.push("readonly");
                }
                if token.modifiers.contains(SemanticTokenModifier::ASYNC) {
                    mods.push("async");
                }
                if token
                    .modifiers
                    .contains(SemanticTokenModifier::DOCUMENTATION)
                {
                    mods.push("documentation");
                }
                if token
                    .modifiers
                    .contains(SemanticTokenModifier::ESCAPE_SEQUENCE)
                {
                    mods.push("escapeSequence");
                }
                let modifiers_text = if mods.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", mods.join(", "))
                };

                writeln!(
                    result,
                    "{:?} @ {}..{}: {:?}{}",
                    token_text,
                    u32::from(token.start()),
                    u32::from(token.end()),
                    token.token_type,
                    modifiers_text
                )
                .unwrap();
            }

            result
        }
    }
}
