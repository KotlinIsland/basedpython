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
use rustc_hash::{FxHashMap, FxHashSet};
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
    /// a string, with the expression of the module's code that makes it, where one does
    Str(CompactString, Option<Origin>),
    /// a filesystem path, as `pathlib` and `os.path` build one
    Path(CompactString),
    Int(i64),
    Bool(bool),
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

impl Value {
    /// what python's `bool` makes of the value, where it can be told
    pub fn truthiness(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            Value::Int(value) => Some(*value != 0),
            Value::None => Some(false),
            Value::Str(text, _) => Some(!text.is_empty()),
            Value::Seq(items) => Some(!items.is_empty()),
            Value::Dict(entries) => Some(!entries.is_empty()),
            Value::Prefix(items) if !items.is_empty() => Some(true),
            _ => None,
        }
    }
}

/// an item of a dict, with where it is written
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct Entry {
    pub key: CompactString,
    pub value: Value,
    pub written: Option<Written>,
}

/// the expression a string is the value of: a literal, or an operation on strings
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, get_size2::GetSize)]
pub struct Origin {
    pub(crate) file: File,
    pub(crate) range: TextRange,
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
    /// bound to the value, by the assignment that gives it where one does
    Bound(Value, Option<Assignment>),
    /// it may or may not be bound
    MaybeUnbound,
}

/// an assignment of a module's top level, `name = value` or `(name := value)`: the value a global
/// holds once the module has run, where that is the value this assignment gives it
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub struct Assignment {
    pub(crate) file: File,
    /// the assigned expression
    pub(crate) value: TextRange,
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
            Some((_, Setting::Bound(value, _))) => SettingRead::Bound(value),
            Some((_, Setting::MaybeUnbound)) => SettingRead::Unknown,
            None if self.open => SettingRead::Unknown,
            None => SettingRead::Unbound,
        }
    }

    /// each setting the module holds a value for that an assignment of its top level, or of a
    /// module it takes the setting from by a star import, gives it, with that assignment
    pub(crate) fn assigned(&self) -> impl Iterator<Item = (&str, &Value, Assignment)> {
        self.settings
            .iter()
            .filter_map(|(name, setting)| match setting {
                Setting::Bound(value, Some(assignment)) => {
                    Some((name.as_str(), value, *assignment))
                }
                _ => None,
            })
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
                Binding::Bound(slot) => {
                    Setting::Bound(state.value(slot, 0), state.assigned.get(name).copied())
                }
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
    Str(CompactString, Option<Origin>),
    Path(SystemPathBuf),
    Int(i64),
    Bool(bool),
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
    /// a function or class the module makes, by the `def` or `class` statement or the `lambda`
    /// at this range, whose code runs when it is called or subclassed
    Code(TextRange),
    Other,
    Unknown,
}

impl Slot {
    /// whether `self` and `other` are the same value to python, wherever each is written
    fn same_value(&self, other: &Slot) -> bool {
        match (self, other) {
            // `True == 1`
            (Slot::Bool(flag), Slot::Int(number)) | (Slot::Int(number), Slot::Bool(flag)) => {
                i64::from(*flag) == *number
            }
            _ => self.agree(other).is_some(),
        }
    }

    /// the value `self` and `other` both are, where they are the same one: a string written in two
    /// places is that string, written in neither
    fn agree(&self, other: &Slot) -> Option<Slot> {
        match (self, other) {
            (Slot::Str(left, left_origin), Slot::Str(right, right_origin)) if left == right => {
                let origin = if left_origin == right_origin {
                    *left_origin
                } else {
                    None
                };
                Some(Slot::Str(left.clone(), origin))
            }
            (Slot::Tuple(left), Slot::Tuple(right)) if left.len() == right.len() => left
                .iter()
                .zip(right)
                .map(|(left, right)| left.agree(right))
                .collect::<Option<Vec<Slot>>>()
                .map(Slot::Tuple),
            (left, right) if left == right => Some(left.clone()),
            _ => None,
        }
    }
}

/// the items `left` and `right` both hold, in the same places, up to the first they differ on
fn agreeing_prefix(left: &[Slot], right: &[Slot]) -> Vec<Slot> {
    left.iter()
        .zip(right)
        .map_while(|(left, right)| left.agree(right))
        .collect()
}

/// the items of two dicts, where both hold the same items written in the same places
fn agreeing_entries(left: &[DictItem], right: &[DictItem]) -> Option<Vec<DictItem>> {
    if left.len() != right.len() {
        return None;
    }
    left.iter()
        .zip(right)
        .map(
            |((key, left, written), (other_key, right, other_written))| {
                if key != other_key || written != other_written {
                    return None;
                }
                Some((key.clone(), left.agree(right)?, *written))
            },
        )
        .collect()
}

/// an item of a dict: its key, its value, and where it is written
type DictItem = (CompactString, Slot, Option<Written>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Object {
    List(Vec<Slot>),
    /// a list that starts with these items, and whose items after them can't be told: one that
    /// a branch whose test can't be told may have added to
    Prefix(Vec<Slot>),
    Dict(Vec<DictItem>),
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
    /// the assignment that gives each of the globals it gives the value the global holds
    assigned: FxHashMap<Name, Assignment>,
    heap: Vec<Object>,
    /// the module's functions and classes handed to code not read here, which may run them
    /// whenever it runs
    released: Released,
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
        self.assigned.clear();
        self.open = true;
    }

    /// binds `name` other than by an assignment of a value to it
    fn bind(&mut self, name: Name, slot: Slot) {
        self.assigned.remove(&name);
        self.globals.insert(name, Binding::Bound(slot));
    }

    /// binds `name` by the assignment `assignment` of the value `slot`
    fn assign(&mut self, name: Name, slot: Slot, assignment: Assignment) {
        self.assigned.insert(name.clone(), assignment);
        self.globals.insert(name, Binding::Bound(slot));
    }

    /// unbinds `name`, or makes it a name that may or may not be bound
    fn unbind(&mut self, name: &Name, maybe: bool) {
        self.assigned.remove(name);
        if maybe {
            self.globals.insert(name.clone(), Binding::MaybeUnbound);
        } else {
            self.globals.remove(name);
        }
    }

    /// makes what each of the globals `names` holds one that can't be told, as code not read here
    /// may change it
    fn escape_globals(&mut self, names: Vec<Name>) {
        for name in names {
            match self.globals.get(&name).cloned() {
                // what a later read copies from the module that binds it is shared with that
                // module, and so may be changed too
                Some(Binding::Bound(Slot::Imported { .. })) => self.bind(name, Slot::Unknown),
                Some(Binding::Bound(slot)) => self.escape(&slot),
                Some(Binding::MaybeUnbound) | None => {}
            }
        }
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
            Slot::Str(text, origin) => Value::Str(text.clone(), *origin),
            Slot::Path(path) => Value::Path(path.as_str().to_compact_string()),
            Slot::Int(value) => Value::Int(*value),
            Slot::Bool(value) => Value::Bool(*value),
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
            Slot::Module(_) | Slot::Code(_) | Slot::Other => Value::Other,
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
                Slot::Code(range) => {
                    self.released.code.insert(range);
                }
                _ => {}
            }
        }
    }

    fn set_item(&mut self, container: &Slot, key: &Slot, value: Slot, written: Option<Written>) {
        match (container, key) {
            (Slot::Dict(id), Slot::Str(key, _)) => {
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
            (Slot::Dict(id), Slot::Str(key, _)) => {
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
                    self.set_item(&Slot::Dict(id), &Slot::Str(key, None), value, written);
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
            (Slot::Dict(id), Slot::Str(key, _)) => match &self.heap[*id] {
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
                (Some(Binding::Bound(left)), Some(Binding::Bound(right))) => {
                    Binding::Bound(left.agree(right).unwrap_or(Slot::Unknown))
                }
                _ => Binding::MaybeUnbound,
            };
            self.globals.insert(name, merged);
        }
        // the value is the one an assignment gives only where python ran that assignment either
        // way
        self.assigned
            .retain(|name, assignment| other.assigned.get(name) == Some(assignment));
        for (id, object) in self.heap.iter_mut().enumerate() {
            let Some(theirs) = other.heap.get(id) else {
                continue;
            };
            if theirs != object {
                *object = match (&*object, theirs) {
                    (Object::List(ours), Object::List(theirs)) if ours.len() == theirs.len() => {
                        let agreed = agreeing_prefix(ours, theirs);
                        if agreed.len() == ours.len() {
                            Object::List(agreed)
                        } else {
                            Object::Prefix(agreed)
                        }
                    }
                    // the items both start with stand, whatever may follow them
                    (
                        Object::List(ours) | Object::Prefix(ours),
                        Object::List(theirs) | Object::Prefix(theirs),
                    ) => Object::Prefix(agreeing_prefix(ours, theirs)),
                    (Object::Dict(ours), Object::Dict(theirs)) => {
                        agreeing_entries(ours, theirs).map_or(Object::Unknown, Object::Dict)
                    }
                    _ => Object::Unknown,
                };
            }
        }
        self.released.code.extend(&other.released.code);
        self.released.read.extend(&other.released.read);
        self.released
            .names
            .extend(other.released.names.iter().cloned());
        self.released
            .rebinds
            .extend(other.released.rebinds.iter().cloned());
        self.open |= other.open;
        self
    }
}

/// the module's functions and classes code not read here was handed, with what running them
/// may change
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Released {
    code: FxHashSet<TextRange>,
    /// the code whose names `names` and `rebinds` hold
    read: FxHashSet<TextRange>,
    /// the globals the code names, whose objects it may change
    names: FxHashSet<Name>,
    /// the globals the code declares `global`, which it may bind
    rebinds: FxHashSet<Name>,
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
            code: None,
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
            state.unbind(&name, true);
        }
        self.modules.insert(file, Some(state.clone()));
        state
    }
}

/// whether `file` reads `globals()`, `vars()` or `locals()`, or runs `exec` or `eval`, any of which
/// may bind a global of any name
pub(crate) fn binds_globals_by_any_name(db: &dyn Db, file: File) -> bool {
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    DynamicWrites::of(parsed.suite()).by_any_name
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
    /// what the code of each function, class and lambda of the module names, read once the
    /// first time code runs
    code: Option<FxHashMap<TextRange, Names>>,
}

impl<'db> Runner<'_, 'db> {
    fn db(&self) -> &'db dyn Db {
        self.interpreter.db
    }

    /// the expression at `range` of the module, as what makes a string
    fn origin(&self, range: TextRange) -> Origin {
        Origin {
            file: self.file,
            range,
        }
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
                    self.assign_statement(state, target, &assign.value, value.clone());
                }
            }
            Stmt::AnnAssign(assign) => {
                self.unread(state, &assign.annotation);
                if let Some(value) = &assign.value {
                    let slot = self.expr(state, value, 0);
                    self.assign_statement(state, &assign.target, value, slot);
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
                iter,
                body,
                orelse,
                ..
            }) => {
                let iterated = self.expr(state, iter, 0);
                // the target is bound to each item in turn, through which the body may change it
                match &iterated {
                    // what iterating a dict binds is its keys, which are strings
                    Slot::Dict(_) => {}
                    iterated => match state.items(iterated) {
                        Some(items) => items.iter().for_each(|item| state.escape(item)),
                        None => state.escape(iterated),
                    },
                }
                let mut loop_state = state.clone();
                self.unknown_target(&mut loop_state, target);
                self.body(&mut loop_state, body);
                self.body(&mut loop_state, orelse);
                let mut skipped = state.clone();
                self.body(&mut skipped, orelse);
                *state = skipped.merge(&loop_state);
            }
            Stmt::While(ast::StmtWhile {
                test, body, orelse, ..
            }) => {
                let value = self.expr(state, test, 0);
                state.escape(&value);
                self.one_of(state, &[body, orelse], true);
                // the test runs again each time round
                self.unread(state, test);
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
                // a pattern may bind a name to the subject or to an item of it, through which the
                // case's body may change it
                let subject = self.expr(state, &matched.subject, 0);
                state.escape(&subject);
                // which case matches can't be told, and one that doesn't match may have bound
                // some of its names before it failed
                for case in &matched.cases {
                    for name in Captures::of(&case.pattern) {
                        state.unbind(&name, true);
                    }
                    if let Some(guard) = &case.guard {
                        self.unread(state, guard);
                    }
                }
                let bodies: Vec<&[Stmt]> =
                    matched.cases.iter().map(|case| &case.body[..]).collect();
                self.one_of(state, &bodies, true);
            }
            Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.expr(state, &decorator.expression, 0);
                }
                self.parameters(state, &function.parameters);
                if let Some(returns) = &function.returns {
                    self.unread(state, returns);
                }
                let code = Slot::Code(function.range());
                state.bind(function.name.id.clone(), code.clone());
                // a decorator is handed the function
                if !function.decorator_list.is_empty() {
                    state.escape(&code);
                    self.code_runs(state);
                }
            }
            Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    self.expr(state, &decorator.expression, 0);
                }
                let mut bases = Vec::new();
                for argument in class.arguments.iter().flat_map(|arguments| {
                    arguments
                        .args
                        .iter()
                        .chain(arguments.keywords.iter().map(|keyword| &keyword.value))
                }) {
                    bases.push(self.expr(state, argument, 0));
                }
                // the class body runs now, as do a base's `__init_subclass__` and its metaclass
                let names = Names::of_body(&class.body);
                state.escape_globals(names.names);
                for name in names.rebinds {
                    state.unbind(&name, true);
                }
                for base in &bases {
                    state.escape(base);
                }
                self.code_runs(state);
                let code = Slot::Code(class.range());
                state.bind(class.name.id.clone(), code.clone());
                if !class.decorator_list.is_empty() {
                    state.escape(&code);
                    self.code_runs(state);
                }
            }
            // python runs an `assert` unless it is run with `-O`
            Stmt::Assert(assert) => {
                self.unread(state, &assert.test);
                if let Some(message) = &assert.msg {
                    self.unread(state, message);
                }
            }
            Stmt::Delete(delete) => {
                for target in &delete.targets {
                    match target {
                        Expr::Name(name) => state.unbind(&name.id, false),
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
        self.clauses(state, &clauses)
    }

    /// runs the first of `clauses` whose test is true, each test running only where python
    /// reaches it
    fn clauses(&mut self, state: &mut State, clauses: &[(Option<&Expr>, &[Stmt])]) -> Ended {
        let Some(((test, body), rest)) = clauses.split_first() else {
            return Ended::Normally;
        };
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
            Some(true) => self.body(state, body),
            Some(false) => self.clauses(state, rest),
            None => {
                let mut otherwise = state.clone();
                self.body(state, body);
                self.clauses(&mut otherwise, rest);
                *state = std::mem::take(state).merge(&otherwise);
                Ended::Normally
            }
        }
    }

    /// a `try` statement, as it runs where nothing but an import can raise: an import of a
    /// module that can't be found raises `ModuleNotFoundError`, and the first handler that
    /// catches it runs in place of the rest of the body
    fn attempt(&mut self, state: &mut State, attempt: &ast::StmtTry) -> Ended {
        let ended = match self.body(state, &attempt.body) {
            Ended::Normally => self.body(state, &attempt.orelse),
            Ended::ImportFailed => {
                for handler in &attempt.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if let Some(caught) = &handler.type_ {
                        self.unread(state, caught);
                    }
                }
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
                // the names the module's `__all__` lists, or else each of its globals not
                // starting with an underscore
                let names: Vec<Name> = match imported.globals.get("__all__") {
                    None => {
                        if imported.open {
                            state.forget();
                        }
                        imported
                            .globals
                            .keys()
                            .filter(|name| !name.starts_with('_'))
                            .cloned()
                            .collect()
                    }
                    Some(Binding::Bound(all)) => {
                        let listed = imported.items(all).and_then(|items| {
                            items
                                .into_iter()
                                .map(|item| match item {
                                    Slot::Str(name, _) => Some(Name::new(name.as_str())),
                                    _ => None,
                                })
                                .collect::<Option<Vec<Name>>>()
                        });
                        let Some(listed) = listed else {
                            state.forget();
                            continue;
                        };
                        listed
                    }
                    Some(Binding::MaybeUnbound) => {
                        state.forget();
                        continue;
                    }
                };
                for name in names {
                    match imported.globals.get(&name) {
                        Some(Binding::Bound(slot)) => {
                            let slot = copy_slot(&imported, slot, state, 0);
                            match imported.assigned.get(&name) {
                                Some(assignment) => state.assign(name, slot, *assignment),
                                None => state.bind(name, slot),
                            }
                        }
                        Some(Binding::MaybeUnbound) => state.unbind(&name, true),
                        None if imported.open => state.unbind(&name, true),
                        // a name `__all__` lists that the module doesn't bind is imported as a
                        // submodule of the package, and raises `ImportError` where there is none
                        None => match ModuleName::new(&format!("{}.{name}", module.name(db)))
                            .filter(|submodule| self.importable(submodule))
                        {
                            Some(submodule) => {
                                let slot = self.module_slot(&submodule);
                                state.bind(name, slot);
                            }
                            None => return Ended::Otherwise,
                        },
                    }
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

    /// assigns `value`, what `expression` evaluates to, to `target` of an assignment statement
    fn assign_statement(
        &mut self,
        state: &mut State,
        target: &Expr,
        expression: &Expr,
        value: Slot,
    ) {
        match target {
            Expr::Name(name) => state.assign(
                name.id.clone(),
                value,
                Assignment {
                    file: self.file,
                    value: expression.range(),
                },
            ),
            target => self.assign(state, target, value),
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
            Expr::Attribute(attribute) => {
                self.expr(state, &attribute.value, 0);
                state.escape(&value);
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
            (ast::Operator::Add, Slot::Str(left, _), Slot::Str(right, _)) => Slot::Str(
                format!("{left}{right}").into(),
                expr.map(|expr| self.origin(expr.range())),
            ),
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
            (ast::Operator::Div, Slot::Path(path), Slot::Str(part, _)) => {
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
            Expr::BooleanLiteral(literal) => return Slot::Bool(literal.value),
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
            Expr::FString(fstring) if is_plain_format(fstring) => {
                return self.format(state, fstring, depth);
            }
            Expr::BinOp(binary) => {
                let left = self.expr(state, &binary.left, depth);
                let right = self.expr(state, &binary.right, depth);
                let result = self.binary(state, binary.op, &left, &right, Some(binary));
                if result != Slot::Unknown {
                    return result;
                }
            }
            Expr::Named(named) => {
                let value = self.expr(state, &named.value, depth);
                if let Expr::Name(target) = named.target.as_ref() {
                    state.assign(
                        target.id.clone(),
                        value.clone(),
                        Assignment {
                            file: self.file,
                            value: named.value.range(),
                        },
                    );
                }
                return value;
            }
            Expr::If(choice) => {
                self.expr(state, &choice.test, depth);
                return match runtime_truthiness(self.model, &choice.test) {
                    Some(true) => self.expr(state, &choice.body, depth),
                    Some(false) => self.expr(state, &choice.orelse, depth),
                    None => {
                        let mut otherwise = state.clone();
                        let body = self.expr(state, &choice.body, depth);
                        let orelse = self.expr(&mut otherwise, &choice.orelse, depth);
                        if let Some(agreed) = body.agree(&orelse) {
                            *state = std::mem::take(state).merge(&otherwise);
                            return agreed;
                        }
                        // what the value can't be told of may be either, and be changed through
                        // whatever is bound to it
                        state.escape(&body);
                        otherwise.escape(&orelse);
                        *state = std::mem::take(state).merge(&otherwise);
                        Slot::Unknown
                    }
                };
            }
            Expr::BoolOp(operation) => {
                // `a or b` is `a` where `a` is true, `a and b` is `a` where `a` is false
                let stops = operation.op == ast::BoolOp::Or;
                for (index, value) in operation.values.iter().enumerate() {
                    let slot = self.expr(state, value, depth);
                    if index + 1 == operation.values.len() {
                        return slot;
                    }
                    match runtime_truthiness(self.model, value) {
                        Some(truth) if truth == stops => return slot,
                        Some(_) => {}
                        None => {
                            // python stops at any of the values that follow, or runs them all,
                            // and the value can't be told of may be any of them
                            state.escape(&slot);
                            let mut ran = state.clone();
                            for value in &operation.values[index + 1..] {
                                let slot = self.expr(&mut ran, value, depth);
                                ran.escape(&slot);
                                *state = std::mem::take(state).merge(&ran);
                            }
                            return Slot::Unknown;
                        }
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
                let object = self.expr(state, &attribute.value, depth);
                if let Slot::Module(file) = object {
                    return self.resolve_imported(state, file, &attribute.attr.id);
                }
                if attribute.attr.as_str() == "parent"
                    && all_named(
                        self.db(),
                        &definitions_for_attribute(self.model, attribute),
                        PATH_PARENT,
                    )
                    && let Slot::Path(path) = object
                {
                    return path
                        .parent()
                        .map_or(Slot::Unknown, |parent| Slot::Path(parent.to_path_buf()));
                }
            }
            Expr::Call(call) => return self.call(state, call, depth),
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    self.parameters(state, parameters);
                }
                return Slot::Code(lambda.range());
            }
            Expr::Starred(starred) => return self.expr(state, &starred.value, depth),
            expr => self.unread(state, expr),
        }
        // what the checker knows the expression to be, where it is a string
        match string_literal_value(self.model, expr) {
            Some(text) => Slot::Str(text.into(), Some(self.origin(expr.range()))),
            None => Slot::Unknown,
        }
    }

    /// the string an f-string makes, where each value it interpolates is a string or a path
    ///
    /// an interpolation with no conversion but `!s` and no format spec is `format(value, "")`,
    /// which is `str(value)` for both
    fn format(&mut self, state: &mut State, fstring: &ast::ExprFString, depth: usize) -> Slot {
        let mut text = String::new();
        let mut told = true;
        for part in &fstring.value {
            match part {
                ast::FStringPartRef::Literal(literal) => text.push_str(&literal.value),
                ast::FStringPartRef::FString(fstring) => {
                    for element in &fstring.elements {
                        match element {
                            ast::InterpolatedStringElement::Literal(literal) => {
                                text.push_str(&literal.value);
                            }
                            ast::InterpolatedStringElement::Interpolation(interpolation) => {
                                let value = self.expr(state, &interpolation.expression, depth + 1);
                                match &value {
                                    Slot::Str(part, _) => text.push_str(part),
                                    Slot::Path(path) => match path_text(path) {
                                        Some(part) => text.push_str(part),
                                        None => told = false,
                                    },
                                    // formatting hands the value to its `__format__`
                                    _ => {
                                        state.escape(&value);
                                        told = false;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if told {
            Slot::Str(text.into(), Some(self.origin(fstring.range())))
        } else {
            Slot::Unknown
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
            let Some(key) = &item.key else {
                // `**other`
                let value = self.expr(state, &item.value, depth);
                state.update(id, &value);
                continue;
            };
            // python evaluates the key first
            let key_slot = self.expr(state, key, depth);
            let value = self.expr(state, &item.value, depth);
            match key_slot {
                // a key written twice keeps its first place, with its last value
                Slot::Str(text, _) => state.set_item(
                    &Slot::Dict(id),
                    &Slot::Str(text, None),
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
            Expr::Name(_) => None,
            // what is called is code not read here
            func => {
                let called = self.expr(state, func, depth);
                state.escape(&called);
                None
            }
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
                    let known = matches!(item, Slot::Str(..) | Slot::Int(_) | Slot::None);
                    if let Object::List(items) | Object::Prefix(items) = &mut state.heap[*id] {
                        match items.iter().position(|existing| existing.same_value(item)) {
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
                                &Slot::Str(key.as_str().into(), None),
                                value,
                                None,
                            ),
                            None => state.update(*id, &value),
                        }
                    }
                    return Slot::None;
                }
                (setdefault, Some(Slot::Dict(id)), [Slot::Str(key, _), default])
                    if plain && DICT_SETDEFAULT.contains(&setdefault) =>
                {
                    let existing = state.item(&Slot::Dict(*id), &Slot::Str(key.clone(), None));
                    if existing == Slot::Unknown {
                        if let Object::Dict(entries) = &state.heap[*id]
                            && !entries.iter().any(|(existing, _, _)| existing == key)
                        {
                            state.set_item(
                                &Slot::Dict(*id),
                                &Slot::Str(key.clone(), None),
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
                                &Slot::Str(key.as_str().into(), None),
                                value,
                                None,
                            ),
                            None => state.update(id, &value),
                        }
                    }
                    return Slot::Dict(id);
                }
                (STR, None, [value @ (Slot::Str(..) | Slot::Path(_))]) if plain => {
                    return value.clone();
                }
                (PATH_CLASS, None, [value @ (Slot::Str(..) | Slot::Path(_))]) if plain => {
                    return match value {
                        Slot::Str(text, _) => Slot::Path(SystemPathBuf::from(text.as_str())),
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

        // a function or class of the module's own may change any global its code names
        if let Expr::Name(name) = call.func.as_ref()
            && let Some(Binding::Bound(code @ Slot::Code(_))) = state.globals.get(&name.id)
        {
            let code = code.clone();
            state.escape(&code);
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
        self.code_runs(state);
        Slot::Unknown
    }

    /// evaluates the defaults of a function's parameters, which are handed to its body whenever
    /// a call leaves the argument out, and the annotations python may evaluate
    fn parameters(&mut self, state: &mut State, parameters: &ast::Parameters) {
        for parameter in parameters {
            if let Some(default) = parameter.default() {
                let value = self.expr(state, default, 0);
                state.escape(&value);
            }
            if let Some(annotation) = parameter.annotation() {
                self.unread(state, annotation);
            }
        }
    }

    /// what python may do running `expr`, which is not read here: a global its `:=` binds can't
    /// be told, and where it calls something or binds a name, any global it names may be changed
    fn unread(&mut self, state: &mut State, expr: &Expr) {
        let mut unread = Unread::default();
        ruff_python_ast::visitor::Visitor::visit_expr(&mut unread, expr);
        if unread.runs_code {
            state.escape_globals(unread.names);
            self.code_runs(state);
        }
        for name in unread.bound {
            state.unbind(&name, true);
        }
    }

    /// what code not read here may do as it runs: run any function or class of the module's it
    /// was handed, which may change any global their code names, and bind any it declares
    /// `global`
    fn code_runs(&mut self, state: &mut State) {
        loop {
            let unread: Vec<TextRange> = state
                .released
                .code
                .difference(&state.released.read)
                .copied()
                .collect();
            for range in unread {
                state.released.read.insert(range);
                if let Some(code) = self.code(range) {
                    let (names, rebinds) = (code.names.clone(), code.rebinds.clone());
                    state.released.names.extend(names);
                    state.released.rebinds.extend(rebinds);
                }
            }
            let released = state.released.code.len();
            let names: Vec<Name> = state.released.names.iter().cloned().collect();
            state.escape_globals(names);
            // escaping a global may hand code not read here more of the module's code
            if state.released.code.len() == released {
                break;
            }
        }
        let rebinds: Vec<Name> = state.released.rebinds.iter().cloned().collect();
        for name in rebinds {
            state.unbind(&name, true);
        }
    }

    /// what the code of the function, class or lambda at `range` names
    fn code(&mut self, range: TextRange) -> Option<&Names> {
        /// each function, class and lambda of a module, by where it is, with what its code names
        #[derive(Default)]
        struct Codes(FxHashMap<TextRange, Names>);
        impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Codes {
            fn visit_stmt(&mut self, stmt: &'ast Stmt) {
                if let Stmt::FunctionDef(ast::StmtFunctionDef { body, .. })
                | Stmt::ClassDef(ast::StmtClassDef { body, .. }) = stmt
                {
                    self.0.insert(stmt.range(), Names::of_body(body));
                }
                ruff_python_ast::visitor::walk_stmt(self, stmt);
            }

            fn visit_expr(&mut self, expr: &'ast Expr) {
                if let Expr::Lambda(lambda) = expr {
                    self.0.insert(lambda.range(), Names::of_expr(&lambda.body));
                }
                ruff_python_ast::visitor::walk_expr(self, expr);
            }
        }
        if self.code.is_none() {
            let db = self.db();
            let parsed = parsed_module(db, self.program_file.python_file(db)).load(db);
            let mut codes = Codes::default();
            ruff_python_ast::visitor::Visitor::visit_body(&mut codes, parsed.suite());
            self.code = Some(codes.0);
        }
        self.code.as_ref()?.get(&range)
    }
}

/// every name an expression or a body reads or writes, wherever in it, and those it declares
/// `global`
#[derive(Default)]
struct Names {
    names: Vec<Name>,
    rebinds: Vec<Name>,
}

impl Names {
    fn of_body(body: &[Stmt]) -> Self {
        let mut names = Self::default();
        ruff_python_ast::visitor::Visitor::visit_body(&mut names, body);
        names
    }

    fn of_expr(expr: &Expr) -> Self {
        let mut names = Self::default();
        ruff_python_ast::visitor::Visitor::visit_expr(&mut names, expr);
        names
    }
}

impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Names {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        if let Stmt::Global(global) = stmt {
            self.rebinds
                .extend(global.names.iter().map(|name| name.id.clone()));
        }
        ruff_python_ast::visitor::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Name(name) = expr {
            self.names.push(name.id.clone());
        }
        ruff_python_ast::visitor::walk_expr(self, expr);
    }
}

/// what running an expression that is not read here may do
#[derive(Default)]
struct Unread {
    /// every name it reads or writes
    names: Vec<Name>,
    /// the names its `:=` bind in the scope it runs in, which a comprehension's do too
    bound: Vec<Name>,
    /// whether it calls something, binds a name, or makes a function, which are what the
    /// interpreter takes for running code
    runs_code: bool,
}

impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Unread {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Name(name) => self.names.push(name.id.clone()),
            Expr::Named(named) => {
                self.runs_code = true;
                if let Expr::Name(target) = named.target.as_ref() {
                    self.bound.push(target.id.clone());
                }
            }
            Expr::Call(_) => self.runs_code = true,
            // a lambda's body runs whenever it is called, and its `:=` bind names of its own,
            // while its defaults run as it is made
            Expr::Lambda(lambda) => {
                self.runs_code = true;
                self.names.extend(Names::of_expr(expr).names);
                if let Some(parameters) = &lambda.parameters {
                    ruff_python_ast::visitor::Visitor::visit_parameters(self, parameters);
                }
                return;
            }
            _ => {}
        }
        ruff_python_ast::visitor::walk_expr(self, expr);
    }
}

/// the names a pattern binds where it matches
#[derive(Default)]
struct Captures(Vec<Name>);

impl Captures {
    fn of(pattern: &ast::Pattern) -> Vec<Name> {
        let mut captures = Self::default();
        ruff_python_ast::visitor::Visitor::visit_pattern(&mut captures, pattern);
        captures.0
    }
}

impl<'ast> ruff_python_ast::visitor::Visitor<'ast> for Captures {
    fn visit_pattern(&mut self, pattern: &'ast ast::Pattern) {
        let captured = match pattern {
            ast::Pattern::MatchAs(ast::PatternMatchAs { name, .. })
            | ast::Pattern::MatchStar(ast::PatternMatchStar { name, .. }) => name.as_ref(),
            ast::Pattern::MatchMapping(mapping) => mapping.find_rest(),
            _ => None,
        };
        if let Some(name) = captured {
            self.0.push(name.id.clone());
        }
        ruff_python_ast::visitor::walk_pattern(self, pattern);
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
        Slot::Str(text, _) => Some(SystemPathBuf::from(text.as_str())),
        _ => None,
    };
    let result = match (function, arguments) {
        ("join", [first, rest @ ..]) => {
            let mut joined = path(first)?;
            for part in rest {
                let Slot::Str(part, _) = part else {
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

/// whether every value an f-string interpolates is formatted as `str(value)`: with no
/// conversion but `!s`, no format spec, and not as `=`
fn is_plain_format(fstring: &ast::ExprFString) -> bool {
    fstring.value.f_strings().all(|fstring| {
        fstring.elements.interpolations().all(|interpolation| {
            interpolation.debug_text.is_none()
                && interpolation.format_spec.is_none()
                && matches!(
                    interpolation.conversion,
                    ast::ConversionFlag::None | ast::ConversionFlag::Str
                )
        })
    })
}

/// the text `str()` gives a path, where pathlib and `os.path` write the same one: pathlib drops a
/// trailing separator, a doubled one and a `.` segment, which `os.path` keeps. on windows pathlib
/// also writes `/` as `\`, which names the same path
pub fn path_text(path: &SystemPath) -> Option<&str> {
    let folded: SystemPathBuf = path.components().collect();
    let segments = |path: &SystemPath| -> Vec<String> {
        path.as_str()
            .split(std::path::is_separator)
            .map(str::to_string)
            .collect()
    };
    (segments(&folded) == segments(path)).then(|| path.as_str())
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
        Slot::Code(_) => Slot::Other,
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
