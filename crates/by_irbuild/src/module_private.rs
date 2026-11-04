//! the module-level `private` symbols, and the name the module binds each under
//!
//! `private` hides a module-level symbol by binding it under another name: `private class
//! Early` is bound as `_Early`, or as `_Early2` where the module already has an `_Early`. the
//! transpiler decides which, since it writes the module that binds it, so a compiled frame
//! reading one from the module namespace asks for that decision rather than spelling a name
//! of its own

use std::cell::OnceCell;

use by_ir::function::{ClassIr, Decorator, Function};
use by_ir::ops::Op;
use ruff_python_ast::PythonVersion;
use ruff_python_ast::name::Name;
use ty_python_semantic::SemanticModel;

use crate::mapper::Decline;

/// the module's `private` symbols, and the name the module binds each under
pub(crate) struct ModulePrivate<'src> {
    /// the module-level names the module declares `private`, as the source declares them
    symbols: Vec<Name>,
    /// the module's text
    source: &'src str,
    /// the version the module is analysed at, which its interpreted build is transpiled for
    python_version: PythonVersion,
    /// the name each symbol is bound under, as the transpile that writes the interpreted build
    /// decides it, asked for the first time a frame reads one. `None` where that transpile
    /// fails, which leaves no name to read one by
    bound: OnceCell<Option<by_transforms::PrivateNames>>,
}

impl<'src> ModulePrivate<'src> {
    /// the `private` symbols of the module `model` reads, whose text is `source`, analysed at
    /// `python_version`
    pub(crate) fn of(
        model: &SemanticModel<'_>,
        source: &'src str,
        python_version: PythonVersion,
    ) -> Self {
        Self {
            symbols: model.private_module_symbols(),
            source,
            python_version,
            bound: OnceCell::new(),
        }
    }

    /// the transpile's decision, or `None` where the module does not transpile
    fn bound(&self) -> Option<&by_transforms::PrivateNames> {
        self.bound
            .get_or_init(|| {
                let config = by_transforms::Config {
                    min_version: self.python_version,
                    ..by_transforms::Config::default()
                };
                by_transforms::private_names_analysed_at(self.source, &config, self.python_version)
                    .ok()
            })
            .as_ref()
    }

    /// whether the module declares no `private` symbol at all
    pub(crate) fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    /// whether the module declares `name` `private`
    pub(crate) fn declares(&self, name: &str) -> bool {
        self.symbols.iter().any(|symbol| symbol == name)
    }

    /// whether the name each `private` symbol is bound under is known
    pub(crate) fn decided(&self) -> bool {
        self.is_empty() || self.bound().is_some()
    }

    /// the name the module binds `name` under, for a frame that reads `name` from the module
    /// namespace: the transpiler's for a `private` symbol, and `name` itself for anything else
    pub(crate) fn bound_as<'a>(&'a self, name: &'a str) -> &'a str {
        if !self.declares(name) {
            return name;
        }
        self.bound()
            .and_then(|bound| bound.emitted(name))
            .unwrap_or(name)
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
        self.declares(name) && self.bound().and_then(|bound| bound.emitted(name)) != Some(name)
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

    fn refuse_renamed<'a>(&self, mut names: impl Iterator<Item = &'a str>) -> Result<(), Decline> {
        match names.find(|name| self.renamed(name)) {
            Some(name) => Err(Decline::new(format!(
                "`{name}` is reached by the name the source declares it under, and the module \
                 binds this `private` symbol under another"
            ))),
            None => Ok(()),
        }
    }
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
