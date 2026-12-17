//! pins that every tracked function of pytest support is on one side of the boundary
//! [`super::project`] draws, read off the support's own source
//!
//! a tracked function is either a home query, whose body enters a [`HomeComputation`] as its first
//! statement, or a project query: a private `*_query` function reached only through a plain
//! function of its name without the suffix, whose body asserts that no home computation is under
//! way ([`assert_outside_home`]) and then calls it. a query that reads syntax alone is a home query
//! too, so that a read of the project it gains later is caught where inference reaches it. each
//! guard and assertion names the function it is the first statement of by its path below
//! `types::dedicated`, so no two computations share a name. the items a body declares before its
//! first statement, which run nothing, are passed over
//!
//! the closures a tracked attribute holds, `cycle_fn` and `cycle_initial`, run outside the body and
//! its guard, so they name no function of pytest support. what they reach through code outside it
//! is not seen
//!
//! the source is read as tokens rather than parsed: comments and the contents of literals are
//! never read as code, every attribute is read as a whole, and any other use of the word `tracked`
//! fails, as does a guard or an assertion named other than to call it, so a tracked function
//! cannot be declared, nor a guard spelled, in a way this does not see
//!
//! [`HomeComputation`]: super::project::HomeComputation
//! [`assert_outside_home`]: super::project::assert_outside_home

#![expect(
    clippy::disallowed_methods,
    reason = "the crate's own source is read off the disk, which no `System` holds"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// the classified tracked functions of pytest support
#[derive(Debug, Default)]
pub(super) struct Classification {
    /// the paths of the home queries
    pub(super) home: BTreeSet<String>,
    /// the names of the project queries, as salsa names them
    pub(super) project: BTreeSet<String>,
}

/// classifies every tracked function of the modules of pytest support, failing with every one
/// that is on neither side of the boundary
pub(super) fn classify_pytest_support() -> Result<Classification, Vec<String>> {
    let dedicated = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/types/dedicated");
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&dedicated).expect("the dedicated modules are readable") {
        let path = entry.expect("the dedicated modules are readable").path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("pytest"))
        {
            collect_sources(&path, &mut paths);
        }
    }
    paths.sort();
    let sources: Vec<(String, String)> = paths
        .iter()
        .map(|path| {
            let relative = path
                .strip_prefix(&dedicated)
                .expect("a source below the dedicated modules")
                .to_string_lossy()
                .replace('\\', "/");
            let source = std::fs::read_to_string(path).expect("a module of pytest support");
            (relative, source)
        })
        .collect();
    let files: Vec<(&str, &str)> = sources
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_str()))
        .collect();
    classify(&files)
}

fn collect_sources(path: &Path, paths: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for entry in std::fs::read_dir(path).expect("a directory of pytest support is readable") {
            collect_sources(
                &entry
                    .expect("a directory of pytest support is readable")
                    .path(),
                paths,
            );
        }
    } else if path.extension().is_some_and(|extension| extension == "rs") {
        paths.push(path.to_path_buf());
    }
}

/// the path of the module a source file below `types/dedicated` defines, `pytest/fixtures/names.rs`
/// as `pytest::fixtures::names`
fn module_path(file: &str) -> Vec<String> {
    let mut segments: Vec<String> = file
        .trim_end_matches(".rs")
        .split('/')
        .map(str::to_owned)
        .collect();
    if segments.last().is_some_and(|last| last == "mod") {
        segments.pop();
    }
    segments
}

/// classifies the tracked functions of `files`, each a path below `types/dedicated` and its source
fn classify(files: &[(&str, &str)]) -> Result<Classification, Vec<String>> {
    let mut errors = Vec::new();
    let mut functions = Vec::new();
    let mut calls = Vec::new();
    let mut test_modules = Vec::new();
    let mut attribute_names = Vec::new();
    let mut identifiers: BTreeMap<String, usize> = BTreeMap::new();
    for (file, source) in files {
        match lex(source) {
            Ok(tokens) => {
                for token in &tokens {
                    if let Kind::Ident(name) = &token.kind {
                        *identifiers.entry(name.clone()).or_default() += 1;
                    }
                }
                let mut reader = Reader {
                    file,
                    tokens: &tokens,
                    module: module_path(file),
                    functions: Vec::new(),
                    calls: Vec::new(),
                    test_modules: Vec::new(),
                    attribute_names: Vec::new(),
                    errors: &mut errors,
                };
                reader.read();
                let Reader {
                    functions: read,
                    calls: called,
                    test_modules: tests,
                    attribute_names: names,
                    ..
                } = reader;
                functions.extend(read);
                calls.extend(called);
                test_modules.extend(tests);
                attribute_names.extend(
                    names
                        .into_iter()
                        .map(|(index, names)| (*file, tokens[index].line, names)),
                );
            }
            Err((line, error)) => errors.push(format!("{file}:{line}: {error}")),
        }
    }

    // a module a parent declares `#[cfg(test)] mod name;` is compiled only for tests, as is all
    // its source
    let in_test_module = |file: &str| {
        let module = module_path(file);
        test_modules
            .iter()
            .any(|test: &Vec<String>| module.starts_with(test))
    };
    for function in &mut functions {
        function.test |= in_test_module(function.file);
    }
    for call in &mut calls {
        call.test |= in_test_module(call.file);
    }

    // the closures of a tracked attribute, `cycle_fn` and `cycle_initial`, run outside the body
    // and its guard, so a function of pytest support they call enters its own. a method is
    // called through its receiver or its type, which this reads as no call
    let unguarded: BTreeSet<&str> = functions
        .iter()
        .filter(|function| {
            !function.method && !function.test && !matches!(function.first, First::Home { .. })
        })
        .map(|function| function.name.as_str())
        .collect();
    for (file, line, names) in &attribute_names {
        for name in names {
            if unguarded.contains(name.as_str()) {
                errors.push(format!(
                    "{file}:{line}: a `#[salsa::tracked]` attribute names `{name}`, a function of \
                     pytest support that enters no `HomeComputation`, which its closures call \
                     outside the guard of the function they belong to"
                ));
            }
        }
    }

    // every guard and assertion opens the function it names
    let opening: BTreeSet<(&str, usize)> = functions
        .iter()
        .filter_map(|function| match &function.first {
            First::Home { call, .. } | First::Assert { call, .. } => Some((function.file, *call)),
            First::Other => None,
        })
        .collect();
    for call in &calls {
        if !call.test && !opening.contains(&(call.file, call.index)) {
            errors.push(format!(
                "{}:{}: `{}` is called other than as the first statement of a function",
                call.file, call.line, call.callee
            ));
        }
    }
    let mut named: BTreeMap<&str, usize> = BTreeMap::new();
    for function in functions.iter().filter(|function| !function.test) {
        let (First::Home { name, .. } | First::Assert { name, .. }) = &function.first else {
            continue;
        };
        if *name != function.path {
            errors.push(format!(
                "{}:{}: `{}` names its computation `{name}`, not its path `{}`",
                function.file, function.line, function.name, function.path
            ));
        }
        *named.entry(name.as_str()).or_default() += 1;
    }
    for (name, count) in named {
        if count > 1 {
            errors.push(format!("{count} computations are named `{name}`"));
        }
    }

    let mut classification = Classification::default();
    for function in functions.iter().filter(|function| function.is_tracked) {
        let at = format!("{}:{}", function.file, function.line);
        if matches!(function.first, First::Home { .. }) {
            classification.home.insert(function.path.clone());
            continue;
        }
        let Some(wrapper_path) = function.path.strip_suffix("_query") else {
            errors.push(format!(
                "{at}: the tracked function `{}` neither enters a `HomeComputation` as its first \
                 statement nor is a `*_query` function behind a wrapper that asserts it runs \
                 outside home",
                function.name
            ));
            continue;
        };
        if function.public {
            errors.push(format!(
                "{at}: the project query `{}` is public, so it may be called past its wrapper",
                function.name
            ));
        }
        let wrappers: Vec<&Function> = functions
            .iter()
            .filter(|wrapper| wrapper.file == function.file && wrapper.path == wrapper_path)
            .collect();
        let [wrapper] = &wrappers[..] else {
            errors.push(format!(
                "{at}: the project query `{}` has {} wrappers named `{wrapper_path}`, not one",
                function.name,
                wrappers.len()
            ));
            continue;
        };
        if wrapper.is_tracked
            || !matches!(wrapper.first, First::Assert { .. })
            || wrapper.rest.as_deref() != Some(function.name.as_str())
        {
            errors.push(format!(
                "{}:{}: `{}`, the wrapper of the project query `{}`, is not a plain function \
                 that asserts it runs outside home and then only calls the query",
                wrapper.file, wrapper.line, wrapper.name, function.name
            ));
        }
        let uses = identifiers.get(&function.name).copied().unwrap_or_default();
        if uses != 2 {
            errors.push(format!(
                "{at}: the project query `{}` is named {uses} times, where its definition and its \
                 wrapper's call are the only uses that keep every call behind the assertion",
                function.name
            ));
        }
        classification.project.insert(function.name.clone());
    }
    if errors.is_empty() {
        Ok(classification)
    } else {
        Err(errors)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Ident(String),
    /// a string literal's contents as written, or a character or byte literal
    Literal(String),
    Number,
    Lifetime,
    Punct(char),
}

#[derive(Debug)]
struct Token {
    kind: Kind,
    line: usize,
}

impl Token {
    fn is_punct(&self, punct: char) -> bool {
        self.kind == Kind::Punct(punct)
    }

    fn is_ident(&self, ident: &str) -> bool {
        matches!(&self.kind, Kind::Ident(name) if name == ident)
    }

    fn ident(&self) -> Option<&str> {
        match &self.kind {
            Kind::Ident(name) => Some(name),
            _ => None,
        }
    }
}

/// the tokens of `source`, without its comments, or the line and reason it cannot be read
fn lex(source: &str) -> Result<Vec<Token>, (usize, &'static str)> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut line = 1;
    let mut at = 0;
    let peek = |at: usize| chars.get(at).copied();
    while let Some(char) = peek(at) {
        let start_line = line;
        if char == '\n' {
            line += 1;
            at += 1;
        } else if char.is_whitespace() {
            at += 1;
        } else if char == '/' && peek(at + 1) == Some('/') {
            while peek(at).is_some_and(|char| char != '\n') {
                at += 1;
            }
        } else if char == '/' && peek(at + 1) == Some('*') {
            let mut depth = 0;
            loop {
                match (peek(at), peek(at + 1)) {
                    (Some('/'), Some('*')) => {
                        depth += 1;
                        at += 2;
                    }
                    (Some('*'), Some('/')) => {
                        depth -= 1;
                        at += 2;
                        if depth == 0 {
                            break;
                        }
                    }
                    (Some(char), _) => {
                        if char == '\n' {
                            line += 1;
                        }
                        at += 1;
                    }
                    (None, _) => return Err((start_line, "an unterminated block comment")),
                }
            }
        } else if let Some(hashes) = raw_string_start(&chars, at) {
            // `r"`, `r#"`, `br#"`, `cr"`: the prefix, the hashes and the quote
            let prefix = if char == 'r' { 1 } else { 2 };
            at += prefix + hashes + 1;
            let content_start = at;
            loop {
                match peek(at) {
                    Some('"') if (1..=hashes).all(|offset| peek(at + offset) == Some('#')) => {
                        break;
                    }
                    Some(char) => {
                        if char == '\n' {
                            line += 1;
                        }
                        at += 1;
                    }
                    None => return Err((start_line, "an unterminated raw string")),
                }
            }
            let content: String = chars[content_start..at].iter().collect();
            at += 1 + hashes;
            tokens.push(Token {
                kind: Kind::Literal(content),
                line: start_line,
            });
        } else if char == '"' || (matches!(char, 'b' | 'c') && peek(at + 1) == Some('"')) {
            at += if char == '"' { 1 } else { 2 };
            let content_start = at;
            loop {
                match peek(at) {
                    Some('"') => break,
                    Some('\\') => {
                        if peek(at + 1) == Some('\n') {
                            line += 1;
                        }
                        at += 2;
                    }
                    Some(char) => {
                        if char == '\n' {
                            line += 1;
                        }
                        at += 1;
                    }
                    None => return Err((start_line, "an unterminated string")),
                }
            }
            let content: String = chars[content_start..at].iter().collect();
            at += 1;
            tokens.push(Token {
                kind: Kind::Literal(content),
                line: start_line,
            });
        } else if char == '\'' || (char == 'b' && peek(at + 1) == Some('\'')) {
            let quote = if char == '\'' { at } else { at + 1 };
            let is_char = peek(quote + 1) == Some('\\') || peek(quote + 2) == Some('\'');
            if is_char {
                at = quote + 1;
                loop {
                    match peek(at) {
                        Some('\'') => break,
                        Some('\\') => at += 2,
                        Some(_) => at += 1,
                        None => return Err((start_line, "an unterminated character")),
                    }
                }
                at += 1;
                tokens.push(Token {
                    kind: Kind::Literal(String::new()),
                    line: start_line,
                });
            } else {
                at = quote + 1;
                while peek(at).is_some_and(|char| char.is_alphanumeric() || char == '_') {
                    at += 1;
                }
                tokens.push(Token {
                    kind: Kind::Lifetime,
                    line: start_line,
                });
            }
        } else if char.is_alphabetic() || char == '_' {
            // a raw identifier, `r#type`, is read as the identifier it spells
            if char == 'r'
                && peek(at + 1) == Some('#')
                && peek(at + 2).is_some_and(|char| char.is_alphabetic() || char == '_')
            {
                at += 2;
            }
            let start = at;
            while peek(at).is_some_and(|char| char.is_alphanumeric() || char == '_') {
                at += 1;
            }
            tokens.push(Token {
                kind: Kind::Ident(chars[start..at].iter().collect()),
                line: start_line,
            });
        } else if char.is_ascii_digit() {
            while peek(at).is_some_and(|char| char.is_alphanumeric() || char == '_') {
                at += 1;
            }
            tokens.push(Token {
                kind: Kind::Number,
                line: start_line,
            });
        } else {
            at += 1;
            tokens.push(Token {
                kind: Kind::Punct(char),
                line: start_line,
            });
        }
    }
    Ok(tokens)
}

/// the number of hashes of the raw string literal starting at `at`, if one does
fn raw_string_start(chars: &[char], at: usize) -> Option<usize> {
    let after_prefix = match (chars.get(at), chars.get(at + 1)) {
        (Some('r'), _) => at + 1,
        (Some('b' | 'c'), Some('r')) => at + 2,
        _ => return None,
    };
    let hashes = chars[after_prefix..]
        .iter()
        .take_while(|char| **char == '#')
        .count();
    (chars.get(after_prefix + hashes) == Some(&'"')).then_some(hashes)
}

/// a function of the source, with what its body starts with
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is a separate fact about the function"
)]
struct Function<'a> {
    file: &'a str,
    line: usize,
    name: String,
    /// the path of the function below `types::dedicated`, `pytest::nodes::module_collection`
    path: String,
    is_tracked: bool,
    public: bool,
    /// whether the function is declared in an `impl` block or a trait
    method: bool,
    /// whether the function is in a module compiled only for tests
    test: bool,
    first: First,
    /// the function the body calls, and does nothing else, after its first statement asserts
    rest: Option<String>,
}

/// what the body of a function starts with
#[derive(Debug)]
enum First {
    /// `let _home = HomeComputation::enter("name");`
    Home {
        name: String,
        call: usize,
    },
    /// `assert_outside_home("name");`, followed by the statement at `next`
    Assert {
        name: String,
        call: usize,
        next: usize,
    },
    Other,
}

/// a call of `HomeComputation::enter` or `assert_outside_home`, at the token `index`
#[derive(Debug)]
struct Call<'a> {
    file: &'a str,
    line: usize,
    index: usize,
    callee: &'static str,
    test: bool,
}

/// an item whose braces are open at a point of the source
#[derive(Debug)]
struct Scope {
    /// the segment the item adds to the path of what it holds: a module's, a trait's or a
    /// function's name, or the type an `impl` block implements for
    name: Option<String>,
    /// the keyword that makes the item, `fn` for a function's body and none for a block
    item: &'static str,
    test: bool,
    /// the function whose body this is
    function: Option<usize>,
}

/// a function signature read up to its body
struct Signature {
    name: String,
    line: usize,
    public: bool,
    /// the index of the `{` that opens its body, if it has one
    body: Option<usize>,
}

struct Reader<'a, 't, 'e> {
    file: &'a str,
    tokens: &'t [Token],
    module: Vec<String>,
    functions: Vec<Function<'a>>,
    calls: Vec<Call<'a>>,
    /// the modules declared `#[cfg(test)] mod name;`, by their paths
    test_modules: Vec<Vec<String>>,
    /// the identifiers each tracked attribute names, at its token
    attribute_names: Vec<(usize, Vec<String>)>,
    errors: &'e mut Vec<String>,
}

impl Reader<'_, '_, '_> {
    fn error(&mut self, index: usize, message: impl std::fmt::Display) {
        let line = self.tokens.get(index).map_or(0, |token| token.line);
        self.errors.push(format!("{}:{line}: {message}", self.file));
    }

    fn read(&mut self) {
        let tokens = self.tokens;
        let mut scopes: Vec<Scope> = Vec::new();
        // where the item or statement under way starts, and the attributes it has read so far,
        // each with whether it is a tracked attribute
        let mut header = 0;
        let mut attributes: Vec<(usize, usize, bool)> = Vec::new();
        // the function whose signature has been read, waiting for its body to open
        let mut pending: Option<(usize, usize)> = None;
        let mut index = 0;
        while index < tokens.len() {
            let token = &tokens[index];
            let in_test = scopes.iter().any(|scope| scope.test);
            if token.is_punct('#') {
                let open = if tokens.get(index + 1).is_some_and(|next| next.is_punct('!')) {
                    index + 2
                } else {
                    index + 1
                };
                if tokens.get(open).is_some_and(|token| token.is_punct('[')) {
                    let Some(close) = self.matching(open) else {
                        self.error(index, "an unclosed attribute");
                        return;
                    };
                    let is_tracked = self.tracked_attribute(open + 1, close);
                    if is_tracked {
                        // a field, `RequestResolution { lookup: .. }` or `previous.lookup`, is
                        // no function
                        let names = (open + 1..close)
                            .filter(|at| {
                                let field = tokens[*at + 1].is_punct(':')
                                    && !tokens.get(*at + 2).is_some_and(|next| next.is_punct(':'));
                                !field && !tokens[*at - 1].is_punct('.')
                            })
                            .filter_map(|at| tokens[at].ident().map(str::to_owned))
                            .collect();
                        self.attribute_names.push((index, names));
                    }
                    attributes.push((open + 1, close, is_tracked));
                    index = close + 1;
                    continue;
                }
            }
            match &token.kind {
                Kind::Ident(word) if word == "tracked" => {
                    self.error(
                        index,
                        "`tracked` is named outside a `#[salsa::tracked]` attribute",
                    );
                }
                Kind::Ident(word) if word == "fn" && self.is_item_start(header, index) => {
                    let Some(signature) = self.signature(header, index) else {
                        self.error(index, "a function signature that cannot be read");
                        return;
                    };
                    let is_tracked = attributes.iter().any(|(_, _, is_tracked)| *is_tracked);
                    let test = in_test
                        || attributes
                            .iter()
                            .any(|(start, end, _)| self.is_cfg_test(*start, *end));
                    if is_tracked && signature.body.is_none() {
                        self.error(index, "a tracked function without a body");
                    }
                    let mut path = self.module.clone();
                    path.extend(scopes.iter().filter_map(|scope| scope.name.clone()));
                    path.push(signature.name.clone());
                    self.functions.push(Function {
                        file: self.file,
                        line: signature.line,
                        name: signature.name,
                        path: path.join("::"),
                        is_tracked,
                        public: signature.public,
                        method: scopes
                            .last()
                            .is_some_and(|scope| matches!(scope.item, "impl" | "trait")),
                        test,
                        first: First::Other,
                        rest: None,
                    });
                    let function = self.functions.len() - 1;
                    match signature.body {
                        Some(body) => {
                            pending = Some((function, body));
                            // the parameters may hold braces of patterns, which open no scope
                            index = body;
                        }
                        None => {
                            // a declaration without a body ends at its `;`
                            index = self.signature_end(index).unwrap_or(index + 1);
                        }
                    }
                    attributes.clear();
                    continue;
                }
                Kind::Ident(word)
                    if (word == "HomeComputation" || word == "assert_outside_home")
                        && tokens
                            .get(index + 1)
                            .is_some_and(|next| next.is_ident("as")) =>
                {
                    self.error(index, format!("`{word}` is imported under another name"));
                }
                Kind::Ident(word)
                    if word == "HomeComputation"
                        && tokens.get(index + 1).is_some_and(|next| next.is_punct(':'))
                        && tokens.get(index + 2).is_some_and(|next| next.is_punct(':'))
                        && tokens
                            .get(index + 3)
                            .is_some_and(|next| next.is_ident("enter"))
                        && !tokens.get(index + 4).is_some_and(|next| next.is_punct('(')) =>
                {
                    self.error(
                        index,
                        "`HomeComputation::enter` is named other than to call it",
                    );
                }
                Kind::Ident(word) if word == "assert_outside_home" => {
                    let defined = index > 0 && tokens[index - 1].is_ident("fn");
                    let called = tokens.get(index + 1).is_some_and(|next| next.is_punct('('));
                    let imported = tokens
                        .get(self.past_qualifiers(header, index))
                        .is_some_and(|token| token.is_ident("use"))
                        || scopes.iter().any(|scope| scope.item == "use");
                    if !defined && !called && !imported {
                        self.error(
                            index,
                            "`assert_outside_home` is named other than to call it",
                        );
                    }
                    if !defined && called {
                        self.calls.push(Call {
                            file: self.file,
                            line: token.line,
                            index,
                            callee: "assert_outside_home",
                            test: in_test,
                        });
                    }
                }
                Kind::Ident(word)
                    if word == "HomeComputation"
                        && tokens.get(index + 1).is_some_and(|next| next.is_punct(':'))
                        && tokens.get(index + 2).is_some_and(|next| next.is_punct(':'))
                        && tokens
                            .get(index + 3)
                            .is_some_and(|next| next.is_ident("enter"))
                        && tokens.get(index + 4).is_some_and(|next| next.is_punct('(')) =>
                {
                    self.calls.push(Call {
                        file: self.file,
                        line: token.line,
                        index,
                        callee: "HomeComputation::enter",
                        test: in_test,
                    });
                }
                Kind::Punct('{') => {
                    let scope = match pending.take() {
                        Some((function, body)) if body == index => {
                            self.functions[function].first = self.first_statement(index);
                            Scope {
                                name: Some(self.functions[function].name.clone()),
                                item: "fn",
                                test: self.functions[function].test,
                                function: Some(function),
                            }
                        }
                        _ => {
                            let (name, item) = self.block_item(header);
                            if attributes.iter().any(|(_, _, is_tracked)| *is_tracked)
                                && !matches!(item, "impl" | "struct")
                            {
                                self.error(index, "a tracked attribute on an item that is neither a function, an `impl` block nor a struct");
                            }
                            // an attribute of a match arm or a field makes no scope of a test
                            Scope {
                                name,
                                item,
                                test: in_test
                                    || !item.is_empty()
                                        && attributes
                                            .iter()
                                            .any(|(start, end, _)| self.is_cfg_test(*start, *end)),
                                function: None,
                            }
                        }
                    };
                    scopes.push(scope);
                    header = index + 1;
                    attributes.clear();
                }
                Kind::Punct('}') => {
                    let Some(scope) = scopes.pop() else {
                        self.error(index, "an unmatched `}`");
                        return;
                    };
                    if let Some(function) = scope.function {
                        let rest = self.wrapped_call(function, index);
                        self.functions[function].rest = rest;
                    }
                    header = index + 1;
                    attributes.clear();
                }
                Kind::Punct(';') => {
                    let (name, item) = self.block_item(header);
                    if item == "mod"
                        && let Some(name) = name
                        && (in_test
                            || attributes
                                .iter()
                                .any(|(start, end, _)| self.is_cfg_test(*start, *end)))
                    {
                        let mut path = self.module.clone();
                        path.extend(scopes.iter().filter_map(|scope| scope.name.clone()));
                        path.push(name);
                        self.test_modules.push(path);
                    }
                    if attributes.iter().any(|(_, _, is_tracked)| *is_tracked) && item != "struct" {
                        self.error(index, "a tracked attribute on an item that is neither a function, an `impl` block nor a struct");
                    }
                    header = index + 1;
                    attributes.clear();
                }
                _ => {}
            }
            index += 1;
        }
        if !scopes.is_empty() {
            self.error(tokens.len().saturating_sub(1), "an unclosed `{`");
        }
    }

    /// the index of the bracket closing the one at `open`
    fn matching(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for (index, token) in self.tokens.iter().enumerate().skip(open) {
            match token.kind {
                Kind::Punct('(' | '[' | '{') => depth += 1,
                Kind::Punct(')' | ']' | '}') => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(index);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// whether the attribute whose contents are the tokens `start..end` is a tracked one, which it
    /// must be spelled `salsa::tracked` to be where it names `tracked` at all
    fn tracked_attribute(&mut self, start: usize, end: usize) -> bool {
        let contents = &self.tokens[start..end];
        if !contents.iter().any(|token| token.is_ident("tracked")) {
            return false;
        }
        // a path from the crate root, `::salsa::tracked`, is the same attribute
        let path = match contents {
            [first, second, rest @ ..] if first.is_punct(':') && second.is_punct(':') => rest,
            _ => contents,
        };
        let spelled = path.len() >= 4
            && path[0].is_ident("salsa")
            && path[1].is_punct(':')
            && path[2].is_punct(':')
            && path[3].is_ident("tracked")
            && path.get(4).is_none_or(|next| next.is_punct('('))
            && !path[4..].iter().any(|token| token.is_ident("tracked"));
        if !spelled {
            self.error(
                start,
                "an attribute naming `tracked` that is not spelled `#[salsa::tracked]` or `#[salsa::tracked(...)]`",
            );
        }
        spelled
    }

    /// whether the attribute whose contents are the tokens `start..end` is `cfg(test)`
    fn is_cfg_test(&self, start: usize, end: usize) -> bool {
        let contents = &self.tokens[start..end];
        contents.len() == 4
            && contents[0].is_ident("cfg")
            && contents[1].is_punct('(')
            && contents[2].is_ident("test")
            && contents[3].is_punct(')')
    }

    /// the index past the visibility and qualifiers of the item whose header starts at `start`,
    /// its attributes skipped
    fn past_qualifiers(&self, start: usize, end: usize) -> usize {
        let tokens = self.tokens;
        let mut index = start;
        while index < end {
            let token = &tokens[index];
            if token.is_punct('#') {
                let open = if tokens.get(index + 1).is_some_and(|next| next.is_punct('!')) {
                    index + 2
                } else {
                    index + 1
                };
                match self.matching(open) {
                    Some(close) if close < end => index = close + 1,
                    _ => return index,
                }
            } else if token.is_ident("pub") {
                index += 1;
                if tokens.get(index).is_some_and(|next| next.is_punct('(')) {
                    match self.matching(index) {
                        Some(close) => index = close + 1,
                        None => return index,
                    }
                }
            } else if ["const", "async", "unsafe", "extern", "default"]
                .iter()
                .any(|qualifier| token.is_ident(qualifier))
                || matches!(token.kind, Kind::Literal(_))
            {
                index += 1;
            } else {
                return index;
            }
        }
        index
    }

    /// whether the `fn` at `index` starts an item, where all that comes before it in the item or
    /// statement under way since `header` is attributes, visibility and qualifiers
    fn is_item_start(&self, header: usize, index: usize) -> bool {
        self.past_qualifiers(header, index) == index
    }

    /// reads the signature of the function whose `fn` is at `index`, in the item starting at `header`
    fn signature(&self, header: usize, index: usize) -> Option<Signature> {
        let tokens = self.tokens;
        let name_token = tokens.get(index + 1)?;
        let name = name_token.ident()?.to_owned();
        // `pub(self)` is private
        let public = tokens[header..index].iter().enumerate().any(|(at, token)| {
            token.is_ident("pub")
                && !matches!(
                    tokens.get(header + at + 1..header + at + 4),
                    Some([open, word, close])
                        if open.is_punct('(') && word.is_ident("self") && close.is_punct(')')
                )
        });
        // the generics, which may hold a parenthesized bound, `F: Fn(u8) -> u8`
        let mut at = index + 2;
        let mut angles = 0usize;
        loop {
            let token = tokens.get(at)?;
            match token.kind {
                Kind::Punct('<') => angles += 1,
                Kind::Punct('>') if !tokens[at - 1].is_punct('-') => {
                    angles = angles.saturating_sub(1);
                }
                Kind::Punct('(') if angles == 0 => break,
                Kind::Punct('(') => at = self.matching(at)?,
                _ => {}
            }
            at += 1;
        }
        let parameters_end = self.matching(at)?;
        let mut body = None;
        let mut at = parameters_end + 1;
        while let Some(token) = tokens.get(at) {
            match token.kind {
                Kind::Punct('(' | '[') => at = self.matching(at)?,
                Kind::Punct('{') => {
                    body = Some(at);
                    break;
                }
                Kind::Punct(';') => break,
                _ => {}
            }
            at += 1;
        }
        Some(Signature {
            name,
            line: name_token.line,
            public,
            body,
        })
    }

    /// the index of the `;` ending the declaration without a body whose `fn` is at `index`
    fn signature_end(&self, index: usize) -> Option<usize> {
        self.tokens
            .iter()
            .enumerate()
            .skip(index)
            .find(|(_, token)| token.is_punct(';'))
            .map(|(at, _)| at)
    }

    /// the segment the item whose header starts at `header` adds to the path of what it holds,
    /// and the keyword that makes it
    fn block_item(&self, header: usize) -> (Option<String>, &'static str) {
        let tokens = self.tokens;
        let start = self.past_qualifiers(header, tokens.len());
        let Some(keyword) = tokens.get(start) else {
            return (None, "");
        };
        let name_after = || {
            tokens
                .get(start + 1)
                .and_then(Token::ident)
                .map(str::to_owned)
        };
        if keyword.is_ident("mod") {
            (name_after(), "mod")
        } else if keyword.is_ident("trait") {
            (name_after(), "trait")
        } else if keyword.is_ident("struct") {
            (None, "struct")
        } else if keyword.is_ident("impl") {
            (self.implemented_type(start + 1), "impl")
        } else if keyword.is_ident("use") {
            (None, "use")
        } else {
            (None, "")
        }
    }

    /// the name of the type an `impl` block implements for, whose header continues at `start`:
    /// the last identifier of its path outside angle brackets, after `for` where there is one
    fn implemented_type(&self, start: usize) -> Option<String> {
        let tokens = self.tokens;
        let mut angles = 0usize;
        let mut name = None;
        let mut at = start;
        while let Some(token) = tokens.get(at) {
            match &token.kind {
                Kind::Punct('{') => break,
                Kind::Punct('<') => angles += 1,
                Kind::Punct('>') if !tokens[at - 1].is_punct('-') => {
                    angles = angles.saturating_sub(1);
                }
                Kind::Ident(word) if angles == 0 && word == "where" => break,
                Kind::Ident(word) if angles == 0 && word == "for" => name = None,
                Kind::Ident(word) if angles == 0 => name = Some(word.clone()),
                _ => {}
            }
            at += 1;
        }
        name
    }

    /// what the body opening at the `{` at `open` starts with, past the items it declares first
    fn first_statement(&self, open: usize) -> First {
        let start = self.past_items(open + 1);
        let tokens = &self.tokens[start..];
        let call = |offset: usize| start + offset;
        // `let _home = <path>::HomeComputation::enter("name");`
        if tokens.first().is_some_and(|token| token.is_ident("let"))
            && tokens.get(1).is_some_and(|token| token.is_ident("_home"))
            && tokens.get(2).is_some_and(|token| token.is_punct('='))
        {
            let path = path_length(&tokens[3..], "HomeComputation");
            let at = 3 + path;
            if tokens
                .get(at)
                .is_some_and(|token| token.is_ident("HomeComputation"))
                && tokens.get(at + 1).is_some_and(|token| token.is_punct(':'))
                && tokens.get(at + 2).is_some_and(|token| token.is_punct(':'))
                && tokens
                    .get(at + 3)
                    .is_some_and(|token| token.is_ident("enter"))
                && let Some((name, _)) = literal_argument(&tokens[at + 4..])
            {
                return First::Home {
                    name,
                    call: call(at),
                };
            }
        }
        // `<path>::assert_outside_home("name");`
        let at = path_length(tokens, "assert_outside_home");
        if tokens
            .get(at)
            .is_some_and(|token| token.is_ident("assert_outside_home"))
            && let Some((name, length)) = literal_argument(&tokens[at + 1..])
        {
            return First::Assert {
                name,
                call: call(at),
                next: call(at + 1 + length),
            };
        }
        First::Other
    }

    /// the index past the items declared from `start` on, each with its attributes and visibility:
    /// an item ends at a `;` outside brackets, or one that holds a block, at the `}` closing it
    fn past_items(&self, start: usize) -> usize {
        const ITEMS: &[&str] = &[
            "const",
            "enum",
            "extern",
            "fn",
            "impl",
            "macro_rules",
            "mod",
            "static",
            "struct",
            "trait",
            "type",
            "union",
            "use",
        ];
        const BLOCK_ITEMS: &[&str] = &[
            "enum",
            "extern",
            "fn",
            "impl",
            "macro_rules",
            "mod",
            "struct",
            "trait",
            "union",
        ];
        let tokens = self.tokens;
        let mut start = start;
        loop {
            let keyword = self.past_qualifiers(start, tokens.len());
            let Some(word) = tokens.get(keyword).and_then(Token::ident) else {
                return start;
            };
            // `past_qualifiers` passes the `const` of `const NAME: T = value;` as it does that of
            // `const fn`
            let constant = keyword > start && tokens[keyword - 1].is_ident("const");
            // `union` and `macro_rules` are no keywords: `union.extend(..)` is a statement
            let item = match word {
                "union" => tokens
                    .get(keyword + 1)
                    .and_then(Token::ident)
                    .is_some_and(|name| name != "as"),
                "macro_rules" => tokens
                    .get(keyword + 1)
                    .is_some_and(|next| next.is_punct('!')),
                _ => ITEMS.contains(&word) || constant,
            };
            if !item {
                return start;
            }
            let block = BLOCK_ITEMS.contains(&word);
            let mut depth = 0usize;
            let mut at = keyword;
            let end = loop {
                let Some(token) = tokens.get(at) else {
                    return start;
                };
                match token.kind {
                    Kind::Punct('(' | '[' | '{') => depth += 1,
                    Kind::Punct(')' | ']') => depth = depth.saturating_sub(1),
                    Kind::Punct('}') => {
                        let Some(inner) = depth.checked_sub(1) else {
                            return start;
                        };
                        depth = inner;
                        if depth == 0 && block {
                            break at + 1;
                        }
                    }
                    Kind::Punct(';') if depth == 0 => break at + 1,
                    _ => {}
                }
                at += 1;
            };
            start = end;
        }
    }

    /// the function the body of `function`, closing at `close`, calls after its first statement
    /// asserts, where that call is all it does: `name(arguments)`, dereferenced or adapted by
    /// methods without arguments, `*name(arguments)` or `name(arguments).as_deref()`
    fn wrapped_call(&self, function: usize, close: usize) -> Option<String> {
        let First::Assert { next, .. } = self.functions[function].first else {
            return None;
        };
        let mut at = next;
        if self.tokens.get(at)?.is_punct('*') {
            at += 1;
        }
        let name = self.tokens.get(at)?.ident()?.to_owned();
        if !self.tokens.get(at + 1)?.is_punct('(') {
            return None;
        }
        let mut at = self.matching(at + 1)? + 1;
        while at < close {
            let [dot, _, open, end] = self.tokens.get(at..at + 4)? else {
                return None;
            };
            if !(dot.is_punct('.') && open.is_punct('(') && end.is_punct(')')) {
                return None;
            }
            self.tokens[at + 1].ident()?;
            at += 4;
        }
        (at == close).then_some(name)
    }
}

/// the number of tokens of the leading `segment::` path of `tokens` to the item `name`
fn path_length(tokens: &[Token], name: &str) -> usize {
    let mut length = 0;
    while tokens
        .get(length)
        .is_some_and(|token| token.ident().is_some_and(|ident| ident != name))
        && tokens
            .get(length + 1)
            .is_some_and(|token| token.is_punct(':'))
        && tokens
            .get(length + 2)
            .is_some_and(|token| token.is_punct(':'))
    {
        length += 3;
    }
    length
}

/// the string of `("name");` or `("name",);`, which `tokens` starts with, and the number of tokens
/// that spell it
fn literal_argument(tokens: &[Token]) -> Option<(String, usize)> {
    let (literal, length) = match tokens {
        [open, literal, close, end, ..]
            if open.is_punct('(') && close.is_punct(')') && end.is_punct(';') =>
        {
            (literal, 4)
        }
        [open, literal, comma, close, end, ..]
            if open.is_punct('(')
                && comma.is_punct(',')
                && close.is_punct(')')
                && end.is_punct(';') =>
        {
            (literal, 5)
        }
        _ => return None,
    };
    match &literal.kind {
        Kind::Literal(name) => Some((name.clone(), length)),
        _ => None,
    }
}

/// every tracked function of pytest support is a home query or a project query
#[test]
fn every_tracked_function_of_pytest_support_is_classified() {
    if let Err(errors) = classify_pytest_support() {
        panic!("{}", errors.join("\n"));
    }
}

/// each shape a tracked function may take on either side, inside modules and `impl` blocks, with
/// a guard a module compiled only for tests enters anywhere
#[test]
fn classifies_each_side_of_the_boundary() {
    let source = r#"
#[salsa::tracked(returns(ref), cycle_initial = |_, _| { None })]
pub(super) fn home<'db>(db: &'db dyn Db, Pattern { a, b }: Pattern) -> u8 {
    #[derive(Default)]
    struct Finder {
        found: [u8; 2],
    }
    impl Finder {
        fn find(&self) {}
    }
    const LIMIT: usize = 2;
    use std::fmt::{Debug, Display};
    let _home = super::project::HomeComputation::enter("pytest::a::home");
    fn nested() {}
    0
}

/// calls `reads_query`
pub(super) fn reads<'db>(db: &'db dyn Db) -> bool {
    super::project::assert_outside_home("pytest::a::reads");
    *reads_query(db)
}

#[salsa::tracked]
fn split<'db>(db: &'db dyn Db) -> bool {
    let _home = super::project::HomeComputation::enter(
        "pytest::a::split",
    );
    true
}

#[salsa::tracked]
fn reads_query<'db>(db: &'db dyn Db) -> bool {
    let text = "assert_outside_home(\"x\"); tracked";
    true
}

fn listed<'db>(db: &'db dyn Db) -> Option<&'db [u8]> {
    super::project::assert_outside_home("pytest::a::listed");
    listed_query(db).as_deref()
}

#[salsa::tracked(returns(ref))]
fn listed_query<'db>(db: &'db dyn Db) -> Option<Box<[u8]>> {
    None
}

fn quoted() {
    quote! { fn f() { #body } }
}

mod inner {
    struct Calls;

    #[salsa::tracked]
    impl<'db> Visitor<'db> for Calls {
        #[cfg(debug_assertions)]
        #[salsa :: tracked]
        fn method(self, db: &dyn Db) -> char {
            let _home = HomeComputation::enter("pytest::a::inner::Calls::method");
            '{'
        }
    }
}

#[cfg(test)]
mod tests {
    fn enters() {
        let _inference = HomeComputation::enter("type inference");
        assert_outside_home("anything");
    }
}
"#;
    let classification =
        classify(&[("pytest/a.rs", source)]).unwrap_or_else(|errors| panic!("{errors:#?}"));
    assert_eq!(
        classification.home.iter().collect::<Vec<_>>(),
        [
            "pytest::a::home",
            "pytest::a::inner::Calls::method",
            "pytest::a::split"
        ]
    );
    assert_eq!(
        classification.project.iter().collect::<Vec<_>>(),
        ["listed_query", "reads_query"]
    );
}

/// each way a tracked function may escape the boundary fails, with what it fails with
#[test]
fn fails_on_each_way_out_of_the_boundary() {
    let wrapper = "fn lone(db: &dyn Db) -> u8 {\n    assert_outside_home(\"pytest::a::lone\");\n    lone_query(db)\n}\n";
    let query = "#[salsa::tracked]\nfn lone_query(db: &dyn Db) -> u8 {\n    0\n}\n";
    let cases: Vec<(String, &str)> = vec![
        (
            "#[salsa::tracked]\nfn unguarded(db: &dyn Db) -> u8 {\n    0\n}\n".to_owned(),
            "the tracked function `unguarded` neither enters",
        ),
        (
            "#[salsa::tracked]\nfn late(db: &dyn Db) -> u8 {\n    let x = 0;\n    let _home = HomeComputation::enter(\"pytest::a::late\");\n    x\n}\n".to_owned(),
            "is called other than as the first statement",
        ),
        (
            "#[salsa::tracked]\nfn dropped(db: &dyn Db) -> u8 {\n    let _ = HomeComputation::enter(\"pytest::a::dropped\");\n    0\n}\n".to_owned(),
            "the tracked function `dropped` neither enters",
        ),
        (
            "#[salsa::tracked]\nfn misnamed(db: &dyn Db) -> u8 {\n    let _home = HomeComputation::enter(\"misnamed\");\n    0\n}\n".to_owned(),
            "names its computation `misnamed`, not its path `pytest::a::misnamed`",
        ),
        (query.to_owned(), "has 0 wrappers named `pytest::a::lone`"),
        (
            format!("{wrapper}#[salsa::tracked]\npub(super) fn lone_query(db: &dyn Db) -> u8 {{\n    0\n}}\n"),
            "the project query `lone_query` is public",
        ),
        (
            format!("fn lone(db: &dyn Db) -> u8 {{\n    assert_outside_home(\"pytest::a::lone\");\n    lone_query(db) + 1\n}}\n{query}"),
            "is not a plain function that asserts",
        ),
        (
            format!("{wrapper}{query}fn past(db: &dyn Db) -> u8 {{\n    lone_query(db)\n}}\n"),
            "the project query `lone_query` is named 3 times",
        ),
        (
            "#[cfg_attr(test, salsa::tracked)]\nfn spelled(db: &dyn Db) -> u8 {\n    0\n}\n".to_owned(),
            "not spelled `#[salsa::tracked]`",
        ),
        (
            "use salsa::tracked;\n".to_owned(),
            "`tracked` is named outside",
        ),
        (
            "#[salsa::tracked]\nenum Kind {\n    A,\n}\n".to_owned(),
            "neither a function",
        ),
        (
            "fn helper() {\n    if true {\n        super::project::assert_outside_home(\"pytest::a::helper\");\n    }\n}\n".to_owned(),
            "is called other than as the first statement",
        ),
    ];
    let cases = cases.into_iter().chain([
        (
            "#[salsa::tracked]\nfn f(db: &dyn Db, union: &mut Vec<u8>) -> u8 {\n    union.extend(reads(db));\n    let _home = HomeComputation::enter(\"pytest::a::f\");\n    0\n}\n".to_owned(),
            "the tracked function `f` neither enters",
        ),
        (
            "fn helper(db: &dyn Db) -> u8 {\n    0\n}\n#[salsa::tracked(cycle_fn = |db, _, _, r, _| { helper(db); r })]\nfn f(db: &dyn Db) -> u8 {\n    let _home = HomeComputation::enter(\"pytest::a::f\");\n    0\n}\n".to_owned(),
            "a `#[salsa::tracked]` attribute names `helper`",
        ),
        (
            "use super::project::HomeComputation as Home;\n".to_owned(),
            "`HomeComputation` is imported under another name",
        ),
        (
            "fn g() {\n    let enter = HomeComputation::enter;\n}\n".to_owned(),
            "`HomeComputation::enter` is named other than to call it",
        ),
        (
            "fn g(x: u8) {\n    match x {\n        #[cfg(test)]\n        0 => (),\n        _ => {\n            HomeComputation::enter(\"x\");\n        }\n    }\n}\n".to_owned(),
            "is called other than as the first statement",
        ),
    ]);
    for (source, expected) in cases {
        match classify(&[("pytest/a.rs", &source)]) {
            Ok(_) => panic!("classified:\n{source}"),
            Err(errors) => assert!(
                errors.iter().any(|error| error.contains(expected)),
                "expected `{expected}` for:\n{source}\nfailed with:\n{errors:#?}"
            ),
        }
    }
}

/// the source of a module its parent declares `#[cfg(test)] mod name;` is all test code
#[test]
fn reads_a_test_module_of_its_own_file_as_test_code() {
    let parent = "#[cfg(test)]\nmod helpers;\n";
    let helpers =
        "fn checks() {\n    let _inference = HomeComputation::enter(\"type inference\");\n}\n";
    if let Err(errors) = classify(&[("pytest.rs", parent), ("pytest/helpers.rs", helpers)]) {
        panic!("{errors:#?}");
    }
}
