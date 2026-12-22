//! every way a module's top level gives a name a value
//!
//! a settings module and a url configuration are both read for what django ends
//! up holding under a name once the module has run: `INSTALLED_APPS`, `TEMPLATES`,
//! `urlpatterns`. nothing here decides which of two statements wins. every
//! statement that gives the name a value is kept, a statement in an `if` beside
//! one outside it, so what a reader builds from them is everything the name may
//! hold: a superset, which is what saying "django has no such template" needs.
//! the one statement that is known to win is a `name = value` the module's top
//! level runs whatever happens, whose value doesn't read the name: nothing bound
//! before it is held once it has run
//!
//! the other half is knowing that nothing else touched the name. a read of it in
//! a position none of the kept statements accounts for (an argument, a subscript,
//! another name's value) may be a change this cannot see, so the name is recorded
//! as loose and its reader gives up on it

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;
use ty_project::Db;
use ty_python_semantic::SemanticModel;

/// one way a module gives a name a value
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum Binding<V> {
    /// `name = value`
    Value(V),
    /// `name += value`, `name.extend(value)`
    Extended(V),
    /// `name.append(value)`, `name.insert(index, value)`
    Element(V),
    /// `from module import original as name`, the module `None` where it can't be found
    Imported(Option<File>, CompactString),
    /// a statement that binds the name any other way
    Opaque,
}

/// a name, and every way the module binds it
type Named<V> = (CompactString, Box<[Binding<V>]>);

/// what a module's top level binds
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct ModuleBindings<V> {
    names: Box<[Named<V>]>,
    /// the bindings a later `name = value` replaced, which the name no longer holds but which
    /// may still hold the value of another name, or be held by one
    replaced: Box<[Named<V>]>,
    /// the modules a `from module import *` names, `None` for one that can't be found
    star_imports: Box<[Option<File>]>,
    /// the names a `name = value` binds after every star import, which none of those modules
    /// gives its value, sorted
    bound_after_star_imports: Box<[CompactString]>,
    /// the names read where no binding accounts for the read, sorted
    loose: Box<[CompactString]>,
}

impl<V> Default for ModuleBindings<V> {
    fn default() -> Self {
        Self {
            names: Box::default(),
            replaced: Box::default(),
            star_imports: Box::default(),
            bound_after_star_imports: Box::default(),
            loose: Box::default(),
        }
    }
}

impl<V> ModuleBindings<V> {
    pub(super) fn of(&self, name: &str) -> &[Binding<V>] {
        self.names
            .iter()
            .find(|(bound, _)| bound == name)
            .map_or(&[], |(_, bindings)| bindings)
    }

    /// the modules whose star import may give `name` the value it holds
    fn star_imports(&self, name: &str) -> &[Option<File>] {
        if self
            .bound_after_star_imports
            .binary_search_by(|bound| bound.as_str().cmp(name))
            .is_ok()
        {
            return &[];
        }
        &self.star_imports
    }

    fn is_loose(&self, name: &str) -> bool {
        self.loose
            .binary_search_by(|loose| loose.as_str().cmp(name))
            .is_ok()
    }

    /// whether the list or dict `name` holds may be changed where no statement
    /// that names it shows the change. `reading` are the names being read
    pub(super) fn changes_unseen(&self, name: &str, reading: &[(File, CompactString)]) -> bool
    where
        V: Read,
    {
        self.is_loose(name)
            // `EXTRA = INSTALLED_APPS` makes `EXTRA.append(…)` a change to
            // `INSTALLED_APPS` that no statement naming `INSTALLED_APPS` shows,
            // unless it is `EXTRA` that is being read
            || self
                .bound(
                    |binding| matches!(binding, Binding::Value(value) if value.name() == Some(name)),
                )
                .any(|alias| !reading.iter().any(|(_, read)| read == alias))
            // and a list or a dict that holds the value can be reached into for it
            || self
                .bound(|binding| {
                    matches!(
                        binding,
                        Binding::Value(value) | Binding::Element(value) if value.holds(name)
                    )
                })
                .any(|holder| self.is_loose(holder))
    }

    /// the names one of whose bindings `matches`, a replaced one among them
    fn bound<'a>(
        &'a self,
        mut matches: impl FnMut(&Binding<V>) -> bool + 'a,
    ) -> impl Iterator<Item = &'a str> + 'a {
        self.names
            .iter()
            .chain(&self.replaced)
            .filter(move |(_, bindings)| bindings.iter().any(&mut matches))
            .map(|(name, _)| name.as_str())
    }
}

/// a value a reader converts the expressions of a module to
pub(super) trait Read: Sized + 'static {
    /// what the top level of `file` binds, read as this kind of value
    fn module(db: &dyn Db, file: File) -> &ModuleBindings<Self>;

    /// the name the value is, where it is nothing but a name
    fn name(&self) -> Option<&str>;

    /// whether the value is a display that keeps hold of what `name` is bound to
    fn holds(&self, name: &str) -> bool;

    /// the statements of other modules that add to the list or dict `name` of
    /// `file` holds, or `None` where another module may change it in a way no
    /// statement shows
    fn added_outside<'db>(
        _db: &'db dyn Db,
        _file: File,
        _name: &str,
    ) -> Option<Vec<(File, &'db Binding<Self>)>> {
        Some(Vec::new())
    }
}

/// how many modules a name is followed through
const MAX_IMPORT_DEPTH: usize = 16;

/// every statement that binds `name` as `file` sees it, with the module each is written in
///
/// `None` where one of them can't be read. `changeable` says the name holds a
/// list or a dict, which a read this didn't account for may have changed.
/// `reading` are the names the caller is in the middle of reading
pub(super) fn bindings_of<'db, V: Read>(
    db: &'db dyn Db,
    file: File,
    name: &str,
    changeable: bool,
    reading: &[(File, CompactString)],
) -> Option<Vec<(File, &'db Binding<V>)>> {
    followed(db, file, name, changeable, reading, MAX_IMPORT_DEPTH)
}

fn followed<'db, V: Read>(
    db: &'db dyn Db,
    file: File,
    name: &str,
    changeable: bool,
    reading: &[(File, CompactString)],
    depth: usize,
) -> Option<Vec<(File, &'db Binding<V>)>> {
    if depth == 0 {
        return None;
    }
    let module = V::module(db, file);
    let mut found = Vec::new();

    if changeable {
        if module.changes_unseen(name, reading) {
            return None;
        }
        found.extend(V::added_outside(db, file, name)?);
    }

    for imported in module.star_imports(name) {
        found.extend(followed(
            db,
            (*imported)?,
            name,
            changeable,
            reading,
            depth - 1,
        )?);
    }
    for binding in module.of(name) {
        match binding {
            Binding::Imported(module, original) => {
                found.extend(followed(
                    db,
                    (*module)?,
                    original,
                    changeable,
                    reading,
                    depth - 1,
                )?);
            }
            Binding::Opaque => return None,
            binding => found.push((file, binding)),
        }
    }

    Some(found)
}

/// the name nodes a reader has accounted for
pub(super) type Reads = FxHashSet<TextRange>;

/// read what the top level of `body`, the module `file`, binds
///
/// `convert` turns a bound expression into the reader's own value, adding to the
/// set it is given every name node it kept as a name
pub(super) fn module_bindings<V>(
    db: &dyn Db,
    file: File,
    body: &[Stmt],
    convert: &mut dyn FnMut(&Expr, &mut Reads) -> V,
) -> ModuleBindings<V> {
    let mut collector = Collector {
        model: SemanticModel::new(db, db.program_file(file)),
        convert,
        names: Vec::new(),
        replaced: Vec::new(),
        star_imports: Vec::new(),
        bound_after_star_imports: FxHashSet::default(),
        accounted: Reads::default(),
    };
    collector.statements(body, true);

    let Collector {
        mut names,
        replaced,
        star_imports,
        bound_after_star_imports,
        accounted,
        ..
    } = collector;

    let mut stray = Stray {
        accounted,
        loose: FxHashSet::default(),
        rebound: Vec::new(),
    };
    stray.visit_body(body);

    for name in stray.rebound {
        push(&mut names, name, Binding::Opaque);
    }

    let mut loose: Vec<CompactString> = stray.loose.into_iter().collect();
    loose.sort_unstable();
    let mut bound_after_star_imports: Vec<CompactString> =
        bound_after_star_imports.into_iter().collect();
    bound_after_star_imports.sort_unstable();

    ModuleBindings {
        names: names
            .into_iter()
            .map(|(name, bindings)| (name, bindings.into_boxed_slice()))
            .collect(),
        replaced: replaced
            .into_iter()
            .map(|(name, bindings)| (name, bindings.into_boxed_slice()))
            .collect(),
        star_imports: star_imports.into_boxed_slice(),
        bound_after_star_imports: bound_after_star_imports.into_boxed_slice(),
        loose: loose.into_boxed_slice(),
    }
}

fn push<V>(
    names: &mut Vec<(CompactString, Vec<Binding<V>>)>,
    name: CompactString,
    binding: Binding<V>,
) {
    match names.iter_mut().find(|(bound, _)| *bound == name) {
        Some((_, bindings)) => bindings.push(binding),
        None => names.push((name, vec![binding])),
    }
}

struct Collector<'a, 'db, V> {
    model: SemanticModel<'db>,
    convert: &'a mut dyn FnMut(&Expr, &mut Reads) -> V,
    names: Vec<(CompactString, Vec<Binding<V>>)>,
    replaced: Vec<(CompactString, Vec<Binding<V>>)>,
    star_imports: Vec<Option<File>>,
    bound_after_star_imports: FxHashSet<CompactString>,
    accounted: Reads,
}

impl<V> Collector<'_, '_, V> {
    fn bind(
        &mut self,
        target: &ast::ExprName,
        binding: impl FnOnce(V) -> Binding<V>,
        value: &Expr,
    ) {
        self.accounted.insert(target.range());
        let value = (self.convert)(value, &mut self.accounted);
        push(
            &mut self.names,
            target.id.to_compact_string(),
            binding(value),
        );
    }

    /// forget what `target` was bound to before `value`, which the module's top level gives it
    /// whatever happens: once that has run, the name holds nothing bound before it, unless
    /// `value` reads the name
    fn replace(&mut self, target: &ast::ExprName, value: &Expr) {
        let mut reads = ReadsName {
            name: &target.id,
            found: false,
        };
        reads.visit_expr(value);
        if reads.found {
            return;
        }
        if let Some(index) = self
            .names
            .iter()
            .position(|(bound, _)| *bound == target.id.as_str())
        {
            let earlier = self.names.remove(index);
            self.replaced.push(earlier);
        }
        self.bound_after_star_imports
            .insert(target.id.to_compact_string());
    }

    /// every statement the module runs at its top level, whichever branch it is in. `top` says
    /// the statements are the module's own top level, which runs each of them in turn
    fn statements(&mut self, body: &[Stmt], top: bool) {
        for statement in body {
            match statement {
                Stmt::Assign(assign) => {
                    if let [Expr::Name(target)] = assign.targets.as_slice() {
                        if top {
                            self.replace(target, &assign.value);
                        }
                        self.bind(target, Binding::Value, &assign.value);
                    }
                }
                Stmt::AnnAssign(assign) => {
                    if let Expr::Name(target) = &*assign.target {
                        match assign.value.as_deref() {
                            Some(value) => {
                                if top {
                                    self.replace(target, value);
                                }
                                self.bind(target, Binding::Value, value);
                            }
                            // a bare annotation binds nothing
                            None => {
                                self.accounted.insert(target.range());
                            }
                        }
                    }
                }
                Stmt::AugAssign(assign) => {
                    if let Expr::Name(target) = &*assign.target
                        && assign.op == ast::Operator::Add
                    {
                        self.bind(target, Binding::Extended, &assign.value);
                    }
                }
                Stmt::Expr(expression) => self.method_call(&expression.value),
                Stmt::ImportFrom(import) => self.import_from(import),
                Stmt::Import(import) => {
                    for alias in &import.names {
                        let bound = alias.asname.as_ref().map_or_else(
                            || alias.name.split('.').next().unwrap_or_default(),
                            ast::Identifier::as_str,
                        );
                        push(&mut self.names, bound.to_compact_string(), Binding::Opaque);
                    }
                }
                Stmt::FunctionDef(function) => {
                    push(
                        &mut self.names,
                        function.name.to_compact_string(),
                        Binding::Opaque,
                    );
                }
                Stmt::ClassDef(class) => {
                    push(
                        &mut self.names,
                        class.name.to_compact_string(),
                        Binding::Opaque,
                    );
                }
                Stmt::If(conditional) => {
                    self.statements(&conditional.body, false);
                    for clause in &conditional.elif_else_clauses {
                        self.statements(&clause.body, false);
                    }
                }
                Stmt::Try(attempt) => {
                    self.statements(&attempt.body, false);
                    for handler in &attempt.handlers {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        self.statements(&handler.body, false);
                    }
                    self.statements(&attempt.orelse, false);
                    self.statements(&attempt.finalbody, false);
                }
                Stmt::With(with) => self.statements(&with.body, false),
                Stmt::For(repeat) => {
                    self.statements(&repeat.body, false);
                    self.statements(&repeat.orelse, false);
                }
                Stmt::While(repeat) => {
                    self.statements(&repeat.body, false);
                    self.statements(&repeat.orelse, false);
                }
                Stmt::Match(matched) => {
                    for case in &matched.cases {
                        self.statements(&case.body, false);
                    }
                }
                _ => {}
            }
        }
    }

    /// `name.append(value)`, `name.insert(index, value)` and `name.extend(value)`
    fn method_call(&mut self, expr: &Expr) {
        let Expr::Call(call) = expr else {
            return;
        };
        let Expr::Attribute(method) = &*call.func else {
            return;
        };
        let Expr::Name(receiver) = &*method.value else {
            return;
        };
        if !call.arguments.keywords.is_empty()
            || call.arguments.args.iter().any(Expr::is_starred_expr)
        {
            return;
        }

        match (method.attr.as_str(), &*call.arguments.args) {
            ("append", [value]) | ("insert", [_, value]) => {
                self.bind(receiver, Binding::Element, value);
            }
            ("extend", [value]) => self.bind(receiver, Binding::Extended, value),
            _ => {}
        }
    }

    fn import_from(&mut self, import: &ast::StmtImportFrom) {
        let module = self
            .model
            .resolve_module(import.module.as_deref(), import.level)
            .and_then(|module| module.file(self.model.db()));

        for alias in &import.names {
            if &alias.name == "*" {
                self.star_imports.push(module);
                // the module may bind any name again
                self.bound_after_star_imports.clear();
                continue;
            }
            let bound = alias.asname.as_ref().unwrap_or(&alias.name);
            push(
                &mut self.names,
                bound.to_compact_string(),
                Binding::Imported(module, alias.name.to_compact_string()),
            );
        }
    }
}

/// whether an expression reads the name `name`, anywhere in it
struct ReadsName<'a> {
    name: &'a str,
    found: bool,
}

impl<'ast> Visitor<'ast> for ReadsName<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Name(name) = expr
            && name.id == self.name
        {
            self.found = true;
        }
        walk_expr(self, expr);
    }
}

/// finds the names read or bound where the collector accounted for neither
struct Stray {
    accounted: Reads,
    loose: FxHashSet<CompactString>,
    rebound: Vec<CompactString>,
}

impl<'ast> Visitor<'ast> for Stray {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            // a comparison reads its operands and changes none of them
            Expr::Compare(compare) => {
                for operand in &compare.operands {
                    if let Expr::Name(name) = operand {
                        self.accounted.insert(name.range());
                    }
                }
            }
            Expr::Name(name) if !self.accounted.contains(&name.range()) => {
                let id = name.id.to_compact_string();
                if !matches!(name.ctx, ExprContext::Load) {
                    self.rebound.push(id.clone());
                }
                self.loose.insert(id);
            }
            _ => {}
        }

        walk_expr(self, expr);
    }
}
