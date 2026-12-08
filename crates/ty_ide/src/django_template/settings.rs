//! a settings module read for everything a setting may hold
//!
//! the reading in [`super::project`] is for suggestions: a setting it cannot read
//! contributes nothing, and a directory too few costs a completion. saying that
//! django has no template of a name, or no route, needs the opposite: every value
//! the setting may hold, or the knowledge that it could not be read. so a setting
//! is read here through every statement that binds it ([`super::bindings`]), in
//! the settings module and in every module it imports the name from, and anything
//! short of a value written out makes the whole setting unknown
//!
//! what is taken on trust is what a type checker takes: a module's names are bound
//! by its statements. a name written into `globals()`, or bound by executing a
//! file, is not seen, which is why a setting no statement binds is unknown rather
//! than empty

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_db::system::{SystemPath, SystemPathBuf};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;
use ty_project::{Db, Project};
use ty_python_semantic::SemanticModel;
use ty_python_semantic::django_settings as settings_source;
use ty_python_semantic::types::ide_support::module_value_file;

use super::bindings::{Binding, ModuleBindings, Read, Reads, bindings_of, module_bindings};
use super::project::{self, defined, defined_as, mentions};

pub(super) const TEMPLATES_SETTING: &str = "TEMPLATES";
pub(super) const INSTALLED_APPS_SETTING: &str = "INSTALLED_APPS";
pub(super) const ROOT_URLCONF_SETTING: &str = "ROOT_URLCONF";
pub(super) const MIDDLEWARE_SETTING: &str = "MIDDLEWARE";

/// the request attribute and the function that give one request a url configuration of its own
const URLCONF_ATTRIBUTE: &str = "urlconf";
pub(super) const SET_URLCONF: (&str, &str) = ("django.urls.base", "set_urlconf");

/// the attribute of `django.contrib.admin` that holds the site django makes
const ADMIN_SITE_ATTRIBUTE: &str = "site";

/// `pytest.mark.urls`
const PYTEST_MODULE: &str = "pytest";
const PYTEST_MARK: &str = "mark";
const PYTEST_URLS_MARKER: &str = "urls";

/// an expression of a settings module, as far as it can be read without running it
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum Value {
    Str(CompactString),
    Bool(bool),
    None,
    /// a list or a tuple display
    List(Box<[Value]>),
    /// `*value` in a display
    Spread(Box<Value>),
    /// a dict display whose keys are all strings
    Dict(Items),
    /// `left + right`
    Concat(Box<Value>, Box<Value>),
    /// an f-string: the text of each part, one after another
    Format(Box<[Value]>),
    Name(CompactString),
    /// `__file__`
    File,
    /// a path with segments joined on: `base / "a"`, `os.path.join(base, "a")`
    Join(Box<Value>, Box<[Value]>),
    /// the directory this many levels above a path: `.parent`, `os.path.dirname()`
    Ancestor(Box<Value>, usize),
    /// a path with its `.` and `..` segments folded away: `os.path.abspath()`
    Normal(Box<Value>),
    /// a path with its symbolic links followed: `.resolve()`, `os.path.realpath()`
    Real(Box<Value>),
    Opaque,
}

/// the items of a dict display
pub(super) type Items = Box<[(CompactString, Value)]>;

/// what the top level of a settings module binds
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
fn settings_module(db: &dyn Db, file: File) -> ModuleBindings<Value> {
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let mut convert = |expr: &Expr, reads: &mut Reads| value(db, file, expr, reads);

    module_bindings(db, file, parsed.suite(), &mut convert)
}

fn value(db: &dyn Db, file: File, expr: &Expr, reads: &mut Reads) -> Value {
    let mut convert = |expr: &Expr| value(db, file, expr, reads);

    match expr {
        Expr::StringLiteral(literal) => Value::Str(literal.value.to_str().to_compact_string()),
        Expr::BooleanLiteral(literal) => Value::Bool(literal.value),
        Expr::NoneLiteral(_) => Value::None,
        Expr::List(ast::ExprList { elts, .. }) | Expr::Tuple(ast::ExprTuple { elts, .. }) => {
            Value::List(elts.iter().map(convert).collect())
        }
        Expr::Starred(starred) => Value::Spread(Box::new(convert(&starred.value))),
        Expr::Dict(dict) => dict
            .items
            .iter()
            .map(|item| match item.key.as_ref() {
                Some(Expr::StringLiteral(key)) => {
                    Some((key.value.to_str().to_compact_string(), convert(&item.value)))
                }
                _ => None,
            })
            .collect::<Option<Box<[_]>>>()
            .map_or(Value::Opaque, Value::Dict),
        Expr::FString(fstring) => format_parts(fstring).map_or(Value::Opaque, |parts| {
            Value::Format(
                parts
                    .into_iter()
                    .map(|part| match part {
                        FormatPart::Text(text) => Value::Str(text.to_compact_string()),
                        FormatPart::Interpolated(expr) => convert(expr),
                    })
                    .collect(),
            )
        }),
        Expr::BinOp(binary) if binary.op == ast::Operator::Add => Value::Concat(
            Box::new(convert(&binary.left)),
            Box::new(convert(&binary.right)),
        ),
        Expr::BinOp(binary) if binary.op == ast::Operator::Div => Value::Join(
            Box::new(convert(&binary.left)),
            Box::new([convert(&binary.right)]),
        ),
        Expr::Name(name) if name.id == "__file__" => Value::File,
        Expr::Name(name) if matches!(name.ctx, ExprContext::Load) => {
            reads.insert(name.range());
            Value::Name(name.id.to_compact_string())
        }
        Expr::Attribute(attribute)
            if attribute.attr.as_str() == "parent" && is_defined_in(db, file, expr, PATHLIB) =>
        {
            Value::Ancestor(Box::new(convert(&attribute.value)), 1)
        }
        // `path.parents[1]`
        Expr::Subscript(subscript) => match (&*subscript.value, &*subscript.slice) {
            (Expr::Attribute(parents), Expr::NumberLiteral(index))
                if parents.attr.as_str() == "parents"
                    && is_defined_in(db, file, &subscript.value, PATHLIB) =>
            {
                match &index.value {
                    ast::Number::Int(index) => index.as_usize().map_or(Value::Opaque, |index| {
                        Value::Ancestor(Box::new(convert(&parents.value)), index + 1)
                    }),
                    _ => Value::Opaque,
                }
            }
            _ => Value::Opaque,
        },
        Expr::Call(call) => {
            let arguments = &call.arguments;
            if !arguments.keywords.is_empty() || arguments.args.iter().any(Expr::is_starred_expr) {
                return Value::Opaque;
            }
            let Some((modules, name)) = function(db, file, &call.func) else {
                return Value::Opaque;
            };
            let within = |expected: &[&str]| {
                modules
                    .iter()
                    .all(|module| expected.contains(&module.as_str()))
            };

            match (name.as_str(), &*arguments.args) {
                // the path a wrapper is given is the path it hands back
                ("Path" | "PurePath" | "PosixPath" | "WindowsPath", [first, rest @ ..])
                    if within(PATHLIB) =>
                {
                    Value::Join(Box::new(convert(first)), rest.iter().map(convert).collect())
                }
                ("join", [first, rest @ ..]) if within(OS_PATH) => {
                    Value::Join(Box::new(convert(first)), rest.iter().map(convert).collect())
                }
                ("abspath" | "normpath", [path]) if within(OS_PATH) => {
                    Value::Normal(Box::new(convert(path)))
                }
                ("realpath", [path]) if within(OS_PATH) => Value::Real(Box::new(convert(path))),
                ("str", [path]) if within(&["builtins"]) => convert(path),
                ("fspath", [path]) if within(&["os"]) => convert(path),
                ("dirname", [path]) if within(OS_PATH) => {
                    Value::Ancestor(Box::new(convert(path)), 1)
                }
                ("resolve", []) if within(PATHLIB) => match &*call.func {
                    Expr::Attribute(method) => Value::Real(Box::new(convert(&method.value))),
                    _ => Value::Opaque,
                },
                // neither changes a path that is already absolute, and no other is read
                ("absolute" | "expanduser", []) if within(PATHLIB) => match &*call.func {
                    Expr::Attribute(method) => convert(&method.value),
                    _ => Value::Opaque,
                },
                ("joinpath", rest) if within(PATHLIB) => match &*call.func {
                    Expr::Attribute(method) => Value::Join(
                        Box::new(convert(&method.value)),
                        rest.iter().map(convert).collect(),
                    ),
                    _ => Value::Opaque,
                },
                _ => Value::Opaque,
            }
        }
        _ => Value::Opaque,
    }
}

/// the modules that define paths: `pathlib`, and the two `os.path` is one of
const PATHLIB: &[&str] = &["pathlib"];
const OS_PATH: &[&str] = &["posixpath", "ntpath"];

/// the top-level module of `name`: `pathlib` for `pathlib.types`
fn top_level(name: &str) -> CompactString {
    name.split('.').next().unwrap_or(name).to_compact_string()
}

/// the function or class `func` names and the top-level modules that define it,
/// where every definition gives it the one name
fn function(db: &dyn Db, file: File, func: &Expr) -> Option<(Vec<CompactString>, CompactString)> {
    let definitions = defined(db, file, func)?;
    let name = definitions.first()?.1.clone()?;

    definitions
        .iter()
        .all(|(_, other)| other.as_ref() == Some(&name))
        .then(|| {
            (
                definitions
                    .iter()
                    .map(|(module, _)| top_level(module))
                    .collect(),
                name,
            )
        })
}

/// whether everything `expr` may name is defined in one of `modules`
///
/// a property is declared without a name of its own to compare, so a member is
/// told by the name it is read under and by where that is declared
fn is_defined_in(db: &dyn Db, file: File, expr: &Expr, modules: &[&str]) -> bool {
    defined(db, file, expr).is_some_and(|definitions| {
        definitions
            .iter()
            .all(|(module, _)| modules.contains(&top_level(module).as_str()))
    })
}

impl Read for Value {
    fn module(db: &dyn Db, file: File) -> &ModuleBindings<Self> {
        settings_module(db, file)
    }

    fn name(&self) -> Option<&str> {
        match self {
            Self::Name(name) => Some(name),
            _ => None,
        }
    }

    fn holds(&self, name: &str) -> bool {
        let holds = |item: &Self| item.name() == Some(name) || item.holds(name);

        match self {
            Self::List(items) => items.iter().any(holds),
            Self::Dict(items) => items.iter().any(|(_, item)| holds(item)),
            _ => false,
        }
    }
}

/// reads settings out of the modules that bind them
pub(super) struct Settings<'db> {
    db: &'db dyn Db,
    /// the names being read, so that `APPS = APPS + […]` reads `APPS` once
    reading: Vec<(File, CompactString)>,
    /// whether a path that asks for its symbolic links to be followed has them followed
    follows_links: bool,
}

impl<'db> Settings<'db> {
    pub(super) fn new(db: &'db dyn Db) -> Self {
        Self {
            db,
            reading: Vec::new(),
            follows_links: true,
        }
    }

    fn bindings(
        &self,
        file: File,
        name: &str,
        changeable: bool,
    ) -> Option<Vec<(File, &'db Binding<Value>)>> {
        bindings_of(self.db, file, name, changeable, &self.reading)
    }

    /// run `read` with `name` marked as being read, or answer `again` where it already is
    fn reading<T>(
        &mut self,
        file: File,
        name: &str,
        again: Option<T>,
        read: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Option<T> {
        let key = (file, name.to_compact_string());
        if self.reading.contains(&key) {
            return again;
        }
        self.reading.push(key);
        let result = read(self);
        self.reading.pop();
        result
    }

    /// the elements of every list `name` may hold, and whether anything binds it
    pub(super) fn named_list(
        &mut self,
        file: File,
        name: &str,
    ) -> Option<(bool, Vec<(File, Value)>)> {
        // a name read while it is being read adds nothing to itself
        self.reading(file, name, Some((true, Vec::new())), |settings| {
            let bindings = settings.bindings(file, name, true)?;
            let mut elements = Vec::new();

            for (file, binding) in &bindings {
                match binding {
                    Binding::Value(value) | Binding::Extended(value) => {
                        elements.extend(settings.list(*file, value)?);
                    }
                    Binding::Element(value) => elements.push((*file, value.clone())),
                    Binding::Imported(..) | Binding::Opaque => return None,
                }
            }

            Some((!bindings.is_empty(), elements))
        })
    }

    /// the elements of every list `value`, written in `file`, may be
    pub(super) fn list(&mut self, file: File, value: &Value) -> Option<Vec<(File, Value)>> {
        match value {
            Value::List(items) => {
                let mut elements = Vec::new();
                for item in items {
                    match item {
                        Value::Spread(spread) => elements.extend(self.list(file, spread)?),
                        item => elements.push((file, item.clone())),
                    }
                }
                Some(elements)
            }
            Value::Concat(left, right) => {
                let mut elements = self.list(file, left)?;
                elements.extend(self.list(file, right)?);
                Some(elements)
            }
            Value::Name(name) => self.named_list(file, name).map(|(_, elements)| elements),
            _ => None,
        }
    }

    /// the items of every dict `value` may be
    pub(super) fn dicts(&mut self, file: File, value: &Value) -> Option<Vec<(File, Items)>> {
        match value {
            Value::Dict(items) => Some(vec![(file, items.clone())]),
            Value::Name(name) => self.reading(file, name, None, |settings| {
                let mut dicts = Vec::new();
                for (file, binding) in settings.bindings(file, name, true)? {
                    let Binding::Value(value) = binding else {
                        return None;
                    };
                    dicts.extend(settings.dicts(file, value)?);
                }
                Some(dicts)
            }),
            _ => None,
        }
    }

    /// every string `value` may be, `None` among them left out
    pub(super) fn strings(&mut self, file: File, value: &Value) -> Option<Vec<CompactString>> {
        match value {
            Value::Str(string) => Some(vec![string.clone()]),
            Value::None => Some(Vec::new()),
            Value::Name(name) => self.reading(file, name, None, |settings| {
                let mut strings = Vec::new();
                for (file, binding) in settings.bindings(file, name, false)? {
                    let Binding::Value(value) = binding else {
                        return None;
                    };
                    strings.extend(settings.strings(file, value)?);
                }
                Some(strings)
            }),
            _ => None,
        }
    }

    /// every string the setting `name` of the settings module `file` may be, or
    /// `None` where it binds none or one of them can't be read
    pub(super) fn named_strings(&mut self, file: File, name: &str) -> Option<Vec<CompactString>> {
        if self.bindings(file, name, false)?.is_empty() {
            return None;
        }

        self.strings(file, &Value::Name(name.to_compact_string()))
    }

    /// every directory `value` may name, each as the path the project's files are known under
    /// where that is the same directory
    ///
    /// `Path(__file__).resolve()` follows symbolic links, and the path it gives is the one
    /// django looks in. where no link changes which directory that is, the path as it is
    /// written is the better one to look in: it is the one a file watcher reports a new
    /// template under
    pub(super) fn directories(&mut self, file: File, value: &Value) -> Option<Vec<SystemPathBuf>> {
        let followed = self.paths(file, value)?;
        self.follows_links = false;
        let written = self.paths(file, value);
        self.follows_links = true;

        let system = self.db.system();
        Some(
            followed
                .into_iter()
                .zip(written?)
                .map(|(followed, written)| {
                    // a loader folds the `..` of a directory away before it looks
                    let written = SystemPath::absolute(&written, &written);
                    let same = match (
                        system.canonicalize_path(&followed),
                        system.canonicalize_path(&written),
                    ) {
                        (Ok(followed), Ok(written)) => followed == written,
                        _ => false,
                    };
                    if same {
                        written
                    } else {
                        SystemPath::absolute(&followed, &followed)
                    }
                })
                .collect(),
        )
    }

    /// every path `value` may be
    ///
    /// a relative path is taken against the directory django is started in, which
    /// nothing here knows, so it names nothing that can be read
    fn paths(&mut self, file: File, value: &Value) -> Option<Vec<SystemPathBuf>> {
        match value {
            Value::File => Some(vec![file.path(self.db).as_system_path()?.to_path_buf()]),
            Value::Str(path) => {
                let path = SystemPathBuf::from(path.as_str());
                path.is_absolute().then(|| vec![path])
            }
            Value::Format(_) => self
                .texts(file, value)?
                .into_iter()
                .map(|text| {
                    let path = SystemPathBuf::from(text.text);
                    (text.absolute || path.is_absolute()).then_some(path)
                })
                .collect(),
            Value::Join(base, segments) => {
                let mut paths = self.paths(file, base)?;
                for segment in segments {
                    let segments = self.strings(file, segment)?;
                    paths = paths
                        .iter()
                        .flat_map(|path| segments.iter().map(|segment| path.join(segment.as_str())))
                        .collect();
                }
                Some(paths)
            }
            Value::Ancestor(path, levels) => self
                .paths(file, path)?
                .into_iter()
                .map(|path| path.ancestors().nth(*levels).map(SystemPath::to_path_buf))
                .collect(),
            Value::Normal(path) => Some(
                self.paths(file, path)?
                    .into_iter()
                    .map(|path| SystemPath::absolute(&path, &path))
                    .collect(),
            ),
            // the links are followed as they are now: a link that is moved
            // afterwards is not seen until the settings are read again. a path
            // that isn't there has no links to follow
            Value::Real(path) => Some(
                self.paths(file, path)?
                    .into_iter()
                    .map(|path| {
                        let folded = SystemPath::absolute(&path, &path);
                        if self.follows_links {
                            self.db.system().canonicalize_path(&path).unwrap_or(folded)
                        } else {
                            folded
                        }
                    })
                    .collect(),
            ),
            Value::Name(name) => self.reading(file, name, None, |settings| {
                let bindings = settings.bindings(file, name, false)?;
                if bindings.is_empty() {
                    return None;
                }
                let mut paths = Vec::new();
                for (file, binding) in bindings {
                    let Binding::Value(value) = binding else {
                        return None;
                    };
                    paths.extend(settings.paths(file, value)?);
                }
                Some(paths)
            }),
            _ => None,
        }
    }

    /// every text `value` may be where it is interpolated into an f-string
    ///
    /// a string is its own text, and a path is the text `str()` gives it, read as
    /// [`path_text`] reads it
    fn texts(&mut self, file: File, value: &Value) -> Option<Vec<Text>> {
        match value {
            Value::Str(text) => Some(vec![Text {
                absolute: SystemPath::new(text.as_str()).is_absolute(),
                text: text.to_string(),
            }]),
            Value::Format(parts) => {
                let mut texts = vec![Text {
                    text: String::new(),
                    absolute: false,
                }];
                for part in parts {
                    let parts = self.texts(file, part)?;
                    texts = texts
                        .iter()
                        .flat_map(|text| parts.iter().map(move |part| text.followed_by(part)))
                        .collect();
                }
                Some(texts)
            }
            Value::Name(name) => self.reading(file, name, None, |settings| {
                let bindings = settings.bindings(file, name, false)?;
                if bindings.is_empty() {
                    return None;
                }
                let mut texts = Vec::new();
                for (file, binding) in bindings {
                    let Binding::Value(value) = binding else {
                        return None;
                    };
                    texts.extend(settings.texts(file, value)?);
                }
                Some(texts)
            }),
            Value::File
            | Value::Join(..)
            | Value::Ancestor(..)
            | Value::Normal(_)
            | Value::Real(_) => self
                .paths(file, value)?
                .into_iter()
                .map(|path| {
                    Some(Text {
                        absolute: path.as_utf8_path().has_root(),
                        text: path_text(path)?,
                    })
                })
                .collect(),
            _ => None,
        }
    }
}

/// a text an f-string may be, or a part of one
struct Text {
    text: String,
    /// whether the text starts with the text of a rooted path, so that it is
    /// absolute whatever follows. for an empty text it is undecided, and the next
    /// part decides it
    ///
    /// this is carried along beside reading the finished text because a path
    /// [`Settings::paths`] reads is rooted in the file system the project's files
    /// are known in, which needn't spell it as the host does: the in-memory one
    /// roots a path at a `\` with no drive on windows. a text whose parts are only
    /// absolute together, as `f"{DRIVE}\\templates"` is, is still read off the
    /// finished text
    absolute: bool,
}

impl Text {
    fn followed_by(&self, next: &Text) -> Text {
        Text {
            text: format!("{}{}", self.text, next.text),
            absolute: if self.text.is_empty() {
                next.absolute
            } else {
                self.absolute
            },
        }
    }
}

/// a part of an f-string
pub(super) enum FormatPart<'a> {
    Text(&'a str),
    /// an expression interpolated as `format(value, "")`, which is `str(value)`
    /// for a string and a path
    Interpolated(&'a Expr),
}

/// the parts of an f-string, or `None` where an expression is interpolated with a
/// conversion other than `!s`, a format spec or as `=`
pub(super) fn format_parts(fstring: &ast::ExprFString) -> Option<Vec<FormatPart<'_>>> {
    let mut parts = Vec::new();
    for part in &fstring.value {
        match part {
            ast::FStringPartRef::Literal(literal) => parts.push(FormatPart::Text(&literal.value)),
            ast::FStringPartRef::FString(fstring) => {
                for element in &fstring.elements {
                    parts.push(match element {
                        ast::InterpolatedStringElement::Literal(literal) => {
                            FormatPart::Text(&literal.value)
                        }
                        ast::InterpolatedStringElement::Interpolation(interpolation)
                            if interpolation.debug_text.is_none()
                                && interpolation.format_spec.is_none()
                                && matches!(
                                    interpolation.conversion,
                                    ast::ConversionFlag::None | ast::ConversionFlag::Str
                                ) =>
                        {
                            FormatPart::Interpolated(&interpolation.expression)
                        }
                        ast::InterpolatedStringElement::Interpolation(_) => return None,
                    });
                }
            }
        }
    }
    Some(parts)
}

/// the text `str()` gives a path, where pathlib and `os.path` give the same one:
/// pathlib drops a trailing separator, a doubled one and a `.` segment, which
/// `os.path` keeps
pub(super) fn path_text(path: SystemPathBuf) -> Option<String> {
    let folded: SystemPathBuf = path.components().collect();
    (folded.as_str() == path.as_str()).then(|| path.into_string())
}

/// every settings module a script of the project names, or `None` where one can't be found
///
/// a project's `manage.py` and `wsgi.py` may name two, and which one django runs
/// under is the environment's to say, so what is said about the project has to
/// hold under each
pub(super) fn settings_files(db: &dyn Db, project: Project) -> Option<Vec<File>> {
    let namings = project::settings_naming(db, project);
    let mut files = Vec::new();

    for file in settings_source::named_settings_files(db, namings) {
        let file = file?;
        if !files.contains(&file) {
            files.push(file);
        }
    }

    (!files.is_empty()).then_some(files)
}

/// the settings the project gives a value outside its settings module
///
/// `override_settings(ROOT_URLCONF=…)` on a test, the `settings` fixture, a
/// `settings.configure(…)`: under each of them django runs with a value the
/// settings module doesn't hold
#[derive(Debug, Clone, Default, PartialEq, Eq, get_size2::GetSize)]
#[expect(clippy::struct_excessive_bools, reason = "one flag per setting")]
pub(super) struct Overrides {
    /// whether `TEMPLATES` or `INSTALLED_APPS` is given a value anywhere
    pub(super) templates: bool,
    /// the modules that have a name `TEMPLATES`, `INSTALLED_APPS` or `MIDDLEWARE` of
    /// their own, each of which may be a settings module django is run under
    pub(super) settings_modules: Box<[File]>,
    /// whether `MIDDLEWARE` is given a value anywhere but by a statement of a settings module
    pub(super) middleware: bool,
    /// the modules `ROOT_URLCONF` is set to anywhere, a settings module's own
    /// assignment among them, sorted
    pub(super) urlconfs: Box<[CompactString]>,
    /// whether a url configuration is set in a way that names no module
    pub(super) urlconf_unknown: bool,
    /// whether a module's `site` is given a value, as `admin.site = MySite()` does
    pub(super) admin_site_replaced: bool,
}

/// every override the project's own files make
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn overrides(db: &dyn Db, project: Project) -> Overrides {
    let mut merged = Overrides::default();
    let mut settings_modules = Vec::new();
    let mut urlconfs = Vec::new();

    for file in &project.source_files(db) {
        let found = overrides_in_file(db, file);
        merged.templates |= found.templates;
        merged.middleware |= found.middleware;
        merged.urlconf_unknown |= found.urlconf_unknown;
        merged.admin_site_replaced |= found.admin_site_replaced;
        settings_modules.extend(found.settings_modules.iter().copied());
        urlconfs.extend(found.urlconfs.iter().cloned());
    }

    urlconfs.sort_unstable();
    urlconfs.dedup();
    merged.urlconfs = urlconfs.into_boxed_slice();
    merged.settings_modules = settings_modules.into_boxed_slice();
    merged
}

/// the overrides one file makes, which may be a file of another package: the
/// code of a middleware is read for the url configuration it gives a request
#[salsa::tracked(returns(ref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn overrides_in_file(db: &dyn Db, file: File) -> Overrides {
    if !mentions(
        db,
        file,
        &[
            TEMPLATES_SETTING,
            INSTALLED_APPS_SETTING,
            ROOT_URLCONF_SETTING,
            MIDDLEWARE_SETTING,
            URLCONF_ATTRIBUTE,
            PYTEST_URLS_MARKER,
            ADMIN_SITE_ATTRIBUTE,
        ],
    ) {
        return Overrides::default();
    }

    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let mut visitor = OverrideVisitor {
        db,
        file,
        found: Overrides::default(),
        urlconfs: Vec::new(),
        read: FxHashSet::default(),
    };
    visitor.visit_body(parsed.suite());

    visitor.urlconfs.sort_unstable();
    visitor.urlconfs.dedup();
    visitor.found.urlconfs = visitor.urlconfs.into_boxed_slice();
    visitor.found
}

struct OverrideVisitor<'db> {
    db: &'db dyn Db,
    file: File,
    found: Overrides,
    urlconfs: Vec<CompactString>,
    /// the assignment targets whose value was read as a url configuration
    read: FxHashSet<TextRange>,
}

impl OverrideVisitor<'_> {
    /// a setting named `name` is given `value`
    fn given(&mut self, name: &str, value: &Expr) {
        match name {
            TEMPLATES_SETTING | INSTALLED_APPS_SETTING => self.found.templates = true,
            ROOT_URLCONF_SETTING => self.urlconf(value),
            MIDDLEWARE_SETTING => self.found.middleware = true,
            _ => {}
        }
    }

    /// a setting is named where a callee may give it a value this can't follow
    fn named(&mut self, name: &str) {
        match name {
            TEMPLATES_SETTING | INSTALLED_APPS_SETTING => self.found.templates = true,
            ROOT_URLCONF_SETTING => self.found.urlconf_unknown = true,
            MIDDLEWARE_SETTING => self.found.middleware = true,
            _ => {}
        }
    }

    fn urlconf(&mut self, value: &Expr) {
        match value {
            Expr::StringLiteral(module) => {
                self.urlconfs
                    .push(module.value.to_str().to_compact_string());
            }
            // `None` puts back the one the settings name
            Expr::NoneLiteral(_) => {}
            _ => self.found.urlconf_unknown = true,
        }
    }

    /// whether `call` is `pytest.mark.urls(…)`, pytest-django's marker that gives
    /// a test a url configuration of its own
    fn is_urls_marker(&self, call: &ast::ExprCall) -> bool {
        let Expr::Attribute(marker) = &*call.func else {
            return false;
        };
        let Expr::Attribute(mark) = &*marker.value else {
            return false;
        };
        if marker.attr.as_str() != PYTEST_URLS_MARKER || mark.attr.as_str() != PYTEST_MARK {
            return false;
        }

        let model = SemanticModel::new(self.db, self.db.program_file(self.file));
        module_value_file(&model, &mark.value)
            .and_then(|file| project::module_name(self.db, file))
            .is_some_and(|module| module == PYTEST_MODULE)
    }
}

impl<'ast> Visitor<'ast> for OverrideVisitor<'_> {
    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        // `settings.ROOT_URLCONF = "tests.urls"`, and a settings module's own
        // `ROOT_URLCONF = "tests.urls"`
        let (targets, value) = match stmt {
            Stmt::Assign(assign) => (assign.targets.as_slice(), Some(&*assign.value)),
            Stmt::AnnAssign(assign) => (
                std::slice::from_ref(&*assign.target),
                assign.value.as_deref(),
            ),
            _ => (&[][..], None),
        };
        if let Some(value) = value {
            for target in targets {
                let named = match target {
                    Expr::Attribute(attribute) => attribute.attr.as_str(),
                    Expr::Name(name) => name.id.as_str(),
                    _ => continue,
                };
                if named == ROOT_URLCONF_SETTING {
                    self.read.insert(target.range());
                    self.urlconf(value);
                }
            }
        }

        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Call(call) => {
                for keyword in &call.arguments.keywords {
                    if let Some(name) = &keyword.arg {
                        self.given(name.as_str(), &keyword.value);
                    }
                }
                // `setattr(settings, "TEMPLATES", …)`, with the value wherever
                // the callee takes it
                for argument in &call.arguments.args {
                    if let Expr::StringLiteral(name) = argument {
                        self.named(name.value.to_str());
                    }
                }

                if defined_as(self.db, self.file, &call.func)
                    .is_some_and(|(module, name)| (module.as_str(), name.as_str()) == SET_URLCONF)
                    && !matches!(&*call.arguments.args, [Expr::NoneLiteral(_)])
                {
                    self.found.urlconf_unknown = true;
                }

                if self.is_urls_marker(call) {
                    match &*call.arguments.args {
                        [module] => self.urlconf(module),
                        _ => self.found.urlconf_unknown = true,
                    }
                }
            }
            // `{"ROOT_URLCONF": "tests.urls"}`, for an `override_settings(**…)`
            Expr::Dict(dict) => {
                for item in &dict.items {
                    if let Some(Expr::StringLiteral(key)) = &item.key {
                        self.given(key.value.to_str(), &item.value);
                    }
                }
            }
            Expr::Attribute(attribute) => {
                let name = attribute.attr.as_str();
                let stored = !matches!(attribute.ctx, ExprContext::Load);

                // `request.urlconf = "tenant.urls"`, which a middleware does
                if stored && name == URLCONF_ATTRIBUTE {
                    self.found.urlconf_unknown = true;
                }
                if stored && name == ROOT_URLCONF_SETTING && !self.read.contains(&attribute.range())
                {
                    self.found.urlconf_unknown = true;
                }
                if stored && matches!(name, TEMPLATES_SETTING | INSTALLED_APPS_SETTING) {
                    self.found.templates = true;
                }
                if stored && name == MIDDLEWARE_SETTING {
                    self.found.middleware = true;
                }
                if stored && name == ADMIN_SITE_ATTRIBUTE {
                    let model = SemanticModel::new(self.db, self.db.program_file(self.file));
                    self.found.admin_site_replaced |=
                        module_value_file(&model, &attribute.value).is_some();
                }
                // `settings.INSTALLED_APPS.append(…)`
                if let Expr::Attribute(receiver) = &*attribute.value {
                    match receiver.attr.as_str() {
                        TEMPLATES_SETTING | INSTALLED_APPS_SETTING => self.found.templates = true,
                        MIDDLEWARE_SETTING => self.found.middleware = true,
                        _ => {}
                    }
                }
            }
            Expr::Name(name) => {
                let stored = !matches!(name.ctx, ExprContext::Load);

                if stored && name.id == ROOT_URLCONF_SETTING && !self.read.contains(&name.range()) {
                    self.found.urlconf_unknown = true;
                }
                if matches!(
                    name.id.as_str(),
                    TEMPLATES_SETTING | INSTALLED_APPS_SETTING | MIDDLEWARE_SETTING
                ) {
                    self.found.settings_modules = Box::new([self.file]);
                }
            }
            // `settings.TEMPLATES[0]["DIRS"] = […]`
            Expr::Subscript(subscript) => {
                if let Expr::Attribute(receiver) = &*subscript.value {
                    match receiver.attr.as_str() {
                        TEMPLATES_SETTING | INSTALLED_APPS_SETTING => self.found.templates = true,
                        MIDDLEWARE_SETTING => self.found.middleware = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        walk_expr(self, expr);
    }
}
