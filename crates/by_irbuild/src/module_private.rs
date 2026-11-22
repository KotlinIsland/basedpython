//! the module-level `private` symbols, and the name the module binds each under
//!
//! `private` hides a module-level symbol by binding it under another name: `private class
//! Early` is bound as `_Early`, or as `_Early2` where the module already has an `_Early`. the
//! transpiler decides which, since it writes the module that binds it, so a compiled frame
//! reading one from the module namespace reads that decision off the module's
//! [twin](crate::twin) rather than spelling a name of its own

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use by_ir::function::{ClassIr, Decorator, Function};
use by_ir::ops::Op;
use ruff_python_ast::name::Name;
use ruff_python_ast::{Expr, Stmt};
use ruff_text_size::{Ranged, TextSize};
use ty_python_semantic::SemanticModel;

use crate::mapper::Decline;
use crate::twin::Twin;

/// the module's `private` symbols, and the name the module binds each under
pub(crate) struct ModulePrivate<'a> {
    /// the module-level names the module declares `private`, as the source declares them
    symbols: Vec<Name>,
    /// the module's text and its statements
    source: &'a str,
    suite: &'a [Stmt],
    /// the python of the interpreted build, where there is one
    twin: Option<&'a Twin>,
    /// the name each symbol is bound under, as that python binds it, asked for the first time
    /// a frame reads one. a symbol the python does not say it of is in here under no name
    bound: OnceCell<HashMap<Name, String>>,
}

impl<'a> ModulePrivate<'a> {
    /// the `private` symbols of the module `model` reads, whose text is `source` and statements
    /// are `suite`, and whose python is `twin`
    pub(crate) fn of(
        model: &SemanticModel<'_>,
        source: &'a str,
        suite: &'a [Stmt],
        twin: Option<&'a Twin>,
    ) -> Self {
        Self {
            symbols: model.private_module_symbols(),
            source,
            suite,
            twin,
            bound: OnceCell::new(),
        }
    }

    /// the name `symbol` is bound under, or `None` where the python does not say
    fn bound(&self, symbol: &str) -> Option<&str> {
        self.bound
            .get_or_init(|| self.read_off_the_twin())
            .get(symbol)
            .map(String::as_str)
    }

    /// each symbol paired with what the python binds where the source binds it
    ///
    /// a line of the python knows the line of the source it comes of, and binds in the order
    /// that line does. a symbol bound on a line that has none of the python's, as an
    /// `enum class` has, or that the two bind a different number of names on, is paired with
    /// nothing
    fn read_off_the_twin(&self) -> HashMap<Name, String> {
        let mut bound: HashMap<Name, String> = HashMap::new();
        let Some(twin) = self.twin else {
            return bound;
        };
        let (Some((lines, _)), Some(parsed)) = (twin.origins.as_ref(), twin.parsed()) else {
            return bound;
        };
        let python = by_line(&twin.python, parsed.suite(), |line| {
            lines.get(line).copied().flatten().map(|line| line as usize)
        });
        let mut unsaid: HashSet<&Name> = HashSet::new();
        for (line, names) in by_line(self.source, self.suite, Some) {
            let written = python
                .get(&line)
                .filter(|written| written.len() == names.len());
            for (index, name) in names.iter().enumerate() {
                let Some(symbol) = self.symbols.iter().find(|symbol| symbol == name) else {
                    continue;
                };
                let emitted = written.and_then(|written| written.get(index));
                if emitted.is_none_or(|emitted| {
                    bound
                        .insert(symbol.clone(), (*emitted).to_owned())
                        .is_some_and(|other| other != *emitted)
                }) {
                    unsaid.insert(symbol);
                }
            }
        }
        bound.retain(|symbol, _| !unsaid.contains(symbol));
        bound
    }

    /// whether the module declares no `private` symbol at all
    pub(crate) fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    /// whether the module declares `name` `private`
    pub(crate) fn declares(&self, name: &str) -> bool {
        self.symbols.iter().any(|symbol| symbol == name)
    }

    /// whether the name the `private` symbol `name` is bound under is known
    pub(crate) fn decided(&self, name: &str) -> bool {
        self.bound(name).is_some()
    }

    /// the name the module binds `name` under, for a frame that reads `name` from the module
    /// namespace: the transpiler's for a `private` symbol, and `name` itself for anything else
    pub(crate) fn bound_as<'n>(&'n self, name: &'n str) -> &'n str {
        if !self.declares(name) {
            return name;
        }
        self.bound(name).unwrap_or(name)
    }

    /// `path`, a name or a chain of attributes read off one that module init looks up in the
    /// module namespace, with its root read under the name the module binds it under
    pub(crate) fn bound_path(&self, path: &str) -> String {
        match path.split_once('.') {
            Some((root, attributes)) => format!("{}.{attributes}", self.bound_as(root)),
            None => self.bound_as(path).to_owned(),
        }
    }

    /// `decorator`, written in the source and applied by module init, resolved from the name
    /// the module binds its root under
    pub(crate) fn bound_decorator(&self, decorator: Decorator) -> Decorator {
        let root = self.bound_as(decorator.root()).to_owned();
        decorator.rooted_at(root)
    }

    /// whether `name` is a `private` symbol the module binds under another name, so the
    /// module namespace never holds it under `name` itself
    fn renamed(&self, name: &str) -> bool {
        self.declares(name) && self.bound(name).is_none_or(|bound| bound != name)
    }

    /// refuse `function` where it reaches the module namespace by the name the source declares
    /// a `private` symbol under, which the module never binds. every frame that reads one is
    /// meant to ask [`Self::bound_as`], and a lowering that reaches the namespace some other
    /// way, such as the test a builtin's own lowering makes that the name still holds it,
    /// would otherwise read past the symbol to whatever the name holds without it
    ///
    /// module init reaches it too: it looks up each decorator it applies, and a module-level
    /// function it installs under the function's own name
    pub(crate) fn verify(&self, function: &Function) -> Result<(), Decline> {
        if self.is_empty() {
            return Ok(());
        }
        let installed =
            (function.exported && function.owner.is_none()).then_some(function.name.as_str());
        self.refuse_renamed(
            function
                .blocks
                .iter()
                .flat_map(|block| &block.ops)
                .flat_map(namespace_names)
                .chain(function.decorators.iter().map(Decorator::root))
                .chain(installed),
        )
    }

    /// refuse `class` where module init, building it, looks up the name the source declares
    /// a `private` symbol under: a base, a class keyword, a decorator, or the class's own
    /// name, which it installs the class under. init runs after the interpreted module has
    /// bound every name, so a lookup by that name fails the whole import with a `NameError`
    /// where the class could have been left interpreted instead
    pub(crate) fn verify_class(&self, class: &ClassIr) -> Result<(), Decline> {
        if self.is_empty() {
            return Ok(());
        }
        let installed = class.exported.then_some(class.name.as_str());
        self.refuse_renamed(class.header_reads().chain(installed))
    }

    fn refuse_renamed<'n>(&self, mut names: impl Iterator<Item = &'n str>) -> Result<(), Decline> {
        match names.find(|name| self.renamed(name)) {
            Some(name) => Err(Decline::new(format!(
                "`{name}` is reached by the name the source declares it under, and the module \
                 binds this `private` symbol under another"
            ))),
            None => Ok(()),
        }
    }
}

/// the names `suite` binds, by the line of `text` each is bound on as `numbered` numbers it. a
/// line is counted by `\n` alone, as the lines a transpile wrote are
fn by_line<'n>(
    text: &str,
    suite: &'n [Stmt],
    numbered: impl Fn(usize) -> Option<usize>,
) -> BTreeMap<usize, Vec<&'n str>> {
    let breaks: Vec<usize> = text.match_indices('\n').map(|(at, _)| at).collect();
    let mut found: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for (name, at) in bindings(suite) {
        let line = breaks.partition_point(|&line_break| line_break < at.to_usize());
        if let Some(line) = numbered(line) {
            found.entry(line).or_default().push(name);
        }
    }
    found
}

/// each name the statements of a module scope bind, and where, in the order they stand
fn bindings(suite: &[Stmt]) -> Vec<(&str, TextSize)> {
    let mut found = Vec::new();
    for statement in crate::walk(suite) {
        match statement {
            Stmt::FunctionDef(node) => found.push((node.name.as_str(), node.name.start())),
            Stmt::ClassDef(node) => found.push((node.name.as_str(), node.name.start())),
            Stmt::TypeAlias(node) => found.extend(target(&node.name)),
            Stmt::AnnAssign(node) => found.extend(target(&node.target)),
            Stmt::Assign(node) => found.extend(node.targets.iter().filter_map(target)),
            _ => {}
        }
    }
    found
}

fn target(expr: &Expr) -> Option<(&str, TextSize)> {
    expr.as_name_expr()
        .map(|name| (name.id.as_str(), name.start()))
}

/// every name `op` looks up in the module namespace
fn namespace_names(op: &Op) -> Vec<&str> {
    match op {
        Op::LoadGlobal { name, .. }
        | Op::StoreGlobal { name, .. }
        | Op::DeleteGlobal { name, .. }
        | Op::BuiltinStands { name, .. }
        | Op::ResolveFunction { name, .. }
        | Op::FunctionStood { name, .. }
        | Op::FunctionStands { name, .. }
        | Op::FunctionCallee { name, .. } => vec![name.as_str()],
        Op::CallPython { callee, .. } => vec![callee.as_str()],
        Op::OnceBound { names, .. } => names.iter().map(String::as_str).collect(),
        _ => Vec::new(),
    }
}
