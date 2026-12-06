//! django's template compiler, read for what it refuses
//!
//! django compiles a template when it loads it: `Lexer` cuts the source into
//! tokens and `Parser.parse` hands each `{% tag %}` to the function registered
//! under its name, which reads its own arguments and as much of what follows as
//! it likes. anything one of them can't read raises `TemplateSyntaxError`, and
//! the template never renders.
//!
//! this module follows that code rather than describing the language: the lexer
//! is django's regular expression, a tag's arguments are split the way its
//! function splits them, and each refusal here is a `raise` there. it reads a
//! template for as long as it knows what django does with it. a tag whose
//! compile function isn't one of django's own that is followed here may read
//! anything after it, so nothing after one is read; a library that can't be read
//! in full ends the reading the same way, and an expression holding a character
//! python's `\w` may or may not take is left alone
//!
//! the editor's own lexer ([`super::lexer`]) is not used: it is written to keep
//! lexing through what the user hasn't finished typing, which is exactly where it
//! parts from django

use std::borrow::Cow;

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_text_size::{TextRange, TextSize};
use rustc_hash::FxHashMap;
use ty_project::{Db, Project};

use super::definitions::{self, Definitions, Parameters, Tag, Takes};
use super::project::{self, DEFAULT_BUILTIN_MODULES};

/// something django raises `TemplateSyntaxError` for, and where
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refused {
    pub(super) range: TextRange,
    pub(super) why: Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Refusal {
    /// the tag ending a `{% block %}` or a `{% partialdef %}` names another one
    EndNames {
        tag: DjangoTag,
        name: CompactString,
    },
    /// a `{% block %}` or a `{% partialdef %}` name the template has already used
    Duplicate {
        tag: DjangoTag,
        name: CompactString,
    },
    /// `{% extends %}` after another tag or a variable
    ExtendsNotFirst,
    ExtendsTwice,
    /// `{% extends %}` inside a block, which reads the rest of the template and
    /// leaves the block nothing to end on
    ExtendsNested,
    /// arguments one of django's own tags does not take
    Arguments {
        tag: DjangoTag,
        message: String,
    },
    /// arguments a `simple_tag`, an `inclusion_tag` or a `simple_block_tag`
    /// does not take, read from the parameters of its function
    LibraryArguments(String),
    /// a filter nothing loaded registers, `Parser.find_filter`'s
    UnknownFilter(CompactString),
    /// a library `{% load %}` names that no library has the name of
    UnknownLibrary(CompactString),
    /// a filter given an argument its function has no parameter for, or not
    /// given one it needs
    FilterArguments {
        name: CompactString,
        takes: Takes,
        given: usize,
    },
    /// a tag no library registers, where nothing open is waiting for it
    Unexpected {
        command: CompactString,
        /// the innermost block open there
        inside: Option<CompactString>,
    },
    /// a block still open where the template ends, or where a tag written for a
    /// block around it turns up
    Unclosed {
        name: CompactString,
        by: Option<CompactString>,
    },
    /// a `{{ }}` or an argument django cannot read as an expression
    Expression(String),
}

impl Refusal {
    pub(super) fn message(&self) -> String {
        match self {
            Self::EndNames { tag, name } => {
                let what = if *tag == DjangoTag::Partialdef {
                    "partial"
                } else {
                    "block"
                };
                format!("this closes nothing: the {what} open here is `{name}`")
            }
            Self::Duplicate { tag, name } => {
                let what = if *tag == DjangoTag::Partialdef {
                    "partial"
                } else {
                    "block"
                };
                format!("{what} `{name}` is defined more than once")
            }
            Self::ExtendsNotFirst => "`extends` must be the first tag of the template".to_string(),
            Self::ExtendsTwice => "a template can have only one `extends`".to_string(),
            Self::ExtendsNested => "`extends` cannot be inside another tag".to_string(),
            Self::UnknownFilter(name) => format!("no template filter named `{name}`"),
            Self::UnknownLibrary(name) => format!("no tag library named `{name}`"),
            Self::Arguments { message, .. }
            | Self::LibraryArguments(message)
            | Self::Expression(message) => message.clone(),
            Self::FilterArguments { name, takes, given } => {
                if given > &takes.most {
                    format!("filter `{name}` takes no argument")
                } else if takes.fewest == 2 {
                    format!("filter `{name}` needs an argument")
                } else {
                    format!("filter `{name}` cannot be called with a value and one argument")
                }
            }
            Self::Unexpected { command, inside } => {
                if command.starts_with("end") {
                    format!("`{command}` closes nothing")
                } else if let Some(inside) = inside {
                    format!("the `{inside}` open here does not take `{command}` at this point")
                } else {
                    format!("`{command}` is outside any tag that takes it")
                }
            }
            Self::Unclosed { name, .. } => format!("unclosed `{name}`"),
        }
    }

    pub(super) fn help(&self) -> Option<String> {
        match self {
            Self::EndNames { tag, name } => {
                let end = if *tag == DjangoTag::Partialdef {
                    "endpartialdef"
                } else {
                    "endblock"
                };
                Some(format!(
                    "close it with `{{% {end} %}}` or `{{% {end} {name} %}}`"
                ))
            }
            Self::ExtendsNotFirst => {
                Some("only text and `{# #}` comments may come before it".to_string())
            }
            Self::Unclosed { by: Some(by), .. } => Some(format!(
                "the `{{% {by} %}}` after it belongs to a tag around it"
            )),
            _ => None,
        }
    }
}

/// compile `source` the way django would, for what it refuses as far as the
/// template could be read, or `None` where the tags and filters every template
/// starts with can't be read
pub(super) fn compile(db: &dyn Db, project: Project, source: &str) -> Option<Compiled> {
    let scope = Scope::builtin(db, project)?;
    let mut compiler = Compiler {
        db,
        project,
        source,
        tokens: tokenize(source),
        position: 0,
        scope,
        waiting: Vec::new(),
        blocks: Vec::new(),
        partials: Vec::new(),
        cycles: Some(Cycles::default()),
        extends: false,
        unread: false,
        refused: Vec::new(),
    };

    let stop = compiler.parse(Until::Nothing, None);
    Some(Compiled {
        refused: compiler.refused,
        whole: stop != Stop::Unread && !compiler.unread,
    })
}

/// what compiling a template came to
pub(super) struct Compiled {
    pub(super) refused: Vec<Refused>,
    /// whether the template was read to its end, so that what wasn't refused is
    /// what django compiles
    pub(super) whole: bool,
}

// ---- django's lexer ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    /// `{{ … }}`
    Variable,
    /// `{% … %}`
    Block,
    /// `{# … #}`
    Comment,
}

/// a token of `Lexer.tokenize`, the text between the constructs left out
#[derive(Debug, Clone, Copy)]
struct Token {
    kind: TokenKind,
    /// the construct, delimiters included
    range: TextRange,
    /// what is between the delimiters, stripped
    contents: TextRange,
}

/// what python's `str.isspace` and `\s` take for whitespace
fn is_space(char: char) -> bool {
    char.is_whitespace() || matches!(char, '\x1c'..='\x1f')
}

/// `Lexer.tokenize`: split on `({%.*?%}|{{.*?}}|{#.*?#})`, with what is inside a
/// `{% verbatim %}` left as text
fn tokenize(source: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    // the contents of the `{% verbatim %}` being read, which name the tag that ends it
    let mut verbatim: Option<&str> = None;
    let mut offset = 0;

    while let Some(found) = memchr::memchr(b'{', &source.as_bytes()[offset..]) {
        let start = offset + found;
        let (kind, close) = match source.as_bytes().get(start + 1) {
            Some(b'%') => (TokenKind::Block, "%}"),
            Some(b'{') => (TokenKind::Variable, "}}"),
            Some(b'#') => (TokenKind::Comment, "#}"),
            _ => {
                offset = start + 1;
                continue;
            }
        };

        // `.` stops at a newline, so a construct is closed on its line or isn't one
        let rest = &source[start + 2..];
        let line = rest.find('\n').map_or(rest, |end| &rest[..end]);
        let Some(length) = line.find(close) else {
            offset = start + 1;
            continue;
        };
        let end = start + 2 + length + 2;
        offset = end;

        let inner = &line[..length];
        let leading = inner.len() - inner.trim_start_matches(is_space).len();
        let contents = inner.trim_matches(is_space);

        if kind == TokenKind::Block {
            if let Some(opening) = verbatim {
                if contents.strip_prefix("end") != Some(opening) {
                    continue;
                }
                verbatim = None;
            } else if contents == "verbatim" || contents.starts_with("verbatim ") {
                verbatim = Some(contents);
            }
        } else if verbatim.is_some() {
            continue;
        }

        tokens.push(Token {
            kind,
            range: range_of(start, end),
            contents: range_of(start + 2 + leading, start + 2 + leading + contents.len()),
        });
    }

    tokens
}

fn range_of(start: usize, end: usize) -> TextRange {
    let start = TextSize::try_from(start).unwrap_or_default();
    let end = TextSize::try_from(end).unwrap_or_default();
    TextRange::new(start.min(end), end)
}

/// one word of a tag, as the tag's function sees it
#[derive(Debug, Clone)]
struct Bit<'s> {
    /// borrowed where it is the source's own text, owned where django joined
    /// several words into one
    text: Cow<'s, str>,
    range: TextRange,
}

impl Bit<'_> {
    fn is(&self, word: &str) -> bool {
        self.text == word
    }
}

/// `str.split()` of the text at `range`
fn words(source: &str, range: TextRange) -> Vec<Bit<'_>> {
    let text = &source[range];
    let base = usize::from(range.start());
    let mut bits = Vec::new();
    let mut start = None;

    for (index, char) in text.char_indices().chain([(text.len(), ' ')]) {
        match (is_space(char), start) {
            (true, Some(from)) => {
                bits.push(Bit {
                    text: Cow::Borrowed(&text[from..index]),
                    range: range_of(base + from, base + index),
                });
                start = None;
            }
            (false, None) => start = Some(index),
            _ => {}
        }
    }

    bits
}

/// `Token.split_contents()` of the text at `range`: split on whitespace with a
/// quoted string kept whole, and a translated one (`_("a b")`) put back together
///
/// `None` where django runs out of words looking for the end of a translated
/// string, which raises something other than `TemplateSyntaxError`
fn split_contents(source: &str, range: TextRange) -> Option<Vec<Bit<'_>>> {
    let text = &source[range];
    let base = usize::from(range.start());
    let mut pieces = smart_split(text).into_iter();
    let mut bits = Vec::new();

    while let Some(piece) = pieces.next() {
        let first = &text[piece.clone()];
        let mut end = piece.end;
        let mut joined = Cow::Borrowed(first);

        if first.starts_with("_(\"") || first.starts_with("_('") {
            let sentinel = [first.as_bytes()[2], b')'];
            let mut last = first;
            while !last.as_bytes().ends_with(&sentinel) {
                let next = pieces.next()?;
                last = &text[next.clone()];
                end = next.end;
                joined = Cow::Owned(format!("{joined} {last}"));
            }
        }

        bits.push(Bit {
            text: joined,
            range: range_of(base + piece.start, base + end),
        });
    }

    Some(bits)
}

/// `django.utils.text.smart_split`: each match of
/// `((?:[^\s'"]*(?:(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')[^\s'"]*)+)|\S+)`
fn smart_split(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut pieces = Vec::new();
    let mut index = 0;

    while let Some(char) = text[index..].chars().next() {
        if is_space(char) {
            index += char.len_utf8();
            continue;
        }

        let start = index;
        // the first alternative needs a whole quoted string somewhere in the word
        let mut end = unquoted_end(text, start);
        let mut quoted = false;
        while let Some(after) = quoted_end(text, end) {
            quoted = true;
            end = unquoted_end(text, after);
        }
        if !quoted {
            end = text[start..]
                .find(is_space)
                .map_or(text.len(), |length| start + length);
        }

        pieces.push(start..end);
        index = end;
    }

    pieces
}

/// where a run of `[^\s'"]` starting at `from` ends
fn unquoted_end(text: &str, from: usize) -> usize {
    text[from..]
        .find(|char: char| is_space(char) || matches!(char, '"' | '\''))
        .map_or(text.len(), |length| from + length)
}

/// where the quoted string starting at `from` ends, if one starts there and is closed
fn quoted_end(text: &str, from: usize) -> Option<usize> {
    let mut chars = text[from..].char_indices();
    let (_, quote) = chars
        .next()
        .filter(|(_, char)| matches!(char, '"' | '\''))?;

    while let Some((index, char)) = chars.next() {
        if char == '\\' {
            chars.next().filter(|(_, escaped)| *escaped != '\n')?;
        } else if char == quote {
            return Some(from + index + 1);
        }
    }

    None
}

// ---- what the template's libraries register ---------------------------------

/// one of django's own tags whose compile function is followed here
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DjangoTag {
    Autoescape,
    Block,
    BlockTranslate,
    Cache,
    Comment,
    CsrfToken,
    Cycle,
    Debug,
    Extends,
    Filter,
    Firstof,
    For,
    /// the tags of `i18n` and `tz` written `{% tag as name %}`
    GetAs,
    GetLanguageInfo,
    /// `get_static_prefix` and `get_media_prefix`
    GetPrefix,
    If,
    Ifchanged,
    Include,
    Language,
    Load,
    Localize,
    Localtime,
    Lorem,
    Now,
    Partial,
    Partialdef,
    Regroup,
    Resetcycle,
    Spaceless,
    Static,
    Templatetag,
    Timezone,
    Translate,
    Url,
    Verbatim,
    Widthratio,
    With,
}

impl DjangoTag {
    /// the tag `module` registers a compile function for under `name`
    ///
    /// a tag is django's by the module that registers it, never by its name alone:
    /// a library of the project that registers an `if` of its own has a compile
    /// function nothing here follows
    fn of(module: &str, name: &str) -> Option<Self> {
        Some(match (module, name) {
            ("django.template.defaulttags", "autoescape") => Self::Autoescape,
            ("django.template.defaulttags", "comment") => Self::Comment,
            ("django.template.defaulttags", "csrf_token") => Self::CsrfToken,
            ("django.template.defaulttags", "cycle") => Self::Cycle,
            ("django.template.defaulttags", "debug") => Self::Debug,
            ("django.template.defaulttags", "filter") => Self::Filter,
            ("django.template.defaulttags", "firstof") => Self::Firstof,
            ("django.template.defaulttags", "for") => Self::For,
            ("django.template.defaulttags", "if") => Self::If,
            ("django.template.defaulttags", "ifchanged") => Self::Ifchanged,
            ("django.template.defaulttags", "load") => Self::Load,
            ("django.template.defaulttags", "lorem") => Self::Lorem,
            ("django.template.defaulttags", "now") => Self::Now,
            ("django.template.defaulttags", "partial") => Self::Partial,
            ("django.template.defaulttags", "partialdef") => Self::Partialdef,
            ("django.template.defaulttags", "regroup") => Self::Regroup,
            ("django.template.defaulttags", "resetcycle") => Self::Resetcycle,
            ("django.template.defaulttags", "spaceless") => Self::Spaceless,
            ("django.template.defaulttags", "templatetag") => Self::Templatetag,
            ("django.template.defaulttags", "url") => Self::Url,
            ("django.template.defaulttags", "verbatim") => Self::Verbatim,
            ("django.template.defaulttags", "widthratio") => Self::Widthratio,
            ("django.template.defaulttags", "with") => Self::With,
            ("django.template.loader_tags", "block") => Self::Block,
            ("django.template.loader_tags", "extends") => Self::Extends,
            ("django.template.loader_tags", "include") => Self::Include,
            ("django.templatetags.cache", "cache") => Self::Cache,
            (
                "django.templatetags.i18n",
                "get_available_languages" | "get_current_language" | "get_current_language_bidi",
            )
            | ("django.templatetags.tz", "get_current_timezone") => Self::GetAs,
            ("django.templatetags.i18n", "get_language_info" | "get_language_info_list") => {
                Self::GetLanguageInfo
            }
            ("django.templatetags.i18n", "translate" | "trans") => Self::Translate,
            ("django.templatetags.i18n", "blocktranslate" | "blocktrans") => Self::BlockTranslate,
            ("django.templatetags.i18n", "language") => Self::Language,
            ("django.templatetags.l10n", "localize") => Self::Localize,
            ("django.templatetags.static", "get_static_prefix" | "get_media_prefix") => {
                Self::GetPrefix
            }
            ("django.templatetags.static", "static") => Self::Static,
            ("django.templatetags.tz", "localtime") => Self::Localtime,
            ("django.templatetags.tz", "timezone") => Self::Timezone,
            _ => return None,
        })
    }
}

/// what the compiler does with a tag
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form<'db> {
    Django(DjangoTag),
    /// a `simple_tag` or an `inclusion_tag`: the tag's own token and nothing else
    Simple {
        assigns: bool,
        parameters: Option<&'db Parameters>,
    },
    /// a `simple_block_tag`: everything up to the tag named
    Block {
        end: &'db str,
        parameters: Option<&'db Parameters>,
    },
    /// a compile function nothing here follows, or more than one registration
    Unknown,
}

/// `Parser.tags` and `Parser.filters`: what each name means where the parser is
#[derive(Debug, Default)]
struct Scope<'db> {
    tags: FxHashMap<CompactString, Form<'db>>,
    /// `None` where the filter's function couldn't be read
    filters: FxHashMap<CompactString, Option<Takes>>,
    /// django's `defaulttags`, which says what `{% templatetag %}` takes
    defaulttags: Option<File>,
}

impl<'db> Scope<'db> {
    /// the libraries every template starts with
    fn builtin(db: &'db dyn Db, project: Project) -> Option<Self> {
        let libraries = project::tag_libraries(db, project);
        let mut scope = Scope::default();
        let mut others = Vec::new();
        let mut own = 0;

        for library in libraries.iter().filter(|library| library.always_loaded) {
            let definitions = definitions::definitions(db, library.file)?;
            if DEFAULT_BUILTIN_MODULES.contains(&definitions.module.as_str()) {
                if definitions.module == "django.template.defaulttags" {
                    scope.defaulttags = Some(library.file);
                }
                scope.add(definitions, |_| true);
                own += 1;
            } else {
                others.push(definitions);
            }
        }
        if own != DEFAULT_BUILTIN_MODULES.len() {
            return None;
        }

        // a library the settings load into every template is one engine's to load,
        // and in which order isn't read: a name it shares with another is unknown
        for definitions in others {
            for (name, _) in definitions.tags() {
                if scope.tags.contains_key(name) {
                    scope.tags.insert(name.clone(), Form::Unknown);
                }
            }
            for (name, _) in definitions.filters() {
                if scope.filters.contains_key(name) {
                    scope.filters.insert(name.clone(), None);
                }
            }
            let (tags, filters) = (&scope.tags, &scope.filters);
            let fresh: Vec<CompactString> = definitions
                .tags()
                .iter()
                .map(|(name, _)| name)
                .filter(|name| !tags.contains_key(*name))
                .chain(
                    definitions
                        .filters()
                        .iter()
                        .map(|(name, _)| name)
                        .filter(|name| !filters.contains_key(*name)),
                )
                .cloned()
                .collect();
            scope.add(definitions, |name| fresh.iter().any(|fresh| fresh == name));
        }

        Some(scope)
    }

    /// `Parser.add_library`, for the names of the library `takes` picks
    fn add(&mut self, definitions: &'db Definitions, takes: impl Fn(&str) -> bool) {
        for (name, tag) in definitions.tags() {
            if takes(name) {
                self.tags.insert(
                    name.clone(),
                    form_of(&definitions.module, name, tag.as_ref()),
                );
            }
        }
        for (name, filter) in definitions.filters() {
            if takes(name) {
                self.filters.insert(name.clone(), *filter);
            }
        }
    }
}

fn form_of<'db>(module: &str, name: &str, tag: Option<&'db Tag>) -> Form<'db> {
    match tag {
        None => Form::Unknown,
        Some(Tag::Compiled) => DjangoTag::of(module, name).map_or(Form::Unknown, Form::Django),
        Some(Tag::Simple {
            assigns,
            parameters,
        }) => Form::Simple {
            assigns: *assigns,
            parameters: parameters.as_ref(),
        },
        Some(Tag::Block { end, parameters }) => Form::Block {
            end,
            parameters: parameters.as_ref(),
        },
    }
}

// ---- django's parser ---------------------------------------------------------

/// the tags a `Parser.parse(parse_until)` stops at
#[derive(Debug, Clone, PartialEq, Eq)]
enum Until {
    /// the end of the template
    Nothing,
    Words(&'static [&'static str]),
    Word(CompactString),
}

impl Until {
    fn takes(&self, command: &str) -> bool {
        match self {
            Self::Nothing => false,
            Self::Words(words) => words.contains(&command),
            Self::Word(word) => word == command,
        }
    }
}

/// why a `Parser.parse` came back
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// at one of the tags it was to stop at, not yet consumed
    At(usize),
    /// the tokens ran out
    End,
    /// at a tag no library registers that a parse around this one is waiting
    /// for, not yet consumed
    Outer,
    /// at something that reads the template in a way nothing here follows, or
    /// where django raises something other than `TemplateSyntaxError`
    Unread,
}

/// a word django's regular expressions may or may not take: python's `\w` and
/// rust's notion of a letter part ways outside ascii
struct Unsure;

/// `parser._named_cycle_nodes` and `parser._last_cycle_node`
#[derive(Debug, Default)]
struct Cycles {
    /// the cycles given a name, `None` until the first of them
    named: Option<Vec<CompactString>>,
    any: bool,
}

/// where an expression is written, for what is wrong inside it to be pointed at
#[derive(Clone, Copy)]
struct Place {
    /// the whole of it
    range: TextRange,
    /// what to add to an offset into the expression's text for the offset into
    /// the source, where the text is the source's own
    shift: Option<TextSize>,
}

impl Place {
    fn of(bit: &Bit<'_>) -> Self {
        Self {
            range: bit.range,
            shift: matches!(bit.text, Cow::Borrowed(_)).then_some(bit.range.start()),
        }
    }

    fn range(self, start: usize, end: usize) -> TextRange {
        match self.shift {
            Some(shift) => range_of(start, end) + shift,
            None => self.range,
        }
    }
}

struct Compiler<'s, 'db> {
    db: &'db dyn Db,
    project: Project,
    source: &'s str,
    tokens: Vec<Token>,
    position: usize,
    scope: Scope<'db>,
    /// what each `Parser.parse` on the way down is to stop at, and the tag that
    /// asked for it
    waiting: Vec<(Until, Option<Token>)>,
    /// `parser.__loaded_blocks`
    blocks: Vec<&'s str>,
    /// `parser.extra_data["partials"]`
    partials: Vec<CompactString>,
    /// `None` where a `{% cycle %}` wasn't read
    cycles: Option<Cycles>,
    /// whether an `{% extends %}` was read
    extends: bool,
    /// whether a word was left alone for holding a character python's `\w` may or
    /// may not take
    unread: bool,
    refused: Vec<Refused>,
}

impl<'s, 'db> Compiler<'s, 'db> {
    fn refuse(&mut self, range: TextRange, why: Refusal) {
        self.refused.push(Refused { range, why });
    }

    fn arguments(&mut self, range: TextRange, tag: DjangoTag, message: impl Into<String>) {
        self.refuse(
            range,
            Refusal::Arguments {
                tag,
                message: message.into(),
            },
        );
    }

    fn refuse_library(&mut self, range: TextRange, message: String) {
        self.refuse(range, Refusal::LibraryArguments(message));
    }

    /// the first word of a block token, the name django looks its function up by
    fn command(&self, token: Token) -> Option<&'s str> {
        self.source[token.contents]
            .split(is_space)
            .next()
            .filter(|command| !command.is_empty())
    }

    /// the name a tag was written under
    fn name(&self, token: Token) -> &'s str {
        self.command(token).unwrap_or_default()
    }

    fn words(&self, token: Token) -> Vec<Bit<'s>> {
        words(self.source, token.contents)
    }

    /// `token.split_contents()`, where django runs out of words looking for the
    /// end of a translated string and raises something other than
    /// `TemplateSyntaxError`, after which nothing is read
    fn split(&self, token: Token) -> Result<Vec<Bit<'s>>, Stop> {
        split_contents(self.source, token.contents).ok_or(Stop::Unread)
    }

    /// `Parser.parse(until)`
    fn parse(&mut self, until: Until, opener: Option<Token>) -> Stop {
        self.waiting.push((until, opener));
        let stop = self.tokens_until();
        self.waiting.pop();
        stop
    }

    fn tokens_until(&mut self) -> Stop {
        // `nodelist.contains_nontext`
        let mut nontext = false;

        loop {
            let Some(&token) = self.tokens.get(self.position) else {
                return Stop::End;
            };

            match token.kind {
                TokenKind::Comment => self.position += 1,
                TokenKind::Variable => {
                    self.position += 1;
                    if token.contents.is_empty() {
                        self.refuse(token.range, Refusal::Expression("empty `{{ }}`".into()));
                    } else {
                        let place = Place {
                            range: token.contents,
                            shift: Some(token.contents.start()),
                        };
                        self.filter_expression(&self.source[token.contents], place);
                    }
                    nontext = true;
                }
                TokenKind::Block => {
                    let Some(command) = self.command(token) else {
                        self.position += 1;
                        self.refuse(token.range, Refusal::Expression("empty `{% %}`".into()));
                        continue;
                    };

                    let (innermost, around) = match self.waiting.split_last() {
                        Some(((until, opener), around)) => (Some((until, opener)), around),
                        None => (None, &[][..]),
                    };
                    if innermost.is_some_and(|(until, _)| until.takes(command)) {
                        return Stop::At(self.position);
                    }

                    let Some(&form) = self.scope.tags.get(command) else {
                        if around.iter().any(|(until, _)| until.takes(command)) {
                            return Stop::Outer;
                        }
                        let inside = innermost
                            .and_then(|(_, opener)| *opener)
                            .and_then(|opener| self.command(opener))
                            .map(ToCompactString::to_compact_string);
                        self.position += 1;
                        self.refuse(
                            token.range,
                            Refusal::Unexpected {
                                command: command.to_compact_string(),
                                inside,
                            },
                        );
                        continue;
                    };

                    self.position += 1;
                    match self.tag(form, token, nontext) {
                        Ok(()) => nontext = true,
                        // the token it stopped at is read again: this parse or one
                        // around it is waiting for it
                        Err(Stop::Outer) => {}
                        Err(stop) => return stop,
                    }
                }
            }
        }
    }

    /// `parser.parse(until)` and `parser.next_token()`: the body of a block tag,
    /// and the tag that ended it
    fn body(&mut self, opener: Token, until: Until) -> Result<Token, Stop> {
        match self.parse(until, Some(opener)) {
            Stop::At(index) => {
                self.position = index + 1;
                Ok(self.tokens[index])
            }
            Stop::Outer => {
                let by = self
                    .tokens
                    .get(self.position)
                    .and_then(|token| self.command(*token))
                    .unwrap_or_default();
                self.unclosed(opener, Some(by));
                Err(Stop::Outer)
            }
            Stop::End => {
                self.unclosed(opener, None);
                Err(Stop::End)
            }
            Stop::Unread => Err(Stop::Unread),
        }
    }

    fn unclosed(&mut self, opener: Token, by: Option<&str>) {
        self.refuse(
            opener.range,
            Refusal::Unclosed {
                name: self.name(opener).to_compact_string(),
                by: by.map(ToCompactString::to_compact_string),
            },
        );
    }

    /// `Parser.skip_past(end)`
    fn skip_past(&mut self, opener: Token, end: &str) -> Result<(), Stop> {
        while let Some(token) = self.tokens.get(self.position) {
            self.position += 1;
            if token.kind == TokenKind::Block && &self.source[token.contents] == end {
                return Ok(());
            }
        }
        self.unclosed(opener, None);
        Err(Stop::End)
    }

    fn tag(&mut self, form: Form<'db>, token: Token, nontext: bool) -> Result<(), Stop> {
        match form {
            Form::Unknown => Err(Stop::Unread),
            Form::Simple {
                assigns,
                parameters,
            } => {
                let bits = self.split(token)?;
                let arguments = if assigns {
                    without_target(&bits[1..])
                } else {
                    &bits[1..]
                };
                let _: Result<(), Unsure> = self.parse_bits(token, arguments, parameters);
                Ok(())
            }
            Form::Block { end, parameters } => {
                let bits = self.split(token)?;
                self.body(token, Until::Word(end.to_compact_string()))?;
                let _: Result<(), Unsure> =
                    self.parse_bits(token, without_target(&bits[1..]), parameters);
                Ok(())
            }
            Form::Django(tag) => self.django(tag, token, nontext),
        }
    }

    /// `parse_bits`: the arguments of a `simple_tag`, an `inclusion_tag` or a
    /// `simple_block_tag` against the parameters of its function, or where those
    /// can't be read, only as far as each argument is compiled
    fn parse_bits(
        &mut self,
        token: Token,
        bits: &[Bit<'s>],
        parameters: Option<&Parameters>,
    ) -> Result<(), Unsure> {
        let tag = self.name(token);
        let mut unhandled: Vec<&str> = parameters
            .map(|parameters| {
                parameters
                    .positional
                    .iter()
                    .map(CompactString::as_str)
                    .collect()
            })
            .unwrap_or_default();
        let mut unhandled_keywords: Vec<&str> = parameters
            .map(|parameters| {
                parameters
                    .required
                    .iter()
                    .map(CompactString::as_str)
                    .collect()
            })
            .unwrap_or_default();
        let mut keywords: Vec<&str> = Vec::new();

        for bit in bits {
            let (is_keyword, value) = self.keyword(bit)?;
            if !is_keyword {
                self.filter(bit);
                let Some(parameters) = parameters else {
                    continue;
                };
                if !keywords.is_empty() {
                    self.refuse_library(
                        bit.range,
                        format!("`{tag}` takes no positional argument after a keyword argument"),
                    );
                    return Ok(());
                }
                if unhandled.is_empty() {
                    if !parameters.varargs {
                        self.refuse_library(
                            bit.range,
                            format!("`{tag}` is given too many positional arguments"),
                        );
                        return Ok(());
                    }
                } else {
                    unhandled.remove(0);
                }
                continue;
            }

            self.filter_expression(&value.text, Place::of(&value));
            let Some(parameters) = parameters else {
                continue;
            };
            let name = &bit.text[..bit.text.len() - value.text.len() - 1];
            if !parameters.positional.iter().any(|known| known == name)
                && !parameters.keyword_only.iter().any(|known| known == name)
                && !parameters.varkw
            {
                self.refuse_library(
                    bit.range,
                    format!("`{tag}` takes no keyword argument `{name}`"),
                );
                return Ok(());
            }
            if keywords.contains(&name) {
                self.refuse_library(bit.range, format!("`{tag}` is given `{name}` twice"));
                return Ok(());
            }
            keywords.push(name);
            if let Some(index) = unhandled.iter().position(|unhandled| *unhandled == name) {
                unhandled.remove(index);
            } else if let Some(index) = unhandled_keywords
                .iter()
                .position(|unhandled| *unhandled == name)
            {
                unhandled_keywords.remove(index);
            }
        }

        let Some(parameters) = parameters else {
            return Ok(());
        };
        // the last of those left are taken for the ones with a default, whichever
        // they are
        unhandled.truncate(unhandled.len().saturating_sub(parameters.defaults));
        unhandled.extend(unhandled_keywords);
        if !unhandled.is_empty() {
            let missing = unhandled
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            self.refuse_library(token.range, format!("`{tag}` needs a value for {missing}"));
        }
        Ok(())
    }

    /// the library a `{% load %}` names, where one library has the name and it
    /// could be read, and `find_library`'s refusal where none has it
    fn library(&mut self, name: &Bit<'_>) -> Result<&'db Definitions, Stop> {
        let mut named = project::tag_libraries(self.db, self.project)
            .iter()
            .filter(|library| library.name == name.text);

        match (named.next(), named.next()) {
            (Some(library), None) => {
                definitions::definitions(self.db, library.file).ok_or(Stop::Unread)
            }
            (None, _) => {
                self.refuse(
                    name.range,
                    Refusal::UnknownLibrary(name.text.to_compact_string()),
                );
                Err(Stop::Unread)
            }
            _ => Err(Stop::Unread),
        }
    }

    /// what the compile function django registers for `tag` does with `token`
    fn django(&mut self, tag: DjangoTag, token: Token, nontext: bool) -> Result<(), Stop> {
        match tag {
            DjangoTag::CsrfToken | DjangoTag::Debug => Ok(()),

            DjangoTag::Autoescape => {
                let bits = self.words(token);
                match &*bits {
                    [_, setting] if setting.is("on") || setting.is("off") => {}
                    _ => self.arguments(token.range, tag, "`autoescape` takes `on` or `off`"),
                }
                self.body(token, Until::Words(&["endautoescape"])).map(drop)
            }

            DjangoTag::BlockTranslate => self.block_translate(token),

            DjangoTag::Cache => {
                // the one tag that reads its body before its arguments
                self.body(token, Until::Words(&["endcache"]))?;
                let bits = self.split(token)?;
                match &*bits {
                    [_, timeout, _, vary @ ..] => {
                        self.filter(timeout);
                        let vary = match vary {
                            [rest @ .., last] if last.text.starts_with("using=") => {
                                if let Ok((true, cache)) = self.keyword(last) {
                                    self.filter_expression(&cache.text, Place::of(&cache));
                                }
                                rest
                            }
                            all => all,
                        };
                        for value in vary {
                            self.filter(value);
                        }
                    }
                    _ => self.arguments(
                        token.range,
                        tag,
                        "`cache` needs a timeout and a name for what it caches",
                    ),
                }
                Ok(())
            }

            DjangoTag::GetAs => {
                let bits = self.words(token);
                if !matches!(&*bits, [_, word, _] if word.is("as")) {
                    let name = self.name(token);
                    self.arguments(
                        token.range,
                        tag,
                        format!("`{name}` is written `{name} as name`"),
                    );
                }
                Ok(())
            }

            DjangoTag::GetLanguageInfo => {
                let bits = self.split(token)?;
                match &*bits {
                    [_, word, value, stored, _] if word.is("for") && stored.is("as") => {
                        self.filter(value);
                    }
                    _ => {
                        let name = self.name(token);
                        self.arguments(
                            token.range,
                            tag,
                            format!("`{name}` is written `{name} for value as name`"),
                        );
                    }
                }
                Ok(())
            }

            DjangoTag::GetPrefix => {
                let bits = self.words(token);
                match &*bits {
                    [_, word, ..] if !word.is("as") => {
                        let name = self.name(token);
                        self.arguments(
                            word.range,
                            tag,
                            format!("`{name}` takes `as name` and nothing else"),
                        );
                    }
                    // `tokens[2]`, which raises an `IndexError` of its own
                    [_, _] => return Err(Stop::Unread),
                    _ => {}
                }
                Ok(())
            }

            DjangoTag::Language | DjangoTag::Timezone => {
                let bits = self.split(token)?;
                match &*bits {
                    [_, value] => {
                        self.filter(value);
                    }
                    _ => {
                        let name = self.name(token);
                        self.arguments(token.range, tag, format!("`{name}` takes one argument"));
                    }
                }
                let end: &'static [&'static str] = if tag == DjangoTag::Language {
                    &["endlanguage"]
                } else {
                    &["endtimezone"]
                };
                self.body(token, Until::Words(end)).map(drop)
            }

            DjangoTag::Localize | DjangoTag::Localtime => {
                let bits = self.split(token)?;
                if !matches!(&*bits, [_])
                    && !matches!(&*bits, [_, setting] if setting.is("on") || setting.is("off"))
                {
                    let name = self.name(token);
                    self.arguments(token.range, tag, format!("`{name}` takes `on` or `off`"));
                }
                let end: &'static [&'static str] = if tag == DjangoTag::Localize {
                    &["endlocalize"]
                } else {
                    &["endlocaltime"]
                };
                self.body(token, Until::Words(end)).map(drop)
            }

            DjangoTag::Static => {
                let bits = self.split(token)?;
                match &*bits {
                    [_, path, ..] => {
                        self.filter(path);
                    }
                    _ => self.arguments(token.range, tag, "`static` needs the path of a file"),
                }
                // `bits[3]` after an `as`, which raises an `IndexError` of its own
                if let [_, word, _] = &*bits
                    && word.is("as")
                {
                    return Err(Stop::Unread);
                }
                Ok(())
            }

            DjangoTag::Translate => {
                let bits = self.split(token)?;
                self.translate(token, &bits);
                Ok(())
            }

            DjangoTag::Block => {
                let bits = self.words(token);
                let name = match &*bits {
                    [_, name] => {
                        let text = &self.source[name.range];
                        if self.blocks.contains(&text) {
                            let name = text.to_compact_string();
                            self.refuse(token.range, Refusal::Duplicate { tag, name });
                        } else {
                            self.blocks.push(text);
                        }
                        Some(text)
                    }
                    _ => {
                        self.arguments(token.range, tag, "`block` takes one argument, its name");
                        None
                    }
                };

                let end = self.body(token, Until::Words(&["endblock"]))?;
                self.end_names(tag, end, name);
                Ok(())
            }

            DjangoTag::Comment => self.skip_past(token, "endcomment"),

            DjangoTag::Cycle => {
                let bits = self.split(token)?;
                if self.cycle(token, &bits).is_err() {
                    self.cycles = None;
                }
                Ok(())
            }

            DjangoTag::Extends => {
                let bits = self.split(token)?;
                match &*bits {
                    [_, parent] => {
                        if !is_relative(&parent.text) {
                            self.filter(parent);
                        }
                    }
                    _ => self.arguments(
                        token.range,
                        tag,
                        "`extends` takes one argument, the template to extend",
                    ),
                }

                if self.waiting.len() > 1 {
                    self.refuse(token.range, Refusal::ExtendsNested);
                } else if self.extends {
                    self.refuse(token.range, Refusal::ExtendsTwice);
                } else if nontext {
                    self.refuse(token.range, Refusal::ExtendsNotFirst);
                }
                self.extends = true;
                Ok(())
            }

            DjangoTag::Filter => {
                // `token.contents.split(None, 1)`, which raises a `ValueError` of its
                // own where nothing follows the tag's name
                let contents = &self.source[token.contents];
                let Some(space) = contents.find(is_space) else {
                    return Err(Stop::Unread);
                };
                let filters = contents[space..].trim_start_matches(is_space);
                let start = token.contents.end() - TextSize::of(filters);
                let place = Place {
                    range: TextRange::new(start, token.contents.end()),
                    shift: Some(start - TextSize::of("var|")),
                };

                for (name, range) in self.filter_expression(&format!("var|{filters}"), place) {
                    // `_filter_name`, which is the name a function was last registered under
                    if matches!(name.as_str(), "escape" | "safe")
                        && matches!(self.scope.filters.get(&name), Some(Some(_)))
                    {
                        self.arguments(
                            range,
                            tag,
                            format!("`filter` does not take `{name}`: use `autoescape`"),
                        );
                    }
                }
                self.body(token, Until::Words(&["endfilter"])).map(drop)
            }

            DjangoTag::Firstof => {
                let bits = self.split(token)?;
                let mut values = &bits[1..];
                if values.is_empty() {
                    self.arguments(token.range, tag, "`firstof` needs at least one value");
                }
                if let [rest @ .., word, _] = values
                    && word.is("as")
                {
                    values = rest;
                }
                for value in values {
                    self.filter(value);
                }
                Ok(())
            }

            DjangoTag::For => {
                let bits = self.split(token)?;
                self.for_arguments(token, &bits);
                let end = self.body(token, Until::Words(&["empty", "endfor"]))?;
                if &self.source[end.contents] == "empty" {
                    self.body(token, Until::Words(&["endfor"]))?;
                }
                Ok(())
            }

            DjangoTag::If => {
                const BRANCHES: Until = Until::Words(&["elif", "else", "endif"]);

                self.condition(token)?;
                let mut end = self.body(token, BRANCHES)?;
                while self.source[end.contents].starts_with("elif") {
                    self.condition(end)?;
                    end = self.body(token, BRANCHES)?;
                }
                if self.command(end) == Some("else") {
                    if &self.source[end.contents] != "else" {
                        self.arguments(end.range, tag, "`else` takes no argument");
                    }
                    end = self.body(token, Until::Words(&["endif"]))?;
                }
                if &self.source[end.contents] != "endif" {
                    self.arguments(end.range, tag, "`endif` takes no argument");
                }
                Ok(())
            }

            DjangoTag::Ifchanged => {
                let end = self.body(token, Until::Words(&["else", "endifchanged"]))?;
                if &self.source[end.contents] == "else" {
                    self.body(token, Until::Words(&["endifchanged"]))?;
                }
                let bits = self.split(token)?;
                for value in &bits[1..] {
                    self.filter(value);
                }
                Ok(())
            }

            DjangoTag::Include => {
                let bits = self.split(token)?;
                let _: Result<(), Unsure> = self.include(token, &bits);
                Ok(())
            }

            DjangoTag::Load => {
                let bits = self.words(token);
                if let [_, names @ .., from, library] = &*bits
                    && !names.is_empty()
                    && from.is("from")
                {
                    let definitions = self.library(library)?;
                    for name in names {
                        if definitions.tag(&name.text).is_none()
                            && definitions.filter(&name.text).is_none()
                        {
                            self.arguments(
                                name.range,
                                tag,
                                format!(
                                    "`{}` has no tag or filter named `{}`",
                                    library.text, name.text
                                ),
                            );
                        }
                    }
                    self.scope.add(definitions, |name| {
                        names.iter().any(|picked| picked.is(name))
                    });
                } else {
                    for library in &bits[1..] {
                        let definitions = self.library(library)?;
                        self.scope.add(definitions, |_| true);
                    }
                }
                Ok(())
            }

            DjangoTag::Lorem => {
                let bits = self.split(token)?;
                let mut bits = &bits[..];
                if let [rest @ .., last] = bits
                    && last.is("random")
                {
                    bits = rest;
                }
                if let [rest @ .., last] = bits
                    && (last.is("w") || last.is("p") || last.is("b"))
                {
                    bits = rest;
                }
                if let [rest @ .., count] = bits
                    && !rest.is_empty()
                {
                    self.filter(count);
                    bits = rest;
                }
                if bits.len() != 1 {
                    self.arguments(
                        token.range,
                        tag,
                        "`lorem` takes a count, `w`, `p` or `b`, and `random`",
                    );
                }
                Ok(())
            }

            DjangoTag::Now => {
                let bits = self.split(token)?;
                let stored = matches!(&*bits, [_, _, word, _] if word.is("as"));
                if !stored && bits.len() != 2 {
                    self.arguments(token.range, tag, "`now` takes one argument, the format");
                }
                Ok(())
            }

            DjangoTag::Partial => {
                if self.split(token)?.len() != 2 {
                    self.arguments(
                        token.range,
                        tag,
                        "`partial` takes one argument, the partial's name",
                    );
                }
                Ok(())
            }

            DjangoTag::Partialdef => {
                let name = match &*self.split(token)? {
                    [_, name, inline] => {
                        if !inline.is("inline") {
                            self.arguments(
                                inline.range,
                                tag,
                                "`partialdef` takes `inline` after the name, and nothing else",
                            );
                        }
                        Some(name.text.to_compact_string())
                    }
                    [_, name] => Some(name.text.to_compact_string()),
                    [_] => {
                        self.arguments(token.range, tag, "`partialdef` needs a name");
                        None
                    }
                    _ => {
                        self.arguments(
                            token.range,
                            tag,
                            "`partialdef` takes a name and `inline`, and nothing else",
                        );
                        None
                    }
                };

                let end = self.body(token, Until::Words(&["endpartialdef"]))?;
                self.end_names(tag, end, name.as_deref());
                if let Some(name) = name {
                    if self.partials.contains(&name) {
                        self.refuse(token.range, Refusal::Duplicate { tag, name });
                    } else {
                        self.partials.push(name);
                    }
                }
                Ok(())
            }

            DjangoTag::Regroup => {
                let bits = self.split(token)?;
                match &*bits {
                    [_, target, by, attribute, word, name] => {
                        self.filter(target);
                        if !by.is("by") || !word.is("as") {
                            self.arguments(
                                token.range,
                                tag,
                                "`regroup` is written `regroup list by attribute as name`",
                            );
                        } else {
                            let place = Place {
                                range: attribute.range.cover(name.range),
                                shift: None,
                            };
                            self.filter_expression(
                                &format!("{}.{}", name.text, attribute.text),
                                place,
                            );
                        }
                    }
                    _ => self.arguments(
                        token.range,
                        tag,
                        "`regroup` is written `regroup list by attribute as name`",
                    ),
                }
                Ok(())
            }

            DjangoTag::Resetcycle => {
                let bits = self.split(token)?;
                match (&*bits, &self.cycles) {
                    ([_, _, _, ..], _) => self.arguments(
                        token.range,
                        tag,
                        "`resetcycle` takes at most one argument, a cycle's name",
                    ),
                    ([_, name], Some(cycles)) => {
                        let named = cycles.named.as_deref().unwrap_or_default();
                        if !named.iter().any(|named| name.is(named)) {
                            self.arguments(
                                name.range,
                                tag,
                                format!("no `cycle` above is named `{}`", name.text),
                            );
                        }
                    }
                    ([_], Some(cycles)) if !cycles.any => {
                        self.arguments(token.range, tag, "no `cycle` above to reset");
                    }
                    _ => {}
                }
                Ok(())
            }

            DjangoTag::Spaceless => self.body(token, Until::Words(&["endspaceless"])).map(drop),

            DjangoTag::Templatetag => {
                let bits = self.words(token);
                let words = self
                    .scope
                    .defaulttags
                    .and_then(|defaulttags| definitions::templatetag_words(self.db, defaulttags));
                match &*bits {
                    [_, word] => {
                        if let Some(words) = words
                            && !words.iter().any(|known| word.is(known))
                        {
                            self.arguments(
                                word.range,
                                tag,
                                format!("`templatetag` takes no `{}`", word.text),
                            );
                        }
                    }
                    _ => self.arguments(token.range, tag, "`templatetag` takes one argument"),
                }
                Ok(())
            }

            DjangoTag::Url => {
                let bits = self.split(token)?;
                let _: Result<(), Unsure> = self.url(token, &bits);
                Ok(())
            }

            DjangoTag::Verbatim => self.body(token, Until::Words(&["endverbatim"])).map(drop),

            DjangoTag::Widthratio => {
                let bits = self.split(token)?;
                match &*bits {
                    [_, values @ ..] if values.len() == 3 => {
                        for value in values {
                            self.filter(value);
                        }
                    }
                    [_, values @ .., word, _] if values.len() == 3 => {
                        if word.is("as") {
                            for value in values {
                                self.filter(value);
                            }
                        } else {
                            self.arguments(
                                word.range,
                                tag,
                                "`widthratio` takes `as` and a name after its three values",
                            );
                        }
                    }
                    _ => self.arguments(
                        token.range,
                        tag,
                        "`widthratio` takes three values: this, the maximum and the width",
                    ),
                }
                Ok(())
            }

            DjangoTag::With => {
                let bits = self.split(token)?;
                let _: Result<(), Unsure> = self.with(token, &bits);
                self.body(token, Until::Words(&["endwith"])).map(drop)
            }
        }
    }

    /// the check `{% block %}` and `{% partialdef %}` make of the tag that ended
    /// them: bare, or naming what it ends
    fn end_names(&mut self, tag: DjangoTag, end: Token, name: Option<&str>) {
        let Some(name) = name else { return };
        let contents = &self.source[end.contents];
        let command = self.command(end).unwrap_or_default();

        if contents != command
            && contents
                .strip_prefix(command)
                .and_then(|rest| rest.strip_prefix(' '))
                != Some(name)
        {
            self.refuse(
                end.range,
                Refusal::EndNames {
                    tag,
                    name: name.to_compact_string(),
                },
            );
        }
    }

    fn cycle(&mut self, token: Token, bits: &[Bit<'s>]) -> Result<(), Unsure> {
        let tag = DjangoTag::Cycle;
        let (values, name) = match bits {
            [_] => {
                self.arguments(token.range, tag, "`cycle` needs at least one value");
                return Ok(());
            }
            [_, name] => {
                if let Some(cycles) = &self.cycles {
                    let named = cycles.named.as_deref().unwrap_or_default();
                    if !named.iter().any(|named| name.is(named)) {
                        self.arguments(
                            name.range,
                            tag,
                            format!("no `cycle` above is named `{}`", name.text),
                        );
                    }
                }
                return Ok(());
            }
            [_, values @ .., word, name, flag] if !values.is_empty() && word.is("as") => {
                if !flag.is("silent") {
                    self.arguments(
                        flag.range,
                        tag,
                        format!(
                            "`cycle` takes only `silent` after its name, not `{}`",
                            flag.text
                        ),
                    );
                    return Ok(());
                }
                (values, Some(name))
            }
            [_, values @ .., word, name] if values.len() >= 2 && word.is("as") => {
                (values, Some(name))
            }
            [_, values @ ..] => (values, None),
            [] => return Ok(()),
        };

        let mut read = true;
        for value in values {
            read &= self.filter(value);
        }
        if !read {
            return Err(Unsure);
        }

        if let Some(cycles) = &mut self.cycles {
            if let Some(name) = name {
                cycles
                    .named
                    .get_or_insert_default()
                    .push(name.text.to_compact_string());
            }
            cycles.any = true;
        }
        Ok(())
    }

    /// `do_translate`, after the tag's name
    fn translate(&mut self, token: Token, bits: &[Bit<'s>]) {
        let tag = DjangoTag::Translate;
        let name = self.name(token);
        let [_, message, options @ ..] = bits else {
            self.arguments(
                token.range,
                tag,
                format!("`{name}` needs the text to translate"),
            );
            return;
        };
        self.filter(message);

        let mut seen: Vec<&Bit<'s>> = Vec::new();
        let mut remaining = options;
        while let [option, rest @ ..] = remaining {
            remaining = rest;
            if seen.iter().any(|seen| seen.text == option.text) {
                self.arguments(
                    option.range,
                    tag,
                    format!("`{name}` takes `{}` once", option.text),
                );
                return;
            }
            match &*option.text {
                "noop" => {}
                "context" => {
                    let [value, rest @ ..] = remaining else {
                        self.arguments(option.range, tag, "`context` needs a value");
                        return;
                    };
                    remaining = rest;
                    if value.is("as") || value.is("noop") {
                        self.arguments(
                            value.range,
                            tag,
                            format!("`context` needs a value, not `{}`", value.text),
                        );
                        return;
                    }
                    self.filter(value);
                }
                "as" => {
                    let [_, rest @ ..] = remaining else {
                        self.arguments(option.range, tag, "`as` needs a name");
                        return;
                    };
                    remaining = rest;
                }
                _ => {
                    self.arguments(
                        option.range,
                        tag,
                        format!(
                            "`{name}` takes `noop`, `context` and `as`, not `{}`",
                            option.text
                        ),
                    );
                    return;
                }
            }
            seen.push(option);
        }
    }

    /// `do_block_translate`
    fn block_translate(&mut self, token: Token) -> Result<(), Stop> {
        let tag = DjangoTag::BlockTranslate;
        let name = self.name(token);
        // `None` where the options weren't read to the end
        let counted = self
            .block_translate_options(token, &self.split(token)?[1..])
            .ok();

        let (mut ended, mut at) = self.text_until_tag(token);
        if ended == "plural"
            && counted != Some(false)
            && let Some(plural) = at
        {
            (ended, at) = self.text_until_tag(plural);
        } else if counted == Some(true) {
            match at {
                Some(at) if ended != "plural" => self.arguments(
                    at.range,
                    tag,
                    format!("`{name}` with `count` needs a `{{% plural %}}` before this"),
                ),
                _ => self.unclosed(token, None),
            }
            return Err(Stop::Unread);
        }

        if ended.strip_prefix("end") == Some(name) {
            return Ok(());
        }
        match at {
            Some(at) => self.arguments(
                at.range,
                tag,
                format!("`{name}` takes text and variables, and no other tag"),
            ),
            None => self.unclosed(token, None),
        }
        Err(Stop::Unread)
    }

    /// the options of a `{% blocktranslate %}`, and whether `count` is one of them
    fn block_translate_options(&mut self, token: Token, bits: &[Bit<'s>]) -> Result<bool, Unsure> {
        let tag = DjangoTag::BlockTranslate;
        let name = self.name(token);

        let mut seen: Vec<&Bit<'s>> = Vec::new();
        let mut remaining = bits;
        while let [option, rest @ ..] = remaining {
            remaining = rest;
            if seen.iter().any(|seen| seen.text == option.text) {
                self.arguments(
                    option.range,
                    tag,
                    format!("`{name}` takes `{}` once", option.text),
                );
                return Err(Unsure);
            }
            match &*option.text {
                "with" => {
                    if self.token_kwargs(&mut remaining, true)?.is_empty() {
                        self.arguments(option.range, tag, "`with` needs at least one `name=value`");
                        return Err(Unsure);
                    }
                }
                "count" => {
                    // a dictionary: a name given twice counts once
                    let mut names = self.token_kwargs(&mut remaining, true)?;
                    names.sort_unstable();
                    names.dedup();
                    if names.len() != 1 {
                        self.arguments(option.range, tag, "`count` takes exactly one `name=value`");
                        return Err(Unsure);
                    }
                }
                "context" => {
                    let [value, rest @ ..] = remaining else {
                        self.arguments(option.range, tag, "`context` needs a value");
                        return Err(Unsure);
                    };
                    remaining = rest;
                    if !self.filter(value) {
                        return Err(Unsure);
                    }
                }
                "trimmed" => {}
                "asvar" => {
                    let [_, rest @ ..] = remaining else {
                        self.arguments(option.range, tag, "`asvar` needs a name");
                        return Err(Unsure);
                    };
                    remaining = rest;
                }
                _ => {
                    self.arguments(
                        option.range,
                        tag,
                        format!(
                            "`{name}` takes `with`, `count`, `context`, `trimmed` and `asvar`, not `{}`",
                            option.text
                        ),
                    );
                    return Err(Unsure);
                }
            }
            seen.push(option);
        }
        Ok(seen.iter().any(|option| option.is("count")))
    }

    /// the text and the variables `{% blocktranslate %}` takes after `before`:
    /// the contents of the token that ended them, and the token where it is a tag
    /// or a `{# #}`
    ///
    /// django compares the contents whatever the token is, so where the template
    /// runs out it is the last text or variable that is read for the closing tag
    fn text_until_tag(&mut self, before: Token) -> (&'s str, Option<Token>) {
        let mut last = before;
        while let Some(&next) = self.tokens.get(self.position) {
            self.position += 1;
            if next.kind != TokenKind::Variable {
                return (&self.source[next.contents], Some(next));
            }
            last = next;
        }

        let tail = &self.source[last.range.end().to_usize()..];
        if tail.is_empty() {
            (&self.source[last.contents], None)
        } else {
            (tail.trim_matches(is_space), None)
        }
    }

    fn for_arguments(&mut self, token: Token, bits: &[Bit<'s>]) {
        let tag = DjangoTag::For;
        let sequence = match bits {
            [_, targets @ .., word, sequence, last] if last.is("reversed") && bits.len() >= 4 => {
                word.is("in").then_some((targets, sequence))
            }
            [_, targets @ .., word, sequence] if bits.len() >= 4 => {
                word.is("in").then_some((targets, sequence))
            }
            _ => None,
        };
        let Some((targets, sequence)) = sequence else {
            self.arguments(token.range, tag, "`for` is written `for x in y`");
            return;
        };

        // `re.split(" *, *", " ".join(targets))`
        let joined = targets
            .iter()
            .map(|target| &*target.text)
            .collect::<Vec<_>>()
            .join(" ");
        let invalid = joined.split(',').any(|target| {
            let target = target.trim_matches(' ');
            target.is_empty() || target.contains([' ', '"', '\'', '|'])
        });
        if invalid {
            let range = match targets {
                [first, .., last] => first.range.cover(last.range),
                [only] => only.range,
                [] => token.range,
            };
            self.arguments(
                range,
                tag,
                "`for` takes names to loop over, separated by commas",
            );
            return;
        }

        self.filter(sequence);
    }

    /// `TemplateIfParser(parser, bits).parse()` for an `{% if %}` or an `{% elif %}`
    fn condition(&mut self, token: Token) -> Result<(), Stop> {
        let bits = self.split(token)?;

        let mut words = Vec::new();
        let mut bits = bits[1..].iter().peekable();
        while let Some(bit) = bits.next() {
            let word = match &*bit.text {
                "is" if bits.next_if(|next| next.is("not")).is_some() => Word::Infix(10),
                "not" if bits.next_if(|next| next.is("in")).is_some() => Word::Infix(9),
                "or" => Word::Infix(6),
                "and" => Word::Infix(7),
                "not" => Word::Not,
                "in" => Word::Infix(9),
                "is" | "==" | "!=" | ">" | ">=" | "<" | "<=" => Word::Infix(10),
                _ => {
                    self.filter(bit);
                    Word::Value
                }
            };
            words.push(word);
        }

        let mut words = words.into_iter().peekable();
        if expression(&mut words, 0).is_none() || words.next().is_some() {
            self.arguments(
                token.contents,
                DjangoTag::If,
                "this condition is not one `if` can read",
            );
        }
        Ok(())
    }

    fn include(&mut self, token: Token, bits: &[Bit<'s>]) -> Result<(), Unsure> {
        let tag = DjangoTag::Include;
        let [_, template, options @ ..] = bits else {
            self.arguments(token.range, tag, "`include` needs the template to include");
            return Ok(());
        };

        let mut remaining = options;
        let (mut with, mut only) = (false, false);
        while let [option, rest @ ..] = remaining {
            remaining = rest;
            let seen = match &*option.text {
                "with" => &mut with,
                "only" => &mut only,
                _ => {
                    self.arguments(
                        option.range,
                        tag,
                        format!("`include` takes `with` and `only`, not `{}`", option.text),
                    );
                    return Ok(());
                }
            };
            if std::mem::replace(seen, true) {
                self.arguments(
                    option.range,
                    tag,
                    format!("`include` takes `{}` once", option.text),
                );
                return Ok(());
            }
            if option.is("with") && self.token_kwargs(&mut remaining, false)?.is_empty() {
                self.arguments(option.range, tag, "`with` needs at least one `name=value`");
                return Ok(());
            }
        }

        if !is_relative(&template.text) {
            self.filter(template);
        }
        Ok(())
    }

    fn url(&mut self, token: Token, bits: &[Bit<'s>]) -> Result<(), Unsure> {
        let [_, name, arguments @ ..] = bits else {
            self.arguments(
                token.range,
                DjangoTag::Url,
                "`url` needs the name of a route",
            );
            return Ok(());
        };
        self.filter(name);

        for argument in without_target(arguments) {
            let (_, value) = self.keyword(argument)?;
            self.filter_expression(&value.text, Place::of(&value));
        }
        Ok(())
    }

    fn with(&mut self, token: Token, bits: &[Bit<'s>]) -> Result<(), Unsure> {
        let tag = DjangoTag::With;
        let mut remaining = &bits[1..];

        if self.token_kwargs(&mut remaining, true)?.is_empty() {
            self.arguments(token.range, tag, "`with` needs at least one `name=value`");
        } else if let Some(extra) = remaining.first() {
            self.arguments(
                extra.range,
                tag,
                format!("`with` takes `name=value`, not `{}`", extra.text),
            );
        }
        Ok(())
    }

    /// `token_kwargs(bits, parser, support_legacy)`: read `name=value` words off
    /// the front of `bits`, or with `legacy` the older `value as name and …`,
    /// and say how many were read
    fn token_kwargs(
        &mut self,
        bits: &mut &[Bit<'s>],
        legacy: bool,
    ) -> Result<Vec<CompactString>, Unsure> {
        let mut read = Vec::new();
        let Some(first) = bits.first() else {
            return Ok(read);
        };
        let keywords = self.keyword(first)?.0;
        let legacy = legacy && matches!(*bits, [_, word, _, ..] if word.is("as"));
        if !keywords && !legacy {
            return Ok(read);
        }

        while let Some(first) = bits.first() {
            if keywords {
                let (true, value) = self.keyword(first)? else {
                    return Ok(read);
                };
                *bits = &bits[1..];
                self.filter_expression(&value.text, Place::of(&value));
                let name = &first.text[..first.text.len() - value.text.len() - 1];
                read.push(name.to_compact_string());
            } else {
                let [value, word, name, rest @ ..] = *bits else {
                    return Ok(read);
                };
                if !word.is("as") {
                    return Ok(read);
                }
                *bits = rest;
                self.filter(value);
                read.push(name.text.to_compact_string());
            }

            if !keywords && let [word, rest @ ..] = *bits {
                if !word.is("and") {
                    return Ok(read);
                }
                *bits = rest;
            }
        }
        Ok(read)
    }

    /// `parser.compile_filter(bit)`, and whether it was read the way django reads it
    fn filter(&mut self, bit: &Bit<'_>) -> bool {
        !matches!(
            self.read_expression(&bit.text, Place::of(bit)),
            Read::Unsure
        )
    }

    /// `FilterExpression(text, parser)`, and the filters it names where django
    /// would have compiled it
    fn filter_expression(&mut self, text: &str, place: Place) -> Vec<(CompactString, TextRange)> {
        match self.read_expression(text, place) {
            Read::Compiled(filters) => filters,
            Read::Refused | Read::Unsure => Vec::new(),
        }
    }

    /// [`keyword`], noting a word left alone
    fn keyword<'b>(&mut self, bit: &'b Bit<'_>) -> Result<(bool, Bit<'b>), Unsure> {
        keyword(bit).inspect_err(|Unsure| self.unread = true)
    }

    fn read_expression(&mut self, text: &str, place: Place) -> Read {
        let read = self.read_expression_as_django(text, place);
        if matches!(read, Read::Unsure) {
            self.unread = true;
        }
        read
    }

    fn read_expression_as_django(&mut self, text: &str, place: Place) -> Read {
        let bytes = text.as_bytes();
        let mut filters = Vec::new();

        // `^(?P<constant>…)|^(?P<var>[\w\.\+-]+)`
        let mut upto = match constant_end(text, 0) {
            Some(end) => end,
            None => {
                let Ok(end) = variable_end(text, 0) else {
                    return Read::Unsure;
                };
                if end == 0 {
                    if text.is_empty() {
                        return Read::Compiled(filters);
                    }
                    return self.unparsed(text, 0, place);
                }
                if let Err(why) = variable(&text[..end]) {
                    self.refuse(place.range(0, end), Refusal::Expression(why));
                    return Read::Refused;
                }
                end
            }
        };

        // `\s*\|\s*(?P<filter_name>\w+)(?::(?:(?P<constant_arg>…)|(?P<var_arg>[\w\.\+-]+)))?`
        while upto < text.len() {
            let spaces = |from: usize| {
                from + text[from..].len() - text[from..].trim_start_matches(is_space).len()
            };

            let pipe = spaces(upto);
            if bytes.get(pipe) != Some(&b'|') {
                return self.unparsed(text, upto, place);
            }
            let start = spaces(pipe + 1);
            let Ok(end) = word_end(text, start) else {
                return Read::Unsure;
            };
            if end == start {
                return self.unparsed(text, upto, place);
            }
            let name = &text[start..end];

            let mut given = 1;
            upto = end;
            if bytes.get(end) == Some(&b':') {
                if let Some(end) = constant_end(text, end + 1) {
                    given = 2;
                    upto = end;
                } else {
                    let Ok(argument) = variable_end(text, end + 1) else {
                        return Read::Unsure;
                    };
                    if argument > end + 1 {
                        if let Err(why) = variable(&text[end + 1..argument]) {
                            self.refuse(place.range(end + 1, argument), Refusal::Expression(why));
                            return Read::Refused;
                        }
                        given = 2;
                        upto = argument;
                    }
                }
            }

            let range = place.range(start, end);
            // a filter whose function wasn't read takes what it is given
            let Some(takes) = self.scope.filters.get(name).copied() else {
                self.refuse(range, Refusal::UnknownFilter(name.to_compact_string()));
                return Read::Refused;
            };
            if let Some(takes) = takes
                && (given < takes.fewest || given > takes.most)
            {
                self.refuse(
                    range,
                    Refusal::FilterArguments {
                        name: name.to_compact_string(),
                        takes,
                        given,
                    },
                );
            }
            filters.push((name.to_compact_string(), range));
        }

        Read::Compiled(filters)
    }

    /// the text from `upto` on is nothing django's expression takes
    fn unparsed(&mut self, text: &str, upto: usize, place: Place) -> Read {
        let rest = text[upto..].trim_start_matches(is_space);
        let message = if upto == 0 {
            format!("`{rest}` is not a variable or a literal")
        } else {
            format!("`{rest}` cannot follow `{}`", &text[..upto])
        };
        self.refuse(
            place.range(text.len() - rest.len(), text.len()),
            Refusal::Expression(message),
        );
        Read::Refused
    }
}

/// what reading an expression came to
enum Read {
    /// django compiles it, with these filters
    Compiled(Vec<(CompactString, TextRange)>),
    Refused,
    Unsure,
}

/// the arguments of a tag that may end in `as name`, without it
fn without_target<'b, 's>(bits: &'b [Bit<'s>]) -> &'b [Bit<'s>] {
    match bits {
        [rest @ .., word, _] if word.is("as") => rest,
        all => all,
    }
}

/// whether a template name is one `construct_relative_path` rewrites against
/// the name the template was loaded under, which isn't known here
fn is_relative(name: &str) -> bool {
    let name = name.trim_matches(['\'', '"']);
    name.starts_with("./") || name.starts_with("../")
}

/// `kwarg_re.match(bit)`, `(?:(\w+)=)?(.+)`: whether the bit is a `name=value`,
/// and its value
fn keyword<'b>(bit: &'b Bit<'_>) -> Result<(bool, Bit<'b>), Unsure> {
    let text = &*bit.text;
    let name = word_end(text, 0)?;

    if name > 0 && text.as_bytes().get(name) == Some(&b'=') && text.len() > name + 1 {
        let value = &text[name + 1..];
        let range = match &bit.text {
            Cow::Borrowed(_) => {
                TextRange::new(bit.range.end() - TextSize::of(value), bit.range.end())
            }
            Cow::Owned(_) => bit.range,
        };
        let text = match &bit.text {
            Cow::Borrowed(text) => Cow::Borrowed(&text[name + 1..]),
            Cow::Owned(_) => Cow::Owned(value.to_string()),
        };
        return Ok((true, Bit { text, range }));
    }

    Ok((
        false,
        Bit {
            text: bit.text.clone(),
            range: bit.range,
        },
    ))
}

/// where a run of `\w` starting at `from` ends
fn word_end(text: &str, from: usize) -> Result<usize, Unsure> {
    run_end(text, from, |_| false)
}

/// where a run of `[\w\.\+-]` starting at `from` ends
fn variable_end(text: &str, from: usize) -> Result<usize, Unsure> {
    run_end(text, from, |byte| matches!(byte, b'.' | b'+' | b'-'))
}

fn run_end(text: &str, from: usize, also: impl Fn(u8) -> bool) -> Result<usize, Unsure> {
    for (index, char) in text[from..].char_indices() {
        if !char.is_ascii() {
            return Err(Unsure);
        }
        let byte = char as u8;
        if !(byte.is_ascii_alphanumeric() || byte == b'_' || also(byte)) {
            return Ok(from + index);
        }
    }
    Ok(text.len())
}

/// where the constant string starting at `from` ends, if one starts there: a
/// quoted string, or one marked for translation with `_( )`
fn constant_end(text: &str, from: usize) -> Option<usize> {
    let rest = &text[from..];
    if let Some(inner) = rest.strip_prefix("_(") {
        let end = quoted_end(inner, 0)?;
        return inner[end..].starts_with(')').then_some(from + 2 + end + 1);
    }
    quoted_end(rest, 0).map(|end| from + end)
}

/// what `Variable(var)` raises for a run of `[\w\.\+-]` that isn't a number
fn variable(var: &str) -> Result<(), String> {
    if is_number(var) {
        return Ok(());
    }
    if var.starts_with('_') || var.contains("._") {
        return Err(format!(
            "`{var}`: a variable or an attribute cannot start with an underscore"
        ));
    }
    if let Some(sign) = var.chars().find(|char| matches!(char, '+' | '-')) {
        return Err(format!("`{var}`: a variable cannot hold a `{sign}`"));
    }
    Ok(())
}

/// whether `Variable` takes `var` for a number: `float(var)` where it holds a
/// `.` or an `e` and doesn't end in a `.`, `int(var)` otherwise
fn is_number(var: &str) -> bool {
    let unsigned = var.strip_prefix(['+', '-']).unwrap_or(var);

    if !var.contains(['.', 'e', 'E']) {
        return digits_end(unsigned) == Some(unsigned.len());
    }
    if var.ends_with('.') {
        return false;
    }

    // `digitpart ["." [digitpart]] [exponent]` or `"." digitpart [exponent]`
    let mut rest = unsigned;
    let whole = digits_end(rest);
    rest = &rest[whole.unwrap_or(0)..];
    let mut fraction = None;
    if let Some(after) = rest.strip_prefix('.') {
        fraction = digits_end(after);
        rest = &after[fraction.unwrap_or(0)..];
    }
    if whole.is_none() && fraction.is_none() {
        return false;
    }
    if let Some(exponent) = rest.strip_prefix(['e', 'E']) {
        let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        return digits_end(exponent) == Some(exponent.len());
    }
    rest.is_empty()
}

/// where python's `digit (["_"] digit)*` starting `text` ends, if it starts it
fn digits_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if !bytes.first()?.is_ascii_digit() {
        return None;
    }

    let mut end = 1;
    loop {
        match (bytes.get(end), bytes.get(end + 1)) {
            (Some(byte), _) if byte.is_ascii_digit() => end += 1,
            (Some(b'_'), Some(byte)) if byte.is_ascii_digit() => end += 2,
            _ => return Some(end),
        }
    }
}

/// a word of an `{% if %}` condition, as `smartif` sees it
#[derive(Clone, Copy)]
enum Word {
    /// a variable or a literal
    Value,
    /// an infix operator and how tightly it binds
    Infix(u8),
    Not,
}

impl Word {
    /// `lbp`
    fn binds(self) -> u8 {
        match self {
            Self::Value => 0,
            Self::Infix(binds) => binds,
            Self::Not => 8,
        }
    }
}

/// `IfParser.expression(rbp)`: `None` where it raises
fn expression(
    words: &mut std::iter::Peekable<impl Iterator<Item = Word>>,
    binds: u8,
) -> Option<()> {
    // `nud`
    match words.next()? {
        Word::Value => {}
        Word::Not => expression(words, 8)?,
        Word::Infix(_) => return None,
    }

    // `led`
    while let Some(next) = words.next_if(|next| binds < next.binds()) {
        match next {
            Word::Infix(binds) => expression(words, binds)?,
            Word::Not | Word::Value => return None,
        }
    }
    Some(())
}
