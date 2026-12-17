//! what a settings module holds once python has run it
//!
//! ```py
//! # mysite/settings/base.py
//! INSTALLED_APPS = ["django.contrib.auth"]
//!
//! # mysite/settings/local.py
//! from .base import *
//!
//! INSTALLED_APPS += ["debug_toolbar"]
//! INSTALLED_APPS.append("polls")
//! ```
//!
//! leaves `INSTALLED_APPS` of `mysite.settings.local` holding three apps. the module's top level is
//! run statement by statement over the values it builds: assignments, augmented assignments, the
//! methods of `list` and `dict` that change one in place, item assignments, and imports of the
//! project's own modules. what each operation is comes from the checker: a call is `list.append`
//! because the checker resolves it to `list.append`, a branch is taken because the checker knows
//! its test, and a string is a string because the checker infers it as one
//!
//! where python may or may not run a statement, what it would change can't be told, and where a
//! value is handed to code that is not read here, which may change it, it can't be told either:
//! each is [`Value::Unknown`] rather than the value the code would have held without it

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_python_ast::name::Name;
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashMap;
use ty_module_resolver::{
    ImportingFile, ModuleName, resolve_module, resolve_module_for_import_from, resolve_real_module,
};
use ty_python_core::ProgramFile;

use crate::declaration::{callee, declaration, single_definition};
use crate::types::ide_support::{
    ResolvedDefinition, definitions_for_attribute, definitions_for_bin_op,
    reads_module_implicit_global, runtime_truthiness, string_literal_value,
};
use crate::{Db, SemanticModel};

/// the path operations a settings module builds a database file's path with
const PATH_CLASS: &str = "pathlib.Path";
const PATH_DIVIDE: &str = "pathlib.PurePath.__truediv__";
const PATH_PARENT: &str = "pathlib.PurePath.parent";
const PATH_RESOLVE: &str = "pathlib.Path.resolve";
const PATH_ABSOLUTE: &str = "pathlib.Path.absolute";
const OS_PATH_MODULES: [&str; 2] = ["posixpath", "ntpath"];

/// the builtins that make a container from the values they are given
const LIST: &str = "builtins.list";
const TUPLE: &str = "builtins.tuple";
const DICT: &str = "builtins.dict";
const STR: &str = "builtins.str";

/// the methods of `list` and `dict` that change the object they are called on
const LIST_APPEND: &str = "builtins.list.append";
const LIST_EXTEND: &str = "builtins.list.extend";
const LIST_INSERT: &str = "builtins.list.insert";
const LIST_REMOVE: &str = "builtins.list.remove";
/// `dict`'s, and the `MutableMapping` ones it inherits where it declares none of its own
const DICT_UPDATE: [&str; 2] = [
    "builtins.dict.update",
    "_collections_abc.MutableMapping.update",
];
const DICT_SETDEFAULT: [&str; 2] = [
    "builtins.dict.setdefault",
    "_collections_abc.MutableMapping.setdefault",
];

/// the builtins that read the values they are given and change none of them
const READING_BUILTINS: [&str; 10] = [
    "builtins.len",
    "builtins.print",
    "builtins.isinstance",
    "builtins.issubclass",
    "builtins.bool",
    "builtins.repr",
    "builtins.sorted",
    "builtins.any",
    "builtins.all",
    "builtins.hasattr",
];

/// the exceptions that catch the `ModuleNotFoundError` an import of a module that can't be found
/// raises
const CATCHES_IMPORT_ERROR: [&str; 4] = [
    "builtins.ModuleNotFoundError",
    "builtins.ImportError",
    "builtins.Exception",
    "builtins.BaseException",
];

/// how deep an expression or a chain of imports is followed
const MAX_DEPTH: usize = 64;

/// a value a module's code makes, as far as it can be told
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum Value {
    Str(CompactString),
    /// a filesystem path, as `pathlib` and `os.path` build one
    Path(CompactString),
    Int(i64),
    None,
    /// a list or a tuple
    Seq(Box<[Value]>),
    /// a list that starts with these items, whose items after them can't be told
    Prefix(Box<[Value]>),
    Dict(Box<[Entry]>),
    /// a value of a kind not read here: a function, a class, a module, a number too large
    Other,
    /// a value that can't be told
    Unknown,
}

/// an item of a dict, with where it is written
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct Entry {
    pub key: CompactString,
    pub value: Value,
    pub written: Option<Written>,
}

/// where a dict's item is written: its key, and the key with its value
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub struct Written {
    pub file: File,
    pub key: TextRange,
    pub entry: TextRange,
}

/// the settings a module holds once it has run: each global whose name django takes for a
/// setting, `name.isupper()`, with its value
#[derive(Debug, Clone, PartialEq, Eq, Default, get_size2::GetSize)]
pub struct ModuleSettings {
    settings: Box<[(CompactString, Setting)]>,
    /// whether the module may bind names it does not list: what it brings in from a library's
    /// module with `import *`, or binds after a statement that may raise, can't be told
    open: bool,
}

/// what a module binds a name to
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum Setting {
    Bound(Value),
    /// it may or may not be bound
    MaybeUnbound,
}

/// what a module makes of a setting
pub(crate) enum SettingRead<'a> {
    /// it binds no such name
    Unbound,
    Bound(&'a Value),
    /// whether, or to what, it binds the name can't be told
    Unknown,
}

impl ModuleSettings {
    pub(crate) fn read(&self, name: &str) -> SettingRead<'_> {
        match self.settings.iter().find(|(setting, _)| setting == name) {
            Some((_, Setting::Bound(value))) => SettingRead::Bound(value),
            Some((_, Setting::MaybeUnbound)) => SettingRead::Unknown,
            None if self.open => SettingRead::Unknown,
            None => SettingRead::Unbound,
        }
    }
}

/// the settings `file` holds once python has run it
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ModuleSettings::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub fn module_settings(db: &dyn Db, file: File) -> ModuleSettings {
    let mut interpreter = Interpreter {
        db,
        modules: FxHashMap::default(),
    };
    let state = interpreter.run(file, true, 0);
    let mut settings: Vec<(CompactString, Setting)> = state
        .globals
        .iter()
        .filter(|(name, _)| is_setting_name(name))
        .map(|(name, slot)| {
            let setting = match slot {
                Binding::Bound(slot) => Setting::Bound(state.value(slot, 0)),
                Binding::MaybeUnbound => Setting::MaybeUnbound,
            };
            (name.to_compact_string(), setting)
        })
        .collect();
    settings.sort_by(|(left, _), (right, _)| left.cmp(right));
    ModuleSettings {
        settings: settings.into_boxed_slice(),
        open: state.open,
    }
}

/// whether django's `Settings` copies a module global of this name: `setting.isupper()`
fn is_setting_name(name: &str) -> bool {
    name.chars().any(char::is_alphabetic) && !name.chars().any(char::is_lowercase)
}

/// a value as the interpreter holds it: a list or dict is an object of the heap, which every
/// name bound to it shares, so that a change through one is seen through all
#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    Str(CompactString),
    Path(SystemPathBuf),
    Int(i64),
    None,
    Tuple(Vec<Slot>),
    List(usize),
    Dict(usize),
    /// a module of the project's, whose globals are read when one is asked for
    Module(File),
    /// a name a module of the project's binds, read when the value is asked for
    Imported {
        file: File,
        name: Name,
    },
    /// a function the module defines
    Function(TextRange),
    Other,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Object {
    List(Vec<Slot>),
    /// a list that starts with these items, and whose items after them can't be told: one that
    /// a branch whose test can't be told may have added to
    Prefix(Vec<Slot>),
    Dict(Vec<(CompactString, Slot, Option<Written>)>),
    /// a container whose items can't be told
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Binding {
    Bound(Slot),
    MaybeUnbound,
}

/// a module's globals part way through running it, with the objects they hold
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct State {
    globals: FxHashMap<Name, Binding>,
    heap: Vec<Object>,
    /// whether a name the globals don't hold may be bound all the same
    open: bool,
}

impl State {
    /// the state after code that may have bound or changed any global: what it holds can't be
    /// told
    fn forget(&mut self) {
        let slots: Vec<Slot> = self
            .globals
            .values()
            .filter_map(|binding| match binding {
                Binding::Bound(slot) => Some(slot.clone()),
                Binding::MaybeUnbound => None,
            })
            .collect();
        for slot in &slots {
            self.escape(slot);
        }
        self.globals
            .values_mut()
            .for_each(|binding| *binding = Binding::MaybeUnbound);
        self.open = true;
    }

    fn bind(&mut self, name: Name, slot: Slot) {
        self.globals.insert(name, Binding::Bound(slot));
    }

    fn alloc(&mut self, object: Object) -> usize {
        self.heap.push(object);
        self.heap.len() - 1
    }

    /// `slot` as a value of its own, its objects read out of the heap
    fn value(&self, slot: &Slot, depth: usize) -> Value {
        if depth > MAX_DEPTH {
            return Value::Unknown;
        }
        match slot {
            Slot::Str(text) => Value::Str(text.clone()),
            Slot::Path(path) => Value::Path(path.as_str().to_compact_string()),
            Slot::Int(value) => Value::Int(*value),
            Slot::None => Value::None,
            Slot::Tuple(items) => Value::Seq(
                items
                    .iter()
                    .map(|item| self.value(item, depth + 1))
                    .collect(),
            ),
            Slot::List(id) | Slot::Dict(id) => match &self.heap[*id] {
                Object::List(items) => Value::Seq(
                    items
                        .iter()
                        .map(|item| self.value(item, depth + 1))
                        .collect(),
                ),
                Object::Prefix(items) => Value::Prefix(
                    items
                        .iter()
                        .map(|item| self.value(item, depth + 1))
                        .collect(),
                ),
                Object::Dict(entries) => Value::Dict(
                    entries
                        .iter()
                        .map(|(key, value, written)| Entry {
                            key: key.clone(),
                            value: self.value(value, depth + 1),
                            written: *written,
                        })
                        .collect(),
                ),
                Object::Unknown => Value::Unknown,
            },
            Slot::Module(_) | Slot::Function(_) | Slot::Other => Value::Other,
            Slot::Imported { .. } | Slot::Unknown => Value::Unknown,
        }
    }

    /// makes every object `slot` holds, and every object those hold, one whose items can't be
    /// told: what happens to a value handed to code that is not read
    fn escape(&mut self, slot: &Slot) {
        let mut pending = vec![slot.clone()];
        while let Some(slot) = pending.pop() {
            match slot {
                Slot::List(id) | Slot::Dict(id) => {
                    match std::mem::replace(&mut self.heap[id], Object::Unknown) {
                        Object::List(items) | Object::Prefix(items) => pending.extend(items),
                        Object::Dict(entries) => {
                            pending.extend(entries.into_iter().map(|(_, value, _)| value));
                        }
                        Object::Unknown => {}
                    }
                }
                Slot::Tuple(items) => pending.extend(items),
                _ => {}
            }
        }
    }

    fn set_item(&mut self, container: &Slot, key: &Slot, value: Slot, written: Option<Written>) {
        match (container, key) {
            (Slot::Dict(id), Slot::Str(key)) => {
                if let Object::Dict(entries) = &mut self.heap[*id] {
                    match entries.iter_mut().find(|(existing, _, _)| existing == key) {
                        // an item already in the dict keeps its place, and where its key is
                        Some(entry) => entry.1 = value,
                        None => entries.push((key.clone(), value, written)),
                    }
                }
            }
            (Slot::List(id), Slot::Int(index)) => {
                if let Object::List(items) = &mut self.heap[*id] {
                    let len = i64::try_from(items.len()).unwrap_or(i64::MAX);
                    let index = if *index < 0 { index + len } else { *index };
                    match usize::try_from(index)
                        .ok()
                        .and_then(|index| items.get_mut(index))
                    {
                        Some(item) => *item = value,
                        None => self.heap[*id] = Object::Unknown,
                    }
                }
            }
            (Slot::List(id) | Slot::Dict(id), _) => {
                self.escape(&value);
                self.heap[*id] = Object::Unknown;
            }
            _ => self.escape(&value),
        }
    }

    fn remove_item(&mut self, container: &Slot, key: &Slot) {
        match (container, key) {
            (Slot::Dict(id), Slot::Str(key)) => {
                if let Object::Dict(entries) = &mut self.heap[*id] {
                    entries.retain(|(existing, _, _)| existing != key);
                }
            }
            (Slot::List(id) | Slot::Dict(id), _) => self.heap[*id] = Object::Unknown,
            _ => {}
        }
    }

    /// the items of a list or tuple
    fn items(&self, slot: &Slot) -> Option<Vec<Slot>> {
        match slot {
            Slot::Tuple(items) => Some(items.clone()),
            Slot::List(id) => match &self.heap[*id] {
                Object::List(items) => Some(items.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// `dict.update(other)` of the dict `id`
    fn update(&mut self, id: usize, other: &Slot) {
        let entries = match other {
            Slot::Dict(other) => match &self.heap[*other] {
                Object::Dict(entries) => Some(entries.clone()),
                _ => None,
            },
            _ => None,
        };
        match entries {
            Some(entries) => {
                for (key, value, written) in entries {
                    self.set_item(&Slot::Dict(id), &Slot::Str(key), value, written);
                }
            }
            None => {
                self.escape(other);
                self.heap[id] = Object::Unknown;
            }
        }
    }

    fn item(&self, container: &Slot, key: &Slot) -> Slot {
        match (container, key) {
            (Slot::Dict(id), Slot::Str(key)) => match &self.heap[*id] {
                Object::Dict(entries) => entries
                    .iter()
                    .find(|(existing, _, _)| existing == key)
                    .map_or(Slot::Unknown, |(_, value, _)| value.clone()),
                Object::List(_) | Object::Prefix(_) | Object::Unknown => Slot::Unknown,
            },
            (Slot::List(_) | Slot::Tuple(_), Slot::Int(index)) => {
                let Some(items) = self.items(container) else {
                    return Slot::Unknown;
                };
                let len = i64::try_from(items.len()).unwrap_or(i64::MAX);
                let index = if *index < 0 { index + len } else { *index };
                usize::try_from(index)
                    .ok()
                    .and_then(|index| items.get(index).cloned())
                    .unwrap_or(Slot::Unknown)
            }
            _ => Slot::Unknown,
        }
    }

    /// makes the list `id` one whose items after those it holds can't be told
    fn open_list(&mut self, id: usize) {
        self.heap[id] = match std::mem::replace(&mut self.heap[id], Object::Unknown) {
            Object::List(items) | Object::Prefix(items) => Object::Prefix(items),
            _ => Object::Unknown,
        };
    }

    /// the state where python may have run what made `other` from `self`, or not: whatever the
    /// two disagree on can't be told
    fn merge(mut self, other: &State) -> State {
        let names: Vec<Name> = self
            .globals
            .keys()
            .chain(other.globals.keys())
            .cloned()
            .collect();
        for name in names {
            let merged = match (self.globals.get(&name), other.globals.get(&name)) {
                (Some(left), Some(right)) if left == right => continue,
                (Some(Binding::Bound(_)), Some(Binding::Bound(_))) => Binding::Bound(Slot::Unknown),
                _ => Binding::MaybeUnbound,
            };
            self.globals.insert(name, merged);
        }
        for (id, object) in self.heap.iter_mut().enumerate() {
            let Some(theirs) = other.heap.get(id) else {
                continue;
            };
            if theirs != object {
                *object = match (&*object, theirs) {
                    // the items both start with stand, whatever may follow them
                    (
                        Object::List(ours) | Object::Prefix(ours),
                        Object::List(theirs) | Object::Prefix(theirs),
                    ) => Object::Prefix(
                        ours.iter()
                            .zip(theirs)
                            .take_while(|(ours, theirs)| ours == theirs)
                            .map(|(item, _)| item.clone())
                            .collect(),
                    ),
                    _ => Object::Unknown,
                };
            }
        }
        self.open |= other.open;
        self
    }
}

/// how running a body ended
enum Ended {
    /// it ran to its end
    Normally,
    /// an import of a module that can't be found raised `ModuleNotFoundError`
    ImportFailed,
    /// it raised something else, or left the module in a way not read here
    Otherwise,
}

struct Interpreter<'db> {
    db: &'db dyn Db,
    /// each module run so far, `None` while it runs: one importing it then reads it part way
    modules: FxHashMap<File, Option<State>>,
}

impl Interpreter<'_> {
    /// the globals `file` holds once it has run. a module outside the project is run only when
    /// it is the one asked about, `root`: the project's settings are what its own modules make
    fn run(&mut self, file: File, root: bool, depth: usize) -> State {
        if let Some(state) = self.modules.get(&file) {
            return state.clone().unwrap_or_default();
        }
        if depth > MAX_DEPTH || (!root && !is_project_module(self.db, file)) {
            return State::default();
        }
        self.modules.insert(file, None);
        let db = self.db;
        let program_file = db.program_file(file);
        let parsed = parsed_module(db, program_file.python_file(db)).load(db);
        let model = SemanticModel::new(db, program_file);
        let mut state = State::default();
        let mut runner = Runner {
            interpreter: self,
            model: &model,
            file,
            program_file,
            depth,
        };
        // what the module binds past a statement that raises can't be told
        if !matches!(runner.body(&mut state, parsed.suite()), Ended::Normally) {
            state.forget();
        }
        let writes = DynamicWrites::of(parsed.suite());
        if writes.by_any_name {
            state.forget();
        }
        for name in writes.declared_global {
            state.globals.insert(name, Binding::MaybeUnbound);
        }
        self.modules.insert(file, Some(state.clone()));
        state
    }
}

/// the globals a module's code may bind other than by the statements of its top level, which the
/// interpreter runs
#[derive(Default)]
struct DynamicWrites {
    /// what a function binds after a `global` statement naming it, whenever it is called
    declared_global: Vec<Name>,
    /// whether the module reads `globals()`, `vars()` or `locals()`, or runs `exec` or `eval`,
    /// which may bind a global of any name
    by_any_name: bool,
}

impl DynamicWrites {
    fn of(suite: &[Stmt]) -> Self {
        let mut writes = Self::default();
        ruff_python_ast::visitor::Visitor::visit_body(&mut writes, suite);
        writes
    }
}

impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for DynamicWrites {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::Global(global) = stmt {
            self.declared_global
                .extend(global.names.iter().map(|name| name.id.clone()));
        }
        ruff_python_ast::visitor::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Name(name) = expr
            && matches!(
                name.id.as_str(),
                "globals" | "vars" | "locals" | "exec" | "eval"
            )
        {
            self.by_any_name = true;
        }
        ruff_python_ast::visitor::walk_expr(self, expr);
    }
}

/// whether `file` is one of the project's own modules, rather than a library's
pub(crate) fn is_project_module(db: &dyn Db, file: File) -> bool {
    ty_module_resolver::file_to_module(db, db.program_file(file).resolver_file(db))
        .and_then(|module| module.search_path(db))
        .is_some_and(ty_module_resolver::SearchPath::is_first_party)
}

/// runs the statements of one module
struct Runner<'a, 'db> {
    interpreter: &'a mut Interpreter<'db>,
    model: &'a SemanticModel<'db>,
    file: File,
    program_file: ProgramFile<'db>,
    depth: usize,
}

impl<'db> Runner<'_, 'db> {
    fn db(&self) -> &'db dyn Db {
        self.interpreter.db
    }

    fn body(&mut self, state: &mut State, body: &[Stmt]) -> Ended {
        for statement in body {
            match self.statement(state, statement) {
                Ended::Normally => {}
                ended => return ended,
            }
        }
        Ended::Normally
    }

    /// runs `bodies` where python runs one of them, or none where `none` says so, and which it
    /// is can't be told
    fn one_of(&mut self, state: &mut State, bodies: &[&[Stmt]], none: bool) {
        let mut outcomes: Vec<State> = Vec::new();
        for body in bodies {
            let mut branch = state.clone();
            self.body(&mut branch, body);
            outcomes.push(branch);
        }
        let mut merged = if none {
            state.clone()
        } else if let Some(first) = outcomes.first() {
            first.clone()
        } else {
            return;
        };
        for outcome in &outcomes {
            merged = merged.merge(outcome);
        }
        *state = merged;
    }

    fn statement(&mut self, state: &mut State, statement: &Stmt) -> Ended {
        match statement {
            Stmt::Assign(assign) => {
                let value = self.expr(state, &assign.value, 0);
                for target in &assign.targets {
                    self.assign(state, target, value.clone());
                }
            }
            Stmt::AnnAssign(assign) => {
                if let Some(value) = &assign.value {
                    let value = self.expr(state, value, 0);
                    self.assign(state, &assign.target, value);
                }
            }
            Stmt::AugAssign(assign) => self.augmented(state, assign),
            Stmt::Expr(expression) => {
                self.expr(state, &expression.value, 0);
            }
            Stmt::Import(import) => {
                for alias in &import.names {
                    let Some(name) = ModuleName::new(&alias.name) else {
                        continue;
                    };
                    if !self.importable(&name) {
                        return Ended::ImportFailed;
                    }
                    let (bound, module) = match &alias.asname {
                        Some(asname) => (asname.id.clone(), name),
                        // `import a.b` binds `a`
                        None => {
                            let first = name.components().next().unwrap_or_default();
                            let Some(top) = ModuleName::new(first) else {
                                continue;
                            };
                            (Name::new(first), top)
                        }
                    };
                    let slot = self.module_slot(&module);
                    state.bind(bound, slot);
                }
            }
            Stmt::ImportFrom(import) => return self.import_from(state, import),
            Stmt::If(branch) => return self.branch(state, branch),
            Stmt::For(ast::StmtFor {
                target,
                body,
                orelse,
                ..
            }) => {
                let mut loop_state = state.clone();
                self.unknown_target(&mut loop_state, target);
                self.body(&mut loop_state, body);
                self.body(&mut loop_state, orelse);
                let mut skipped = state.clone();
                self.body(&mut skipped, orelse);
                *state = skipped.merge(&loop_state);
            }
            Stmt::While(ast::StmtWhile { body, orelse, .. }) => {
                self.one_of(state, &[body, orelse], true);
            }
            Stmt::With(with) => {
                for item in &with.items {
                    let value = self.expr(state, &item.context_expr, 0);
                    state.escape(&value);
                    if let Some(target) = &item.optional_vars {
                        self.unknown_target(state, target);
                    }
                }
                return self.body(state, &with.body);
            }
            Stmt::Try(attempt) => return self.attempt(state, attempt),
            Stmt::Match(matched) => {
                let bodies: Vec<&[Stmt]> =
                    matched.cases.iter().map(|case| &case.body[..]).collect();
                self.one_of(state, &bodies, true);
            }
            Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.expr(state, &decorator.expression, 0);
                }
                state.bind(function.name.id.clone(), Slot::Function(function.range()));
            }
            Stmt::ClassDef(class) => {
                state.bind(class.name.id.clone(), Slot::Other);
            }
            Stmt::Delete(delete) => {
                for target in &delete.targets {
                    match target {
                        Expr::Name(name) => {
                            state.globals.remove(&name.id);
                        }
                        Expr::Subscript(subscript) => {
                            let container = self.expr(state, &subscript.value, 0);
                            let key = self.expr(state, &subscript.slice, 0);
                            state.remove_item(&container, &key);
                        }
                        _ => {}
                    }
                }
            }
            Stmt::Raise(_) | Stmt::Return(_) => return Ended::Otherwise,
            Stmt::TypeAlias(alias) => {
                if let Expr::Name(name) = alias.name.as_ref() {
                    state.bind(name.id.clone(), Slot::Other);
                }
            }
            _ => {}
        }
        Ended::Normally
    }

    fn branch(&mut self, state: &mut State, branch: &ast::StmtIf) -> Ended {
        let mut clauses: Vec<(Option<&Expr>, &[Stmt])> = vec![(Some(&branch.test), &branch.body)];
        clauses.extend(
            branch
                .elif_else_clauses
                .iter()
                .map(|clause| (clause.test.as_ref(), &clause.body[..])),
        );
        let mut undecided: Vec<&[Stmt]> = Vec::new();
        for (test, body) in clauses {
            let truth = match test {
                None => Some(true),
                Some(test) => {
                    // the test runs, and may change what it is given
                    let value = self.expr(state, test, 0);
                    state.escape(&value);
                    runtime_truthiness(self.model, test)
                }
            };
            match truth {
                Some(true) if undecided.is_empty() => return self.body(state, body),
                Some(true) => {
                    undecided.push(body);
                    self.one_of(state, &undecided, false);
                    return Ended::Normally;
                }
                Some(false) => {}
                None => undecided.push(body),
            }
        }
        if !undecided.is_empty() {
            self.one_of(state, &undecided, true);
        }
        Ended::Normally
    }

    /// a `try` statement, as it runs where nothing but an import can raise: an import of a
    /// module that can't be found raises `ModuleNotFoundError`, and the first handler that
    /// catches it runs in place of the rest of the body
    fn attempt(&mut self, state: &mut State, attempt: &ast::StmtTry) -> Ended {
        let ended = match self.body(state, &attempt.body) {
            Ended::Normally => self.body(state, &attempt.orelse),
            Ended::ImportFailed => {
                match attempt
                    .handlers
                    .iter()
                    .map(|handler| {
                        let ast::ExceptHandler::ExceptHandler(handler) = handler;
                        handler
                    })
                    .find(|handler| self.catches_import_error(handler.type_.as_deref()))
                {
                    Some(handler) => {
                        if let Some(name) = &handler.name {
                            state.bind(name.id.clone(), Slot::Other);
                        }
                        self.body(state, &handler.body)
                    }
                    None => Ended::ImportFailed,
                }
            }
            Ended::Otherwise => Ended::Otherwise,
        };
        match self.body(state, &attempt.finalbody) {
            Ended::Normally => ended,
            finally => finally,
        }
    }

    /// whether an `except` clause catching `caught` catches `ModuleNotFoundError`
    fn catches_import_error(&self, caught: Option<&Expr>) -> bool {
        let Some(caught) = caught else {
            return true;
        };
        let caught = match caught {
            Expr::Tuple(tuple) => &tuple.elts[..],
            single => std::slice::from_ref(single),
        };
        caught.iter().any(|caught| {
            single_definition(self.model, caught).is_some_and(|definition| {
                declaration(self.db(), &definition)
                    .and_then(|declaration| declaration.qualified_name)
                    .is_some_and(|name| CATCHES_IMPORT_ERROR.contains(&name.as_str()))
            })
        })
    }

    fn importing(&self) -> ImportingFile<'db> {
        ImportingFile::File(self.file, self.program_file.resolver_environment(self.db()))
    }

    /// whether python finds the module `name`: the checker finds it, a stub of the standard
    /// library's standing for the module python has
    fn importable(&self, name: &ModuleName) -> bool {
        resolve_module(self.db(), self.importing(), name).is_some()
    }

    /// the value an import binds for the module `name`: one of the project's modules is read
    fn module_slot(&self, name: &ModuleName) -> Slot {
        match resolve_real_module(self.db(), self.importing(), name)
            .and_then(|module| module.file(self.db()))
        {
            Some(file) if is_project_module(self.db(), file) => Slot::Module(file),
            _ => Slot::Other,
        }
    }

    fn import_from(&mut self, state: &mut State, import: &ast::StmtImportFrom) -> Ended {
        let db = self.db();
        let Some(module) = resolve_module_for_import_from(db, self.importing(), import) else {
            return Ended::ImportFailed;
        };
        let file = resolve_real_module(db, self.importing(), module.name(db))
            .and_then(|module| module.file(db));
        for alias in &import.names {
            if alias.name.as_str() == "*" {
                let Some(file) = file.filter(|file| is_project_module(db, *file)) else {
                    // what a library's module brings in is not read, and may be anything
                    state.forget();
                    continue;
                };
                let imported = self.interpreter.run(file, false, self.depth + 1);
                if imported.open {
                    state.forget();
                }
                let names: Vec<Name> = imported
                    .globals
                    .keys()
                    .filter(|name| !name.starts_with('_'))
                    .cloned()
                    .collect();
                for name in names {
                    let binding = match &imported.globals[&name] {
                        Binding::Bound(slot) => {
                            Binding::Bound(copy_slot(&imported, slot, state, 0))
                        }
                        Binding::MaybeUnbound => Binding::MaybeUnbound,
                    };
                    state.globals.insert(name, binding);
                }
                continue;
            }
            let bound = alias.asname.as_ref().unwrap_or(&alias.name).id.clone();
            // a submodule of the package, where the package binds no such name
            let submodule = ModuleName::new(&format!("{}.{}", module.name(db), alias.name))
                .filter(|name| self.importable(name));
            let slot = match file {
                Some(file) if is_project_module(db, file) => match submodule {
                    Some(submodule)
                        if crate::types::ide_support::module_global_is_unbound(
                            db,
                            db.program_file(file),
                            alias.name.as_str(),
                        ) =>
                    {
                        self.module_slot(&submodule)
                    }
                    _ => Slot::Imported {
                        file,
                        name: alias.name.id.clone(),
                    },
                },
                _ => match submodule {
                    Some(submodule) => self.module_slot(&submodule),
                    None => Slot::Other,
                },
            };
            state.bind(bound, slot);
        }
        Ended::Normally
    }

    /// the value a name bound by an import of a module of the project's holds
    fn resolve_imported(&mut self, state: &mut State, file: File, name: &Name) -> Slot {
        let imported = self.interpreter.run(file, false, self.depth + 1);
        match imported.globals.get(name) {
            Some(Binding::Bound(slot)) => copy_slot(&imported, slot, state, 0),
            _ => Slot::Unknown,
        }
    }

    /// the value of the global `name`
    fn global(&mut self, state: &mut State, name: &ast::ExprName) -> Slot {
        match state.globals.get(&name.id).cloned() {
            Some(Binding::Bound(Slot::Imported {
                file,
                name: imported,
            })) => {
                let slot = self.resolve_imported(state, file, &imported);
                state.bind(name.id.clone(), slot.clone());
                slot
            }
            Some(Binding::Bound(slot)) => slot,
            Some(Binding::MaybeUnbound) => Slot::Unknown,
            None => {
                if name.id.as_str() == "__file__" && reads_module_implicit_global(self.model, name)
                {
                    return self
                        .file
                        .path(self.db())
                        .as_system_path()
                        .map_or(Slot::Unknown, |path| Slot::Path(path.to_path_buf()));
                }
                Slot::Unknown
            }
        }
    }

    fn assign(&mut self, state: &mut State, target: &Expr, value: Slot) {
        match target {
            Expr::Name(name) => state.bind(name.id.clone(), value),
            Expr::Tuple(ast::ExprTuple { elts, .. }) | Expr::List(ast::ExprList { elts, .. }) => {
                let items = match &value {
                    Slot::Tuple(items) => Some(items.clone()),
                    Slot::List(id) => match &state.heap[*id] {
                        Object::List(items) => Some(items.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                match items {
                    Some(items)
                        if items.len() == elts.len()
                            && !elts.iter().any(ast::Expr::is_starred_expr) =>
                    {
                        for (target, item) in elts.iter().zip(items) {
                            self.assign(state, target, item);
                        }
                    }
                    _ => self.unknown_target(state, target),
                }
            }
            Expr::Subscript(subscript) => {
                let container = self.expr(state, &subscript.value, 0);
                let key = self.expr(state, &subscript.slice, 0);
                let written = Written {
                    file: self.file,
                    key: subscript.slice.range(),
                    entry: target.range(),
                };
                state.set_item(&container, &key, value, Some(written));
            }
            _ => state.escape(&value),
        }
    }

    /// binds every name `target` assigns to a value that can't be told
    fn unknown_target(&mut self, state: &mut State, target: &Expr) {
        match target {
            Expr::Name(name) => state.bind(name.id.clone(), Slot::Unknown),
            Expr::Tuple(ast::ExprTuple { elts, .. }) | Expr::List(ast::ExprList { elts, .. }) => {
                for target in elts {
                    self.unknown_target(state, target);
                }
            }
            Expr::Starred(starred) => self.unknown_target(state, &starred.value),
            Expr::Subscript(subscript) => {
                let container = self.expr(state, &subscript.value, 0);
                state.escape(&container);
            }
            _ => {}
        }
    }

    fn augmented(&mut self, state: &mut State, assign: &ast::StmtAugAssign) {
        let value = self.expr(state, &assign.value, 0);
        let current = match assign.target.as_ref() {
            Expr::Name(name) => self.global(state, name),
            target => self.expr(state, target, 0),
        };
        let result = match (assign.op, &current) {
            // `+=` extends a list in place, which every name bound to it sees
            (ast::Operator::Add, Slot::List(id)) => {
                match state.items(&value) {
                    Some(items) => {
                        if let Object::List(existing) = &mut state.heap[*id] {
                            existing.extend(items);
                        }
                    }
                    None => {
                        state.escape(&value);
                        state.open_list(*id);
                    }
                }
                current.clone()
            }
            (ast::Operator::BitOr, Slot::Dict(id)) => {
                state.update(*id, &value);
                current.clone()
            }
            (operator, _) => self.binary(state, operator, &current, &value, None),
        };
        match assign.target.as_ref() {
            Expr::Name(name) => state.bind(name.id.clone(), result),
            target => self.assign(state, target, result),
        }
    }

    fn binary(
        &mut self,
        state: &mut State,
        operator: ast::Operator,
        left: &Slot,
        right: &Slot,
        expr: Option<&ast::ExprBinOp>,
    ) -> Slot {
        match (operator, left, right) {
            (ast::Operator::Add, Slot::Str(left), Slot::Str(right)) => {
                Slot::Str(format!("{left}{right}").into())
            }
            (ast::Operator::Add, Slot::Tuple(left), Slot::Tuple(right)) => {
                Slot::Tuple(left.iter().chain(right).cloned().collect())
            }
            (ast::Operator::Add, Slot::List(_), Slot::List(_)) => {
                match (state.items(left), state.items(right)) {
                    (Some(mut left), Some(right)) => {
                        left.extend(right);
                        Slot::List(state.alloc(Object::List(left)))
                    }
                    _ => Slot::Unknown,
                }
            }
            (ast::Operator::Div, Slot::Path(path), Slot::Str(part)) => {
                // `/` is `PurePath.__truediv__` only where the checker says it is
                let divides = expr.is_some_and(|expr| {
                    definitions_for_bin_op(self.model, expr).is_some_and(|(definitions, _)| {
                        all_named(self.db(), &definitions, PATH_DIVIDE)
                    })
                });
                if divides {
                    Slot::Path(path.join(part.as_str()))
                } else {
                    Slot::Unknown
                }
            }
            _ => Slot::Unknown,
        }
    }

    fn expr(&mut self, state: &mut State, expr: &Expr, depth: usize) -> Slot {
        if depth > MAX_DEPTH {
            return Slot::Unknown;
        }
        let depth = depth + 1;
        match expr {
            Expr::Name(name) => return self.global(state, name),
            Expr::NoneLiteral(_) => return Slot::None,
            Expr::NumberLiteral(ast::ExprNumberLiteral {
                value: ast::Number::Int(value),
                ..
            }) => return value.as_i64().map_or(Slot::Other, Slot::Int),
            Expr::List(list) => {
                let items = self.sequence(state, &list.elts, depth);
                return match items {
                    Some(items) => Slot::List(state.alloc(Object::List(items))),
                    None => Slot::List(state.alloc(Object::Unknown)),
                };
            }
            Expr::Tuple(tuple) => {
                return self
                    .sequence(state, &tuple.elts, depth)
                    .map_or(Slot::Unknown, Slot::Tuple);
            }
            Expr::Dict(dict) => return self.dict(state, dict, depth),
            Expr::BinOp(binary) => {
                let left = self.expr(state, &binary.left, depth);
                let right = self.expr(state, &binary.right, depth);
                let result = self.binary(state, binary.op, &left, &right, Some(binary));
                if result != Slot::Unknown {
                    return result;
                }
            }
            Expr::If(choice) => {
                let truth = runtime_truthiness(self.model, &choice.test);
                return match truth {
                    Some(true) => self.expr(state, &choice.body, depth),
                    Some(false) => self.expr(state, &choice.orelse, depth),
                    None => {
                        let body = self.expr(state, &choice.body, depth);
                        let orelse = self.expr(state, &choice.orelse, depth);
                        if body == orelse { body } else { Slot::Unknown }
                    }
                };
            }
            Expr::BoolOp(operation) => {
                // `a or b` is `a` where `a` is true, `a and b` is `a` where `a` is false
                let stops = operation.op == ast::BoolOp::Or;
                for (index, value) in operation.values.iter().enumerate() {
                    let last = index + 1 == operation.values.len();
                    if last {
                        return self.expr(state, value, depth);
                    }
                    match runtime_truthiness(self.model, value) {
                        Some(truth) if truth == stops => return self.expr(state, value, depth),
                        Some(_) => {}
                        None => return Slot::Unknown,
                    }
                }
            }
            Expr::Subscript(subscript) => {
                let container = self.expr(state, &subscript.value, depth);
                let key = self.expr(state, &subscript.slice, depth);
                let item = state.item(&container, &key);
                if item != Slot::Unknown {
                    return item;
                }
            }
            Expr::Attribute(attribute) => {
                if let Slot::Module(file) = self.expr(state, &attribute.value, depth) {
                    return self.resolve_imported(state, file, &attribute.attr.id);
                }
                if attribute.attr.as_str() == "parent"
                    && all_named(
                        self.db(),
                        &definitions_for_attribute(self.model, attribute),
                        PATH_PARENT,
                    )
                    && let Slot::Path(path) = self.expr(state, &attribute.value, depth)
                {
                    return path
                        .parent()
                        .map_or(Slot::Unknown, |parent| Slot::Path(parent.to_path_buf()));
                }
            }
            Expr::Call(call) => return self.call(state, call, depth),
            Expr::Lambda(_) => return Slot::Other,
            Expr::Starred(starred) => return self.expr(state, &starred.value, depth),
            _ => {}
        }
        // what the checker knows the expression to be, where it is a string
        match string_literal_value(self.model, expr) {
            Some(text) => Slot::Str(text.into()),
            None => Slot::Unknown,
        }
    }

    /// the items of a list or tuple display: `None` where a splat's items can't be told
    fn sequence(
        &mut self,
        state: &mut State,
        elements: &[Expr],
        depth: usize,
    ) -> Option<Vec<Slot>> {
        let mut items = Vec::new();
        let mut known = true;
        for element in elements {
            if let Expr::Starred(starred) = element {
                let value = self.expr(state, &starred.value, depth);
                match state.items(&value) {
                    Some(splat) => items.extend(splat),
                    None => known = false,
                }
            } else {
                items.push(self.expr(state, element, depth));
            }
        }
        known.then_some(items)
    }

    fn dict(&mut self, state: &mut State, dict: &ast::ExprDict, depth: usize) -> Slot {
        let id = state.alloc(Object::Dict(Vec::new()));
        for item in &dict.items {
            let value = self.expr(state, &item.value, depth);
            let Some(key) = &item.key else {
                // `**other`
                state.update(id, &value);
                continue;
            };
            match self.expr(state, key, depth) {
                // a key written twice keeps its first place, with its last value
                Slot::Str(text) => state.set_item(
                    &Slot::Dict(id),
                    &Slot::Str(text),
                    value,
                    Some(Written {
                        file: self.file,
                        key: key.range(),
                        entry: TextRange::new(key.start(), item.value.end()),
                    }),
                ),
                _ => state.heap[id] = Object::Unknown,
            }
        }
        Slot::Dict(id)
    }

    fn call(&mut self, state: &mut State, call: &ast::ExprCall, depth: usize) -> Slot {
        let db = self.db();
        let callee = callee(db, self.model, call);
        let receiver = match call.func.as_ref() {
            Expr::Attribute(attribute) => Some(self.expr(state, &attribute.value, depth)),
            _ => None,
        };
        let mut arguments = Vec::new();
        for argument in &call.arguments.args {
            arguments.push(self.expr(state, argument, depth));
        }
        let mut keywords = Vec::new();
        for keyword in &call.arguments.keywords {
            keywords.push((
                keyword.arg.as_ref().map(|arg| arg.id.clone()),
                self.expr(state, &keyword.value, depth),
            ));
        }
        let plain = call.arguments.keywords.is_empty()
            && !call.arguments.args.iter().any(ast::Expr::is_starred_expr);

        if let Some(callee) = callee.as_deref() {
            match (callee, &receiver, arguments.as_slice()) {
                (LIST_APPEND, Some(Slot::List(id)), [item]) if plain => {
                    if let Object::List(items) = &mut state.heap[*id] {
                        items.push(item.clone());
                    }
                    return Slot::None;
                }
                (LIST_EXTEND, Some(Slot::List(id)), [other]) if plain => {
                    match state.items(other) {
                        Some(extra) => {
                            if let Object::List(items) = &mut state.heap[*id] {
                                items.extend(extra);
                            }
                        }
                        None => {
                            state.escape(other);
                            state.open_list(*id);
                        }
                    }
                    return Slot::None;
                }
                (LIST_INSERT, Some(Slot::List(id)), [Slot::Int(index), item]) if plain => {
                    let open = matches!(state.heap[*id], Object::Prefix(_));
                    if let Object::List(items) | Object::Prefix(items) = &mut state.heap[*id] {
                        // where the list ends can't be told of a prefix, so only an index from
                        // its start that lands within it says where the item goes
                        if open
                            && (*index < 0
                                || usize::try_from(*index).unwrap_or(usize::MAX) > items.len())
                        {
                            return Slot::None;
                        }
                        // `list.insert` clamps its index to the list
                        let len = i64::try_from(items.len()).unwrap_or(i64::MAX);
                        let index = if *index < 0 {
                            (index + len).max(0)
                        } else {
                            (*index).min(len)
                        };
                        items.insert(usize::try_from(index).unwrap_or_default(), item.clone());
                    }
                    return Slot::None;
                }
                (LIST_REMOVE, Some(Slot::List(id)), [item]) if plain => {
                    let known = matches!(item, Slot::Str(_) | Slot::Int(_) | Slot::None);
                    if let Object::List(items) | Object::Prefix(items) = &mut state.heap[*id] {
                        match items.iter().position(|existing| existing == item) {
                            Some(position) if known => {
                                items.remove(position);
                            }
                            _ => state.heap[*id] = Object::Unknown,
                        }
                    }
                    return Slot::None;
                }
                (update, Some(Slot::Dict(id)), [] | [_]) if DICT_UPDATE.contains(&update) => {
                    if let [other] = arguments.as_slice() {
                        state.update(*id, other);
                    }
                    for (key, value) in keywords {
                        match key {
                            Some(key) => state.set_item(
                                &Slot::Dict(*id),
                                &Slot::Str(key.as_str().into()),
                                value,
                                None,
                            ),
                            None => state.update(*id, &value),
                        }
                    }
                    return Slot::None;
                }
                (setdefault, Some(Slot::Dict(id)), [Slot::Str(key), default])
                    if plain && DICT_SETDEFAULT.contains(&setdefault) =>
                {
                    let existing = state.item(&Slot::Dict(*id), &Slot::Str(key.clone()));
                    if existing == Slot::Unknown {
                        if let Object::Dict(entries) = &state.heap[*id]
                            && !entries.iter().any(|(existing, _, _)| existing == key)
                        {
                            state.set_item(
                                &Slot::Dict(*id),
                                &Slot::Str(key.clone()),
                                default.clone(),
                                None,
                            );
                            return default.clone();
                        }
                        return Slot::Unknown;
                    }
                    return existing;
                }
                (LIST | TUPLE, None, []) if plain => {
                    return if callee == LIST {
                        Slot::List(state.alloc(Object::List(Vec::new())))
                    } else {
                        Slot::Tuple(Vec::new())
                    };
                }
                (LIST | TUPLE, None, [items]) if plain => {
                    if let Some(items) = state.items(items) {
                        return if callee == LIST {
                            Slot::List(state.alloc(Object::List(items)))
                        } else {
                            Slot::Tuple(items)
                        };
                    }
                }
                (DICT, None, [] | [_]) => {
                    let id = state.alloc(Object::Dict(Vec::new()));
                    if let [other] = arguments.as_slice() {
                        state.update(id, other);
                    }
                    for (key, value) in keywords {
                        match key {
                            Some(key) => state.set_item(
                                &Slot::Dict(id),
                                &Slot::Str(key.as_str().into()),
                                value,
                                None,
                            ),
                            None => state.update(id, &value),
                        }
                    }
                    return Slot::Dict(id);
                }
                (STR, None, [value @ (Slot::Str(_) | Slot::Path(_))]) if plain => {
                    return value.clone();
                }
                (PATH_CLASS, None, [value @ (Slot::Str(_) | Slot::Path(_))]) if plain => {
                    return match value {
                        Slot::Str(text) => Slot::Path(SystemPathBuf::from(text.as_str())),
                        other => other.clone(),
                    };
                }
                (PATH_RESOLVE | PATH_ABSOLUTE, Some(Slot::Path(path)), []) if plain => {
                    return if callee == PATH_RESOLVE {
                        db.system()
                            .canonicalize_path(path)
                            .map_or(Slot::Unknown, Slot::Path)
                    } else if path.as_std_path().has_root() {
                        Slot::Path(path.clone())
                    } else {
                        Slot::Unknown
                    };
                }
                _ => {}
            }
            if let Some(path) = os_path(db, callee, &arguments) {
                return path;
            }
            if READING_BUILTINS.contains(&callee) {
                return Slot::Unknown;
            }
        }

        // a function of the module's own may change any global its body names
        if let Some(Slot::Function(range)) = match call.func.as_ref() {
            Expr::Name(name) => state
                .globals
                .get(&name.id)
                .and_then(|binding| match binding {
                    Binding::Bound(slot) => Some(slot.clone()),
                    Binding::MaybeUnbound => None,
                }),
            _ => None,
        } {
            self.escape_globals_named_in(state, range);
        }
        // code not read here may change what it is handed
        if let Some(receiver) = &receiver {
            state.escape(receiver);
        }
        for argument in arguments {
            state.escape(&argument);
        }
        for (_, value) in keywords {
            state.escape(&value);
        }
        Slot::Unknown
    }

    /// makes every global the body of the function statement at `range` names one that can't
    /// be told, with what it holds
    fn escape_globals_named_in(&mut self, state: &mut State, range: TextRange) {
        struct Names(Vec<Name>);
        impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Names {
            fn visit_expr(&mut self, expr: &'ast Expr) {
                if let Expr::Name(name) = expr {
                    self.0.push(name.id.clone());
                }
                ruff_python_ast::visitor::walk_expr(self, expr);
            }
        }
        let db = self.db();
        let parsed = parsed_module(db, self.program_file.python_file(db)).load(db);
        let Some(function) = parsed.suite().iter().find_map(|statement| match statement {
            Stmt::FunctionDef(function) if function.range() == range => Some(function),
            _ => None,
        }) else {
            return;
        };
        let mut names = Names(Vec::new());
        ruff_python_ast::visitor::Visitor::visit_body(&mut names, &function.body);
        for name in names.0 {
            if let Some(Binding::Bound(slot)) = state.globals.get(&name).cloned() {
                state.escape(&slot);
            }
        }
    }
}

/// what an `os.path` function the checker resolves `callee` to makes of its arguments
fn os_path(db: &dyn Db, callee: &str, arguments: &[Slot]) -> Option<Slot> {
    let (module, function) = callee.rsplit_once('.')?;
    if !OS_PATH_MODULES.contains(&module) {
        return None;
    }
    let path = |slot: &Slot| match slot {
        Slot::Path(path) => Some(path.clone()),
        Slot::Str(text) => Some(SystemPathBuf::from(text.as_str())),
        _ => None,
    };
    let result = match (function, arguments) {
        ("join", [first, rest @ ..]) => {
            let mut joined = path(first)?;
            for part in rest {
                let Slot::Str(part) = part else {
                    return Some(Slot::Unknown);
                };
                joined.push(part.as_str());
            }
            Some(joined)
        }
        ("dirname", [argument]) => path(argument)
            .as_deref()
            .and_then(SystemPath::parent)
            .map(SystemPath::to_path_buf),
        ("abspath" | "realpath", [argument]) => {
            let argument = path(argument)?;
            if function == "realpath" {
                db.system().canonicalize_path(&argument).ok()
            } else {
                argument.as_std_path().has_root().then_some(argument)
            }
        }
        _ => return Some(Slot::Unknown),
    };
    Some(result.map_or(Slot::Unknown, Slot::Path))
}

/// `slot` of `from`, a module run separately, as a value of `to`'s
fn copy_slot(from: &State, slot: &Slot, to: &mut State, depth: usize) -> Slot {
    if depth > MAX_DEPTH {
        return Slot::Unknown;
    }
    match slot {
        Slot::List(id) | Slot::Dict(id) => {
            let object = match &from.heap[*id] {
                Object::List(items) => Object::List(
                    items
                        .iter()
                        .map(|item| copy_slot(from, item, to, depth + 1))
                        .collect(),
                ),
                Object::Prefix(items) => Object::Prefix(
                    items
                        .iter()
                        .map(|item| copy_slot(from, item, to, depth + 1))
                        .collect(),
                ),
                Object::Dict(entries) => Object::Dict(
                    entries
                        .iter()
                        .map(|(key, value, written)| {
                            (key.clone(), copy_slot(from, value, to, depth + 1), *written)
                        })
                        .collect(),
                ),
                Object::Unknown => Object::Unknown,
            };
            let copied = to.alloc(object);
            if matches!(slot, Slot::List(_)) {
                Slot::List(copied)
            } else {
                Slot::Dict(copied)
            }
        }
        Slot::Tuple(items) => Slot::Tuple(
            items
                .iter()
                .map(|item| copy_slot(from, item, to, depth + 1))
                .collect(),
        ),
        // a function is called in its own module, which this one does not run
        Slot::Function(_) => Slot::Other,
        other => other.clone(),
    }
}

/// whether every definition is the declaration `qualified`
fn all_named(db: &dyn Db, definitions: &[ResolvedDefinition<'_>], qualified: &str) -> bool {
    !definitions.is_empty()
        && definitions.iter().all(|definition| {
            declaration(db, definition)
                .and_then(|declaration| declaration.qualified_name)
                .as_deref()
                == Some(qualified)
        })
}
