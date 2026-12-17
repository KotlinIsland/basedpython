//! what a module does to django's registries as python runs it
//!
//! ```py
//! from django.contrib import admin
//!
//! from .models import Tag
//!
//! admin.site.register(Tag)
//!
//! def later():
//!     admin.site.register(Other)
//! ```
//!
//! registers `Tag` with the admin when the module is imported, and `Other` only when `later` is
//! called, which nothing here does. so what a module does is read from the code python runs as it
//! imports the module: its top level and the bodies of its classes, not the bodies of its
//! functions, and each piece with whether python certainly runs it or only may. a function that
//! does run as django is set up, an app config's `ready`, is read the same way on its own

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_module_resolver::{
    ImportingFile, ModuleName, resolve_module_for_import_from, resolve_real_module,
};
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};

use super::{
    AdminRef, MODEL, MODEL_ADMIN, ModelRef, is_class_of, module_name_of, mro_names, qualified_name,
};
use crate::declaration::{declaration, expression_definitions, single_definition};
use crate::types::ide_support::{
    ImportAliasResolution, ResolvedDefinition, class_attribute_function, instance_class_definition,
    may_be_anything, runtime_truthiness, string_literal_value,
};
use crate::{Db, HasDefinition, SemanticModel};

/// the classes django gives a role to, by their qualified names
const INLINE_MODEL_ADMIN: &str = "django.contrib.admin.options.InlineModelAdmin";
const BASE_FORM: &str = "django.forms.forms.BaseForm";
const BASE_SERIALIZER: &str = "rest_framework.serializers.BaseSerializer";

/// the functions and methods django registers with, by their qualified names
pub const SITE_REGISTER: &str = "django.contrib.admin.sites.AdminSite.register";
/// the name of the method of an admin site that registers models with it
pub(crate) const SITE_REGISTER_METHOD: &str = "register";
pub const SITE_UNREGISTER: &str = "django.contrib.admin.sites.AdminSite.unregister";
const REGISTER_DECORATOR: &str = "django.contrib.admin.decorators.register";
const RECEIVER_DECORATOR: &str = "django.dispatch.dispatcher.receiver";
/// django's `connect` methods: `Signal`'s, and the `ModelSignal` override its model signals use
const SIGNAL_CONNECTS: [&str; 2] = [
    "django.dispatch.dispatcher.Signal.connect",
    "django.db.models.signals.ModelSignal.connect",
];
/// the admin site `admin.site` is, which `@admin.register` registers with unless told another
const DEFAULT_SITE: &str = "django.contrib.admin.sites.site";
/// the class of django's admin sites
const ADMIN_SITE: &str = "django.contrib.admin.sites.AdminSite";

/// the calls that import modules
const AUTODISCOVER: &str = "django.contrib.admin.autodiscover";
const AUTODISCOVER_MODULES: &str = "django.utils.module_loading.autodiscover_modules";
const IMPORT_MODULE: &str = "importlib.import_module";
const DJANGO_INCLUDE: &str = "django.urls.conf.include";
/// the submodule of each installed app `admin.autodiscover()` imports
pub(crate) const ADMIN_MODULE: &str = "admin";

/// how deep an alias of a site or a bound method is followed
const MAX_DEPTH: usize = 16;

/// whether python runs a piece of code once what holds it runs
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, get_size2::GetSize)]
pub enum Runs {
    /// it may or may not: it is in a branch whose test can't be told, a loop, or a handler
    Maybe,
    Certainly,
}

impl Runs {
    /// code that runs as `inner` says within code that runs as `self` says
    #[must_use]
    pub(crate) fn and(self, inner: Runs) -> Runs {
        self.min(inner)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub enum ClassRole {
    Admin { inline: bool },
    Form,
    Serializer,
}

/// a class of a module django gives a role to
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct ClassFact {
    pub name: CompactString,
    pub name_range: TextRange,
    pub full_range: TextRange,
    pub role: ClassRole,
}

/// the admin site a registration is made with
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub enum Site {
    /// django's own, `admin.site`
    Default,
    /// another, such as an `AdminSite()` of the project's
    Other,
    /// which one can't be told
    Unknown,
}

/// what a call to a site's method does
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum Method {
    Register,
    Unregister,
    /// the attribute of this name of `admin.site`, a `LazyObject` whose attributes are those of
    /// the site class the admin's app config names, which is not known before the project's
    /// apps are
    OfDefaultSite(Name),
}

/// the admin class a registration names
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum AdminArgument {
    /// none: django's own `ModelAdmin`
    Default,
    Class(AdminRef),
    /// one that can't be read, with the admin classes it may be where it can only be one of those
    /// it names
    Unreadable {
        among: Option<Box<[AdminRef]>>,
    },
}

/// a call registering models with an admin site, or unregistering them
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct Registration {
    pub method: Method,
    pub site: Site,
    /// `None` where which models can't be read
    pub models: Option<Box<[ModelRef]>>,
    pub admin: AdminArgument,
    /// the call, which the same registration reached twice is told apart by
    pub file: File,
    pub range: TextRange,
}

/// a function connected to a signal
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub struct ReceiverFact {
    pub file: File,
    /// the module the function is in
    pub module: CompactString,
    pub name: CompactString,
    pub name_range: TextRange,
    pub full_range: TextRange,
    pub signal: CompactString,
    pub sender: Option<ModelRef>,
}

/// something running a module does to what django holds, in the order it does it
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub enum Event {
    /// a module imported, which runs it unless it has run already
    Import(File),
    /// `autodiscover_modules(name)`: the submodule `name` of each installed app imported
    Autodiscover(CompactString),
    Registration(Registration),
    /// a call that can't be told apart from one registering models with `admin.site`, or
    /// unregistering them, with any admin class
    MayRegister,
    /// a call of what may be anything, which may register any model, or unregister it, but with
    /// an admin class of the project's only one it is handed
    CallsUnknown,
    Receiver(ReceiverFact),
}

/// what running a module, or a function, does
#[derive(Debug, Clone, PartialEq, Eq, Default, get_size2::GetSize)]
pub struct Facts {
    pub(crate) events: Box<[(Event, Runs)]>,
}

/// the classes django gives a role to that a module declares where python runs it
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| Box::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub fn file_classes(db: &dyn Db, file: File) -> Box<[ClassFact]> {
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let model = SemanticModel::new(db, program_file);
    let mut visitor = FactsVisitor::new(db, file, program_file, &model, Collect::Classes);
    visitor.body(parsed.suite());
    visitor.classes.into_boxed_slice()
}

/// what python running `file` as it imports it does
///
/// what the code means may depend on a model's reverse accessors, which the checker works out
/// from what the modules django imports do, so reading a module may ask for itself: that
/// fixpoint starts from a module that does nothing
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| Facts::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub fn file_facts(db: &dyn Db, file: File) -> Facts {
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let model = SemanticModel::new(db, program_file);
    let mut visitor = FactsVisitor::new(db, file, program_file, &model, Collect::Events);
    visitor.body(parsed.suite());
    Facts {
        events: visitor.events.into_boxed_slice(),
    }
}

/// what python running the body of the function `function` does when it is called
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| Facts::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub fn function_facts<'db>(db: &'db dyn Db, function: Definition<'db>) -> Facts {
    let DefinitionKind::Function(node) = function.kind(db) else {
        return Facts::default();
    };
    let program_file = function.program_file(db);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let model = SemanticModel::new(db, program_file);
    let mut visitor = FactsVisitor::new(
        db,
        program_file.file(db),
        program_file,
        &model,
        Collect::Events,
    );
    visitor.body(&node.node(&parsed).body);
    Facts {
        events: visitor.events.into_boxed_slice(),
    }
}

/// each name a function or a class of `file` declares `global` or `nonlocal`, which the code
/// declaring it binds in an enclosing scope whenever it runs, out of the order of that scope's own
/// statements
#[salsa::tracked(returns(ref), heap_size = ruff_memory_usage::heap_size)]
pub(super) fn declared_outer_names(db: &dyn Db, file: File) -> Box<[Name]> {
    struct Declared(Vec<Name>);
    impl<'ast> Visitor<'ast> for Declared {
        fn visit_stmt(&mut self, statement: &'ast Stmt) {
            match statement {
                Stmt::Global(ast::StmtGlobal { names, .. })
                | Stmt::Nonlocal(ast::StmtNonlocal { names, .. }) => {
                    self.0.extend(names.iter().map(|name| name.id.clone()));
                }
                _ => ruff_python_ast::visitor::walk_stmt(self, statement),
            }
        }
    }
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);
    let mut declared = Declared(Vec::new());
    declared.visit_body(parsed.suite());
    declared.0.sort_unstable();
    declared.0.dedup();
    declared.0.into_boxed_slice()
}

/// whether what `definition` binds is what its name holds wherever the binding reaches: no code
/// declares the name `global` or `nonlocal`, which may bind it again from a function as it runs
fn binds_alone(db: &dyn Db, definition: Definition<'_>) -> bool {
    let parsed = parsed_module(db, definition.python_file(db)).load(db);
    let source = source_text(db, definition.file(db));
    let name = &source[definition.focus_range(db, &parsed).range()];
    !declared_outer_names(db, definition.file(db))
        .iter()
        .any(|declared| declared.as_str() == name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Collect {
    Classes,
    Events,
}

struct FactsVisitor<'a, 'db> {
    db: &'db dyn Db,
    file: File,
    program_file: ProgramFile<'db>,
    model: &'a SemanticModel<'db>,
    collect: Collect,
    /// whether python runs the code being read
    runs: Runs,
    classes: Vec<ClassFact>,
    events: Vec<(Event, Runs)>,
}

impl<'a, 'db> FactsVisitor<'a, 'db> {
    fn new(
        db: &'db dyn Db,
        file: File,
        program_file: ProgramFile<'db>,
        model: &'a SemanticModel<'db>,
        collect: Collect,
    ) -> Self {
        Self {
            db,
            file,
            program_file,
            model,
            collect,
            runs: Runs::Certainly,
            classes: Vec::new(),
            events: Vec::new(),
        }
    }

    fn push(&mut self, event: Event) {
        self.events.push((event, self.runs));
    }

    /// reads `body` as python runs it where what holds it runs as `runs` says
    fn body_running(&mut self, body: &[Stmt], runs: Runs) {
        let outer = self.runs;
        self.runs = outer.and(runs);
        self.body(body);
        self.runs = outer;
    }

    fn body(&mut self, body: &[Stmt]) {
        for statement in body {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &Stmt) {
        match statement {
            Stmt::FunctionDef(function) => {
                // the decorators and defaults run as the `def` does, the body when it is called
                for decorator in &function.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                for parameter in &*function.parameters {
                    if let Some(default) = parameter.default() {
                        self.visit_expr(default);
                    }
                }
                if self.collect == Collect::Events {
                    self.receiver(function);
                }
            }
            Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                if let Some(arguments) = &class.arguments {
                    for argument in &arguments.args {
                        self.visit_expr(argument);
                    }
                    for keyword in &arguments.keywords {
                        self.visit_expr(&keyword.value);
                    }
                }
                match self.collect {
                    Collect::Classes => self.class_role(class),
                    Collect::Events => self.class_registrations(class),
                }
                self.body(&class.body);
            }
            Stmt::If(branch) => {
                let mut clauses: Vec<(Option<&Expr>, &[Stmt])> =
                    vec![(Some(&branch.test), &branch.body)];
                clauses.extend(
                    branch
                        .elif_else_clauses
                        .iter()
                        .map(|clause| (clause.test.as_ref(), &clause.body[..])),
                );
                let outer = self.runs;
                for (test, body) in clauses {
                    let truth = match test {
                        Some(test) => {
                            self.visit_expr(test);
                            runtime_truthiness(self.model, test)
                        }
                        None => Some(true),
                    };
                    match truth {
                        Some(true) => {
                            self.body(body);
                            break;
                        }
                        Some(false) => {}
                        // this clause and every one after it may or may not run
                        None => {
                            self.runs = Runs::Maybe;
                            self.body(body);
                        }
                    }
                }
                self.runs = outer;
            }
            Stmt::For(ast::StmtFor {
                iter, body, orelse, ..
            }) => {
                self.visit_expr(iter);
                self.body_running(body, Runs::Maybe);
                self.body_running(orelse, Runs::Maybe);
            }
            Stmt::While(ast::StmtWhile {
                test, body, orelse, ..
            }) => {
                self.visit_expr(test);
                self.body_running(body, Runs::Maybe);
                self.body_running(orelse, Runs::Maybe);
            }
            Stmt::Try(attempt) => {
                self.body(&attempt.body);
                for handler in &attempt.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    self.body_running(&handler.body, Runs::Maybe);
                }
                self.body(&attempt.orelse);
                self.body(&attempt.finalbody);
            }
            Stmt::With(with) => {
                for item in &with.items {
                    self.visit_expr(&item.context_expr);
                }
                self.body(&with.body);
            }
            Stmt::Match(matched) => {
                self.visit_expr(&matched.subject);
                for case in &matched.cases {
                    self.body_running(&case.body, Runs::Maybe);
                }
            }
            Stmt::Import(import) if self.collect == Collect::Events => {
                self.import(import);
            }
            Stmt::ImportFrom(import) if self.collect == Collect::Events => {
                self.import_from(import);
            }
            _ => ruff_python_ast::visitor::walk_stmt(self, statement),
        }
    }

    fn importing(&self) -> ImportingFile<'db> {
        ImportingFile::File(self.file, self.program_file.resolver_environment(self.db))
    }

    /// `import a.b` imports `a` and then `a.b`
    fn import(&mut self, import: &ast::StmtImport) {
        for alias in &import.names {
            let Some(name) = ModuleName::new(&alias.name) else {
                continue;
            };
            for ancestor in name.ancestors().collect::<Vec<_>>().into_iter().rev() {
                if let Some(file) = resolve_real_module(self.db, self.importing(), &ancestor)
                    .and_then(|module| module.file(self.db))
                {
                    self.push(Event::Import(file));
                }
            }
        }
    }

    /// `from a import b` imports `a`, and `a.b` where that is a submodule
    fn import_from(&mut self, import: &ast::StmtImportFrom) {
        let db = self.db;
        let Some(module) = resolve_module_for_import_from(db, self.importing(), import)
            .and_then(|module| resolve_real_module(db, self.importing(), module.name(db)))
        else {
            return;
        };
        // a relative import runs each package above the module first
        for ancestor in module
            .name(db)
            .ancestors()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            if let Some(file) = resolve_real_module(db, self.importing(), &ancestor)
                .and_then(|module| module.file(db))
            {
                self.push(Event::Import(file));
            }
        }
        for alias in &import.names {
            if let Some(file) = ModuleName::new(&format!("{}.{}", module.name(db), alias.name))
                .and_then(|name| resolve_real_module(db, self.importing(), &name))
                .and_then(|module| module.file(db))
            {
                self.push(Event::Import(file));
            }
        }
    }

    /// the module a call imports by name, `import_module("polls.signals")` or
    /// `include("polls.urls")`, imported where it is called
    fn import_named(&mut self, name: &Expr) {
        let Some(name) = string_literal_value(self.model, name) else {
            return;
        };
        let Some(name) = ModuleName::new(&name) else {
            return;
        };
        for ancestor in name.ancestors().collect::<Vec<_>>().into_iter().rev() {
            if let Some(file) = resolve_real_module(self.db, self.importing(), &ancestor)
                .and_then(|module| module.file(self.db))
            {
                self.push(Event::Import(file));
            }
        }
    }

    fn class_role(&mut self, class: &ast::StmtClassDef) {
        if class.bases().is_empty() {
            return;
        }
        let names = mro_names(self.db, class.definition(self.model));
        let has = |base: &str| names.iter().any(|name| name == base);
        let role = if has(INLINE_MODEL_ADMIN) {
            ClassRole::Admin { inline: true }
        } else if has(MODEL_ADMIN) {
            ClassRole::Admin { inline: false }
        } else if has(BASE_FORM) {
            ClassRole::Form
        } else if has(BASE_SERIALIZER) {
            ClassRole::Serializer
        } else {
            return;
        };
        self.classes.push(ClassFact {
            name: class.name.id.to_compact_string(),
            name_range: class.name.range(),
            full_range: class.range(),
            role,
        });
    }

    /// `@admin.register(*models, site=None)` on a class
    fn class_registrations(&mut self, class: &ast::StmtClassDef) {
        for decorator in &class.decorator_list {
            let Expr::Call(call) = &decorator.expression else {
                continue;
            };
            if called(self.db, self.model, &call.func, 0)
                .function
                .as_deref()
                != Some(REGISTER_DECORATOR)
            {
                continue;
            }
            let site = match call.arguments.find_keyword("site") {
                None => Site::Default,
                Some(keyword) if keyword.value.is_none_literal_expr() => Site::Default,
                Some(keyword) => {
                    let site = site_of(self.db, self.model, &keyword.value, 0);
                    // the decorator calls the `register` of the site it is given, which a site
                    // class of the project's may replace with its own
                    if site != Site::Default && !self.registers_as_djangos(&keyword.value) {
                        self.push(Event::MayRegister);
                    }
                    site
                }
            };
            let models = if call.arguments.args.iter().any(Expr::is_starred_expr) {
                None
            } else {
                self.models(&call.arguments.args)
            };
            self.push(Event::Registration(Registration {
                method: Method::Register,
                site,
                models,
                admin: AdminArgument::Class(AdminRef {
                    file: self.file,
                    name: class.name.id.to_compact_string(),
                    name_range: class.name.range(),
                    full_range: class.range(),
                }),
                file: self.file,
                range: call.range(),
            }));
        }
    }

    /// whether the `register` of the admin site `site` is django's own
    fn registers_as_djangos(&self, site: &Expr) -> bool {
        instance_class_definition(self.model, site)
            .and_then(|class| class_attribute_function(self.db, class, SITE_REGISTER_METHOD))
            .and_then(|register| qualified_name(self.db, register))
            .is_some_and(|register| register == SITE_REGISTER)
    }

    /// whether `func` is a method of an admin site class of the project's, whose body isn't read
    fn is_project_site_method(&self, func: &Expr, function: &str) -> bool {
        let Expr::Attribute(attribute) = func else {
            return false;
        };
        function.split('.').next() != Some("django")
            && instance_class_definition(self.model, &attribute.value)
                .is_some_and(|class| is_class_of(self.db, class, ADMIN_SITE))
    }

    /// the models a registration's arguments name: each a model class, or a list or tuple of
    /// them. `None` where any can't be read
    fn models(&self, arguments: &[Expr]) -> Option<Box<[ModelRef]>> {
        let mut models = Vec::new();
        for argument in arguments {
            match argument {
                Expr::List(ast::ExprList { elts, .. })
                | Expr::Tuple(ast::ExprTuple { elts, .. }) => {
                    models.extend(self.models(elts)?);
                }
                Expr::Starred(_) => return None,
                single => models.push(self.model_named(single)?),
            }
        }
        Some(models.into_boxed_slice())
    }

    /// the model the class `expr` names
    fn model_named(&self, expr: &Expr) -> Option<ModelRef> {
        let ResolvedDefinition::Definition(definition) = single_definition(self.model, expr)?
        else {
            return None;
        };
        if !is_class_of(self.db, definition, MODEL) {
            return None;
        }
        ModelRef::of(self.db, definition)
    }

    fn call(&mut self, call: &ast::ExprCall) {
        let called = called(self.db, self.model, &call.func, 0);
        let site = || {
            called
                .bound
                .as_ref()
                .map_or(Site::Unknown, |(site, _)| *site)
        };
        match called.function.as_deref() {
            Some(SITE_REGISTER) => self.registration(call, Method::Register, site()),
            Some(SITE_UNREGISTER) => self.registration(call, Method::Unregister, site()),
            Some(AUTODISCOVER) => self.push(Event::Autodiscover(ADMIN_MODULE.into())),
            Some(AUTODISCOVER_MODULES) => {
                for argument in &call.arguments.args {
                    match string_literal_value(self.model, argument) {
                        Some(name) => self.push(Event::Autodiscover(name.into())),
                        None => self.push(Event::MayRegister),
                    }
                }
            }
            Some(IMPORT_MODULE) => {
                if call.arguments.find_argument_value("package", 1).is_none()
                    && let Some(name) = call.arguments.find_argument_value("name", 0)
                {
                    self.import_named(name);
                }
            }
            Some(DJANGO_INCLUDE) => {
                if let Some(included) = call.arguments.find_argument_value("arg", 0) {
                    let included = match included {
                        Expr::Tuple(pair) => pair.elts.first().unwrap_or(included),
                        other => other,
                    };
                    self.import_named(included);
                }
            }
            Some(callee) if SIGNAL_CONNECTS.contains(&callee) => self.connect(call),
            // a method of a site of the project's may register anything
            Some(callee) if self.is_project_site_method(&call.func, callee) => {
                self.push(Event::MayRegister);
            }
            // `admin.site` is a `LazyObject`, whose attributes the checker can't follow without
            // django-stubs: a call of an attribute of it is read as a call of that attribute of
            // the site class the admin app's config names, once that is known. any other call
            // of what may be anything may be a registration
            function => match called.bound {
                Some((Site::Default, attribute)) if function.is_none() => {
                    self.registration(call, Method::OfDefaultSite(attribute), Site::Default);
                }
                _ if !called.declared && may_be_anything(self.model, &call.func) => {
                    self.push(Event::CallsUnknown);
                }
                _ => {}
            },
        }
    }

    fn registration(&mut self, call: &ast::ExprCall, method: Method, site: Site) {
        let models = call
            .arguments
            .find_argument_value("model_or_iterable", 0)
            .and_then(|models| self.models(std::slice::from_ref(models)));
        let admin = match call.arguments.find_argument_value("admin_class", 1) {
            None | Some(Expr::NoneLiteral(_)) => AdminArgument::Default,
            Some(admin) => match admin_named(self.db, self.model, admin) {
                Some(admin) => AdminArgument::Class(admin),
                None => AdminArgument::Unreadable {
                    among: admins_among(self.db, self.model, admin, 0).map(Vec::into_boxed_slice),
                },
            },
        };
        let has_unpacking = call.arguments.args.iter().any(Expr::is_starred_expr)
            || call
                .arguments
                .keywords
                .iter()
                .any(|keyword| keyword.arg.is_none());
        self.push(Event::Registration(Registration {
            method,
            site,
            models: if has_unpacking { None } else { models },
            admin: if has_unpacking {
                AdminArgument::Unreadable { among: None }
            } else {
                admin
            },
            file: self.file,
            range: call.range(),
        }));
    }

    /// the signals a `receiver(...)` decorator or a `connect(...)` call names, each by its name:
    /// django's own by the name it is bound to, any other by its dotted path
    fn signals(&self, signal: &Expr) -> Vec<CompactString> {
        let signals = match signal {
            Expr::List(list) => &list.elts[..],
            Expr::Tuple(tuple) => &tuple.elts[..],
            single => std::slice::from_ref(single),
        };
        signals
            .iter()
            .filter_map(|signal| {
                let resolved = single_definition(self.model, signal)?;
                let qualified = declaration(self.db, &resolved)?.qualified_name?;
                Some(if qualified.starts_with("django.") {
                    qualified.rsplit('.').next()?.to_compact_string()
                } else {
                    qualified.to_compact_string()
                })
            })
            .collect()
    }

    /// `@receiver(signal, sender=..., ...)` on a function
    fn receiver(&mut self, function: &ast::StmtFunctionDef) {
        for decorator in &function.decorator_list {
            let Expr::Call(call) = &decorator.expression else {
                continue;
            };
            if called(self.db, self.model, &call.func, 0)
                .function
                .as_deref()
                != Some(RECEIVER_DECORATOR)
            {
                continue;
            }
            let Some(signal) = call.arguments.find_argument_value("signal", 0) else {
                continue;
            };
            let sender = call
                .arguments
                .find_keyword("sender")
                .and_then(|sender| self.model_named(&sender.value));
            let Some(module) = module_name_of(self.db, self.file) else {
                continue;
            };
            for signal in self.signals(signal) {
                self.push(Event::Receiver(ReceiverFact {
                    file: self.file,
                    module: module.to_compact_string(),
                    name: function.name.id.to_compact_string(),
                    name_range: function.name.range(),
                    full_range: function.range(),
                    signal,
                    sender: sender.clone(),
                }));
            }
        }
    }

    /// `signal.connect(receiver, sender=None, ...)`
    fn connect(&mut self, call: &ast::ExprCall) {
        let Expr::Attribute(attribute) = call.func.as_ref() else {
            return;
        };
        let Some(ResolvedDefinition::Definition(function)) = call
            .arguments
            .find_argument_value("receiver", 0)
            .and_then(|receiver| single_definition(self.model, receiver))
        else {
            return;
        };
        if !matches!(function.kind(self.db), DefinitionKind::Function(_)) {
            return;
        }
        let file = function.file(self.db);
        let Some(module) = module_name_of(self.db, file) else {
            return;
        };
        let parsed = parsed_module(self.db, function.python_file(self.db)).load(self.db);
        let sender = call
            .arguments
            .find_keyword("sender")
            .and_then(|sender| self.model_named(&sender.value));
        let name = declaration(self.db, &ResolvedDefinition::Definition(function))
            .map(|declaration| declaration.name)
            .unwrap_or_default();
        for signal in self.signals(&attribute.value) {
            self.push(Event::Receiver(ReceiverFact {
                file,
                module: module.to_compact_string(),
                name: name.to_compact_string(),
                name_range: function.focus_range(self.db, &parsed).range(),
                full_range: function.full_range(self.db, &parsed).range(),
                signal,
                sender: sender.clone(),
            }));
        }
    }
}

impl<'ast> Visitor<'ast> for FactsVisitor<'_, '_> {
    fn visit_stmt(&mut self, statement: &'ast Stmt) {
        self.statement(statement);
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            // a lambda's body runs when it is called
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    for parameter in &**parameters {
                        if let Some(default) = parameter.default() {
                            self.visit_expr(default);
                        }
                    }
                }
                return;
            }
            // a comprehension's elements run once per item, and there may be none
            Expr::ListComp(_) | Expr::SetComp(_) | Expr::DictComp(_) | Expr::Generator(_) => {
                let outer = self.runs;
                self.runs = Runs::Maybe;
                walk_expr(self, expr);
                self.runs = outer;
                return;
            }
            Expr::Call(call) if self.collect == Collect::Events => self.call(call),
            _ => {}
        }
        walk_expr(self, expr);
    }
}

/// the admin class `expr` names
fn admin_named(db: &dyn Db, model: &SemanticModel<'_>, expr: &Expr) -> Option<AdminRef> {
    let ResolvedDefinition::Definition(definition) = single_definition(model, expr)? else {
        return None;
    };
    if !is_class_of(db, definition, MODEL_ADMIN) || !binds_alone(db, definition) {
        return None;
    }
    let file = definition.file(db);
    let module = parsed_module(db, definition.python_file(db)).load(db);
    Some(AdminRef {
        file,
        name: declaration(db, &ResolvedDefinition::Definition(definition))?
            .name
            .into(),
        name_range: definition.focus_range(db, &module).range(),
        full_range: definition.full_range(db, &module).range(),
    })
}

/// each admin class `expr` may be, where it names none itself: what the value of a walrus or
/// either arm of a conditional expression may be, `None`, which is django's own, and what a name
/// may be by the statement binding it, an assignment, a walrus, or a loop over a display
///
/// `None` where it may be any admin class. reflection, `getattr(module, name)`, reaches a class
/// without naming it, and a list or a dict held by a name may have had any class put in it by
/// the time it is read, which its type doesn't tell: a value of type `Any` can be put in a list
/// of any type
fn admins_among(
    db: &dyn Db,
    model: &SemanticModel<'_>,
    expr: &Expr,
    depth: usize,
) -> Option<Vec<AdminRef>> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(admin) = admin_named(db, model, expr) {
        return Some(vec![admin]);
    }
    match expr {
        Expr::NoneLiteral(_) => Some(Vec::new()),
        Expr::Named(named) => admins_among(db, model, &named.value, depth + 1),
        Expr::If(conditional) => {
            let mut among = admins_among(db, model, &conditional.body, depth + 1)?;
            among.extend(admins_among(db, model, &conditional.orelse, depth + 1)?);
            Some(among)
        }
        Expr::Name(_) => {
            let ResolvedDefinition::Definition(definition) = single_definition(model, expr)? else {
                return None;
            };
            if !binds_alone(db, definition) {
                return None;
            }
            let file = definition.program_file(db);
            let parsed = parsed_module(db, file.python_file(db)).load(db);
            let model = SemanticModel::new(db, file);
            let name = definition.focus_range(db, &parsed).range();
            match definition.kind(db) {
                DefinitionKind::NamedExpression(named) => {
                    admins_among(db, &model, &named.node(&parsed).value, depth + 1)
                }
                DefinitionKind::Assignment(assignment)
                    if matches!(assignment.target(&parsed), Expr::Name(_)) =>
                {
                    admins_among(db, &model, assignment.value(&parsed), depth + 1)
                }
                DefinitionKind::For(looped) => {
                    let statement = looped.statement(&parsed);
                    let path = unpacked_at(&statement.target, name)?;
                    iterated_admins(db, &model, &statement.iter, &path, depth + 1)
                }
                DefinitionKind::Comprehension(looped) => {
                    let clause = looped.comprehension(&parsed);
                    let path = unpacked_at(&clause.target, name)?;
                    iterated_admins(db, &model, &clause.iter, &path, depth + 1)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// where unpacking a value into `target` puts the part the name at `name` is bound to: the index
/// of each tuple it is in, outermost first, with that tuple's length. `None` where a starred
/// target makes the index depend on the value's length
fn unpacked_at(target: &Expr, name: TextRange) -> Option<Vec<(usize, usize)>> {
    match target {
        Expr::Name(target) => (target.range() == name).then(Vec::new),
        Expr::Tuple(ast::ExprTuple { elts, .. }) | Expr::List(ast::ExprList { elts, .. }) => {
            if elts.iter().any(Expr::is_starred_expr) {
                return None;
            }
            elts.iter().enumerate().find_map(|(index, element)| {
                let mut path = unpacked_at(element, name)?;
                path.insert(0, (index, elts.len()));
                Some(path)
            })
        }
        _ => None,
    }
}

/// each admin class a loop over `iterable` may bind the part at `path` of each item to, where the
/// items are the elements of a display: a list, tuple or set display, the keys of a dict display
/// or its `items()`, `keys()` or `values()`, or a tuple display a name is bound to, which nothing
/// can change
fn iterated_admins(
    db: &dyn Db,
    model: &SemanticModel<'_>,
    iterable: &Expr,
    path: &[(usize, usize)],
    depth: usize,
) -> Option<Vec<AdminRef>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut among = Vec::new();
    match iterable {
        Expr::List(ast::ExprList { elts, .. })
        | Expr::Tuple(ast::ExprTuple { elts, .. })
        | Expr::Set(ast::ExprSet { elts, .. }) => {
            for element in elts {
                among.extend(admins_at(db, model, element, path, true, depth)?);
            }
        }
        Expr::Dict(dict) => {
            for item in &dict.items {
                among.extend(admins_at(db, model, item.key.as_ref()?, path, true, depth)?);
            }
        }
        Expr::Call(call) if call.arguments.is_empty() => {
            let Expr::Attribute(method) = &*call.func else {
                return None;
            };
            let Expr::Dict(dict) = &*method.value else {
                return None;
            };
            for item in &dict.items {
                let key = item.key.as_ref()?;
                let (part, path) = match method.attr.as_str() {
                    "keys" => (key, path),
                    "values" => (&item.value, path),
                    "items" => match path.split_first()? {
                        ((0, 2), rest) => (key, rest),
                        ((1, 2), rest) => (&item.value, rest),
                        _ => return None,
                    },
                    _ => return None,
                };
                among.extend(admins_at(db, model, part, path, true, depth)?);
            }
        }
        Expr::Name(_) => {
            let ResolvedDefinition::Definition(definition) = single_definition(model, iterable)?
            else {
                return None;
            };
            if !binds_alone(db, definition) {
                return None;
            }
            let file = definition.program_file(db);
            let parsed = parsed_module(db, file.python_file(db)).load(db);
            let DefinitionKind::Assignment(assignment) = definition.kind(db) else {
                return None;
            };
            let (Expr::Name(_), Expr::Tuple(tuple)) =
                (assignment.target(&parsed), assignment.value(&parsed))
            else {
                return None;
            };
            let model = SemanticModel::new(db, file);
            for element in &tuple.elts {
                among.extend(admins_at(db, &model, element, path, false, depth)?);
            }
        }
        _ => return None,
    }
    Some(among)
}

/// each admin class the part at `path` of `element` may be, as unpacking takes it apart. `fresh`
/// is whether the displays `element` is in are made where the loop reads them, which nothing else
/// holds: a list held elsewhere may have changed
fn admins_at(
    db: &dyn Db,
    model: &SemanticModel<'_>,
    element: &Expr,
    path: &[(usize, usize)],
    fresh: bool,
    depth: usize,
) -> Option<Vec<AdminRef>> {
    let Some(((index, length), rest)) = path.split_first() else {
        return admins_among(db, model, element, depth + 1);
    };
    let elts = match element {
        Expr::Tuple(tuple) => &tuple.elts,
        Expr::List(list) if fresh => &list.elts,
        _ => return None,
    };
    if elts.len() != *length || elts.iter().any(Expr::is_starred_expr) {
        return None;
    }
    admins_at(db, model, &elts[*index], rest, fresh, depth)
}

/// the admin site `expr` is, following the names and assignments that make it
fn site_of(db: &dyn Db, model: &SemanticModel<'_>, expr: &Expr, depth: usize) -> Site {
    if depth > MAX_DEPTH {
        return Site::Unknown;
    }
    let Some(ResolvedDefinition::Definition(definition)) = single_definition(model, expr) else {
        return Site::Unknown;
    };
    if qualified_name(db, definition).as_deref() == Some(DEFAULT_SITE) {
        return Site::Default;
    }
    let file = definition.program_file(db);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment)
            if matches!(assignment.target(&parsed), Expr::Name(_)) =>
        {
            assignment.value(&parsed)
        }
        DefinitionKind::AnnotatedAssignment(assignment) => match assignment.value(&parsed) {
            Some(value) => value,
            None => return Site::Unknown,
        },
        _ => return Site::Unknown,
    };
    match value {
        // a site made where it is assigned is a site of its own
        Expr::Call(_) => Site::Other,
        value => site_of(db, &SemanticModel::new(db, file), value, depth + 1),
    }
}

/// what calling an expression calls
#[derive(Default)]
struct Called {
    /// the function or class, by its qualified name, where the checker says what it is
    function: Option<String>,
    /// for a method of an object, the admin site the object is and the method's name
    bound: Option<(Site, Name)>,
    /// whether it is a function or a class a `def` or a `class` statement makes, which is what
    /// it is whatever type the checker gives it
    declared: bool,
}

/// what calling `func` calls, seeing through a name bound to another: `admin.site.register`,
/// and `add` where `add = admin.site.register`
fn called(db: &dyn Db, model: &SemanticModel<'_>, func: &Expr, depth: usize) -> Called {
    if depth > MAX_DEPTH {
        return Called::default();
    }
    if let Expr::Name(_) = func
        && let Some(ResolvedDefinition::Definition(definition)) = single_definition(model, func)
    {
        let file = definition.program_file(db);
        let parsed = parsed_module(db, file.python_file(db)).load(db);
        let value = match definition.kind(db) {
            DefinitionKind::Assignment(assignment)
                if matches!(assignment.target(&parsed), Expr::Name(_)) =>
            {
                Some(assignment.value(&parsed))
            }
            DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&parsed),
            _ => None,
        };
        // a name bound to what a call returns is a value of its own, which the checker tells
        if let Some(value @ (Expr::Name(_) | Expr::Attribute(_))) = value {
            return called(db, &SemanticModel::new(db, file), value, depth + 1);
        }
    }
    let definitions: Vec<ResolvedDefinition<'_>> =
        expression_definitions(model, func.into(), ImportAliasResolution::ResolveAliases)
            .unwrap_or_default();
    let mut names = definitions.iter().map(|resolved| {
        declaration(db, resolved).and_then(|declaration| declaration.qualified_name)
    });
    let function = names
        .next()
        .flatten()
        .filter(|first| names.all(|other| other.as_ref() == Some(first)));
    Called {
        function,
        bound: match func {
            Expr::Attribute(attribute) => Some((
                site_of(db, model, &attribute.value, 0),
                attribute.attr.id.clone(),
            )),
            _ => None,
        },
        declared: !definitions.is_empty()
            && definitions.iter().all(|definition| {
                matches!(
                    definition,
                    ResolvedDefinition::Definition(definition)
                        if matches!(
                            definition.kind(db),
                            DefinitionKind::Function(_) | DefinitionKind::Class(_)
                        )
                )
            }),
    }
}
