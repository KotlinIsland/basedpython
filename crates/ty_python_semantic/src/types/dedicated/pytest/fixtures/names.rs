//! which bindings of a scope may expose a fixture under a given name, read off the syntax alone
//!
//! pytest names a fixture by the `name` its decorator gives, or else by the attribute that holds
//! it, so a fixture exposed as `resource` is held by a binding of that name, or by one whose
//! fixture is given a name:
//!
//! ```py
//! @pytest.fixture
//! def resource(): ...  # exposed as `resource`
//!
//! @pytest.fixture(name="resource")
//! def make_resource(): ...  # exposed as `resource`
//!
//! @pytest.fixture(name=RESOURCE_NAME)
//! def make_other(): ...  # exposed as whatever `RESOURCE_NAME` holds
//!
//! from helpers import make_resource  # exposed as the name `helpers.make_resource` is given
//! ```
//!
//! looking a request up then asks only those bindings what they hold, which infers their
//! decorators and follows their imports, rather than every binding of every module searched. the
//! index never decides that a binding holds a fixture: it only rules out the bindings whose syntax
//! cannot give one the requested name, and over-approximates everything else. a `name` that is not
//! a string literal is read by inference, so a binding with one is asked for every name
//!
//! this is exact only while the index reads at least the syntax these read, which a new shape of
//! declaration, alias or import they learn must also be read by here:
//!
//! - `fixture_declaration`, `fixture_application` and `unwrap_static_method`: the decorators and
//!   assigned values that declare a fixture
//! - `literal_fixture_name` and `fixture_name_from_arguments`: the `name` a declaration gives
//! - `exposures_contributed_by_definition`: the kinds of binding that expose a fixture, and the
//!   aliases, imports and stubs it follows to one
//! - `runtime_only_declaration`: the `name` a binding the checker does not reach gives

use ruff_db::parsed::{ParsedModuleRef, parsed_module};
use ruff_python_ast::{self as ast, name::Name};
use ty_module_resolver::{resolve_module_for_import_from, stub_file_to_real_module};
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::ScopeId;
use ty_python_core::{ProgramFile, global_scope, place_table, use_def_map};

use crate::Db;

/// what the syntax of a scope's bindings says about the fixture names they may give, for each
/// symbol whose bindings say anything, sorted by the symbol's name
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ScopeNames<'db> {
    symbols: Box<[(Name, SymbolNames<'db>)]>,
}

impl<'db> ScopeNames<'db> {
    fn symbol(&self, name: &Name) -> Option<&SymbolNames<'db>> {
        self.symbols
            .binary_search_by(|(symbol, _)| symbol.cmp(name))
            .ok()
            .and_then(|index| self.symbols.get(index))
            .map(|(_, names)| names)
    }

    /// returns whether a binding of `symbol` may give its fixture `name` as a string literal,
    /// leaving out what the bindings it takes its value from give
    pub(super) fn may_give_literally(&self, symbol: &Name, name: &Name) -> bool {
        self.symbol(symbol)
            .is_some_and(|names| names.given.literal.binary_search(name).is_ok())
    }

    /// the symbols with a binding whose fixture an f-string may name, which may make its name a
    /// pattern
    pub(super) fn f_string_named(&self) -> impl Iterator<Item = &Name> {
        self.symbols
            .iter()
            .filter(|(_, names)| names.f_string)
            .map(|(symbol, _)| symbol)
    }
}

/// what the syntax of one symbol's bindings says about the fixture names they may give
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct SymbolNames<'db> {
    given: GivenNames,
    /// whether a `name=` argument is an f-string that interpolates something
    f_string: bool,
    /// the names an assignment of the scope may take its value from: the assigned name, or the one
    /// positional argument of an assigned call when it is a name. this holds more than the aliases
    /// pytest follows, `alias = resource` and in a class `alias = staticmethod(resource)`, as
    /// `resource = pytest.fixture(make_resource)` records `make_resource`
    aliases: Box<[Name]>,
    /// the `from ... import` bindings, whose fixture is named as the one they import is
    imports: Box<[Definition<'db>]>,
}

/// the names a fixture may be given in place of the name of the binding that holds it
#[derive(Clone, Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct GivenNames {
    /// the names a `name=` argument spells as a string literal, sorted and without repeats
    literal: Box<[Name]>,
    /// whether a `name=` argument is any other expression, whose value only inference reads
    computed: bool,
}

impl GivenNames {
    /// returns whether every name `other` may give, `self` may too
    fn includes(&self, other: &GivenNames) -> bool {
        (self.computed || !other.computed)
            && other
                .literal
                .iter()
                .all(|name| self.literal.binary_search(name).is_ok())
    }

    fn union(&self, other: &GivenNames) -> GivenNames {
        let mut given = GivenNamesBuilder::default();
        given.add(self);
        given.add(other);
        given.finish()
    }
}

/// the [`GivenNames`] of several bindings, gathered before they are sorted
#[derive(Default)]
struct GivenNamesBuilder {
    literal: Vec<Name>,
    computed: bool,
}

impl GivenNamesBuilder {
    fn add(&mut self, given: &GivenNames) {
        self.computed |= given.computed;
        self.literal.extend_from_slice(&given.literal);
    }

    fn finish(mut self) -> GivenNames {
        self.literal.sort_unstable();
        self.literal.dedup();
        GivenNames {
            literal: self.literal.into_boxed_slice(),
            computed: self.computed,
        }
    }
}

/// reads every binding of `scope` for the fixture names its syntax may give, see [`ScopeNames`]
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn scope_names<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> ScopeNames<'db> {
    let _home =
        super::super::project::HomeComputation::enter("pytest::fixtures::names::scope_names");
    let file = scope.program_file(db);
    let module = parsed_module(db, file.python_file(db)).load(db);
    let table = place_table(db, scope);
    let mut bindings: Vec<(Name, BindingNames<'db>)> = Vec::new();
    for (_, definition, _) in use_def_map(db, scope).definitions_with_usage() {
        let Some(symbol) = definition.place(db).as_symbol() else {
            continue;
        };
        let mut names = BindingNames::default();
        match definition.kind(db) {
            DefinitionKind::Function(function) => {
                for decorator in &function.node(&module).decorator_list {
                    names.read(&decorator.expression);
                }
            }
            DefinitionKind::Assignment(assignment) => {
                let value = assignment.value(&module);
                names.read(value);
                match value {
                    ast::Expr::Name(source) => names.aliases.push(source.id.clone()),
                    ast::Expr::Call(call) => {
                        if let [ast::Expr::Name(source)] = &*call.arguments.args {
                            names.aliases.push(source.id.clone());
                        }
                    }
                    _ => {}
                }
            }
            DefinitionKind::ImportFrom(_) | DefinitionKind::StarImport(_) => {
                names.imports.push(definition);
            }
            _ => continue,
        }
        if !names.is_empty() {
            bindings.push((table.symbol(symbol).name().clone(), names));
        }
    }

    // a stable sort keeps each symbol's bindings in the order they are written
    bindings.sort_by(|(left, _), (right, _)| left.cmp(right));
    let mut symbols: Vec<(Name, BindingNames<'db>)> = Vec::new();
    for (symbol, names) in bindings {
        match symbols.last_mut() {
            Some((last, merged)) if *last == symbol => merged.extend(names),
            _ => symbols.push((symbol, names)),
        }
    }
    ScopeNames {
        symbols: symbols
            .into_iter()
            .map(|(symbol, names)| (symbol, names.finish()))
            .collect(),
    }
}

/// what the syntax of a symbol's bindings says, before it is sorted into its [`SymbolNames`]
#[derive(Default)]
struct BindingNames<'db> {
    literal: Vec<Name>,
    computed: bool,
    f_string: bool,
    aliases: Vec<Name>,
    imports: Vec<Definition<'db>>,
}

impl<'db> BindingNames<'db> {
    /// reads the `name=` argument of every call in `expression`, the calls it calls included:
    /// `fixture(name=...)`, `fixture(name=...)(function)` and `staticmethod(fixture(...))`
    fn read(&mut self, expression: &ast::Expr) {
        let ast::Expr::Call(call) = expression else {
            return;
        };
        for keyword in &call.arguments.keywords {
            if keyword
                .arg
                .as_ref()
                .is_none_or(|argument| argument.as_str() != "name")
            {
                continue;
            }
            match &keyword.value {
                // an empty name, or none, names the fixture by its binding
                ast::Expr::NoneLiteral(_) => {}
                ast::Expr::StringLiteral(literal) => {
                    let name = literal.value.to_str();
                    if !name.is_empty() {
                        self.literal.push(Name::new(name));
                    }
                }
                // with nothing interpolated, an f-string spells its name as a literal does
                ast::Expr::FString(f_string) => match uninterpolated_text(f_string) {
                    Some(name) => {
                        if !name.is_empty() {
                            self.literal.push(Name::new(name));
                        }
                    }
                    None => {
                        self.computed = true;
                        self.f_string = true;
                    }
                },
                _ => self.computed = true,
            }
        }
        self.read(&call.func);
        for argument in &call.arguments.args {
            self.read(argument);
        }
    }

    fn is_empty(&self) -> bool {
        self.literal.is_empty()
            && !self.computed
            && self.aliases.is_empty()
            && self.imports.is_empty()
    }

    fn extend(&mut self, other: BindingNames<'db>) {
        self.literal.extend(other.literal);
        self.computed |= other.computed;
        self.f_string |= other.f_string;
        self.aliases.extend(other.aliases);
        self.imports.extend(other.imports);
    }

    fn finish(self) -> SymbolNames<'db> {
        let given = GivenNamesBuilder {
            literal: self.literal,
            computed: self.computed,
        };
        SymbolNames {
            given: given.finish(),
            f_string: self.f_string,
            aliases: self.aliases.into_boxed_slice(),
            imports: self.imports.into_boxed_slice(),
        }
    }
}

/// the text of `f_string`, when it interpolates nothing
fn uninterpolated_text(f_string: &ast::ExprFString) -> Option<String> {
    let mut text = String::new();
    for part in &f_string.value {
        match part {
            ast::FStringPartRef::Literal(literal) => text.push_str(&literal.value),
            ast::FStringPartRef::FString(f_string) => {
                for element in &f_string.elements {
                    match element {
                        ast::InterpolatedStringElement::Literal(literal) => {
                            text.push_str(&literal.value);
                        }
                        ast::InterpolatedStringElement::Interpolation(_) => return None,
                    }
                }
            }
        }
    }
    Some(text)
}

/// the names the fixtures each symbol of a module's scope holds may be given, see
/// [`module_given_names`]
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
struct ModuleGivenNames {
    /// each symbol whose fixtures may be given a name, sorted by the symbol's name
    symbols: Box<[(Name, GivenNames)]>,
}

impl ModuleGivenNames {
    fn get(&self, symbol: &Name) -> Option<&GivenNames> {
        self.symbols
            .binary_search_by(|(known, _)| known.cmp(symbol))
            .ok()
            .and_then(|index| self.symbols.get(index))
            .map(|(_, given)| given)
    }
}

/// the names the fixtures the module `file` holds under `symbol` may be given, through its own
/// bindings and the aliases and imports they take their value from, as
/// `exposures_contributed_by_definition` follows them. a stub's binding is read as its runtime
/// module's. what [`module_given_names`] gives `symbol`, read for `symbol` alone, so that an
/// import of one name reads only what that name takes its value from
///
/// imports may meet in a cycle, which gives no names until another binding does
#[allow(
    clippy::needless_pass_by_value,
    reason = "Salsa requires owned query keys, and lint expectations cannot observe diagnostics from the generated function"
)]
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| GivenNames::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn given_names<'db>(db: &'db dyn Db, file: ProgramFile<'db>, symbol: Name) -> GivenNames {
    let _home =
        super::super::project::HomeComputation::enter("pytest::fixtures::names::given_names");
    let mut given = GivenNamesBuilder::default();
    if file.file(db).is_stub(db)
        && let Some(source) =
            stub_file_to_real_module(db, file.resolver_file(db)).and_then(|module| module.file(db))
    {
        given.add(given_names(
            db,
            ProgramFile::new(db, source, file.program(db)),
            symbol.clone(),
        ));
    }
    let Some(names) = scope_names(db, global_scope(db, file)).symbol(&symbol) else {
        return given.finish();
    };
    given.add(&names.given);
    for alias in &names.aliases {
        given.add(given_names(db, file, alias.clone()));
    }
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    add_imported_names(
        db,
        file,
        &parsed,
        &symbol,
        &names.imports,
        Reading::Symbol,
        &mut given,
    );
    given.finish()
}

/// how much of a module a reading of what its symbols are given reads
#[derive(Clone, Copy)]
enum Reading {
    /// one symbol, by [`given_names`]
    Symbol,
    /// every symbol, by [`module_given_names`]
    Module,
}

/// adds to `given` what the bindings `imports` of `symbol` in the module `file` import are given:
/// one name of a module by what that name alone takes its value from, and a name a star import
/// imports as `reading` reads the module it is imported from
fn add_imported_names<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    parsed: &ParsedModuleRef,
    symbol: &Name,
    imports: &[Definition<'db>],
    reading: Reading,
    given: &mut GivenNamesBuilder,
) {
    for import in imports {
        let statement = match import.kind(db) {
            DefinitionKind::ImportFrom(import) => import.import(parsed),
            DefinitionKind::StarImport(import) => import.import(parsed),
            _ => continue,
        };
        let Some(source) =
            resolve_module_for_import_from(db, file.as_importing_file(db), statement)
                .and_then(|module| module.file(db))
        else {
            continue;
        };
        let source = ProgramFile::new(db, source, file.program(db));
        match import.kind(db) {
            DefinitionKind::ImportFrom(import) => {
                given.add(given_names(
                    db,
                    source,
                    import.alias(parsed).name.id.clone(),
                ));
            }
            _ => match reading {
                Reading::Symbol => given.add(given_names(db, source, symbol.clone())),
                Reading::Module => {
                    if let Some(imported) = module_given_names(db, source).get(symbol) {
                        given.add(imported);
                    }
                }
            },
        }
    }
}

/// the names the fixtures each symbol of the module `file` holds may be given, as
/// [`given_names`] reads them for one
///
/// a module is read as a whole, rather than one symbol at a time, where a lookup needs every
/// symbol: for the bindings of a module searched, and for the module a star import of a module
/// read as a whole imports from, so that modules whose star imports meet in a cycle meet once for
/// all their symbols. such a cycle gives no names until another binding does
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ModuleGivenNames::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
fn module_given_names<'db>(db: &'db dyn Db, file: ProgramFile<'db>) -> ModuleGivenNames {
    let _home = super::super::project::HomeComputation::enter(
        "pytest::fixtures::names::module_given_names",
    );
    let runtime = if file.file(db).is_stub(db) {
        stub_file_to_real_module(db, file.resolver_file(db))
            .and_then(|module| module.file(db))
            .map(|source| module_given_names(db, ProgramFile::new(db, source, file.program(db))))
    } else {
        None
    };
    let runtime_given = |symbol: &Name| runtime.and_then(|runtime| runtime.get(symbol));
    let symbols = &scope_names(db, global_scope(db, file)).symbols;
    let parsed = parsed_module(db, file.python_file(db)).load(db);

    // what each symbol's own bindings give, with what the bindings they import are given
    let mut builders: Vec<GivenNamesBuilder> = symbols
        .iter()
        .map(|(symbol, names)| {
            let mut given = GivenNamesBuilder::default();
            if let Some(runtime) = runtime_given(symbol) {
                given.add(runtime);
            }
            given.add(&names.given);
            add_imported_names(
                db,
                file,
                &parsed,
                symbol,
                &names.imports,
                Reading::Module,
                &mut given,
            );
            given
        })
        .collect();

    // an alias is given what the symbol it takes its value from is: the symbols that alias each
    // symbol of the scope, and for a stub what its runtime module gives a symbol the stub does not
    // bind
    let mut aliased_by: Vec<Vec<usize>> = vec![Vec::new(); symbols.len()];
    for (index, (_, names)) in symbols.iter().enumerate() {
        for alias in &names.aliases {
            match symbols.binary_search_by(|(symbol, _)| symbol.cmp(alias)) {
                Ok(source) => {
                    if let Some(aliases) = aliased_by.get_mut(source) {
                        aliases.push(index);
                    }
                }
                Err(_) => {
                    if let (Some(runtime), Some(given)) =
                        (runtime_given(alias), builders.get_mut(index))
                    {
                        given.add(runtime);
                    }
                }
            }
        }
    }
    let mut given: Vec<GivenNames> = builders
        .into_iter()
        .map(GivenNamesBuilder::finish)
        .collect();
    let mut pending: Vec<usize> = (0..symbols.len()).collect();
    while let Some(source) = pending.pop() {
        let Some(aliases) = aliased_by.get(source) else {
            continue;
        };
        for &alias in aliases {
            let (Some(source_given), Some(alias_given)) = (given.get(source), given.get(alias))
            else {
                continue;
            };
            if alias_given.includes(source_given) {
                continue;
            }
            let merged = alias_given.union(source_given);
            if let Some(alias_given) = given.get_mut(alias) {
                *alias_given = merged;
            }
            pending.push(alias);
        }
    }

    let own = symbols
        .iter()
        .zip(given)
        .map(|((symbol, _), given)| (symbol.clone(), given));
    // a stub's importers read what its runtime module gives a symbol the stub does not bind
    let runtime_only = runtime
        .into_iter()
        .flat_map(|runtime| &runtime.symbols)
        .filter(|(symbol, _)| {
            symbols
                .binary_search_by(|(known, _)| known.cmp(symbol))
                .is_err()
        })
        .map(|(symbol, given)| (symbol.clone(), given.clone()));
    let mut entries: Vec<(Name, GivenNames)> = own
        .chain(runtime_only)
        .filter(|(_, given)| given.computed || !given.literal.is_empty())
        .collect();
    entries.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    ModuleGivenNames {
        symbols: entries.into_boxed_slice(),
    }
}

/// for each name, the symbols of a module's scope that may expose a fixture under it although
/// they are named otherwise (see [`module_fixture_names`])
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ModuleFixtureNames {
    /// the symbols whose fixtures may be given each name a literal spells, sorted by that name
    literal: Box<[(Name, Box<[Name]>)]>,
    /// the symbols whose fixtures may be given a name only inference reads, sorted
    computed: Box<[Name]>,
}

impl ModuleFixtureNames {
    /// the symbols whose fixtures a string literal may give `name`, leaving out the
    /// [`Self::computed`] ones
    pub(super) fn literally_giving(&self, name: &Name) -> &[Name] {
        self.literal
            .binary_search_by(|(literal, _)| literal.cmp(name))
            .ok()
            .and_then(|index| self.literal.get(index))
            .map_or(&[], |(_, symbols)| symbols)
    }

    /// the symbols whose fixtures may be given any name, sorted
    pub(super) fn computed(&self) -> &[Name] {
        &self.computed
    }

    pub(super) fn is_computed(&self, symbol: &Name) -> bool {
        self.computed.binary_search(symbol).is_ok()
    }
}

/// the symbols of the module scope of `file`, which is no stub, that may expose a fixture under a
/// name other than their own: the names [`module_given_names`] finds for each
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn module_fixture_names<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
) -> ModuleFixtureNames {
    let _home = super::super::project::HomeComputation::enter(
        "pytest::fixtures::names::module_fixture_names",
    );
    let mut literal: Vec<(Name, Name)> = Vec::new();
    let mut computed = Vec::new();
    // the symbols are sorted, so `computed` is too
    for (symbol, given) in &module_given_names(db, file).symbols {
        if given.computed {
            computed.push(symbol.clone());
            continue;
        }
        literal.extend(
            given
                .literal
                .iter()
                .map(|name| (name.clone(), symbol.clone())),
        );
    }
    literal.sort_unstable();

    let mut buckets: Vec<(Name, Vec<Name>)> = Vec::new();
    for (name, symbol) in literal {
        match buckets.last_mut() {
            Some((last, symbols)) if *last == name => symbols.push(symbol),
            _ => buckets.push((name, vec![symbol])),
        }
    }
    ModuleFixtureNames {
        literal: buckets
            .into_iter()
            .map(|(name, symbols)| (name, symbols.into_boxed_slice()))
            .collect(),
        computed: computed.into_boxed_slice(),
    }
}
