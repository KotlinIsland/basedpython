//! the lookups and transforms django answers for a field class, read from every registration the
//! installed code makes
//!
//! ```py
//! @models.CharField.register_lookup
//! class NotEqual(models.Lookup):
//!     lookup_name = "ne"
//! ```
//!
//! makes `ne` a lookup of `CharField` and of every class inheriting from it: `register_lookup`
//! puts what it is given in the `class_lookups` of the class it is called on, and
//! `RegisterLookupMixin.get_lookup` and `get_transform` answer from those, merged over the class's
//! mro. any module that runs may make one, on any class: django's own, an installed library, a
//! library that is no app, or the project. which modules run can't be bounded, since django
//! imports modules named by strings, so every module of every search path is read where its
//! source names the registration's api, and where it names a function that registers what its
//! parameters are given
//!
//! a class is closed where every registration that may reach it is read in full and each method
//! django answers from is one this reading follows. anything else leaves the class, and every
//! class inheriting from it, open, and a registration on what may be any class leaves every class
//! open. an open class is answered for nothing
//!
//! the methods followed are django's own, each known by its qualified name: the mixin's, the mro
//! `ForeignObject.get_class_lookups` reads up to itself, `ForeignObjectRel` asking its field, and
//! the output field `BaseExpression` gives a transform. a class's mro is made from the bases its
//! source names, where django's `deconstructible` gives back the class it decorates
//!
//! the reading assumes no reflection: a registration spells the api's name in its source. one that
//! builds the name at run time, as `getattr(models.CharField, "register_" + "lookup")(Reversed)`
//! does, isn't seen

use compact_str::CompactString;
use ruff_db::files::{File, FileError, directory_listing, system_path_to_file};
use ruff_db::parsed::parsed_module;
use ruff_db::source::read_source_text;
use ruff_db::system::FileType;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_except_handler, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_python_stdlib::identifiers::is_identifier;
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::{
    ImportingFile, KnownModule, ModuleName, ModuleResolveMode, ResolverEnvironment, file_to_module,
    resolve_real_module_confident, runtime_file_to_module, search_paths,
};
use unicode_normalization::UnicodeNormalization;

use super::{body_has, own_binding};
use crate::declaration::{declaration, expression_definitions};
use crate::django_registry::{APP_CONFIG, INSTALLED_APPS, Settings};
use crate::types::ide_support::module_global_definition;
use crate::types::infer::original_class_type;
use crate::types::{
    ClassBase, ClassLiteral, ProgramEnvironment, StaticClassLiteral, SubclassOfInner, Type,
};
use crate::{Db, HasDefinition, HasType, ImportAliasResolution, SemanticModel};
use ty_python_core::definition::DefinitionKind;

/// the class every class django registers lookups on inherits its registration from
const MIXIN: &str = "django.db.models.query_utils.RegisterLookupMixin";
/// the relation whose `get_class_lookups` reads the mro only up to itself
const FOREIGN_OBJECT: &str = "django.db.models.fields.related.ForeignObject";
/// the reverse relation whose `get_lookup`, `get_lookups` and `get_transform` ask its field
const FOREIGN_OBJECT_REL: &str = "django.db.models.fields.reverse_related.ForeignObjectRel";
/// the expression whose output field a transform falls back to for what it doesn't register
const BASE_EXPRESSION: &str = "django.db.models.expressions.BaseExpression";
const LOOKUP: &str = "django.db.models.lookups.Lookup";
const OBJECT: &str = "builtins.object";
const TYPE: &str = "builtins.type";
const FIELD: &str = "django.db.models.fields.Field";
const JSON_FIELD: &str = "django.db.models.fields.json.JSONField";
const KEY_TRANSFORM: &str = "django.db.models.fields.json.KeyTransform";
const TRANSFORM: &str = "django.db.models.lookups.Transform";

/// the names a registration spells in its source: the methods that register, the attributes they
/// register in, and the attribute a registration that is given no name keys by
const API: [&str; 6] = [
    "register_lookup",
    "register_class_lookup",
    "register_instance_lookup",
    "class_lookups",
    "instance_lookups",
    LOOKUP_NAME,
];
const REGISTERS: [&str; 3] = [
    "register_lookup",
    "register_class_lookup",
    "register_instance_lookup",
];
const STORES: [&str; 2] = ["class_lookups", "instance_lookups"];
const LOOKUP_NAME: &str = "lookup_name";

/// the methods `get_lookup` and `get_transform` reach as `RegisterLookupMixin` defines them,
/// which a class leaves to it where it is closed
const MIXIN_METHODS: [&str; 6] = [
    "_get_lookup",
    "get_instance_lookups",
    "merge_dicts",
    "register_lookup",
    "register_class_lookup",
    "register_instance_lookup",
];

/// how deep below a search path a directory is read before the reading gives up, which a loop of
/// symbolic links would otherwise never reach the end of
const MAX_DIRECTORY_DEPTH: usize = 64;

/// how many bases deep a class's mro is read, which a class that is its own base would otherwise
/// never reach the end of
const MAX_BASE_DEPTH: usize = 64;

/// a class, by its module and its name, the same whether read from a stub or from its source
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, get_size2::GetSize)]
pub(crate) struct ClassKey {
    module: CompactString,
    name: CompactString,
}

impl ClassKey {
    /// the key of the class the qualified name `qualified` names
    pub(crate) fn named(qualified: &str) -> Option<Self> {
        let (module, name) = qualified.rsplit_once('.')?;
        Some(Self {
            module: module.into(),
            name: name.into(),
        })
    }

    /// the key of `class`, where it is a global of its module
    pub(crate) fn of(db: &dyn Db, class: StaticClassLiteral<'_>) -> Option<Self> {
        if !class.definition(db).file_scope(db).is_global() {
            return None;
        }
        let module = runtime_file_to_module(db, class.program_file(db).resolver_file(db))?;
        Some(Self {
            module: module.name(db).as_str().into(),
            name: class.name(db).as_str().into(),
        })
    }

    fn is(&self, qualified: &str) -> bool {
        qualified
            .strip_prefix(self.module.as_str())
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|name| name == self.name)
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// whether the class is one of django's own
    pub(crate) fn is_djangos(&self) -> bool {
        self.module.split('.').next() == Some("django")
    }
}

/// a parameter of a function, as a call binds an argument to it
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
struct ParameterRef {
    name: Name,
    /// its position among the positional parameters, `None` for a keyword-only one
    position: Option<u32>,
    /// whether it is the `*args` that collects the positional arguments from `position` on
    variadic: bool,
}

/// what a part of a registration made in a function is
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
enum Slot<T> {
    Known(T),
    /// what the function's caller hands its parameter, or, for a variadic one, each of them
    Parameter(ParameterRef),
}

/// the name a registration registers under: the one given, or the class's `lookup_name`
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, get_size2::GetSize)]
enum RegisteredName {
    Default,
    Given(CompactString),
}

/// a function of a module whose registration takes what a parameter of it is given, as
/// `django.test.utils.register_lookup(field, *lookups, lookup_name=None)` does
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
pub(crate) struct RegisteringFunction {
    module: CompactString,
    name: Name,
    receiver: Slot<Box<[ClassKey]>>,
    lookup: Slot<Box<[ClassKey]>>,
    lookup_name: Slot<RegisteredName>,
}

/// the classes a write of `lookup_name` outside a class's body may change the name of, which a
/// registration given no name keys by when it runs
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, get_size2::GetSize)]
enum Renamed {
    /// this class
    Class(ClassKey),
    /// this class or any class inheriting from it
    Subclasses(ClassKey),
}

/// a registration read in full
#[derive(Debug, Clone, PartialEq, Eq, Hash, get_size2::GetSize)]
struct Registration {
    receiver: ClassKey,
    lookup: ClassKey,
    name: RegisteredName,
    /// the app config whose `ready` makes the registration, which django runs for an installed
    /// app's config alone
    ready_of: Option<ClassKey>,
}

/// what the registrations a piece of code makes come to
#[derive(Debug, Clone, PartialEq, Eq, Default, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct LookupFacts {
    registrations: Box<[Registration]>,
    /// the classes a registration that can't be read is made on: each, and each class
    /// inheriting from it, is open
    opened: Box<[ClassKey]>,
    /// the classes whose `lookup_name` is written outside their body
    renamed: Box<[Renamed]>,
    /// whether a registration is made on, or a `lookup_name` written to, what may be any class
    opens_all: bool,
    registering: Box<[RegisteringFunction]>,
}

#[derive(Default)]
struct FactsBuilder {
    registrations: Vec<Registration>,
    opened: Vec<ClassKey>,
    renamed: Vec<Renamed>,
    opens_all: bool,
    registering: Vec<RegisteringFunction>,
}

impl FactsBuilder {
    fn finish(mut self) -> LookupFacts {
        self.opened.sort_unstable();
        self.opened.dedup();
        self.renamed.sort_unstable();
        self.renamed.dedup();
        LookupFacts {
            registrations: self.registrations.into_boxed_slice(),
            opened: self.opened.into_boxed_slice(),
            renamed: self.renamed.into_boxed_slice(),
            opens_all: self.opens_all,
            registering: self.registering.into_boxed_slice(),
        }
    }
}

/// whether `source` names one of `names`: has a word that, normalized as python normalizes
/// identifiers, is one of them. a comment or a string may hold it too, which only reads a file
/// that names none
fn names_any(source: &str, names: &[&str]) -> bool {
    let is_word = |c: char| c == '_' || unicode_ident::is_xid_continue(c);
    let bounded = |name: &str| {
        source.match_indices(name).any(|(start, _)| {
            let before = source[..start].chars().next_back();
            let after = source[start + name.len()..].chars().next();
            !before.is_some_and(is_word) && !after.is_some_and(is_word)
        })
    };
    if names.iter().any(|name| bounded(name)) {
        return true;
    }
    if source.is_ascii() {
        return false;
    }
    // a name spelled with compatibility characters, as `ｒegister_lookup`, is the name to python
    source
        .split(|c: char| !is_word(c))
        .filter(|word| !word.is_ascii())
        .any(|word| {
            let normalized: String = word.nfkc().collect();
            names.contains(&normalized.as_str())
        })
}

/// whether the source of `file` names the registration's api
#[salsa::tracked(heap_size = ruff_memory_usage::heap_size)]
fn names_lookup_api(db: &dyn Db, file: File) -> bool {
    names_any(read_source_text(db, file).as_str(), &API)
}

/// whether the source of `file` names the registering function `function`
#[salsa::tracked(heap_size = ruff_memory_usage::heap_size)]
fn names_function<'db>(db: &'db dyn Db, file: File, function: RegisteringFunctionId<'db>) -> bool {
    names_any(
        read_source_text(db, file).as_str(),
        &[function.function(db).name.as_str()],
    )
}

#[salsa::interned(debug, heap_size = ruff_memory_usage::heap_size)]
struct RegisteringFunctionId<'db> {
    #[returns(ref)]
    function: RegisteringFunction,
}

/// every module file python may import from the search paths of `environment`: each `.py` and
/// `.by` file under a directory a package may be, by its name. `None` where a directory is too
/// deep to have been reached by anything but a loop of links
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
fn module_files<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
) -> Option<Box<[File]>> {
    let mut files = FxHashSet::default();
    for search_path in search_paths(db, environment, ModuleResolveMode::Runtime) {
        let Some(root) = search_path.as_system_path() else {
            continue;
        };
        let mut stack = vec![(root.to_path_buf(), 0)];
        while let Some((directory, depth)) = stack.pop() {
            if depth > MAX_DIRECTORY_DEPTH {
                return None;
            }
            let Ok(listing) = directory_listing(db, &directory) else {
                continue;
            };
            for (name, kind) in listing.iter() {
                if listing.entry_is_directory(db, &directory, name) {
                    if is_identifier(name) {
                        stack.push((directory.join(name), depth + 1));
                    }
                    continue;
                }
                if matches!(kind, FileType::Directory) {
                    continue;
                }
                let Some(stem) = name
                    .strip_suffix(".py")
                    .or_else(|| name.strip_suffix(".by"))
                else {
                    continue;
                };
                if !is_identifier(stem) {
                    continue;
                }
                match system_path_to_file(db, directory.join(name)) {
                    Ok(file) => {
                        files.insert(file);
                    }
                    Err(FileError::NotFound | FileError::IsADirectory) => {}
                }
            }
        }
    }
    let mut files: Vec<File> = files.into_iter().collect();
    files.sort_unstable_by_key(|file| file.path(db).as_str().to_string());
    Some(files.into_boxed_slice())
}

/// what the registrations of the module `file` come to, in its top level and in the bodies of its
/// functions and classes alike: a registration in a function may run whenever the function does
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| LookupFacts { opens_all: true, ..LookupFacts::default() },
    heap_size = ruff_memory_usage::heap_size,
)]
fn file_lookup_facts(db: &dyn Db, file: File) -> LookupFacts {
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let model = SemanticModel::new(db, program_file);
    let Some(module) = runtime_file_to_module(db, program_file.resolver_file(db)) else {
        // a file that is no module isn't run by an import, but by what runs it as a script, which
        // may hand its registrations anything
        return LookupFacts {
            opens_all: true,
            ..LookupFacts::default()
        };
    };
    let mut visitor = RegistrationVisitor {
        db,
        model: &model,
        module: module.name(db).as_str().into(),
        scopes: Vec::new(),
        facts: FactsBuilder::default(),
    };
    visitor.visit_body(parsed.suite());
    visitor.facts.finish()
}

/// the calls of the registering function `function` in the module `file`, read as the
/// registrations they make. any other use of the function, which may hand it to anything, leaves
/// every class open
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| LookupFacts { opens_all: true, ..LookupFacts::default() },
    heap_size = ruff_memory_usage::heap_size,
)]
fn registering_calls<'db>(
    db: &'db dyn Db,
    file: File,
    function: RegisteringFunctionId<'db>,
) -> LookupFacts {
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let model = SemanticModel::new(db, program_file);
    let function = function.function(db);
    let mut visitor = CallsVisitor {
        db,
        model: &model,
        function,
        qualified: format!("{}.{}", function.module, function.name),
        facts: FactsBuilder::default(),
    };
    visitor.visit_body(parsed.suite());
    visitor.facts.finish()
}

/// what a registration is made on
enum Receiver {
    /// each of these classes
    Classes(Vec<ClassKey>),
    /// an instance of one of these, or one of their subclasses: what can't be told apart leaves
    /// each open
    Opened(Vec<ClassKey>),
    Parameter(ParameterRef),
    /// nothing of django's
    Other,
    /// what may be any class
    Any,
}

/// what is registered, or the name it is registered under
enum Given<T> {
    Known(T),
    Parameter(ParameterRef),
    Unreadable,
}

#[derive(Clone, Copy)]
enum ScopeRef<'a> {
    Class(&'a ast::StmtClassDef),
    Function(&'a ast::StmtFunctionDef),
}

struct RegistrationVisitor<'a, 'db> {
    db: &'db dyn Db,
    model: &'a SemanticModel<'db>,
    module: CompactString,
    scopes: Vec<ScopeRef<'a>>,
    facts: FactsBuilder,
}

impl<'a> RegistrationVisitor<'a, '_> {
    fn innermost_function(&self) -> Option<&'a ast::StmtFunctionDef> {
        match self.scopes.last() {
            Some(ScopeRef::Function(function)) => Some(function),
            _ => None,
        }
    }

    /// the function the code being read is in, where its module binds it: the one function whose
    /// calls can all be found
    fn module_function(&self) -> Option<&'a ast::StmtFunctionDef> {
        match self.scopes.as_slice() {
            [ScopeRef::Function(function)] => Some(function),
            _ => None,
        }
    }

    /// the class whose body the innermost function is a method of
    fn method_class(&self) -> Option<&'a ast::StmtClassDef> {
        match self.scopes.as_slice() {
            [.., ScopeRef::Class(class), ScopeRef::Function(_)] => Some(class),
            _ => None,
        }
    }

    fn class_key_of_statement(&self, class: &ast::StmtClassDef) -> Option<ClassKey> {
        let definition = class.definition(self.model);
        ClassKey::of(
            self.db,
            original_class_type(self.db, definition)?.as_static()?,
        )
    }

    /// whether the code being read is the body of a method of `RegisterLookupMixin`, which is
    /// where django keeps what is registered
    fn in_mixin(&self) -> bool {
        self.scopes.iter().any(|scope| match scope {
            ScopeRef::Class(class) => self
                .class_key_of_statement(class)
                .is_some_and(|key| key.is(MIXIN)),
            ScopeRef::Function(_) => false,
        })
    }

    fn receiver(&self, expr: &Expr) -> Receiver {
        if let Some(parameter) = self.parameter(expr) {
            return Receiver::Parameter(parameter);
        }
        let Some(ty) = expr.inferred_type(self.model) else {
            return Receiver::Any;
        };
        receiver_of_type(self.db, &self.model.program_environment(), ty)
    }

    fn lookup_classes(&self, expr: &Expr) -> Given<Vec<ClassKey>> {
        if let Some(parameter) = self.parameter(expr).or_else(|| self.variadic_element(expr)) {
            return Given::Parameter(parameter);
        }
        expr.inferred_type(self.model)
            .and_then(|ty| class_keys(self.db, ty))
            .map_or(Given::Unreadable, Given::Known)
    }

    fn lookup_name(&self, expr: Option<&Expr>) -> Given<RegisteredName> {
        let Some(expr) = expr else {
            return Given::Known(RegisteredName::Default);
        };
        if let Some(parameter) = self.parameter(expr) {
            return Given::Parameter(parameter);
        }
        registered_name_of(self.db, expr.inferred_type(self.model))
    }

    /// the parameter of the module's function `expr` names, where nothing else in the function
    /// binds the name. a parameter of any other function, as a method's `self`, is read by its type
    fn parameter(&self, expr: &Expr) -> Option<ParameterRef> {
        let Expr::Name(name) = expr else {
            return None;
        };
        let function = self.module_function()?;
        let parameter = parameter_named(&function.parameters, &name.id)?;
        (bindings_of(&function.body, &name.id).is_empty()).then_some(parameter)
    }

    /// the variadic parameter of the module's function `expr` is an element of, where every
    /// binding of the name is a loop over that parameter: `lookup` in `for lookup in lookups`
    fn variadic_element(&self, expr: &Expr) -> Option<ParameterRef> {
        let Expr::Name(name) = expr else {
            return None;
        };
        let function = self.module_function()?;
        let bindings = bindings_of(&function.body, &name.id);
        let mut iterated = None;
        for binding in &bindings {
            let Binding::LoopOver(Expr::Name(over)) = binding else {
                return None;
            };
            if iterated.is_some_and(|known: &Name| *known != over.id) {
                return None;
            }
            iterated = Some(&over.id);
        }
        let parameter = parameter_named(&function.parameters, iterated?)?;
        (parameter.variadic && bindings_of(&function.body, &parameter.name).is_empty())
            .then_some(parameter)
    }

    /// read a registration on `receiver` of `lookup`, under `name`
    fn register(
        &mut self,
        receiver: Receiver,
        lookup: Given<Vec<ClassKey>>,
        name: Given<RegisteredName>,
    ) {
        let receiver = match receiver {
            Receiver::Other => return,
            Receiver::Any => {
                self.facts.opens_all = true;
                return;
            }
            Receiver::Opened(classes) => {
                self.facts.opened.extend(classes);
                return;
            }
            Receiver::Classes(classes) => Slot::Known(classes.into_boxed_slice()),
            Receiver::Parameter(parameter) => Slot::Parameter(parameter),
        };
        let lookup = match lookup {
            Given::Known(classes) => Slot::Known(classes.into_boxed_slice()),
            Given::Parameter(parameter) => Slot::Parameter(parameter),
            Given::Unreadable => {
                self.open(&receiver);
                return;
            }
        };
        let name = match name {
            Given::Known(name) => Slot::Known(name),
            Given::Parameter(parameter) => Slot::Parameter(parameter),
            Given::Unreadable => {
                self.open(&receiver);
                return;
            }
        };
        match (receiver, lookup, name) {
            (Slot::Known(receivers), Slot::Known(lookups), Slot::Known(name)) => {
                let ready_of = self.ready_of();
                for receiver in &receivers {
                    for lookup in &lookups {
                        self.facts.registrations.push(Registration {
                            receiver: receiver.clone(),
                            lookup: lookup.clone(),
                            name: name.clone(),
                            ready_of: ready_of.clone(),
                        });
                    }
                }
            }
            (receiver, lookup, name) => {
                // a parameter of a function its module binds can be found where it is called
                let Some(function) = self.module_function() else {
                    self.open(&receiver);
                    return;
                };
                self.facts.registering.push(RegisteringFunction {
                    module: self.module.clone(),
                    name: function.name.id.clone(),
                    receiver,
                    lookup,
                    lookup_name: name,
                });
            }
        }
    }

    fn open(&mut self, receiver: &Slot<Box<[ClassKey]>>) {
        match receiver {
            Slot::Known(classes) => self.facts.opened.extend(classes.iter().cloned()),
            Slot::Parameter(_) => self.facts.opens_all = true,
        }
    }

    /// a write of `lookup_name` to `receiver`, which may change the name a registration of the
    /// class, given none, keys it by
    fn rename(&mut self, receiver: &Expr) {
        let renamed = receiver
            .inferred_type(self.model)
            .and_then(|ty| renamed_by_write(self.db, &self.model.program_environment(), ty));
        match renamed {
            Some(renamed) => self.facts.renamed.extend(renamed),
            None => self.facts.opens_all = true,
        }
    }

    /// whether `call` is python's `setattr` or `delattr`, given `lookup_name` as the name
    fn sets_lookup_name(&self, call: &ast::ExprCall) -> bool {
        let names_it = call
            .arguments
            .find_positional(1)
            .and_then(Expr::as_string_literal_expr)
            .is_some_and(|name| name.value.to_str() == LOOKUP_NAME);
        names_it
            && call
                .func
                .inferred_type(self.model)
                .and_then(Type::as_function_literal)
                .is_some_and(|function| {
                    matches!(function.name(self.db).as_str(), "setattr" | "delattr")
                        && file_to_module(
                            self.db,
                            function
                                .definition(self.db)
                                .program_file(self.db)
                                .resolver_file(self.db),
                        )
                        .and_then(|module| module.known(self.db))
                            == Some(KnownModule::Builtins)
                })
    }

    /// the app config a registration in its `ready` is made by
    fn ready_of(&self) -> Option<ClassKey> {
        let function = self.innermost_function()?;
        if function.name.id.as_str() != "ready" || self.scopes.len() != 2 {
            return None;
        }
        self.class_key_of_statement(self.method_class()?)
    }

    /// a call `call` whose callee is the attribute `register` of `receiver`
    fn registration_call(&mut self, receiver: &Expr, call: &ast::ExprCall) {
        let receiver = self.receiver(receiver);
        if matches!(receiver, Receiver::Other) {
            return;
        }
        let arguments = &call.arguments;
        if arguments.args.iter().any(Expr::is_starred_expr)
            || arguments
                .keywords
                .iter()
                .any(|keyword| keyword.arg.is_none())
        {
            self.register(receiver, Given::Unreadable, Given::Unreadable);
            return;
        }
        let lookup = arguments.find_argument_value("lookup", 0);
        let name = arguments.find_argument_value("lookup_name", 1);
        let Some(lookup) = lookup else {
            // a call that raises registers nothing
            return;
        };
        let lookup = self.lookup_classes(lookup);
        let name = self.lookup_name(name);
        self.register(receiver, lookup, name);
    }
}

impl<'a> Visitor<'a> for RegistrationVisitor<'a, '_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    match &decorator.expression {
                        Expr::Attribute(attribute)
                            if REGISTERS.contains(&attribute.attr.id.as_str()) =>
                        {
                            let receiver = self.receiver(&attribute.value);
                            let lookup = self
                                .class_key_of_statement(class)
                                .map_or(Given::Unreadable, |key| Given::Known(vec![key]));
                            self.register(receiver, lookup, Given::Known(RegisteredName::Default));
                            self.visit_expr(&attribute.value);
                        }
                        expression => self.visit_expr(expression),
                    }
                }
                if let Some(arguments) = &class.arguments {
                    self.visit_arguments(arguments);
                }
                self.scopes.push(ScopeRef::Class(class));
                self.visit_body(&class.body);
                self.scopes.pop();
            }
            Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.visit_decorator(decorator);
                }
                self.visit_parameters(&function.parameters);
                if let Some(returns) = &function.returns {
                    self.visit_annotation(returns);
                }
                self.scopes.push(ScopeRef::Function(function));
                self.visit_body(&function.body);
                self.scopes.pop();
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Call(call) => {
                if self.sets_lookup_name(call)
                    && let Some(receiver) = call.arguments.find_positional(0)
                {
                    self.rename(receiver);
                }
                if let Expr::Attribute(attribute) = &*call.func
                    && REGISTERS.contains(&attribute.attr.id.as_str())
                    && !self.in_mixin()
                {
                    self.registration_call(&attribute.value, call);
                    self.visit_expr(&attribute.value);
                    self.visit_arguments(&call.arguments);
                    return;
                }
                walk_expr(self, expr);
            }
            Expr::Attribute(attribute)
                if REGISTERS.contains(&attribute.attr.id.as_str()) && !self.in_mixin() =>
            {
                // the method taken as a value may register anything with the class it is bound to
                let receiver = self.receiver(&attribute.value);
                self.register(receiver, Given::Unreadable, Given::Unreadable);
                walk_expr(self, expr);
            }
            // a class body binding the name is read as the class's own; a write anywhere else may
            // run before or after any registration
            Expr::Attribute(attribute)
                if attribute.attr.id.as_str() == LOOKUP_NAME && !attribute.ctx.is_load() =>
            {
                self.rename(&attribute.value);
                walk_expr(self, expr);
            }
            Expr::Attribute(attribute)
                if STORES.contains(&attribute.attr.id.as_str()) && !self.in_mixin() =>
            {
                // what a class keeps its registrations in, read where it may be changed
                let receiver = self.receiver(&attribute.value);
                self.register(receiver, Given::Unreadable, Given::Unreadable);
                walk_expr(self, expr);
            }
            _ => walk_expr(self, expr),
        }
    }
}

/// what a registration made on a value of type `ty` is made on
fn receiver_of_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Receiver {
    let is_mixin = |class: StaticClassLiteral<'db>| {
        class
            .iter_mro(db, None)
            .filter_map(ClassBase::into_class)
            .filter_map(|base| base.class_literal(db).as_static())
            .any(|base| ClassKey::of(db, base).is_some_and(|key| key.is(MIXIN)))
    };
    let keyed = |class: StaticClassLiteral<'db>, of: fn(Vec<ClassKey>) -> Receiver| {
        if !is_mixin(class) {
            return Receiver::Other;
        }
        ClassKey::of(db, class).map_or(Receiver::Any, |key| of(vec![key]))
    };
    match ty {
        Type::ClassLiteral(ClassLiteral::Static(class)) => keyed(class, Receiver::Classes),
        Type::GenericAlias(alias) => match alias.origin(db) {
            ClassLiteral::Static(class) => keyed(class, Receiver::Classes),
            _ => Receiver::Any,
        },
        Type::SubclassOf(subclass_of) => {
            match subclass_of
                .subclass_of()
                .into_class(db, env)
                .and_then(|class| class.class_literal(db).as_static())
            {
                Some(class) => keyed(class, Receiver::Opened),
                None => Receiver::Any,
            }
        }
        Type::Union(union) => {
            let mut classes = Vec::new();
            let mut opened = Vec::new();
            for element in union.elements(db) {
                match receiver_of_type(db, env, *element) {
                    Receiver::Classes(found) => classes.extend(found),
                    Receiver::Opened(found) => opened.extend(found),
                    Receiver::Other => {}
                    Receiver::Any | Receiver::Parameter(_) => return Receiver::Any,
                }
            }
            if !opened.is_empty() {
                opened.extend(classes);
                Receiver::Opened(opened)
            } else if classes.is_empty() {
                Receiver::Other
            } else {
                Receiver::Classes(classes)
            }
        }
        ty if ty.is_dynamic() => Receiver::Any,
        ty => match ty
            .erase_restriction(db)
            .nominal_class(db, env)
            .and_then(|class| class.class_literal(db).as_static())
        {
            // a registration on an instance reaches that instance alone, which can't be told
            // apart from the others of its class
            Some(class) => keyed(class, Receiver::Opened),
            None => Receiver::Other,
        },
    }
}

/// what a write of `lookup_name` to a value of type `ty` may rename, `None` where it may be any
/// class. a write to an instance, as django's `Extract.__init__` makes, sets the instance's own
/// attribute, which no registration reads, unless the instance may be a class
fn renamed_by_write<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<Vec<Renamed>> {
    match ty {
        Type::ClassLiteral(ClassLiteral::Static(class)) => {
            Some(vec![Renamed::Class(ClassKey::of(db, class)?)])
        }
        Type::GenericAlias(alias) => Some(vec![Renamed::Class(ClassKey::of(
            db,
            alias.origin(db).as_static()?,
        )?)]),
        Type::SubclassOf(subclass_of) => {
            let class = subclass_of
                .subclass_of()
                .into_class(db, env)?
                .class_literal(db)
                .as_static()?;
            Some(vec![Renamed::Subclasses(ClassKey::of(db, class)?)])
        }
        Type::Union(union) => {
            let mut renamed = Vec::new();
            for element in union.elements(db) {
                renamed.extend(renamed_by_write(db, env, *element)?);
            }
            Some(renamed)
        }
        ty if ty.is_dynamic() => None,
        ty => {
            let class = ty
                .erase_restriction(db)
                .nominal_class(db, env)?
                .class_literal(db)
                .as_static()?;
            let key = ClassKey::of(db, class)?;
            // an instance of `object`, or of a metaclass, may be a class
            let may_be_class = key.is(OBJECT)
                || class
                    .iter_mro(db, None)
                    .filter_map(ClassBase::into_class)
                    .filter_map(|base| base.class_literal(db).as_static())
                    .any(|base| ClassKey::of(db, base).is_some_and(|key| key.is(TYPE)));
            (!may_be_class).then(Vec::new)
        }
    }
}

/// the classes a value of type `ty` may be, where it is one of them
fn class_keys(db: &dyn Db, ty: Type<'_>) -> Option<Vec<ClassKey>> {
    match ty {
        Type::ClassLiteral(ClassLiteral::Static(class)) => Some(vec![ClassKey::of(db, class)?]),
        Type::GenericAlias(alias) => Some(vec![ClassKey::of(db, alias.origin(db).as_static()?)?]),
        Type::Union(union) => {
            let mut keys = Vec::new();
            for element in union.elements(db) {
                keys.extend(class_keys(db, *element)?);
            }
            Some(keys)
        }
        _ => None,
    }
}

/// the name a registration given a value of type `ty` for `lookup_name` registers under
fn registered_name_of(db: &dyn Db, ty: Option<Type<'_>>) -> Given<RegisteredName> {
    match ty {
        Some(ty) if ty.is_none(db) => Given::Known(RegisteredName::Default),
        Some(ty) => match ty.as_string_literal() {
            Some(name) => Given::Known(RegisteredName::Given(name.value(db).into())),
            None => Given::Unreadable,
        },
        None => Given::Unreadable,
    }
}

fn parameters_of(parameters: &ast::Parameters) -> Box<[ParameterRef]> {
    let mut found = Vec::new();
    let mut position = 0;
    for parameter in parameters.posonlyargs.iter().chain(&parameters.args) {
        found.push(ParameterRef {
            name: parameter.parameter.name.id.clone(),
            position: Some(position),
            variadic: false,
        });
        position += 1;
    }
    if let Some(variadic) = &parameters.vararg {
        found.push(ParameterRef {
            name: variadic.name.id.clone(),
            position: Some(position),
            variadic: true,
        });
    }
    for parameter in &parameters.kwonlyargs {
        found.push(ParameterRef {
            name: parameter.parameter.name.id.clone(),
            position: None,
            variadic: false,
        });
    }
    found.into_boxed_slice()
}

fn parameter_named(parameters: &ast::Parameters, name: &str) -> Option<ParameterRef> {
    parameters_of(parameters)
        .into_vec()
        .into_iter()
        .find(|parameter| parameter.name.as_str() == name)
}

/// how a function's body binds a name
enum Binding<'a> {
    /// as the target of a `for` loop over this
    LoopOver(&'a Expr),
    Other,
}

/// each binding of `name` in `body`, the bodies of the functions and classes in it, which may
/// bind it through `nonlocal`, included
fn bindings_of<'a>(body: &'a [Stmt], name: &str) -> Vec<Binding<'a>> {
    struct Bindings<'a, 'n> {
        name: &'n str,
        found: Vec<Binding<'a>>,
    }
    impl<'a> Visitor<'a> for Bindings<'a, '_> {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::For(looped) if matches!(&*looped.target, Expr::Name(target) if target.id == self.name) =>
                {
                    self.found.push(Binding::LoopOver(&looped.iter));
                    self.visit_expr(&looped.iter);
                    self.visit_body(&looped.body);
                    self.visit_body(&looped.orelse);
                }
                Stmt::FunctionDef(function) if function.name.id == self.name => {
                    self.found.push(Binding::Other);
                    walk_stmt(self, stmt);
                }
                Stmt::ClassDef(class) if class.name.id == self.name => {
                    self.found.push(Binding::Other);
                    walk_stmt(self, stmt);
                }
                Stmt::Global(ast::StmtGlobal { names, .. })
                | Stmt::Nonlocal(ast::StmtNonlocal { names, .. })
                    if names.iter().any(|declared| declared.id == self.name) =>
                {
                    self.found.push(Binding::Other);
                }
                Stmt::Import(ast::StmtImport { names, .. })
                | Stmt::ImportFrom(ast::StmtImportFrom { names, .. })
                    if names.iter().any(|alias| {
                        alias.asname.as_ref().unwrap_or(&alias.name).id.as_str() == self.name
                            || alias.name.id.split('.').next() == Some(self.name)
                    }) =>
                {
                    self.found.push(Binding::Other);
                }
                Stmt::Delete(_) => {
                    self.found.push(Binding::Other);
                    walk_stmt(self, stmt);
                }
                _ => walk_stmt(self, stmt),
            }
        }

        fn visit_expr(&mut self, expr: &'a Expr) {
            if let Expr::Name(name) = expr
                && name.id == self.name
                && !name.ctx.is_load()
            {
                self.found.push(Binding::Other);
            }
            walk_expr(self, expr);
        }

        fn visit_except_handler(&mut self, handler: &'a ast::ExceptHandler) {
            let ast::ExceptHandler::ExceptHandler(except) = handler;
            if except
                .name
                .as_ref()
                .is_some_and(|bound| bound.id == self.name)
            {
                self.found.push(Binding::Other);
            }
            walk_except_handler(self, handler);
        }
    }
    let mut bindings = Bindings {
        name,
        found: Vec::new(),
    };
    bindings.visit_body(body);
    bindings.found
}

/// reads the calls of a registering function, and every other use of it
struct CallsVisitor<'a, 'db> {
    db: &'db dyn Db,
    model: &'a SemanticModel<'db>,
    function: &'a RegisteringFunction,
    qualified: String,
    facts: FactsBuilder,
}

impl CallsVisitor<'_, '_> {
    /// whether `expr` names the function
    fn names_function(&self, expr: &Expr) -> bool {
        let spelled = match expr {
            Expr::Name(name) => &name.id,
            Expr::Attribute(attribute) => &attribute.attr.id,
            _ => return false,
        };
        if *spelled != self.function.name {
            return false;
        }
        expression_definitions(
            self.model,
            expr.into(),
            ImportAliasResolution::ResolveAliases,
        )
        .unwrap_or_default()
        .iter()
        .any(|resolved| {
            declaration(self.db, resolved)
                .and_then(|declaration| declaration.qualified_name)
                .is_some_and(|name| name == self.qualified)
        })
    }

    fn call(&mut self, call: &ast::ExprCall) {
        let arguments = &call.arguments;
        if arguments.args.iter().any(Expr::is_starred_expr)
            || arguments
                .keywords
                .iter()
                .any(|keyword| keyword.arg.is_none())
        {
            self.open_receiver();
            return;
        }
        // the arguments each parameter is given
        let given = |parameter: &ParameterRef| -> Option<Vec<&Expr>> {
            if parameter.variadic {
                let start = parameter.position? as usize;
                return Some(arguments.args.iter().skip(start).collect());
            }
            if let Some(position) = parameter.position
                && let Some(argument) = arguments.args.get(position as usize)
            {
                return Some(vec![argument]);
            }
            Some(
                arguments
                    .keywords
                    .iter()
                    .filter(|keyword| {
                        keyword
                            .arg
                            .as_ref()
                            .is_some_and(|arg| arg.id == parameter.name)
                    })
                    .map(|keyword| &keyword.value)
                    .collect(),
            )
        };
        let receivers = match &self.function.receiver {
            Slot::Known(classes) => Ok(classes.to_vec()),
            Slot::Parameter(parameter) => {
                let mut classes = Vec::new();
                let mut result = Ok(());
                for argument in given(parameter).unwrap_or_default() {
                    match argument
                        .inferred_type(self.model)
                        .map(|ty| receiver_of_type(self.db, &self.model.program_environment(), ty))
                    {
                        Some(Receiver::Classes(found)) => classes.extend(found),
                        Some(Receiver::Other) => {}
                        Some(Receiver::Opened(found)) => {
                            self.facts.opened.extend(found);
                            result = Err(());
                        }
                        _ => {
                            self.facts.opens_all = true;
                            return;
                        }
                    }
                }
                result.map(|()| classes)
            }
        };
        let Ok(receivers) = receivers else {
            return;
        };
        let lookups = match &self.function.lookup {
            Slot::Known(classes) => Some(classes.to_vec()),
            Slot::Parameter(parameter) => given(parameter).and_then(|arguments| {
                let mut classes = Vec::new();
                for argument in arguments {
                    classes.extend(class_keys(self.db, argument.inferred_type(self.model)?)?);
                }
                Some(classes)
            }),
        };
        let name = match &self.function.lookup_name {
            Slot::Known(name) => Given::Known(name.clone()),
            Slot::Parameter(parameter) => match given(parameter).as_deref() {
                Some([]) => Given::Known(RegisteredName::Default),
                Some([argument]) => registered_name_of(self.db, argument.inferred_type(self.model)),
                _ => Given::Unreadable,
            },
        };
        let (Some(lookups), Given::Known(name)) = (lookups, name) else {
            self.facts.opened.extend(receivers);
            return;
        };
        for receiver in &receivers {
            for lookup in &lookups {
                self.facts.registrations.push(Registration {
                    receiver: receiver.clone(),
                    lookup: lookup.clone(),
                    name: name.clone(),
                    ready_of: None,
                });
            }
        }
    }

    fn open_receiver(&mut self) {
        match &self.function.receiver {
            Slot::Known(classes) => self.facts.opened.extend(classes.iter().cloned()),
            Slot::Parameter(_) => self.facts.opens_all = true,
        }
    }
}

impl<'a> Visitor<'a> for CallsVisitor<'a, '_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        // the function bound under a name of its own may be handed to anything by that name
        if let Stmt::ImportFrom(import) = stmt
            && import.names.iter().any(|alias| {
                alias.name.id == self.function.name
                    && alias
                        .asname
                        .as_ref()
                        .is_some_and(|asname| asname.id != self.function.name)
            })
        {
            self.facts.opens_all = true;
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Call(call) if self.names_function(&call.func) => {
                self.call(call);
                if let Expr::Attribute(attribute) = &*call.func {
                    self.visit_expr(&attribute.value);
                }
                self.visit_arguments(&call.arguments);
            }
            Expr::Name(_) | Expr::Attribute(_) if self.names_function(expr) => {
                self.facts.opens_all = true;
                walk_expr(self, expr);
            }
            _ => walk_expr(self, expr),
        }
    }
}

/// the registrations made on one class: each name, with the class registered under it
type ClassRegistrations = Box<[(RegisteredName, ClassKey)]>;

/// every registration the installed code of `environment` makes, merged
#[derive(Debug, Clone, PartialEq, Eq, Default, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) struct RegisteredLookups {
    opens_all: bool,
    /// each class's registrations, by the class, sorted
    registrations: Box<[(ClassKey, ClassRegistrations)]>,
    /// sorted
    opened: Box<[ClassKey]>,
    /// sorted
    renamed: Box<[Renamed]>,
}

impl RegisteredLookups {
    /// whether `class`'s own `lookup_name` may be written outside a class body
    fn is_renamed(&self, class: &ClassKey) -> bool {
        self.renamed
            .binary_search(&Renamed::Class(class.clone()))
            .is_ok()
    }

    /// whether the `lookup_name` of `class`, or of any class inheriting from it, may be written
    /// outside a class body
    fn renames_subclasses_of(&self, class: &ClassKey) -> bool {
        self.renamed
            .binary_search(&Renamed::Subclasses(class.clone()))
            .is_ok()
    }

    fn registered_on(&self, class: &ClassKey) -> &[(RegisteredName, ClassKey)] {
        self.registrations
            .binary_search_by(|(key, _)| key.cmp(class))
            .ok()
            .and_then(|index| self.registrations.get(index))
            .map_or(&[], |(_, registered)| registered)
    }

    fn is_opened(&self, class: &ClassKey) -> bool {
        self.opened.binary_search(class).is_ok()
    }
}

/// [`RegisteredLookups`] of the installed code of `environment`
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| RegisteredLookups { opens_all: true, ..RegisteredLookups::default() },
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn registered_lookups<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
) -> RegisteredLookups {
    let open = RegisteredLookups {
        opens_all: true,
        ..RegisteredLookups::default()
    };
    let Some(files) = module_files(db, environment) else {
        return open;
    };
    let mut registrations: Vec<Registration> = Vec::new();
    let mut opened: Vec<ClassKey> = Vec::new();
    let mut renamed: Vec<Renamed> = Vec::new();
    let mut registering: Vec<RegisteringFunction> = Vec::new();
    let merge = |facts: &LookupFacts,
                 registrations: &mut Vec<Registration>,
                 opened: &mut Vec<ClassKey>,
                 renamed: &mut Vec<Renamed>,
                 registering: &mut Vec<RegisteringFunction>|
     -> bool {
        registrations.extend(facts.registrations.iter().cloned());
        opened.extend(facts.opened.iter().cloned());
        renamed.extend(facts.renamed.iter().cloned());
        registering.extend(facts.registering.iter().cloned());
        facts.opens_all
    };
    for file in files.iter().copied() {
        if !names_lookup_api(db, file) {
            continue;
        }
        if merge(
            file_lookup_facts(db, file),
            &mut registrations,
            &mut opened,
            &mut renamed,
            &mut registering,
        ) {
            tracing::debug!("a registration of `{}` opens every class", file.path(db));
            return open;
        }
    }
    // the calls of each function that registers what it is given, wherever it is named
    let mut read: FxHashSet<RegisteringFunction> = FxHashSet::default();
    while let Some(function) = registering.pop() {
        if !read.insert(function.clone()) {
            continue;
        }
        let id = RegisteringFunctionId::new(db, function);
        for file in files.iter().copied() {
            if !names_function(db, file, id) {
                continue;
            }
            let mut none = Vec::new();
            if merge(
                registering_calls(db, file, id),
                &mut registrations,
                &mut opened,
                &mut renamed,
                &mut none,
            ) {
                tracing::debug!(
                    "a use of `{}` in `{}` opens every class",
                    id.function(db).name,
                    file.path(db)
                );
                return open;
            }
        }
    }

    let installed = installed_configs(db);
    let is_installed = |config: &ClassKey| {
        installed.as_ref().is_none_or(|installed| {
            installed.binary_search(config).is_ok() || !is_app_config(db, environment, config)
        })
    };
    let mut by_class: Vec<(ClassKey, (RegisteredName, ClassKey))> = registrations
        .into_iter()
        .filter(|registration| registration.ready_of.as_ref().is_none_or(is_installed))
        .map(|registration| {
            (
                registration.receiver,
                (registration.name, registration.lookup),
            )
        })
        .collect();
    by_class.sort_unstable();
    by_class.dedup();
    let mut merged: Vec<(ClassKey, Vec<(RegisteredName, ClassKey)>)> = Vec::new();
    for (class, registration) in by_class {
        match merged.last_mut() {
            Some((last, registered)) if *last == class => registered.push(registration),
            _ => merged.push((class, vec![registration])),
        }
    }
    opened.sort_unstable();
    opened.dedup();
    renamed.sort_unstable();
    renamed.dedup();
    RegisteredLookups {
        opens_all: false,
        registrations: merged
            .into_iter()
            .map(|(class, registered)| (class, registered.into_boxed_slice()))
            .collect(),
        opened: opened.into_boxed_slice(),
        renamed: renamed.into_boxed_slice(),
    }
}

/// the classes along the mro of each installed app's config, sorted, as django runs their
/// `ready`: `None` where which configs are installed can't all be told
fn installed_configs(db: &dyn Db) -> Option<Vec<ClassKey>> {
    let settings = db.django_settings_file()?;
    let importing =
        ImportingFile::File(settings, db.program_file(settings).resolver_environment(db));
    let values = Settings::new(db, importing, settings);
    let apps = values.apps();
    if values
        .into_undecided()
        .iter()
        .any(|name| name == INSTALLED_APPS)
    {
        return None;
    }
    let mut keys = Vec::new();
    for app in &apps {
        // an app without a config of its own is django's `AppConfig`, whose `ready` does nothing
        let Some(config) = app.config else {
            continue;
        };
        let class = original_class_type(db, config)?.as_static()?;
        for base in class.iter_mro(db, None) {
            if let ClassBase::Class(base) = base
                && let Some(base) = base.class_literal(db).as_static()
                && let Some(key) = ClassKey::of(db, base)
            {
                keys.push(key);
            }
        }
    }
    keys.sort_unstable();
    keys.dedup();
    Some(keys)
}

/// whether `class` is an app config, whose `ready` django runs for an installed app alone
fn is_app_config(db: &dyn Db, environment: ResolverEnvironment<'_>, class: &ClassKey) -> bool {
    runtime_static_class(db, environment, class).is_some_and(|class| {
        class
            .iter_mro(db, None)
            .filter_map(ClassBase::into_class)
            .filter_map(|base| base.class_literal(db).as_static())
            .any(|base| ClassKey::of(db, base).is_some_and(|key| key.is(APP_CONFIG)))
    })
}

/// the class `key` names as python runs it: the class its module's source binds the name to
fn runtime_static_class<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
    key: &ClassKey,
) -> Option<StaticClassLiteral<'db>> {
    let module =
        resolve_real_module_confident(db, environment, &ModuleName::new(key.module.as_str())?)?;
    let file = db.program_file(module.file(db)?);
    let definition = module_global_definition(db, file, &key.name)?;
    let class = original_class_type(db, definition)?.as_static()?;
    (ClassKey::of(db, class).as_ref() == Some(key)).then_some(class)
}

/// what a class answers `get_lookup` or `get_transform` with for a name
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub(crate) enum Kind {
    Lookup,
    Transform,
    /// neither, which both answer `None` for
    Neither,
}

/// one class registered under a name
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(crate) struct Registered {
    class: ClassKey,
    kind: Kind,
}

/// what django answers for the names of a class's lookups and transforms
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize, salsa::SalsaValue)]
pub(crate) enum ClassLookups {
    /// every registration that may reach the class is read, and the methods it is answered from
    /// are followed
    Closed {
        /// each name, with each class registered under it that may be the one found, sorted
        names: Box<[(CompactString, Box<[Registered]>)]>,
        /// whether `get_lookup` answers what can't be read
        lookups_open: bool,
        /// whether `get_transform` answers what can't be read
        transforms_open: bool,
        /// what `get_lookup` and `get_transform` fall back to for a name the class has none of:
        /// a field django asks in its place
        fallback: Fallback,
    },
    Open,
}

/// what a class asks for a name it registers nothing under
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(crate) enum Fallback {
    /// nothing: `None`
    Nothing,
    /// the field it is a reverse relation of, which `ForeignObjectRel` asks for every name
    Field,
    /// the output field of an expression, a transform's: the class of one its body makes
    Output(ClassKey),
    /// the output field of an expression whose own is that of what it is applied to
    Source,
}

impl ClassLookups {
    /// what `get_lookup` (for [`Kind::Lookup`]) or `get_transform` answers `name` with from the
    /// class's own registrations: `None` where the class registers nothing under it, and asks its
    /// fallback
    fn own_answer(&self, name: &str, kind: Kind) -> Option<Answer<'_>> {
        let Self::Closed {
            names,
            lookups_open,
            transforms_open,
            ..
        } = self
        else {
            return Some(Answer::Open);
        };
        let open = match kind {
            Kind::Lookup => *lookups_open,
            Kind::Transform => *transforms_open,
            Kind::Neither => true,
        };
        if open {
            return Some(Answer::Open);
        }
        let index = names
            .binary_search_by(|(known, _)| known.as_str().cmp(name))
            .ok()?;
        let (_, registered) = names.get(index)?;
        // a name registered with a class of the other kind is answered with `None`, without the
        // fallback
        let found: Vec<&Registered> = registered
            .iter()
            .filter(|registered| registered.kind == kind)
            .collect();
        Some(if found.is_empty() {
            Answer::Missing
        } else {
            Answer::Found(found)
        })
    }

    fn fallback(&self) -> Option<&Fallback> {
        match self {
            Self::Closed { fallback, .. } => Some(fallback),
            Self::Open => None,
        }
    }
}

/// what `get_lookup` or `get_transform` answers a name with
enum Answer<'a> {
    /// one of these classes
    Found(Vec<&'a Registered>),
    /// `None`
    Missing,
    /// what can't be read
    Open,
}

/// an expression a name of a lookup string is applied to: a field, or a transform applied to one
struct Lhs<'db> {
    /// the transform's own lookups, which it answers from before its output field
    own: Option<&'db ClassLookups>,
    /// the class of the expression's output field
    output: ClassKey,
}

impl<'db> Lhs<'db> {
    fn field(output: ClassKey) -> Self {
        Self { own: None, output }
    }

    fn answer(
        &self,
        db: &'db dyn Db,
        environment: ResolverEnvironment<'db>,
        name: &str,
        kind: Kind,
    ) -> Answer<'db> {
        if let Some(own) = self.own
            && let Some(answer) = own.own_answer(name, kind)
        {
            return answer;
        }
        let output = field_class_lookups(db, environment, &self.output);
        match output.own_answer(name, kind) {
            Some(answer) => answer,
            None => match output.fallback() {
                Some(Fallback::Nothing) => Answer::Missing,
                _ => Answer::Open,
            },
        }
    }

    /// the names `get_lookup` or `get_transform` answers with a class of one of `kinds`. `None`
    /// where what they answer can't all be read
    fn names(
        &self,
        db: &'db dyn Db,
        environment: ResolverEnvironment<'db>,
        kinds: &[Kind],
    ) -> Option<Vec<CompactString>> {
        let output = field_class_lookups(db, environment, &self.output);
        if !matches!(output.fallback(), Some(Fallback::Nothing)) {
            return None;
        }
        let mut candidates: Vec<&CompactString> = Vec::new();
        for lookups in self.own.into_iter().chain([output]) {
            let ClassLookups::Closed { names, .. } = lookups else {
                return None;
            };
            candidates.extend(names.iter().map(|(name, _)| name));
        }
        let mut found = Vec::new();
        for name in candidates {
            let mut taken = false;
            for kind in kinds {
                match self.answer(db, environment, name, *kind) {
                    Answer::Found(_) => taken = true,
                    Answer::Missing => {}
                    Answer::Open => return None,
                }
            }
            if taken {
                found.push(name.clone());
            }
        }
        Some(found)
    }

    /// the expression the transform `transform` makes of this one
    fn transformed(
        &self,
        db: &'db dyn Db,
        environment: ResolverEnvironment<'db>,
        transform: &ClassKey,
    ) -> Option<Self> {
        let own = field_class_lookups(db, environment, transform);
        let output = match own.fallback()? {
            Fallback::Output(output) => output.clone(),
            Fallback::Source => self.output.clone(),
            Fallback::Nothing | Fallback::Field => return None,
        };
        Some(Self {
            own: Some(own),
            output,
        })
    }
}

/// the names django takes after `before`, transforms applied in turn to a field of the class
/// `field`, as `end` reads them: where `last`, a lookup or a transform for [`ChainEnd::Lookup`],
/// and otherwise a transform. empty where what it takes can't be read
pub(crate) fn names_after(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    field: ClassKey,
    before: &[&str],
    end: ChainEnd,
    last: bool,
) -> Vec<CompactString> {
    let mut lhss = vec![Lhs::field(field)];
    for name in before {
        let mut next = Vec::new();
        for lhs in &lhss {
            match lhs.answer(db, environment, name, Kind::Transform) {
                Answer::Found(found) => {
                    for transform in found {
                        let Some(transformed) = lhs.transformed(db, environment, &transform.class)
                        else {
                            return Vec::new();
                        };
                        next.push(transformed);
                    }
                }
                Answer::Missing => {}
                Answer::Open => return Vec::new(),
            }
        }
        lhss = next;
    }
    let kinds: &[Kind] = if last && end == ChainEnd::Lookup {
        &[Kind::Lookup, Kind::Transform]
    } else {
        &[Kind::Transform]
    };
    let mut names = Vec::new();
    for lhs in &lhss {
        let Some(found) = lhs.names(db, environment, kinds) else {
            return Vec::new();
        };
        names.extend(found);
    }
    names.sort_unstable();
    names.dedup();
    names
}

/// [`ClassLookups`] of the class `key` names
fn field_class_lookups<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
    key: &ClassKey,
) -> &'db ClassLookups {
    class_lookups(db, environment, LookupClass::new(db, key.clone()))
}

/// the names a json field of the class `field` reads as a lookup or a transform rather than as a
/// key: those registered on it and on `KeyTransform`, which a key makes of it. `JSONField`'s
/// `get_transform` answers a registered transform before it makes a key, so what is registered is
/// read here even though it answers every other name too. `None` where the names can't be read
pub(crate) fn json_registered_names(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    field: ClassKey,
) -> Option<Vec<CompactString>> {
    let mro = runtime_mro(db, environment, &field)?;
    let definer = mro
        .iter()
        .find(|(_, class)| binds(db, *class, "get_transform"))
        .map(|(key, _)| key);
    if !definer.is_some_and(|key| key.is(JSON_FIELD)) {
        return None;
    }
    let mut found = Vec::new();
    for class in [field, ClassKey::named(KEY_TRANSFORM)?] {
        let ClassLookups::Closed {
            names,
            lookups_open: false,
            ..
        } = field_class_lookups(db, environment, &class)
        else {
            return None;
        };
        found.extend(
            names
                .iter()
                .filter(|(_, registered)| {
                    registered
                        .iter()
                        .any(|registered| registered.kind != Kind::Neither)
                })
                .map(|(name, _)| name.clone()),
        );
    }
    Some(found)
}

/// whether a field of the class `field` answers `name` as a lookup or as a transform, as its
/// `get_lookup` and `get_transform` do. `None` where what it answers can't be read
pub(crate) fn field_answers(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    field: ClassKey,
    name: &str,
) -> Option<bool> {
    let lhs = Lhs::field(field);
    let answers =
        [Kind::Lookup, Kind::Transform].map(|kind| lhs.answer(db, environment, name, kind));
    if answers
        .iter()
        .any(|answer| matches!(answer, Answer::Found(_)))
    {
        Some(true)
    } else if answers.iter().any(|answer| matches!(answer, Answer::Open)) {
        None
    } else {
        Some(false)
    }
}

/// how the code reading the names after a field reads them
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChainEnd {
    /// as `Query.build_lookup` reads a filter's: transforms, then a lookup, or a transform that
    /// `exact` is applied to
    Lookup,
    /// as `Query.setup_joins` reads those of `values()`, `order_by()` and `F()`: transforms alone
    Transform,
}

/// what django makes of the names after a field
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Chain {
    /// it takes them. `lookup` is each class the last name may be found as, where it is found as
    /// a lookup
    Taken { lookup: Option<Box<[ClassKey]>> },
    /// it refuses the name at `index`, applied to an expression whose output field is of the
    /// class `field`
    Refused { index: usize, field: ClassKey },
    /// what it makes of them can't be read
    Open,
}

/// what django makes of `names`, applied in turn to a field of the class `field` as `end` reads
/// them
pub(crate) fn read_chain(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    field: ClassKey,
    names: &[&str],
    end: ChainEnd,
) -> Chain {
    if names.is_empty() {
        return Chain::Taken { lookup: None };
    }
    chain_from(db, environment, &Lhs::field(field), names, 0, end)
}

fn chain_from<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
    lhs: &Lhs<'db>,
    names: &[&str],
    index: usize,
    end: ChainEnd,
) -> Chain {
    let Some(&name) = names.get(index) else {
        return Chain::Open;
    };
    let is_last = index + 1 == names.len();
    let refused = || Chain::Refused {
        index,
        field: lhs.output.clone(),
    };
    if is_last && end == ChainEnd::Lookup {
        match lhs.answer(db, environment, name, Kind::Lookup) {
            Answer::Found(found) => {
                return Chain::Taken {
                    lookup: Some(found.iter().map(|found| found.class.clone()).collect()),
                };
            }
            Answer::Open => return Chain::Open,
            Answer::Missing => {}
        }
    }
    let transforms = match lhs.answer(db, environment, name, Kind::Transform) {
        Answer::Found(found) => found,
        Answer::Missing => return refused(),
        Answer::Open => return Chain::Open,
    };
    if is_last {
        // `exact` applied to the transform is taken whatever it finds: `build_lookup` returns
        // nothing for a transform without one, which no `FieldError` reports
        return Chain::Taken { lookup: None };
    }
    // the name may be any of the transforms, so the names after it are taken where they are
    // taken after one of them
    let mut outcome = None;
    for transform in transforms {
        let Some(next) = lhs.transformed(db, environment, &transform.class) else {
            return Chain::Open;
        };
        match chain_from(db, environment, &next, names, index + 1, end) {
            taken @ Chain::Taken { .. } => return taken,
            Chain::Open => return Chain::Open,
            refused @ Chain::Refused { .. } => {
                outcome.get_or_insert(refused);
            }
        }
    }
    outcome.unwrap_or_else(refused)
}

#[salsa::interned(debug, heap_size = ruff_memory_usage::heap_size)]
pub(crate) struct LookupClass<'db> {
    #[returns(ref)]
    key: ClassKey,
}

/// [`ClassLookups`] of `class`
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _, _| ClassLookups::Open,
    heap_size = ruff_memory_usage::heap_size,
)]
pub(crate) fn class_lookups<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
    class: LookupClass<'db>,
) -> ClassLookups {
    read_class_lookups(db, environment, class.key(db)).unwrap_or(ClassLookups::Open)
}

/// the classes along the mro of the class `key` names, as python runs it: each class of the mro
/// with the class python runs for it, `object` left out. `None` where a class of it has no source,
/// or names a base that can't be read as a class
fn runtime_mro<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
    key: &ClassKey,
) -> Option<Vec<(ClassKey, StaticClassLiteral<'db>)>> {
    let class = runtime_static_class(db, environment, key)?;
    let mut linearized = FxHashMap::default();
    linearize(db, environment, key.clone(), class, &mut linearized, 0)
}

/// the c3 linearization python makes of `class`, from the bases its source names. `linearized`
/// keeps what is already made
fn linearize<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
    key: ClassKey,
    class: StaticClassLiteral<'db>,
    linearized: &mut FxHashMap<ClassKey, Option<Vec<(ClassKey, StaticClassLiteral<'db>)>>>,
    depth: usize,
) -> Option<Vec<(ClassKey, StaticClassLiteral<'db>)>> {
    if let Some(known) = linearized.get(&key) {
        return known.clone();
    }
    // a class that is its own base can't be made, and a chain this deep is not read
    if depth > MAX_BASE_DEPTH {
        return None;
    }
    linearized.insert(key.clone(), None);
    let mut sequences = Vec::new();
    let mut bases = Vec::new();
    for base in class.explicit_bases(db) {
        let RuntimeBase::Class(base_key, base) = runtime_base(db, environment, *base)? else {
            continue;
        };
        sequences.push(linearize(
            db,
            environment,
            base_key.clone(),
            base,
            linearized,
            depth + 1,
        )?);
        bases.push((base_key, base));
    }
    sequences.push(bases);
    let mut mro = vec![(key.clone(), class)];
    loop {
        sequences.retain(|sequence| !sequence.is_empty());
        if sequences.is_empty() {
            break;
        }
        // the first head no sequence has in its tail
        let head = sequences.iter().find_map(|sequence| {
            let (head, _) = sequence.split_first()?;
            sequences
                .iter()
                .all(|other| {
                    other
                        .split_first()
                        .is_none_or(|(_, tail)| tail.iter().all(|(key, _)| *key != head.0))
                })
                .then(|| head.clone())
        });
        // python refuses to make a class whose bases can't be ordered
        let head = head?;
        for sequence in &mut sequences {
            if sequence.first().is_some_and(|(key, _)| *key == head.0) {
                sequence.remove(0);
            }
        }
        mro.push(head);
    }
    linearized.insert(key, Some(mro.clone()));
    Some(mro)
}

/// what a base a class's source names is to the reading
enum RuntimeBase<'db> {
    /// the class the base names, with the class python runs for it
    Class(ClassKey, StaticClassLiteral<'db>),
    /// what adds nothing the reading asks of a class, as `object` and `Generic[T]`
    Nothing,
}

/// what the base `base` of a class's source is, `None` where it can't be read
fn runtime_base<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
    base: Type<'db>,
) -> Option<RuntimeBase<'db>> {
    let base = match base {
        Type::ClassLiteral(ClassLiteral::Static(base)) => base,
        Type::GenericAlias(alias) => alias.origin(db).as_static()?,
        Type::SubclassOf(subclass_of) => {
            let SubclassOfInner::Class(base) = subclass_of.subclass_of() else {
                return None;
            };
            let base = base.class_literal(db).as_static()?;
            if !returns_class_it_decorates(db, base) {
                return None;
            }
            base
        }
        Type::SpecialForm(_) | Type::KnownInstance(_) => return Some(RuntimeBase::Nothing),
        _ => return None,
    };
    let key = ClassKey::of(db, base)?;
    if key.is(OBJECT) {
        return Some(RuntimeBase::Nothing);
    }
    match runtime_static_class(db, environment, &key) {
        Some(runtime) => Some(RuntimeBase::Class(key, runtime)),
        // a class of the standard library with no source of its own is read as typeshed declares
        // it
        None if base.program_file(db).file(db).path(db).is_vendored_path() => {
            Some(RuntimeBase::Class(key, base))
        }
        None => None,
    }
}

/// whether each decorator of the class statement `class` gives back the class it is given, so the
/// name the statement binds is the class: django's `deconstructible`, which adds `deconstruct`
/// and `__new__` to the class and returns it, alone or called with a `path`
fn returns_class_it_decorates(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    let definition = class.definition(db);
    let DefinitionKind::Class(statement) = definition.kind(db) else {
        return false;
    };
    let program_file = class.program_file(db);
    let module = parsed_module(db, program_file.python_file(db)).load(db);
    let statement = statement.node(&module);
    if statement.decorator_list.is_empty() {
        return false;
    }
    let model = SemanticModel::new(db, program_file);
    statement.decorator_list.iter().all(|decorator| {
        let callee =
            match &decorator.expression {
                Expr::Call(call)
                    if call.arguments.args.is_empty()
                        && call.arguments.keywords.iter().all(|keyword| {
                            keyword.arg.as_ref().is_some_and(|arg| arg == "path")
                        }) =>
                {
                    &call.func
                }
                expression => expression,
            };
        callee
            .inferred_type(&model)
            .and_then(Type::as_function_literal)
            .is_some_and(|function| {
                function.name(db) == "deconstructible"
                    && runtime_file_to_module(
                        db,
                        function.definition(db).program_file(db).resolver_file(db),
                    )
                    .is_some_and(|module| module.name(db) == "django.utils.deconstruct")
            })
    })
}

/// whether the body of `class`, as python runs it, binds `name`
fn binds(db: &dyn Db, class: StaticClassLiteral<'_>, name: &str) -> bool {
    body_has(db, class.body_scope(db), name)
}

fn read_class_lookups(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    key: &ClassKey,
) -> Option<ClassLookups> {
    let registered = registered_lookups(db, environment);
    if registered.opens_all {
        return None;
    }
    let mro = runtime_mro(db, environment, key)?;
    if mro.iter().any(|(key, _)| registered.is_opened(key)) {
        return None;
    }
    // the class of the mro that binds `name` first, which python reads it from
    let definer = |name: &str| {
        mro.iter()
            .find(|(_, class)| binds(db, *class, name))
            .map(|(key, _)| key)
    };
    let is_definer =
        |name: &str, qualified: &str| definer(name).is_some_and(|key| key.is(qualified));
    let is_expression = mro.iter().any(|(key, _)| key.is(BASE_EXPRESSION));
    let is_reverse = is_definer("get_lookup", FOREIGN_OBJECT_REL);

    if is_reverse {
        let delegated = ["get_lookup", "get_lookups", "get_transform"]
            .iter()
            .all(|name| is_definer(name, FOREIGN_OBJECT_REL));
        return delegated.then_some(ClassLookups::Closed {
            names: Box::default(),
            lookups_open: false,
            transforms_open: false,
            fallback: Fallback::Field,
        });
    }

    // the mechanism `get_lookup` and `get_transform` answer through is the mixin's
    if !MIXIN_METHODS
        .iter()
        .chain(&["get_lookups"])
        .all(|name| is_definer(name, MIXIN))
    {
        return None;
    }
    if STORES.iter().any(|name| definer(name).is_some()) {
        return None;
    }
    let lookups_open = !is_definer("get_lookup", MIXIN);
    let transforms_open = !is_definer("get_transform", MIXIN);
    let reads = match definer("get_class_lookups") {
        Some(found) if found.is(MIXIN) => mro.len(),
        Some(found) if found.is(FOREIGN_OBJECT) => {
            mro.iter().position(|(key, _)| key.is(FOREIGN_OBJECT))? + 1
        }
        _ => return None,
    };

    let fallback = if is_expression {
        output_field(db, environment, &mro)?
    } else {
        // a field with an output field of its own asks it for what it registers nothing under,
        // and so does one answering `hasattr` through an attribute lookup of its own
        let answers = ["output_field", "__getattr__", "__getattribute__"]
            .iter()
            .any(|name| definer(name).is_some());
        if answers {
            return None;
        }
        Fallback::Nothing
    };

    // `merge_dicts` keeps a name the first class along the mro registers. a class registering a
    // name twice keeps the one registered last, which of the two that is can't be told
    let mut names: Vec<(CompactString, Vec<Registered>)> = Vec::new();
    for (class, _) in &mro[..reads] {
        let mut own: Vec<(CompactString, Registered)> = Vec::new();
        for (name, lookup) in registered.registered_on(class) {
            let name = match name {
                RegisteredName::Given(name) => name.clone(),
                RegisteredName::Default => {
                    match default_lookup_name(db, environment, registered, lookup)? {
                        DefaultName::Named(name) => name,
                        DefaultName::Unnamed => continue,
                    }
                }
            };
            own.push((
                name,
                Registered {
                    class: lookup.clone(),
                    kind: kind_of(db, environment, lookup)?,
                },
            ));
        }
        let earlier = names.len();
        for (name, registered) in own {
            if names[..earlier].iter().any(|(known, _)| *known == name) {
                continue;
            }
            match names[earlier..]
                .iter_mut()
                .find(|(known, _)| *known == name)
            {
                Some((_, found)) => {
                    if !found.contains(&registered) {
                        found.push(registered);
                    }
                }
                None => names.push((name, vec![registered])),
            }
        }
    }
    names.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    Some(ClassLookups::Closed {
        names: names
            .into_iter()
            .map(|(name, registered)| (name, registered.into_boxed_slice()))
            .collect(),
        lookups_open,
        transforms_open,
        fallback,
    })
}

/// the `lookup_name` a lookup class gives
enum DefaultName {
    Named(CompactString),
    /// `None`, which no lookup string names
    Unnamed,
}

/// the `lookup_name` of the class `key` names, as python reads it along its mro, `None` where it
/// can't be read: where it may be written outside a class body to a class it is read off, or to
/// one the class inherits from
fn default_lookup_name(
    db: &dyn Db,
    environment: ResolverEnvironment<'_>,
    registered: &RegisteredLookups,
    key: &ClassKey,
) -> Option<DefaultName> {
    let mro = runtime_mro(db, environment, key)?;
    if mro
        .iter()
        .any(|(key, _)| registered.renames_subclasses_of(key))
    {
        return None;
    }
    for (key, class) in mro {
        if registered.is_renamed(&key) {
            return None;
        }
        let env = ProgramEnvironment::from_scope(class.body_scope(db));
        if let Some(ty) = own_binding(db, &env, class, "lookup_name").ok()? {
            if ty.is_none(db) {
                return Some(DefaultName::Unnamed);
            }
            return Some(DefaultName::Named(ty.as_string_literal()?.value(db).into()));
        }
    }
    Some(DefaultName::Unnamed)
}

/// whether the class `key` names is a lookup, a transform, or neither
fn kind_of(db: &dyn Db, environment: ResolverEnvironment<'_>, key: &ClassKey) -> Option<Kind> {
    let mro = runtime_mro(db, environment, key)?;
    Some(if mro.iter().any(|(key, _)| key.is(LOOKUP)) {
        Kind::Lookup
    } else if mro.iter().any(|(key, _)| key.is(TRANSFORM)) {
        Kind::Transform
    } else {
        Kind::Neither
    })
}

/// the output field of an expression of the class whose mro is `mro`, as `BaseExpression` reads
/// it for one `build_lookup` makes: a field its body makes, or else the field of what it is
/// applied to. `None` where the class reads it some other way, or may be given another one as it
/// is made
fn output_field<'db>(
    db: &'db dyn Db,
    environment: ResolverEnvironment<'db>,
    mro: &[(ClassKey, StaticClassLiteral<'db>)],
) -> Option<Fallback> {
    for (key, class) in mro {
        if key.is(BASE_EXPRESSION) {
            return Some(Fallback::Source);
        }
        // django's own `__init__` and `resolve_expression` keep the output field of a transform
        // `build_lookup` makes, which it gives no `output_field`
        if binds(db, *class, "_resolve_output_field")
            || (!key.is_djangos()
                && ["__init__", "resolve_expression"]
                    .iter()
                    .any(|name| binds(db, *class, name)))
        {
            return None;
        }
        if binds(db, *class, "output_field") {
            let env = ProgramEnvironment::from_scope(class.body_scope(db));
            let ty = own_binding(db, &env, *class, "output_field").ok()??;
            // a field made where the body is, not a property computing one
            let Type::NominalInstance(instance) = ty else {
                return None;
            };
            let field = instance.class(db, &env).class_literal(db).as_static()?;
            let field = ClassKey::of(db, field)?;
            let is_field = runtime_mro(db, environment, &field)?
                .iter()
                .any(|(key, _)| key.is(FIELD));
            return is_field.then_some(Fallback::Output(field));
        }
    }
    None
}
