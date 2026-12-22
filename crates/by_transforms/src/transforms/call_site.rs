//! call sites (basedpython).
//!
//! a `context` parameter of type `CallSite` is filled at each call with the site of that call
//! (ty decides which calls, `types::context_params`). each site is a constant the module binds
//! once, at import, and the call passes it by keyword:
//!
//! ```by
//! def state(initial: int, context site: CallSite) -> int: ...
//!
//! let count = state(0)
//! ```
//!
//! →
//!
//! ```python
//! _by_site_0 = CallSite("app.by", 3, 13, 3, 21, "count", 0x…)
//! def state(initial: int, site: CallSite) -> int: ...
//!
//! count: Final = state(0, site=_by_site_0)
//! ```
//!
//! inside a function that declares a `CallSite` parameter of its own the call passes that
//! parameter's child for it instead, `site.at(_by_site_0)`, which the runtime memoizes
//!
//! everything a constant holds is read off the `.by` as it was written, and not off the source
//! phase 0 reads, which a pre-pass may have rewritten: the file, the call's span, numbered as a
//! diagnostic numbers it, the name the call's value is bound to ([`BoundNames`]) and the durable
//! key ([`durable_key`])

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Pattern, PySourceType, Stmt};
use ruff_python_parser::parse_unchecked_source;
use ruff_source_file::{LineIndex, OneIndexed};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::WrittenNames;
use crate::columns::{CopiedPlaces, Runs};
use crate::transforms::ast_driver::{Fragment, PassContext, TypeAwarePass, render_expr};
use crate::transforms::source_util::{
    PrologueStatement, body_prologue, first_body_statement, python_string_literal,
};
use crate::type_info::{ImplicitContextArgument, TypeInfo};

/// the import a module reading `CallSite` is given. a stub keeps it, for the checker that reads
/// the stub, and in a module python runs the import is replaced by the runtime's class
pub(crate) const CALL_SITE_IMPORT: &str = "from _basedpython_extensions import CallSite";

/// gives a module that reads the implicit name `CallSite` the class
pub(crate) struct CallSiteNamePass;

impl TypeAwarePass for CallSiteNamePass {
    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut reads = ImplicitReads {
            types,
            found: false,
        };
        for stmt in stmts {
            reads.visit_stmt(stmt);
            if reads.found {
                break;
            }
        }
        if reads.found {
            ctx.required_imports.push(CALL_SITE_IMPORT.to_owned());
        }
    }
}

/// finds a read of `CallSite` that nothing in the module binds
struct ImplicitReads<'a> {
    types: &'a dyn TypeInfo,
    found: bool,
}

impl<'a> Visitor<'a> for ImplicitReads<'_> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Name(name) = expr
            && name.id.as_str() == "CallSite"
            && name.ctx.is_load()
            && self.types.is_unbound_at("CallSite", expr)
        {
            self.found = true;
        }
        if !self.found {
            walk_expr(self, expr);
        }
    }
}

/// what a module's call sites are read against: the `.by` as it was written, and how the source
/// phase 0 reads stands to it
pub(crate) struct SiteOrigin<'a> {
    /// the `.by`
    pub(crate) by_source: &'a str,
    /// the `.by` path relative to its packaging root, `/`-separated
    pub(crate) file: String,
    /// the columns of the source phase 0 reads against the `.by`, or `None` when nothing before
    /// phase 0 rewrote it and the two are one text
    pub(crate) working_columns: Option<Runs>,
}

/// the constants a module's calls pass as their sites, and the names the functions whose sites
/// calls take children of bind them to, all found ahead of the passes writing the calls
/// ([`CallSiteParentPass`])
pub(crate) struct CallSites<'a> {
    written: WrittenNames<'a>,
    found: RefCell<FoundSites>,
}

#[derive(Default)]
struct FoundSites {
    /// each expression given a site, in source order, with the name of the constant holding it
    /// and whether a pass wrote it
    sites: Vec<(TextRange, String, bool)>,
    /// where in [`Self::sites`] each expression is, by its range in the source phase 0 reads
    index: HashMap<TextRange, usize>,
    /// the name each `CallSite` parameter a call takes a child of is bound to as its function
    /// is entered, by the range of the parameter's name
    parents: HashMap<TextRange, String>,
    /// what a pass asked for that was not found ahead of it, which the lowering refuses
    errors: Vec<String>,
}

impl<'a> CallSites<'a> {
    pub(crate) fn new(written: WrittenNames<'a>) -> Self {
        Self {
            written,
            found: RefCell::new(FoundSites::default()),
        }
    }

    /// name the constant of each expression of `sites`, given in source order, and the name
    /// each parameter of `parents` is bound to, each with the name of its function
    fn name(&self, sites: &[TextRange], parents: &[(TextRange, &str)]) -> Vec<String> {
        let mut found = self.found.borrow_mut();
        for range in sites {
            if found.index.contains_key(range) {
                continue;
            }
            let name = self
                .written
                .fresh(&format!("_by_site_{}", found.sites.len()));
            self.written.bind_all([name.as_str()]);
            let at = found.sites.len();
            found.index.insert(*range, at);
            found.sites.push((*range, name, false));
        }
        // the stems of functions of one name are told apart by a count of their own, which
        // `fresh` would otherwise reach by asking for each of the names before it again
        let mut seen: HashMap<&str, usize> = HashMap::new();
        parents
            .iter()
            .map(|(parameter, function)| {
                let count = seen.entry(*function).or_default();
                *count += 1;
                let stem = match *count {
                    1 => format!("_by_site_of_{function}"),
                    count => format!("_by_site_of_{function}{count}"),
                };
                let alias = self.written.fresh(&stem);
                self.written.bind_all([alias.as_str()]);
                found.parents.insert(*parameter, alias.clone());
                alias
            })
            .collect()
    }

    /// the name of the module-level constant holding the static site of the expression at
    /// `range`: the same name however often it is asked for
    pub(crate) fn constant(&self, range: TextRange) -> String {
        let mut found = self.found.borrow_mut();
        if let Some(at) = found.index.get(&range).copied() {
            found.sites[at].2 = true;
            return found.sites[at].1.clone();
        }
        found.errors.push(
            "a call is given a site that was not found among the module's calls ahead of the \
             lowering"
                .to_owned(),
        );
        "_by_site".to_owned()
    }

    /// the name the function declaring the `CallSite` parameter whose name is at `parameter`
    /// binds the parameter's value to as it is entered, which nothing in the function rebinds
    pub(crate) fn parent(&self, parameter: TextRange) -> String {
        let mut found = self.found.borrow_mut();
        if let Some(alias) = found.parents.get(&parameter) {
            return alias.clone();
        }
        found.errors.push(
            "a call is given the child of a site whose function binds it to no name".to_owned(),
        );
        "_by_site_of".to_owned()
    }

    /// the statements binding every constant a pass wrote, in source order, or, in a stub,
    /// declaring each a `CallSite`. `None` when no call was given a site
    pub(crate) fn declarations(
        &self,
        origin: &SiteOrigin,
        working: &str,
        is_stub: bool,
    ) -> Result<Option<String>, String> {
        let found = self.found.borrow();
        if let Some(error) = found.errors.first() {
            return Err(error.clone());
        }
        let constants: Vec<(TextRange, &str)> = found
            .sites
            .iter()
            .filter(|(_, _, written)| *written)
            .map(|(range, name, _)| (*range, name.as_str()))
            .collect();
        if constants.is_empty() {
            return Ok(None);
        }
        if is_stub {
            let declarations: Vec<String> = constants
                .iter()
                .map(|(_, name)| format!("{name}: CallSite"))
                .collect();
            return Ok(Some(declarations.join("\n")));
        }
        let parsed = parse_unchecked_source(origin.by_source, PySourceType::BasedPython);
        let sites = WrittenSites::of(parsed.suite());
        let lines = LineIndex::from_source_text(origin.by_source);
        let places = origin
            .working_columns
            .as_ref()
            .map(|columns| WorkingPlaces::new(columns, working, origin.by_source));
        let mut keys: HashMap<u64, TextRange> = HashMap::new();
        let mut statements = Vec::with_capacity(constants.len());
        for (range, name) in constants {
            let by_range = match &places {
                Some(places) => places.by_range(range),
                None => Some(range),
            };
            let Some(site) = by_range.and_then(|by_range| sites.get(by_range)) else {
                return Err(format!(
                    "the call `{}` is given a site, but no call of the `.by` is written where it is",
                    &working[range]
                ));
            };
            let key = site.key(&lines, origin.by_source);
            // a key is read off where the call is written in its definition alone, so two calls
            // share one only where two inputs hash alike
            if let Some(other) = keys.insert(key, site.range)
                && other != site.range
            {
                return Err(format!(
                    "the calls `{}` and `{}` hash to one durable key",
                    &origin.by_source[other], &origin.by_source[site.range]
                ));
            }
            let start = lines.line_column(site.range.start(), origin.by_source);
            let end = lines.line_column(site.range.end(), origin.by_source);
            let bound = site
                .name
                .as_deref()
                .map_or_else(|| "None".to_owned(), python_string_literal);
            statements.push(format!(
                "{name} = CallSite({file}, {}, {}, {}, {}, {bound}, {key:#018x})",
                start.line,
                start.column,
                end.line,
                end.column,
                file = python_string_literal(&origin.file),
            ));
        }
        Ok(Some(statements.join("\n")))
    }
}

/// finds every call of a module given a site and the functions whose sites calls take children
/// of, then binds each such function's site to a name of its own as the function is entered
///
/// it runs ahead of every pass writing a call, so the constants are named in source order and
/// the bindings are written at the top of their bodies ahead of what any other pass writes
/// there: a default the lowering moves into a body reads the site of the function around it, and
/// everything else the site of the function or the constants
pub(crate) struct CallSiteParentPass<'a> {
    pub(crate) source: &'a str,
    pub(crate) sites: &'a CallSites<'a>,
}

impl TypeAwarePass for CallSiteParentPass<'_> {
    fn run(&self, stmts: &[Stmt], types: &dyn TypeInfo, ctx: &mut PassContext) {
        let mut finder = SiteFinder {
            types,
            sites: Vec::new(),
            parents: Vec::new(),
            functions: HashMap::new(),
        };
        for stmt in stmts {
            finder.visit_stmt(stmt);
        }
        let mut parents: Vec<(TextRange, &str)> = Vec::new();
        for parameter in &finder.parents {
            if parents.iter().any(|(known, _)| known == parameter) {
                continue;
            }
            let function = match finder.functions.get(parameter) {
                Some(SiteFunction::Def(function, _)) => function.name.as_str(),
                Some(SiteFunction::Lambda(..)) | None => "lambda",
            };
            parents.push((*parameter, function));
        }
        parents.sort_by_key(|(parameter, _)| parameter.start());
        let aliases = self.sites.name(&finder.sites, &parents);
        for ((parameter, _), alias) in parents.iter().zip(aliases) {
            match finder.functions.get(parameter) {
                Some(SiteFunction::Def(function, name)) => {
                    let binding = SiteBinding {
                        alias,
                        parameter: name.clone(),
                    };
                    match body_prologue(self.source, function, &[binding]) {
                        Some(inserts) => ctx.statement_inserts.extend(inserts),
                        None => ctx.errors.push(format!(
                            "`{}` gives the calls in it children of its site, but has no body to \
                             bind the site in",
                            function.name
                        )),
                    }
                }
                // a lambda's body is an expression, and binds the site ahead of evaluating it
                Some(SiteFunction::Lambda(body, name)) => ctx.template_edits.push((
                    *body,
                    vec![
                        Fragment::Lit(format!("(({alias} := {name}), (")),
                        Fragment::Src(*body),
                        Fragment::Lit("))[1]".to_owned()),
                    ],
                )),
                None => ctx.errors.push(
                    "a call is given the child of a site no function in the module declares"
                        .to_owned(),
                ),
            }
        }
    }
}

/// `alias = parameter`, the binding of a function's site at the top of its body
struct SiteBinding {
    alias: String,
    parameter: String,
}

impl PrologueStatement for SiteBinding {
    fn push(&self, frags: &mut Vec<Fragment>, _indent: &str) {
        frags.push(Fragment::Lit(format!(
            "{} = {}",
            self.alias, self.parameter
        )));
    }
}

/// a function that declares a `context` parameter, by what binds its site
enum SiteFunction<'a> {
    /// a `def`, with the name of the parameter
    Def(&'a ast::StmtFunctionDef, String),
    /// a lambda, by the range of its body, with the name of the parameter
    Lambda(TextRange, String),
}

/// every expression of a module given a site and the `CallSite` parameter each takes a child of,
/// in source order, asked of the checker as the passes writing them ask
struct SiteFinder<'a, 't> {
    types: &'t dyn TypeInfo,
    sites: Vec<TextRange>,
    /// the parameter each site in [`Self::sites`] with a parent is a child of, by its name
    parents: Vec<TextRange>,
    /// the function declaring each `context` parameter, by the range of its name
    functions: HashMap<TextRange, SiteFunction<'a>>,
}

impl SiteFinder<'_, '_> {
    fn found(&mut self, arguments: Result<Vec<ImplicitContextArgument>, String>) {
        // a refused argument is reported by the pass that would write it
        for argument in arguments.into_iter().flatten() {
            if let Some((call, parent)) = argument.call_site() {
                self.sites.push(call);
                self.parents.extend(parent);
            }
        }
    }
}

impl<'a> Visitor<'a> for SiteFinder<'a, '_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::FunctionDef(function) = stmt {
            // a callee written without parentheses, `each:`, is a call the trailing block's
            // lowering writes
            if let Some(callee) = function.trailing_lambda_callee()
                && function.trailing_lambda_call().is_none()
            {
                let arguments = self.types.implicit_block_context_arguments(callee);
                self.found(arguments);
            }
            for parameter in function
                .parameters
                .iter()
                .map(ast::AnyParameterRef::as_parameter)
            {
                if parameter.is_context {
                    self.functions.insert(
                        parameter.name.range(),
                        SiteFunction::Def(function, parameter.name.id.to_string()),
                    );
                }
            }
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Call(call) => {
                let arguments = self.types.implicit_context_arguments(call);
                self.found(arguments);
            }
            Expr::Lambda(lambda) => {
                for parameter in lambda
                    .parameters
                    .iter()
                    .flat_map(|parameters| parameters.iter())
                    .map(ast::AnyParameterRef::as_parameter)
                {
                    if parameter.is_context {
                        self.functions.insert(
                            parameter.name.range(),
                            SiteFunction::Lambda(
                                lambda.body.range(),
                                parameter.name.id.to_string(),
                            ),
                        );
                    }
                }
            }
            _ => {}
        }
        walk_expr(self, expr);
    }
}

/// the durable key of a call: the 64-bit FNV-1a hash of the path of the definition the call is
/// written in, for any but the first definition of that path in the module a NUL and how many
/// come before it, then a NUL, the call's start place, a NUL and its end place, each number
/// written in decimal
///
/// the path is the names of the `def`s and classes the call is written in, outermost first,
/// joined by `.`, with `get` or `set` for an accessor block of a property, and empty for a call
/// written at module level. a place is `line:column`: the line counted from the line the
/// definition's body starts on, and the column in characters counted from the definition's own,
/// so that the first character of a line indented as the definition is column 1, or at module
/// level from the first line of the file and from column 1. a decorator added to the definition,
/// its signature written over more lines, the whole definition indented further or the file's
/// line endings change neither, and neither does an edit to any other definition of the module
pub(crate) fn durable_key(path: &str, index: usize, places: (KeyPlace, KeyPlace)) -> u64 {
    let (start, end) = places;
    let mut input = path.to_owned();
    if index > 0 {
        input.push('\0');
        input.push_str(&index.to_string());
    }
    let _ = write!(
        input,
        "\0{}:{}\0{}:{}",
        start.line, start.column, end.line, end.column
    );
    fnv1a_64(input.as_bytes())
}

/// the 64-bit FNV-1a hash of `bytes`
fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    bytes.iter().fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
    })
}

/// the places in the `.by` of the ranges of the source phase 0 reads
struct WorkingPlaces<'a> {
    places: CopiedPlaces<'a>,
    working: &'a str,
    by_source: &'a str,
    by_lines: LineIndex,
}

impl<'a> WorkingPlaces<'a> {
    fn new(columns: &'a Runs, working: &'a str, by_source: &'a str) -> Self {
        Self {
            places: CopiedPlaces::new(columns, working),
            working,
            by_source,
            by_lines: LineIndex::from_source_text(by_source),
        }
    }

    /// the `.by` range `range` copies, read off where its first and its last character are
    /// copied from: a pre-pass may rewrite what is between them, as qualification writes
    /// `Color.Red` for an argument `Red`
    fn by_range(&self, range: TextRange) -> Option<TextRange> {
        let text = self.working.get(range.to_std_range())?;
        let first = text.chars().next()?.len_utf8();
        let last = text.chars().next_back()?.len_utf8();
        let start = self.by_offset(range.start().to_usize()..range.start().to_usize() + first)?;
        let end = self.by_offset(range.end().to_usize() - last..range.end().to_usize())?;
        Some(TextRange::new(start.start(), end.end()))
    }

    /// the `.by` range the bytes `range` copy
    fn by_offset(&self, range: std::ops::Range<usize>) -> Option<TextRange> {
        let (line, start, end) = self.places.place(range)?;
        let line = OneIndexed::from_zero_indexed(usize::try_from(line).ok()?);
        let line_start = self.by_lines.line_start(line, self.by_source);
        Some(TextRange::new(
            line_start + TextSize::from(start),
            line_start + TextSize::from(end),
        ))
    }
}

/// a call written in the `.by`, as its static site describes it
struct WrittenSite {
    range: TextRange,
    /// the definition it is written in
    definition: KeyedDefinition,
    name: Option<String>,
}

/// a definition the durable keys of the calls written in it are read against ([`durable_key`])
#[derive(Clone)]
struct KeyedDefinition {
    path: String,
    /// how many definitions of the same path the module writes before it
    index: usize,
    /// where its body starts, or the start of the file
    body: TextSize,
    /// where the definition starts, whose column the columns of its calls count from
    start: TextSize,
}

impl KeyedDefinition {
    fn module() -> Self {
        Self {
            path: String::new(),
            index: 0,
            body: TextSize::from(0),
            start: TextSize::from(0),
        }
    }
}

/// a place a durable key is read off ([`durable_key`])
#[derive(Clone, Copy)]
pub(crate) struct KeyPlace {
    /// lines from the line the definition's body starts on
    line: usize,
    /// the character column, counted from the definition's column
    column: i64,
}

impl WrittenSite {
    fn key(&self, lines: &LineIndex, source: &str) -> u64 {
        let definition = &self.definition;
        let body = lines.line_column(definition.body, source);
        let column = lines
            .line_column(definition.start, source)
            .column
            .to_zero_indexed();
        let place = |offset: TextSize| {
            let place = lines.line_column(offset, source);
            KeyPlace {
                // what a definition holds is written in its body
                line: place.line.get().saturating_sub(body.line.get()),
                column: i64::try_from(place.column.get()).unwrap_or(i64::MAX)
                    - i64::try_from(column).unwrap_or(i64::MAX),
            }
        };
        durable_key(
            &definition.path,
            definition.index,
            (place(self.range.start()), place(self.range.end())),
        )
    }
}

/// every expression of a module that can be given a site, a call or the callee of a trailing
/// block written without parentheses (`each:`), by its range
struct WrittenSites(HashMap<TextRange, WrittenSite>);

impl WrittenSites {
    fn of(suite: &[Stmt]) -> Self {
        let mut collector = SiteCollector {
            scopes: Vec::new(),
            paths: HashMap::new(),
            bound: BoundNames::default(),
            sites: HashMap::new(),
        };
        for stmt in suite {
            collector.visit_stmt(stmt);
        }
        Self(collector.sites)
    }

    fn get(&self, range: TextRange) -> Option<&WrittenSite> {
        self.0.get(&range)
    }
}

/// the name a binding target binds, an attribute or a subscript written as the codegen writes
/// it, so `self . x` and `self.x` name one thing
fn target_name(target: &Expr) -> Option<String> {
    match target {
        Expr::Name(name) => Some(name.id.to_string()),
        Expr::Attribute(_) | Expr::Subscript(_) => Some(render_expr(target)),
        _ => None,
    }
}

/// the name each value of a module is bound to, by the value's range, where the value is the
/// whole of what one target is bound to
///
/// a rule over the syntax and nothing else: an assignment's, an annotated assignment's or an
/// assignment expression's one target is bound to its value, a tuple or list target is bound
/// element by element to a tuple or list display of as many elements, and a capture pattern of
/// a `let` or an `if let` to its subject. anything else, an augmented assignment, a `for`
/// target, a chained assignment, the value of a binary operation or of an attribute, names
/// nothing
#[derive(Default)]
struct BoundNames(HashMap<TextRange, String>);

impl BoundNames {
    fn assign(&mut self, target: &Expr, value: &Expr) {
        match (target, value) {
            (
                Expr::Tuple(ast::ExprTuple { elts: targets, .. })
                | Expr::List(ast::ExprList { elts: targets, .. }),
                Expr::Tuple(ast::ExprTuple { elts: values, .. })
                | Expr::List(ast::ExprList { elts: values, .. }),
            ) => {
                if values.iter().any(Expr::is_starred_expr) {
                    return;
                }
                match targets.iter().position(Expr::is_starred_expr) {
                    None if targets.len() == values.len() => {
                        for (target, value) in targets.iter().zip(values) {
                            self.assign(target, value);
                        }
                    }
                    None => {}
                    // the elements ahead of a starred target and after it are bound one to
                    // one, and the starred one to a list of what is between
                    Some(star) if targets.len() - 1 <= values.len() => {
                        for (target, value) in targets[..star].iter().zip(values) {
                            self.assign(target, value);
                        }
                        let after = targets.len() - star - 1;
                        for (target, value) in targets[star + 1..]
                            .iter()
                            .zip(&values[values.len() - after..])
                        {
                            self.assign(target, value);
                        }
                    }
                    Some(_) => {}
                }
            }
            _ => {
                if let Some(name) = target_name(target) {
                    self.0.insert(site_range(value), name);
                }
            }
        }
    }

    fn pattern(&mut self, pattern: &Pattern, subject: &Expr) {
        match pattern {
            Pattern::MatchAs(ast::PatternMatchAs {
                name: Some(name), ..
            }) => {
                self.0.insert(site_range(subject), name.id.to_string());
            }
            Pattern::MatchSequence(ast::PatternMatchSequence { patterns, .. }) => {
                if let Expr::Tuple(ast::ExprTuple { elts: values, .. })
                | Expr::List(ast::ExprList { elts: values, .. }) = subject
                    && patterns.len() == values.len()
                    && !patterns
                        .iter()
                        .any(|pattern| matches!(pattern, Pattern::MatchStar(_)))
                    && !values.iter().any(Expr::is_starred_expr)
                {
                    for (pattern, value) in patterns.iter().zip(values) {
                        self.pattern(pattern, value);
                    }
                }
            }
            _ => {}
        }
    }
}

/// the range of the expression a site of `value` is keyed on: a trailing block standing as a
/// value is the call its block is passed to
fn site_range(value: &Expr) -> TextRange {
    if let Expr::Statement(statement) = value
        && let Stmt::FunctionDef(function) = statement.stmt.as_ref()
        && function.is_trailing_lambda
        && let Some(decorator) = function.decorator_list.first()
    {
        return decorator.expression.range();
    }
    value.range()
}

struct SiteCollector {
    /// the definitions the walk is inside, innermost last
    scopes: Vec<KeyedDefinition>,
    /// how many definitions of each path the walk has entered
    paths: HashMap<String, usize>,
    bound: BoundNames,
    sites: HashMap<TextRange, WrittenSite>,
}

impl SiteCollector {
    fn record(&mut self, range: TextRange) {
        let definition = self
            .scopes
            .last()
            .cloned()
            .unwrap_or_else(KeyedDefinition::module);
        self.sites.insert(
            range,
            WrittenSite {
                range,
                definition,
                name: self.bound.0.get(&range).cloned(),
            },
        );
    }

    /// walk `body`, the body of a definition named `name` that starts at `start` and whose body
    /// starts at `body_start`, as the definition the calls in it are keyed in
    fn enter(&mut self, name: &str, start: TextSize, body_start: TextSize, body: &[Stmt]) {
        let path = match self.scopes.last() {
            Some(outer) => format!("{}.{name}", outer.path),
            None => name.to_owned(),
        };
        let count = self.paths.entry(path.clone()).or_default();
        let index = *count;
        *count += 1;
        self.scopes.push(KeyedDefinition {
            path,
            index,
            body: body_start,
            start,
        });
        self.visit_body(body);
        self.scopes.pop();
    }

    /// walk the signature of `function`, which belongs to the definition around it, and enter
    /// its body as a definition named `name`
    fn function(&mut self, function: &ast::StmtFunctionDef, name: &str) {
        for decorator in &function.decorator_list {
            self.visit_decorator(decorator);
        }
        if let Some(type_params) = &function.type_params {
            self.visit_type_params(type_params);
        }
        self.visit_parameters(&function.parameters);
        if let Some(returns) = &function.returns {
            self.visit_annotation(returns);
        }
        // a body the parser synthesized, a property's getter written without a `get()` block,
        // holds no call
        let body_start = first_body_statement(function)
            .map_or(function.range().start(), |stmt| stmt.range().start());
        self.enter(name, function.range().start(), body_start, &function.body);
    }

    fn bind(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Assign(assign) => {
                if let [target] = assign.targets.as_slice() {
                    self.bound.assign(target, &assign.value);
                }
            }
            Stmt::AnnAssign(assign) => {
                if let Some(value) = &assign.value {
                    self.bound.assign(&assign.target, value);
                }
            }
            Stmt::Let(stmt) => self.bound.pattern(&stmt.pattern, &stmt.value),
            Stmt::If(stmt) => {
                if let Some(pattern) = &stmt.pattern {
                    self.bound.pattern(pattern, &stmt.test);
                }
                for clause in &stmt.elif_else_clauses {
                    if let (Some(pattern), Some(test)) = (&clause.pattern, &clause.test) {
                        self.bound.pattern(pattern, test);
                    }
                }
            }
            _ => {}
        }
    }
}

impl<'a> Visitor<'a> for SiteCollector {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        self.bind(stmt);
        match stmt {
            // a trailing block is a part of the function it is written in, and not a
            // definition of its own: the call it is passed to is a site of the enclosing one
            Stmt::FunctionDef(function) if function.is_trailing_lambda => {
                if let Some(decorator) = function.decorator_list.first()
                    && !decorator.expression.is_call_expr()
                {
                    self.record(decorator.expression.range());
                }
                walk_stmt(self, stmt);
            }
            Stmt::FunctionDef(function) => self.function(function, function.name.as_str()),
            Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    self.visit_decorator(decorator);
                }
                if let Some(type_params) = &class.type_params {
                    self.visit_type_params(type_params);
                }
                if let Some(arguments) = &class.arguments {
                    self.visit_arguments(arguments);
                }
                let path = match self.scopes.last() {
                    Some(outer) => format!("{}.{}", outer.path, class.name.id),
                    None => class.name.id.to_string(),
                };
                let count = self.paths.entry(path.clone()).or_default();
                let index = *count;
                *count += 1;
                let body_start = class
                    .body
                    .iter()
                    .find(|stmt| !stmt.range().is_empty())
                    .map_or(class.range().start(), |stmt| stmt.range().start());
                self.scopes.push(KeyedDefinition {
                    path,
                    index,
                    body: body_start,
                    start: class.range().start(),
                });
                // a property written with accessor blocks is a getter marked with the span of
                // the whole construct, and a setter inside that span. each accessor is a
                // definition of its own, so an edit to one leaves the keys of the other
                let mut construct: Option<TextRange> = None;
                for member in &class.body {
                    match member {
                        Stmt::FunctionDef(function)
                            if let Some(property) = function.property_construct() =>
                        {
                            construct = Some(property.range);
                            self.function(function, &format!("{}.get", function.name.id));
                        }
                        Stmt::FunctionDef(function)
                            if construct
                                .is_some_and(|range| range.contains_range(function.range())) =>
                        {
                            self.function(function, &format!("{}.set", function.name.id));
                        }
                        _ => self.visit_stmt(member),
                    }
                }
                self.scopes.pop();
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Call(call) => {
                self.record(call.range());
                walk_expr(self, expr);
            }
            Expr::Named(named) => {
                self.bound.assign(&named.target, &named.value);
                walk_expr(self, expr);
            }
            _ => walk_expr(self, expr),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyPlace, durable_key, fnv1a_64};
    use crate::python_passthrough::lazify_expected;
    use crate::{Config, transpile};
    use indoc::indoc;

    const STATE: &str = "def state(initial: int, context site: CallSite) -> CallSite: ...\n";

    fn lowered(input: &str) -> String {
        // the import of `CallSite` is replaced by the runtime's class, as it is in a build
        let config = Config {
            runtime_module: Some("_by_runtime".to_owned()),
            bind_extension_modules: true,
            ..Config::test_default()
        };
        transpile(&format!("{STATE}{input}"), &config)
            .unwrap_or_else(|error| panic!("{input:?}: {error}"))
    }

    fn check(input: &str, expected: &str) {
        assert_eq!(lowered(input), lazify_expected(expected));
    }

    /// the constants alone, one per line, as `name` and `key` of each
    fn constants(input: &str) -> Vec<String> {
        lowered(input)
            .lines()
            .filter(|line| line.starts_with("_by_site_"))
            .map(ToOwned::to_owned)
            .collect()
    }

    #[test]
    fn a_call_passes_its_own_site() {
        check(
            "let count = state(0)\n",
            indoc! {r#"
                from _by_runtime import _by_call_site_class
                CallSite = _by_call_site_class()
                from typing import Final
                _by_site_0 = CallSite("input.by", 2, 13, 2, 21, "count", 0x2e658f6bd610beee)
                def state(initial: int, site: CallSite) -> CallSite: ...
                count: Final = state(0, site=_by_site_0)
            "#},
        );
    }

    #[test]
    fn a_call_in_a_function_with_a_site_passes_its_child() {
        check(
            indoc! {"
                def pair(context site: CallSite) -> (CallSite, CallSite):
                    return (state(0), state(1))
            "},
            indoc! {r#"
                from _by_runtime import _by_call_site_class
                CallSite = _by_call_site_class()
                _by_site_0 = CallSite("input.by", 3, 13, 3, 21, None, 0x28e39382c8790760)
                _by_site_1 = CallSite("input.by", 3, 23, 3, 31, None, 0x4c2535825fc081ec)
                def state(initial: int, site: CallSite) -> CallSite: ...
                def pair(site: CallSite) -> tuple[CallSite, CallSite]:
                    _by_site_of_pair = site
                    return (state(0, site=_by_site_of_pair.at(_by_site_0)), state(1, site=_by_site_of_pair.at(_by_site_1)))
            "#},
        );
    }

    /// a function whose calls are given children of its site binds the site to a name of its
    /// own as it is entered, after its docstring and ahead of the lowering of a default, which
    /// reads the site of the function around it
    #[test]
    fn a_function_binds_its_site_as_it_is_entered() {
        let lowered = lowered(indoc! {r#"
            def outer(context site: CallSite) -> CallSite:
                """what outer does"""
                def inner(made: list[CallSite] = [state(0)], context site: CallSite) -> CallSite:
                    return state(1)
                return inner()
        "#});
        assert!(
            lowered.contains(indoc! {r#"
                def outer(site: CallSite) -> CallSite:
                    """what outer does"""
                    _by_site_of_outer = site
                    def inner(made: list[CallSite] = _MISSING, site: CallSite = _MISSING2) -> CallSite:
                        _by_site_of_inner = site
                        if made is _MISSING:
                            made = [state(0, site=_by_site_of_outer.at(_by_site_0))]
            "#}),
            "{lowered}"
        );
        assert!(
            lowered.contains("return state(1, site=_by_site_of_inner.at(_by_site_1))"),
            "{lowered}"
        );
        assert!(
            lowered.contains("return inner(site=_by_site_of_outer.at(_by_site_2))"),
            "{lowered}"
        );
    }

    /// a body written on the `def`'s line is given a line of its own to bind the site on, and a
    /// lambda binds it as its body starts
    #[test]
    fn a_one_line_body_and_a_lambda_bind_their_sites() {
        let lowered = lowered(indoc! {"
            def one_line(context site: CallSite) -> CallSite: return state(2)
            let through: (context site: CallSite) -> CallSite = lambda context site: state(3)
        "});
        assert!(
            lowered.contains(
                "def one_line(site: CallSite) -> CallSite: \n    _by_site_of_one_line = site\n    \
                 return state(2, site=_by_site_of_one_line.at(_by_site_0))\n"
            ),
            "{lowered}"
        );
        assert!(
            lowered.contains(
                "lambda site: ((_by_site_of_lambda := site), (state(3, \
                 site=_by_site_of_lambda.at(_by_site_1))))[1]\n"
            ),
            "{lowered}"
        );
    }

    /// a lambda's body is parenthesized where its site is bound, so a `yield` body, which a
    /// tuple element can't be unparenthesized, stays valid python
    #[test]
    fn a_lambda_yielding_binds_its_site() {
        let lowered = lowered(
            "let f: (context site: CallSite) -> object = lambda context site: (yield state(1))\n",
        );
        assert!(
            lowered.contains(
                "lambda site: (((_by_site_of_lambda := site), (yield state(1, \
                 site=_by_site_of_lambda.at(_by_site_0))))[1])\n"
            ),
            "{lowered}"
        );
    }

    /// functions of one name bind their sites under names of their own
    #[test]
    fn functions_of_one_name_bind_sites_of_their_own() {
        let lowered =
            lowered(&"def f(context site: CallSite) -> CallSite:\n    return state(0)\n".repeat(3));
        for alias in ["_by_site_of_f ", "_by_site_of_f2 ", "_by_site_of_f3 "] {
            assert!(lowered.contains(&format!("{alias}= site")), "{lowered}");
        }
    }

    /// a function none of whose calls takes a child of its site binds nothing
    #[test]
    fn a_function_whose_site_no_call_takes_binds_nothing() {
        let lowered = lowered("def f(context site: CallSite) -> CallSite:\n    return site\n");
        assert!(!lowered.contains("_by_site_of"), "{lowered}");
    }

    #[test]
    fn an_explicit_site_is_passed_as_written() {
        check(
            "let saved = state(0)\nstate(1, site=saved)\n",
            indoc! {r#"
                from _by_runtime import _by_call_site_class
                CallSite = _by_call_site_class()
                from typing import Final
                _by_site_0 = CallSite("input.by", 2, 13, 2, 21, "saved", 0x2e658f6bd610beee)
                def state(initial: int, site: CallSite) -> CallSite: ...
                saved: Final = state(0, site=_by_site_0)
                state(1, site=saved)
            "#},
        );
    }

    #[test]
    fn binding_names() {
        let names = |input: &str| -> Vec<String> {
            constants(input)
                .iter()
                .map(|line| line.split(", ").nth(5).unwrap_or_default().to_owned())
                .collect()
        };
        assert_eq!(names("let count = state(0)\n"), [r#""count""#]);
        assert_eq!(names("count = state(0)\n"), [r#""count""#]);
        assert_eq!(names("count: CallSite = state(0)\n"), [r#""count""#]);
        assert_eq!(
            names("let (a, b) := (state(0), state(1))\n"),
            [r#""a""#, r#""b""#]
        );
        assert_eq!(names("a, b = state(0), state(1)\n"), [r#""a""#, r#""b""#]);
        assert_eq!(
            names("[a, b] = [state(0), state(1)]\n"),
            [r#""a""#, r#""b""#]
        );
        assert_eq!(
            names("a, *rest, b = state(0), state(1), state(2), state(3)\n"),
            [r#""a""#, "None", "None", r#""b""#]
        );
        assert_eq!(
            names("(a, b) = (state(0), (state(1)))\n"),
            [r#""a""#, r#""b""#]
        );
        assert_eq!(names("a = b = state(0)\n"), ["None"]);
        assert_eq!(names("let n = 1 + state(0).start_line\n"), ["None"]);
        assert_eq!(names("let k = state(0).key\n"), ["None"]);
        assert_eq!(
            names("if (s := state(0)).start_line:\n    pass\n"),
            [r#""s""#]
        );
        assert_eq!(names("if let s := state(0):\n    pass\n"), [r#""s""#]);
        assert_eq!(
            names("class Form:\n    def __init__(self):\n        self.total = state(0)\n"),
            [r#""self.total""#]
        );
        assert_eq!(
            names("class Form:\n    def __init__(self):\n        self . total = state(0)\n"),
            [r#""self.total""#]
        );
        assert_eq!(
            names("sites: dict[int, CallSite] = {}\nsites[0] = state(0)\n"),
            [r#""sites[0]""#]
        );
        assert_eq!(
            names("sites: dict[int, CallSite] = {}\nsites[ 0 ] = state(0)\n"),
            [r#""sites[0]""#]
        );
        assert_eq!(names("total = 0\ntotal += state(0).start_line\n"), ["None"]);
        assert_eq!(names("for site in [state(0)]:\n    pass\n"), ["None"]);
        assert_eq!(names("print(state(0))\n"), ["None"]);
    }

    /// a site is read off the `.by` as it was written, which the steps ahead of the passes
    /// writing the calls may have rewritten: an enum lowers to a class hierarchy of more lines,
    /// and an unqualified member is qualified, `Red` being written `Color.Red`
    #[test]
    fn a_site_is_where_the_by_writes_the_call() {
        let sites = constants(indoc! {"
            enum class Color:
                case Red, Green

            def paint(colour: Color, context site: CallSite) -> CallSite: ...

            let painted = paint(Red)
        "});
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert!(
            sites[0].contains(r#"CallSite("input.by", 7, 15, 7, 25, "painted", "#),
            "{sites:?}"
        );
    }

    /// a variant's field default is copied into the class the enum lowers to as it is written,
    /// so the call in it keeps its place
    #[test]
    fn a_call_in_a_variant_default_is_where_the_by_writes_it() {
        let sites = constants(indoc! {"
            enum class Shape:
                case Circle(r: int, made: CallSite = state(0))
                case Square
        "});
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert!(
            sites[0].contains(r#"CallSite("input.by", 3, 42, 3, 50, "made", "#),
            "{sites:?}"
        );
    }

    /// a class attribute holding a site is annotated with the class the module is given, and
    /// not with the `ty_extensions` python has no module for
    #[test]
    fn a_class_attribute_holding_a_site_is_annotated_with_the_class() {
        let lowered = lowered("class Form:\n    total = state(0)\n");
        assert!(
            lowered.contains("    total: \"CallSite\" = state(0, site=_by_site_0)\n"),
            "{lowered}"
        );
        // the name is bound once, to the class
        assert_eq!(lowered.matches("CallSite = ").count(), 1, "{lowered}");
        assert!(!lowered.contains("ty_extensions"), "{lowered}");
    }

    /// a stub declares the constants its calls pass, and reads `CallSite` from where a checker
    /// finds it
    #[test]
    fn a_stub_declares_its_sites() {
        let config = Config {
            is_stub: true,
            ..Config::test_default()
        };
        let lowered = transpile(&format!("{STATE}let count = state(0)\n"), &config)
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            lowered.contains("from _basedpython_extensions import CallSite\n"),
            "{lowered}"
        );
        assert!(lowered.contains("_by_site_0: CallSite\n"), "{lowered}");
        assert!(!lowered.contains("_by_call_site_class"), "{lowered}");
    }

    /// a key reads the definition the call is in and where in it the call is, so an edit
    /// outside the definition leaves it as it was
    #[test]
    fn a_durable_key_survives_an_edit_above_its_function() {
        let key = |line: &str| line.rsplit(", ").next().unwrap_or_default().to_owned();
        let function = "def f(context site: CallSite) -> CallSite:\n    return state(0)\n";
        let before = constants(function);
        let after = constants(&format!("let x = 1\n\n{function}"));
        assert_eq!(before.len(), 1);
        assert_eq!(after.len(), 1);
        assert_eq!(key(&before[0]), key(&after[0]));
        assert_ne!(before[0], after[0], "the line moves while the key stays");
    }

    #[test]
    fn a_durable_key_survives_a_decorator_added_to_its_function() {
        let key = |line: &str| line.rsplit(", ").next().unwrap_or_default().to_owned();
        let function = "def f(context site: CallSite) -> CallSite:\n    return state(0)\n";
        let before = constants(function);
        let after = constants(&format!("@staticmethod\n{function}"));
        assert_eq!(before.len(), 1);
        assert_eq!(after.len(), 1);
        assert_eq!(key(&before[0]), key(&after[0]));
    }

    /// a key counts lines and characters, so a file whose lines end `\r\n` keys its calls as one
    /// whose lines end `\n` does
    #[test]
    fn a_durable_key_is_the_same_whatever_the_line_endings() {
        let key = |line: &str| line.rsplit(", ").next().unwrap_or_default().to_owned();
        let function =
            "def f(context site: CallSite) -> CallSite:\n    let a = 1\n    return state(0)\n";
        let lf = constants(function);
        let crlf = constants(&function.replace('\n', "\r\n"));
        assert_eq!(lf.len(), 1);
        assert_eq!(crlf.len(), 1);
        assert_eq!(key(&lf[0]), key(&crlf[0]));
    }

    /// a lambda is a part of the definition it is written in, and two lambdas of one definition
    /// don't share a path whose keys an edit to one could hand to the other
    #[test]
    fn a_call_in_a_lambda_is_keyed_in_the_definition_holding_it() {
        let key = |line: &str| line.rsplit(", ").next().unwrap_or_default().to_owned();
        let sites = constants(indoc! {"
            def f(context site: CallSite) -> CallSite:
                let first = lambda: state(0)
                let second = lambda: state(0)
                return first()
        "});
        assert_eq!(sites.len(), 2, "{sites:?}");
        assert_ne!(key(&sites[0]), key(&sites[1]));
        let moved = constants(indoc! {"
            def f(context site: CallSite) -> CallSite:
                let first = lambda: (1, state(0))[1]
                let second = lambda: state(0)
                return first()
        "});
        assert_eq!(key(&sites[1]), key(&moved[1]), "{moved:?}");
    }

    #[test]
    fn two_calls_of_a_function_have_two_keys() {
        let key = |line: &str| line.rsplit(", ").next().unwrap_or_default().to_owned();
        let sites = constants(
            "def f(context site: CallSite) -> (CallSite, CallSite):\n    return (state(0), state(0))\n",
        );
        assert_eq!(sites.len(), 2);
        assert_ne!(key(&sites[0]), key(&sites[1]));
    }

    /// FNV-1a's published test vectors: the algorithm is fixed, so a key one build writes is
    /// the key another reads back
    #[test]
    fn the_hash_is_fnv_1a_64() {
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    fn places(start: (usize, i64), end: (usize, i64)) -> (KeyPlace, KeyPlace) {
        (
            KeyPlace {
                line: start.0,
                column: start.1,
            },
            KeyPlace {
                line: end.0,
                column: end.1,
            },
        )
    }

    #[test]
    fn the_durable_key_hashes_the_path_and_the_places() {
        assert_eq!(
            durable_key("Form", 0, places((2, 13), (2, 21))),
            fnv1a_64(b"Form\x002:13\x002:21")
        );
        assert_eq!(
            durable_key("Form", 2, places((2, 13), (2, 21))),
            fnv1a_64(b"Form\x002\x002:13\x002:21")
        );
        assert_eq!(
            durable_key("Form", 0, places((0, -3), (1, 2))),
            fnv1a_64(b"Form\x000:-3\x001:2")
        );
        assert_ne!(
            durable_key("Form", 0, places((2, 13), (2, 21))),
            durable_key("Form", 0, places((2, 13), (2, 22)))
        );
        assert_ne!(
            durable_key("Form", 0, places((2, 13), (2, 21))),
            durable_key("Other", 0, places((2, 13), (2, 21)))
        );
    }

    /// the worked example of the docs: a call at module level on line 4, columns 13 to 21
    #[test]
    fn the_documented_key() {
        assert_eq!(
            durable_key("", 0, places((3, 13), (3, 21))),
            fnv1a_64(b"\x003:13\x003:21")
        );
        assert_eq!(fnv1a_64(b"\x003:13\x003:21"), 0xa154_9891_1557_6f5e);
    }

    /// the key of each constant of `input`, in the order the module binds them
    fn keys(input: &str) -> Vec<String> {
        constants(input)
            .iter()
            .map(|line| line.rsplit(", ").next().unwrap_or_default().to_owned())
            .collect()
    }

    /// two definitions of one path, a function written in each branch of an `if`, are told
    /// apart by how many of that path come before each, so an edit to one leaves the keys of
    /// the other
    #[test]
    fn a_definition_of_a_repeated_path_keeps_its_keys_when_another_is_edited() {
        let before = keys(indoc! {"
            if True:
                def f() -> CallSite:
                    return state(1)
            else:
                def f() -> CallSite:
                    return state(2)
        "});
        let after = keys(indoc! {"
            if True:
                def f() -> CallSite:
                    let a = 1
                    return state(1)
            else:
                def f() -> CallSite:
                    return state(2)
        "});
        assert_eq!(before.len(), 2);
        assert_ne!(before[0], before[1]);
        assert_ne!(before[0], after[0], "the edited definition's call moved");
        assert_eq!(before[1], after[1]);
    }

    /// a python property and its setter are two definitions of one path
    #[test]
    fn a_setter_keeps_its_keys_when_its_getter_is_edited() {
        let property = |getter: &str| {
            keys(&format!(
                "class Form:\n    @property\n    def value(self) -> CallSite:\n{getter}        \
                 return state(1)\n    @value.setter\n    def value(self, v: int):\n        \
                 print(state(v))\n"
            ))
        };
        let before = property("");
        let after = property("        print(state(0))\n");
        assert_eq!(before.len(), 2);
        assert_eq!(after.len(), 3);
        assert_eq!(before[1], after[2]);
    }

    /// a property's `get()` and `set()` blocks are each a definition of their own
    #[test]
    fn a_set_block_keeps_its_keys_when_the_get_block_is_edited() {
        let property = |getter: &str| {
            keys(&format!(
                "class Person:\n    var age: int = 0\n        get():\n{getter}            \
                 print(state(1))\n            return field\n        set(value):\n            \
                 print(state(2))\n            field = value\n"
            ))
        };
        let before = property("");
        let after = property("            print(1)\n");
        assert_eq!(before.len(), 2);
        assert_eq!(after.len(), 2);
        assert_ne!(before[0], after[0], "the edited block's call moved");
        assert_eq!(before[1], after[1]);
    }

    /// lines count from where the body starts, so a signature written over more lines leaves
    /// the keys of the calls in the body
    #[test]
    fn a_durable_key_survives_its_signature_being_wrapped() {
        let one_line =
            keys("def f(a: int, context site: CallSite) -> CallSite:\n    return state(a)\n");
        let wrapped = keys(indoc! {"
            def f(
                a: int,
                context site: CallSite,
            ) -> CallSite:
                return state(a)
        "});
        assert_eq!(one_line.len(), 1);
        assert_eq!(one_line, wrapped);
    }

    /// columns count from the definition's own, so indenting the whole definition, into an
    /// `if`, leaves the keys of its calls
    #[test]
    fn a_durable_key_survives_its_definition_being_indented() {
        let top = keys("def f(context site: CallSite) -> CallSite:\n    return state(0)\n");
        let nested = keys(
            "if True:\n    def f(context site: CallSite) -> CallSite:\n        return state(0)\n",
        );
        assert_eq!(top.len(), 1);
        assert_eq!(top, nested);
    }

    /// the constants are named in the order the calls are written, whichever pass writes each:
    /// the trailing block's lowering, which writes `each:`, runs ahead of the one writing the
    /// other two
    #[test]
    fn the_constants_are_named_in_source_order() {
        let sites = constants(indoc! {"
            def each(fn: () -> None, context site: CallSite) -> CallSite:
                fn()
                return site

            let first = state(0)
            let second = each:
                pass
            let third = each():
                pass
        "});
        let named: Vec<&str> = sites
            .iter()
            .map(|line| line.split(" = ").next().unwrap_or_default())
            .collect();
        assert_eq!(
            named,
            ["_by_site_0", "_by_site_1", "_by_site_2"],
            "{sites:?}"
        );
        assert!(sites[0].contains("\"first\""), "{sites:?}");
        assert!(sites[1].contains("\"second\""), "{sites:?}");
        assert!(sites[2].contains("\"third\""), "{sites:?}");
    }
}
