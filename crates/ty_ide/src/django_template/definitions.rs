//! what a tag library registers, read for what django's compiler does with it
//!
//! a library is the `Library()` django's `import_library` takes from the module's
//! `register` once the module has run. it is read here through every use the
//! module makes of it: a registration written as a decorator on a function, or as
//! a call of one of `Library`'s methods in any of the forms its signature takes,
//! is read, and any other use of the object leaves the library unread. what is read serves two
//! readers. the project registry ([`super::project`]) takes every name found, for
//! suggestions, where a name too few costs a completion. saying that django
//! refuses a template ([`super::compile`]) takes the opposite, everything a
//! library registers and how each of them reads the template, so it takes a
//! library only where nothing in it was left unread

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_project::Db;
use ty_python_core::definition::Definition;
use ty_python_core::{DefinitionState, global_scope, place_table, use_def_map};

use super::project::{defined_as, definitions_of, docstring_summary, module_name};

/// the class a tag library is an instance of
const LIBRARY: (&str, &str) = ("django.template.library", "Library");

/// the module attribute django's `import_library` takes a library from
const REGISTER: &str = "register";

/// django's decorator that turns a filter's value into a string, which keeps the
/// function it wraps reachable through `__wrapped__`
const STRINGFILTER: (&str, &str) = ("django.template.defaultfilters", "stringfilter");

/// the node `{% templatetag %}` compiles to, and the attribute of it that maps
/// each word the tag takes to what it renders
const TEMPLATETAG_NODE: &str = "TemplateTagNode";
const TEMPLATETAG_MAPPING: &str = "mapping";

/// how a tag reads the template it is written in
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum Tag {
    /// a compile function of the library's own (`@register.tag`), which reads
    /// whatever it likes of what follows
    Compiled,
    /// `simple_tag` or `inclusion_tag`: the tag's own token and nothing else
    Simple {
        /// whether `as name` may end the tag, which a `simple_tag` takes and an
        /// `inclusion_tag` doesn't
        assigns: bool,
        /// `None` where they aren't read: the function is wrapped by a decorator
        /// other than django's `stringfilter`, or `takes_context` isn't a literal
        parameters: Option<Parameters>,
    },
    /// `simple_block_tag`: everything up to the tag that ends it
    Block {
        end: CompactString,
        /// as a `simple_tag`'s
        parameters: Option<Parameters>,
    },
}

/// what `parse_bits` checks the arguments of a `simple_tag`, an `inclusion_tag`
/// or a `simple_block_tag` against: `getfullargspec` of the function, less the
/// `context` and the `content` django hands it itself
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Parameters {
    pub(super) positional: Box<[CompactString]>,
    /// how many positional parameters have a default, `context` and `content`
    /// counted
    pub(super) defaults: usize,
    pub(super) varargs: bool,
    pub(super) keyword_only: Box<[CompactString]>,
    /// the keyword-only parameters without a default
    pub(super) required: Box<[CompactString]>,
    pub(super) varkw: bool,
}

impl Parameters {
    /// the parameters of `function` registered by `method`, or `None` where
    /// the registration raises when the library is imported
    fn of(parameters: &ast::Parameters, method: Method, context: bool) -> Option<Self> {
        let all = || parameters.posonlyargs.iter().chain(&parameters.args);
        let mut positional: Vec<&str> = all().map(|parameter| parameter.name().as_str()).collect();

        let mut take = |index: usize, name: &str| {
            (positional.get(index) == Some(&name)).then(|| positional.remove(index))
        };
        match (method, context) {
            (Method::SimpleBlockTag, true) => {
                take(1, "content")?;
                take(0, "context")?;
            }
            (Method::SimpleBlockTag, false) => {
                take(0, "content")?;
            }
            (_, true) => {
                take(0, "context")?;
            }
            (_, false) => {}
        }

        let keyword_only = || parameters.kwonlyargs.iter();
        Some(Self {
            positional: positional.into_iter().map(CompactString::from).collect(),
            defaults: all()
                .filter(|parameter| parameter.default.is_some())
                .count(),
            varargs: parameters.vararg.is_some(),
            keyword_only: keyword_only()
                .map(|parameter| parameter.name().to_compact_string())
                .collect(),
            required: keyword_only()
                .filter(|parameter| parameter.default.is_none())
                .map(|parameter| parameter.name().to_compact_string())
                .collect(),
            varkw: parameters.kwarg.is_some(),
        })
    }
}

/// how many arguments a filter's function takes, the value it filters included
///
/// this is what `FilterExpression.args_check` reads off the function: its
/// positional parameters, and how many of them have a default
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Takes {
    pub(super) fewest: usize,
    pub(super) most: usize,
}

impl Takes {
    fn of(parameters: &ast::Parameters) -> Self {
        let positional = || parameters.posonlyargs.iter().chain(&parameters.args);
        let most = positional().count();
        Self {
            fewest: most
                - positional()
                    .filter(|parameter| parameter.default.is_some())
                    .count(),
            most,
        }
    }
}

/// everything one library registers
///
/// a name is `None` where what it is registered as can't be told: a name registered
/// only under a condition, or a filter wrapped by a decorator that isn't django's
/// own. a name registered more than once is what the last registration of it
/// registers
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Definitions {
    /// the dotted name of the library's module
    pub(super) module: CompactString,
    tags: Box<[(CompactString, Option<Tag>)]>,
    filters: Box<[(CompactString, Option<Takes>)]>,
}

impl Definitions {
    pub(super) fn tags(&self) -> &[(CompactString, Option<Tag>)] {
        &self.tags
    }

    pub(super) fn filters(&self) -> &[(CompactString, Option<Takes>)] {
        &self.filters
    }

    pub(super) fn tag(&self, name: &str) -> Option<&Option<Tag>> {
        self.tags
            .iter()
            .find_map(|(tag, form)| (tag == name).then_some(form))
    }

    pub(super) fn filter(&self, name: &str) -> Option<&Option<Takes>> {
        self.filters
            .iter()
            .find_map(|(filter, takes)| (filter == name).then_some(takes))
    }
}

/// whether a registration is of a filter or a tag
#[derive(Debug, Clone, Copy, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum Kind {
    Filter,
    /// `block` for a `simple_block_tag`, which reads up to the tag ending it
    Tag {
        block: bool,
    },
}

/// one registration a library makes
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Registered {
    pub(super) name: CompactString,
    pub(super) kind: Kind,
    /// how a tag reads the template, `None` where that can't be told
    tag: Option<Tag>,
    /// what a filter takes, `None` where that can't be told
    takes: Option<Takes>,
    /// whether the registration is made once and where it is written: at the top of the module,
    /// outside every statement that may not run it and every body that runs later
    certain: bool,
    /// in the library's module, the name of the function registered where the
    /// module defines it, or else the expression handing it over
    pub(super) range: TextRange,
    /// the first paragraph of the registered function's docstring
    pub(super) documentation: Option<Box<str>>,
}

/// what reading a library came to
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Reading {
    /// the dotted name of the library's module
    module: CompactString,
    /// each registration found, in the order the module makes them
    pub(super) registered: Box<[Registered]>,
    /// whether the library is used in a way that isn't a registration read here,
    /// which may register anything
    pub(super) unread: bool,
}

/// what the library `file` registers, as far as it can be read, or `None` where
/// what the module's `register` is once the module has run isn't one `Library()`
/// a top-level assignment makes
#[salsa::tracked(returns(as_ref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn reading(db: &dyn Db, file: File) -> Option<Reading> {
    let module = module_name(db, file)?;
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);

    let global = global_scope(db, program_file);
    let table = place_table(db, global);
    let use_def = use_def_map(db, global);
    let suite = parsed.suite();
    // the statement at the top of the module that `definition` binds a name in, as
    // `name = value`, with its index
    let assignment = |definition: Definition| {
        let target = definition.focus_range(db, &parsed).range();
        suite.iter().enumerate().find_map(|(index, statement)| {
            let Stmt::Assign(assign) = statement else {
                return None;
            };
            let [Expr::Name(name)] = &*assign.targets else {
                return None;
            };
            (name.range() == target).then_some((index, assign))
        })
    };

    // the only binding of `name` anywhere in the module
    let sole_binding = |name: &str| {
        let symbol = table.symbol_id(name)?;
        let mut bindings = use_def
            .reachable_symbol_bindings(symbol)
            .filter_map(|binding| match binding.binding {
                DefinitionState::Defined(definition) => Some(definition),
                DefinitionState::Undefined | DefinitionState::Deleted => None,
            });
        match (bindings.next(), bindings.next()) {
            (Some(definition), None) => Some(definition),
            _ => None,
        }
    };

    let symbol = table.symbol_id(REGISTER)?;
    let DefinitionState::Defined(definition) = use_def
        .end_of_scope_symbol_bindings(symbol)
        .as_single()?
        .binding
    else {
        return None;
    };
    let (mut index, mut made) = assignment(definition)?;
    // `register = lib`: the library is the one the name is bound to before, where that is
    // the only binding of the name in the module, and so is `register`'s
    if made.value.is_name_expr() {
        sole_binding(REGISTER)?;
    }
    while let Expr::Name(name) = &*made.value {
        let (earlier, assign) = assignment(sole_binding(name.id.as_str())?)?;
        if earlier >= index {
            return None;
        }
        (index, made) = (earlier, assign);
    }
    let Expr::Call(call) = &*made.value else {
        return None;
    };
    let (defining, name) = defined_as(db, file, &call.func)?;
    if (defining.as_str(), name.as_str()) != LIBRARY {
        return None;
    }

    // the names the library is bound to: the one it is made as, and each a statement at the
    // top of the module binds to one of them, as `lib = register`, where that is the only
    // binding of the name in the module
    let mut aliases: Vec<TextRange> = Vec::new();
    let mut names: Vec<Name> = made
        .targets
        .iter()
        .filter_map(|target| Some(target.as_name_expr()?.id.clone()))
        .collect();
    for (offset, statement) in suite[index + 1..].iter().enumerate() {
        if let Stmt::Assign(assign) = statement
            && let ([Expr::Name(target)], Expr::Name(value)) = (&*assign.targets, &*assign.value)
            && names.contains(&value.id)
            && sole_binding(target.id.as_str())
                .and_then(assignment)
                .is_some_and(|(bound, _)| bound == index + 1 + offset)
        {
            aliases.push(assign.range());
            names.push(target.id.clone());
        }
    }
    if !names.iter().any(|name| name.as_str() == REGISTER) {
        return None;
    }

    let mut reader = Reader {
        db,
        file,
        names: &names,
        aliases: &aliases,
        active: 1,
        deferred: 0,
        conditional: 0,
        unread: false,
        registered: Vec::new(),
    };
    // what runs before the library is made uses an object django never takes, but the body of
    // a function or lambda defined there runs when it is called, if it ever is, and that may be
    // once the library is made
    let mut earlier = Deferred::default();
    earlier.visit_body(&suite[..index]);
    reader.deferred += 1;
    reader.conditional += 1;
    for body in earlier.bodies {
        match body {
            Body::Function(body) => reader.visit_body(body),
            Body::Lambda(body) => reader.visit_expr(body),
        }
    }
    reader.deferred -= 1;
    reader.conditional -= 1;
    reader.visit_body(&suite[index + 1..]);

    Some(Reading {
        module,
        registered: reader.registered.into_boxed_slice(),
        unread: reader.unread,
    })
}

/// the outermost bodies of functions and lambdas, code that may run later than where it is
/// written
#[derive(Default)]
struct Deferred<'a> {
    bodies: Vec<Body<'a>>,
}

enum Body<'a> {
    Function(&'a [Stmt]),
    Lambda(&'a Expr),
}

impl<'a> Visitor<'a> for Deferred<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.visit_decorator(decorator);
                }
                if let Some(type_params) = &function.type_params {
                    self.visit_type_params(type_params);
                }
                self.visit_parameters(&function.parameters);
                if let Some(returns) = &function.returns {
                    self.visit_expr(returns);
                }
                self.bodies.push(Body::Function(&function.body));
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    self.visit_parameters(parameters);
                }
                self.bodies.push(Body::Lambda(&lambda.body));
            }
            _ => walk_expr(self, expr),
        }
    }
}

/// everything the library `file` registers, or `None` where it can't all be read
#[salsa::tracked(returns(as_ref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn definitions(db: &dyn Db, file: File) -> Option<Definitions> {
    let reading = reading(db, file)?;
    if reading.unread {
        return None;
    }
    let (filters, tags): (Vec<&Registered>, Vec<&Registered>) = reading
        .registered
        .iter()
        .partition(|registered| registered.kind == Kind::Filter);

    Some(Definitions {
        module: reading.module.clone(),
        tags: last_registered(&tags, |registered| registered.tag.clone()),
        filters: last_registered(&filters, |registered| registered.takes),
    })
}

/// the words `{% templatetag %}` takes: the keys of `TemplateTagNode.mapping` in
/// django's `defaulttags`, or `None` where they aren't written out there
#[salsa::tracked(returns(as_deref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn templatetag_words(db: &dyn Db, defaulttags: File) -> Option<Box<[CompactString]>> {
    let parsed = parsed_module(db, db.program_file(defaulttags).python_file(db)).load(db);

    let class = parsed
        .suite()
        .iter()
        .find_map(|statement| match statement {
            Stmt::ClassDef(class) if class.name.as_str() == TEMPLATETAG_NODE => Some(class),
            _ => None,
        })?;
    let mapping = class.body.iter().find_map(|statement| match statement {
        Stmt::Assign(assign)
            if matches!(&*assign.targets, [Expr::Name(name)] if name.id.as_str() == TEMPLATETAG_MAPPING) =>
        {
            Some(&*assign.value)
        }
        _ => None,
    })?;
    let Expr::Dict(mapping) = mapping else {
        return None;
    };

    mapping
        .items
        .iter()
        .map(|item| item.key.as_ref().and_then(string))
        .collect()
}

/// one entry per name: what the last registration of it registers, as `Library.tags` and
/// `Library.filters` are dicts each registration sets the name in, known only where every
/// registration of the name is certain, so that the last one written is the last one made
fn last_registered<T>(
    registrations: &[&Registered],
    form: impl Fn(&Registered) -> Option<T>,
) -> Box<[(CompactString, Option<T>)]> {
    let mut settled: Vec<(CompactString, Option<T>)> = Vec::new();
    let mut uncertain: Vec<&str> = Vec::new();
    for registered in registrations {
        if !registered.certain {
            uncertain.push(&registered.name);
        }
        match settled
            .iter_mut()
            .find(|(existing, _)| *existing == registered.name)
        {
            Some((_, existing)) => *existing = form(registered),
            None => settled.push((registered.name.clone(), form(registered))),
        }
    }
    for (name, form) in &mut settled {
        if uncertain.contains(&name.as_str()) {
            *form = None;
        }
    }
    settled.into_boxed_slice()
}

struct Reader<'a> {
    db: &'a dyn Db,
    file: File,
    /// the names the library is bound to
    names: &'a [Name],
    /// the statements at the top of the module that bind one of `names` to another
    aliases: &'a [TextRange],
    /// how many of `names` are bound where the statement being read runs, at the top of
    /// the module: a name an alias binds is unbound until the alias runs
    active: usize,
    /// how many function or lambda bodies the node being read is inside, which run once
    /// every name is bound, if they ever do
    deferred: usize,
    /// how many statements that may not run, or not once, the one being read is inside
    conditional: usize,
    /// whether the library was used in a way that isn't a registration read here
    unread: bool,
    registered: Vec<Registered>,
}

/// which of `Library`'s methods a registration goes through
#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Filter,
    FilterFunction,
    Tag,
    TagFunction,
    SimpleTag,
    InclusionTag,
    SimpleBlockTag,
}

impl Method {
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "filter" => Self::Filter,
            "filter_function" => Self::FilterFunction,
            "tag" => Self::Tag,
            "tag_function" => Self::TagFunction,
            "simple_tag" => Self::SimpleTag,
            "inclusion_tag" => Self::InclusionTag,
            "simple_block_tag" => Self::SimpleBlockTag,
            _ => return None,
        })
    }

    /// the parameters the method's signature names after `self`, in order
    fn parameters(self) -> &'static [&'static str] {
        match self {
            Self::Filter => &["name", "filter_func"],
            Self::Tag => &["name", "compile_function"],
            Self::FilterFunction | Self::TagFunction => &["func"],
            Self::SimpleTag => &["func", "takes_context", "name"],
            Self::SimpleBlockTag => &["func", "takes_context", "name", "end_name"],
            Self::InclusionTag => &["filename", "func", "takes_context", "name"],
        }
    }

    /// the keyword arguments its `**flags` takes, which say nothing about the
    /// name or the function
    fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Filter | Self::FilterFunction => {
                &["is_safe", "needs_autoescape", "expects_localtime"]
            }
            _ => &[],
        }
    }

    fn kind(self) -> Kind {
        match self {
            Self::Filter | Self::FilterFunction => Kind::Filter,
            Self::SimpleBlockTag => Kind::Tag { block: true },
            Self::Tag | Self::TagFunction | Self::SimpleTag | Self::InclusionTag => {
                Kind::Tag { block: false }
            }
        }
    }
}

/// the registration a use of one of the library's methods makes once it is
/// handed a function
struct Pending {
    method: Method,
    /// the name the arguments give, `None` where it is the function's `__name__`
    name: Option<CompactString>,
    /// `end_name=`, for a `simple_block_tag`
    end: Option<CompactString>,
    /// `takes_context=`, `None` where it isn't written as `True`, `False` or `None`
    context: Option<bool>,
}

/// what a use of one of the library's methods does, as `Library` reads its arguments
enum Use<'e> {
    /// it returns a decorator registering what it is handed
    Decorator(Pending),
    /// it registers the function `Expr` evaluates to
    Registers(Pending, &'e Expr),
    /// what it does isn't read: it may register anything, or raise
    Unread,
}

/// a function a registration is handed
struct Handed {
    /// its `__name__`, `None` where a decorator may have changed it
    name: Option<CompactString>,
    /// its parameters, `None` where they aren't what django reads: it is wrapped
    /// by a decorator other than django's `stringfilter`
    parameters: Option<ast::Parameters>,
    /// in the library's module, its name where the module defines it, or else
    /// the expression handing it over
    range: TextRange,
    documentation: Option<Box<str>>,
}

impl Handed {
    /// whether `callable()` certainly holds for it
    fn is_callable(&self) -> bool {
        self.name.is_some()
    }
}

/// the arguments of `call` bound to `method`'s parameters, in the order
/// [`Method::parameters`] names them, or `None` where they can't be bound: a
/// starred argument, one too many, or a keyword the method doesn't take
fn bind(method: Method, call: &ast::ExprCall) -> Option<Vec<Option<&Expr>>> {
    let parameters = method.parameters();
    let mut bound: Vec<Option<&Expr>> = vec![None; parameters.len()];
    if call.arguments.args.len() > parameters.len() {
        return None;
    }
    for (slot, argument) in bound.iter_mut().zip(&call.arguments.args) {
        if argument.is_starred_expr() {
            return None;
        }
        *slot = Some(argument);
    }
    for keyword in &call.arguments.keywords {
        let name = keyword.arg.as_ref()?.as_str();
        if let Some(index) = parameters.iter().position(|parameter| *parameter == name) {
            if bound[index].is_some() {
                return None;
            }
            bound[index] = Some(&keyword.value);
        } else if !method.flags().contains(&name) {
            return None;
        }
    }
    Some(bound)
}

impl<'a> Reader<'a> {
    /// the names bound to the library where the node being read runs
    fn bound(&self) -> &'a [Name] {
        if self.deferred > 0 {
            self.names
        } else {
            &self.names[..self.active]
        }
    }

    /// the method of the library `expr` names, as `register.filter` does
    fn library_method(&self, expr: &Expr) -> Option<Method> {
        let Expr::Attribute(attribute) = expr else {
            return None;
        };
        let Expr::Name(object) = &*attribute.value else {
            return None;
        };
        self.bound()
            .contains(&object.id)
            .then(|| Method::of(attribute.attr.as_str()))
            .flatten()
    }

    /// whether `expr` uses one of the library's methods, as a decorator or a call
    fn registers_with(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Call(call) => self.library_method(&call.func).is_some(),
            expr => self.library_method(expr).is_some(),
        }
    }

    /// what `expr`, `register.filter` or a call of it, does: `Library`'s methods
    /// tell a decorator use from a registration by which of their arguments are
    /// given, and by whether the first of them is callable
    fn use_of<'e>(&self, expr: &'e Expr) -> Use<'e> {
        let Expr::Call(call) = expr else {
            // `@register.filter`: the method is handed the function itself, which
            // `inclusion_tag` takes for its template's name
            return match self.library_method(expr) {
                Some(Method::InclusionTag) | None => Use::Unread,
                Some(method) => Use::Decorator(Pending {
                    method,
                    name: None,
                    end: None,
                    context: Some(false),
                }),
            };
        };
        let Some(method) = self.library_method(&call.func) else {
            return Use::Unread;
        };
        let Some(bound) = bind(method, call) else {
            return Use::Unread;
        };
        let argument = |parameter: &str| {
            method
                .parameters()
                .iter()
                .position(|known| *known == parameter)
                .and_then(|index| bound[index])
        };
        let callable = |expr: &Expr| self.handed(expr).is_some_and(|handed| handed.is_callable());
        let mut pending = Pending {
            method,
            name: None,
            end: None,
            context: Some(false),
        };

        match method {
            Method::Filter | Method::Tag => {
                let function = argument(if method == Method::Filter {
                    "filter_func"
                } else {
                    "compile_function"
                });
                match (argument("name"), function) {
                    (None, None) => Use::Decorator(pending),
                    (Some(name), None) => {
                        if let Some(name) = self.name(name) {
                            pending.name = Some(name);
                            Use::Decorator(pending)
                        } else if callable(name) {
                            Use::Registers(pending, name)
                        } else {
                            Use::Unread
                        }
                    }
                    (Some(name), Some(function)) => match self.name(name) {
                        Some(name) => {
                            pending.name = Some(name);
                            Use::Registers(pending, function)
                        }
                        None => Use::Unread,
                    },
                    // `ValueError`
                    (None, Some(_)) => Use::Unread,
                }
            }
            Method::FilterFunction | Method::TagFunction => match argument("func") {
                Some(function) => Use::Registers(pending, function),
                None => Use::Unread,
            },
            Method::SimpleTag | Method::SimpleBlockTag | Method::InclusionTag => {
                if method == Method::InclusionTag && argument("filename").is_none() {
                    return Use::Unread;
                }
                // `name or func.__name__`
                match argument("name") {
                    None | Some(Expr::NoneLiteral(_)) => {}
                    Some(name) => match self.name(name) {
                        Some(name) => pending.name = Some(name).filter(|name| !name.is_empty()),
                        None => return Use::Unread,
                    },
                }
                if let Some(context) = argument("takes_context") {
                    pending.context = match context {
                        Expr::BooleanLiteral(literal) => Some(literal.value),
                        Expr::NoneLiteral(_) => Some(false),
                        _ => None,
                    };
                }
                match argument("end_name") {
                    None | Some(Expr::NoneLiteral(_)) => {}
                    Some(end) => match string(end) {
                        Some(end) => pending.end = Some(end),
                        None => return Use::Unread,
                    },
                }
                match argument("func") {
                    // `inclusion_tag` returns its decorator whatever `func` is
                    _ if method == Method::InclusionTag => Use::Decorator(pending),
                    None | Some(Expr::NoneLiteral(_)) => Use::Decorator(pending),
                    Some(function) if callable(function) => Use::Registers(pending, function),
                    // `ValueError` where it isn't callable
                    Some(_) => Use::Unread,
                }
            }
        }
    }

    /// the string `expr` evaluates to, where it is a literal or the `__name__` of
    /// a function whose name is known
    fn name(&self, expr: &Expr) -> Option<CompactString> {
        match expr {
            Expr::Attribute(attribute) if attribute.attr.as_str() == "__name__" => {
                self.handed(&attribute.value)?.name
            }
            expr => string(expr),
        }
    }

    /// the function `expr` evaluates to, where it is a lambda or names a
    /// function whose definition can be found
    fn handed(&self, expr: &Expr) -> Option<Handed> {
        match expr {
            Expr::Lambda(lambda) => Some(Handed {
                name: Some(CompactString::const_new("<lambda>")),
                parameters: Some(lambda.parameters.as_deref().cloned().unwrap_or_default()),
                range: lambda.range(),
                documentation: None,
            }),
            Expr::Name(_) | Expr::Attribute(_) => {
                let [resolved] = &definitions_of(self.db, self.file, expr)[..] else {
                    return None;
                };
                let definition = resolved.definition()?;
                let defining = definition.file(self.db);
                let parsed =
                    parsed_module(self.db, self.db.program_file(defining).python_file(self.db))
                        .load(self.db);
                let function = definition.kind(self.db).as_function()?.node(&parsed);
                // django's `stringfilter` keeps the name and reaches the function
                // through `__wrapped__`, and each of `Library`'s methods hands back
                // the function it registers
                let transparent = function.decorator_list.iter().all(|decorator| {
                    (defining == self.file && self.registers_with(&decorator.expression))
                        || defined_as(self.db, defining, &decorator.expression).is_some_and(
                            |(module, name)| (module.as_str(), name.as_str()) == STRINGFILTER,
                        )
                });
                Some(Handed {
                    name: transparent.then(|| function.name.id.to_compact_string()),
                    parameters: transparent.then(|| (*function.parameters).clone()),
                    range: if defining == self.file {
                        function.name.range()
                    } else {
                        expr.range()
                    },
                    documentation: docstring_summary(&function.body),
                })
            }
            _ => None,
        }
    }

    /// record what `pending` registers once handed `handed`, where `takes` says
    /// whether a filter's arguments are read off the function's parameters
    fn register(
        &mut self,
        pending: Pending,
        handed: Option<&Handed>,
        range: TextRange,
        takes: bool,
    ) {
        let certain = self.conditional == 0;
        let Some(name) = pending
            .name
            .or_else(|| handed.and_then(|handed| handed.name.clone()))
        else {
            self.unread = true;
            return;
        };
        let parameters = handed.and_then(|handed| handed.parameters.as_ref());

        let kind = pending.method.kind();
        let (tag, takes) = match pending.method {
            Method::Filter | Method::FilterFunction => {
                (None, parameters.filter(|_| takes).map(Takes::of))
            }
            Method::Tag | Method::TagFunction => (Some(Tag::Compiled), None),
            method => {
                // `Err` where the registration raises when the library is imported,
                // its function lacking the `context` or the `content` django hands it
                let parameters = match (pending.context, parameters) {
                    (Some(context), Some(parameters)) => {
                        Parameters::of(parameters, method, context)
                            .map(Some)
                            .ok_or(())
                    }
                    _ => Ok(None),
                };
                let tag = parameters.ok().map(|parameters| match method {
                    Method::SimpleBlockTag => Tag::Block {
                        end: pending
                            .end
                            .unwrap_or_else(|| compact_str::format_compact!("end{name}")),
                        parameters,
                    },
                    _ => Tag::Simple {
                        assigns: method == Method::SimpleTag,
                        parameters,
                    },
                });
                (tag, None)
            }
        };

        self.registered.push(Registered {
            name,
            kind,
            tag: tag.filter(|_| certain),
            takes: takes.filter(|_| certain),
            certain,
            range: handed.map_or(range, |handed| handed.range),
            documentation: handed.and_then(|handed| handed.documentation.clone()),
        });
    }

    /// read the decorators of a function, each a registration or a wrapper
    fn function(&mut self, function: &'a ast::StmtFunctionDef) {
        let mut registrations = Vec::new();
        let mut transparent = true;

        // innermost first, the order python applies them in
        for decorator in function.decorator_list.iter().rev() {
            if !self.registers_with(&decorator.expression) {
                transparent &= defined_as(self.db, self.file, &decorator.expression)
                    .is_some_and(|(module, name)| (module.as_str(), name.as_str()) == STRINGFILTER);
                self.visit_decorator(decorator);
                continue;
            }
            match self.use_of(&decorator.expression) {
                // a registration that isn't given a name takes the `__name__` of what
                // it is handed, which a wrapper below it may have changed
                Use::Decorator(pending) if pending.name.is_some() || transparent => {
                    registrations.push(pending);
                }
                _ => self.unread = true,
            }
            if let Expr::Call(call) = &decorator.expression {
                self.visit_arguments(&call.arguments);
            }
        }

        let handed = Handed {
            name: transparent.then(|| function.name.id.to_compact_string()),
            parameters: transparent.then(|| (*function.parameters).clone()),
            range: function.name.range(),
            documentation: docstring_summary(&function.body),
        };
        // a function registered under two names carries only the last of them as
        // its `_filter_name`, which `{% filter %}` reads
        let takes = registrations.len() == 1;
        for pending in registrations.into_iter().rev() {
            self.register(pending, Some(&handed), function.name.range(), takes);
        }
    }

    /// read a use of one of the library's methods outside a decorator:
    /// `register.filter("name", function)`, or the decorator one returns handed a
    /// function, `register.simple_tag(name="name")(function)`
    fn call(&mut self, expr: &'a Expr) -> bool {
        let Expr::Call(call) = expr else {
            return false;
        };
        let (pending, function, arguments) = if self.library_method(&call.func).is_some() {
            let Use::Registers(pending, function) = self.use_of(expr) else {
                self.unread = true;
                return true;
            };
            (pending, function, &call.arguments)
        } else if let Expr::Call(inner) = &*call.func
            && self.library_method(&inner.func).is_some()
        {
            let Use::Decorator(pending) = self.use_of(&call.func) else {
                self.unread = true;
                return true;
            };
            let ([function], []) = (&*call.arguments.args, &*call.arguments.keywords) else {
                self.unread = true;
                return true;
            };
            if function.is_starred_expr() {
                self.unread = true;
                return true;
            }
            self.visit_arguments(&call.arguments);
            (pending, function, &inner.arguments)
        } else {
            return false;
        };

        let handed = self.handed(function);
        self.register(pending, handed.as_ref(), function.range(), true);
        self.visit_arguments(arguments);
        true
    }
}

impl<'a> Visitor<'a> for Reader<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Global(global)
                if global
                    .names
                    .iter()
                    .any(|name| self.names.contains(&name.id)) =>
            {
                self.unread = true;
            }
            Stmt::Assign(assign) if self.aliases.contains(&assign.range()) => {
                if self.deferred == 0 {
                    self.active += 1;
                }
            }
            // a decorator one of the library's methods returns and nothing keeps
            // registers nothing
            Stmt::Expr(statement)
                if let Expr::Call(call) = &*statement.value
                    && self.library_method(&call.func).is_some()
                    && matches!(self.use_of(&statement.value), Use::Decorator(_)) =>
            {
                self.visit_arguments(&call.arguments);
            }
            Stmt::FunctionDef(function) => {
                self.function(function);
                self.visit_parameters(&function.parameters);
                if let Some(returns) = &function.returns {
                    self.visit_expr(returns);
                }
                // a body runs when the function is called, if it ever is
                self.deferred += 1;
                self.conditional += 1;
                self.visit_body(&function.body);
                self.conditional -= 1;
                self.deferred -= 1;
            }
            Stmt::ClassDef(_)
            | Stmt::If(_)
            | Stmt::Try(_)
            | Stmt::With(_)
            | Stmt::For(_)
            | Stmt::While(_)
            | Stmt::Match(_) => {
                self.conditional += 1;
                walk_stmt(self, stmt);
                self.conditional -= 1;
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.call(expr) {
            return;
        }
        match expr {
            Expr::Name(name) if self.names.contains(&name.id) => self.unread = true,
            // a body runs when the lambda is called, if it ever is
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    self.visit_parameters(parameters);
                }
                self.deferred += 1;
                self.conditional += 1;
                self.visit_expr(&lambda.body);
                self.conditional -= 1;
                self.deferred -= 1;
                return;
            }
            // the operands after the first, the branches of a conditional expression and the
            // parts of a comprehension may not run, or not once
            Expr::BoolOp(operation) if let Some((first, rest)) = operation.values.split_first() => {
                self.visit_expr(first);
                self.conditional += 1;
                for value in rest {
                    self.visit_expr(value);
                }
                self.conditional -= 1;
                return;
            }
            Expr::If(conditional) => {
                self.visit_expr(&conditional.test);
                self.conditional += 1;
                self.visit_expr(&conditional.body);
                self.visit_expr(&conditional.orelse);
                self.conditional -= 1;
                return;
            }
            Expr::ListComp(_) | Expr::SetComp(_) | Expr::DictComp(_) | Expr::Generator(_) => {
                self.conditional += 1;
                walk_expr(self, expr);
                self.conditional -= 1;
                return;
            }
            _ => {}
        }
        walk_expr(self, expr);
    }
}

fn string(expr: &Expr) -> Option<CompactString> {
    match expr {
        Expr::StringLiteral(literal) => Some(literal.value.to_str().to_compact_string()),
        _ => None,
    }
}
