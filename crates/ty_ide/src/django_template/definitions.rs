//! what a tag library registers, read for what django's compiler does with it
//!
//! the registrations [`super::project`] collects are for suggestions: a name too
//! few costs a completion. saying that django refuses a template takes the
//! opposite, everything a library registers and how each of them reads the
//! template, or the knowledge that the library could not be read. so a library is
//! read here through every use it makes of its `Library()`: a registration
//! written as a decorator on a function, or as a call that names what it
//! registers, is read, and any other use of the object makes the whole library
//! unknown

use compact_str::{CompactString, ToCompactString};
use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, Stmt};
use ty_project::Db;

use super::project::{defined_as, module_name};

/// the class a tag library is an instance of
const LIBRARY: (&str, &str) = ("django.template.library", "Library");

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
    fn of(function: &ast::StmtFunctionDef, method: Method, context: bool) -> Option<Self> {
        let parameters = &function.parameters;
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

/// everything one library registers
///
/// a name is `None` where what it is registered as can't be told: registered
/// more than once, registered only under a condition, or a filter wrapped by a
/// decorator that isn't django's own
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

/// everything the library `file` registers, or `None` where it can't all be read
#[salsa::tracked(returns(as_ref), heap_size=ruff_memory_usage::heap_size)]
pub(super) fn definitions(db: &dyn Db, file: File) -> Option<Definitions> {
    let module = module_name(db, file)?;
    let parsed = parsed_module(db, db.program_file(file).python_file(db)).load(db);

    let mut libraries = parsed.suite().iter().filter_map(|statement| {
        let Stmt::Assign(assign) = statement else {
            return None;
        };
        let ([Expr::Name(target)], Expr::Call(call)) = (&*assign.targets, &*assign.value) else {
            return None;
        };
        let (defining, name) = defined_as(db, file, &call.func)?;
        ((defining.as_str(), name.as_str()) == LIBRARY).then_some((target.id.as_str(), assign))
    });
    // a module with two libraries registers into one that its name doesn't say
    let (library, assignment) = libraries.next()?;
    if libraries.next().is_some() {
        return None;
    }

    let mut reader = Reader {
        db,
        file,
        library,
        assignment,
        conditional: 0,
        unread: false,
        tags: Vec::new(),
        filters: Vec::new(),
    };
    reader.visit_body(parsed.suite());
    if reader.unread {
        return None;
    }

    Some(Definitions {
        module,
        tags: settled(reader.tags),
        filters: settled(reader.filters),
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

/// one entry per name, known only where the name is registered once and always
fn settled<T>(found: Vec<(CompactString, Option<T>)>) -> Box<[(CompactString, Option<T>)]> {
    let mut settled: Vec<(CompactString, Option<T>)> = Vec::new();
    for (name, form) in found {
        match settled.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, existing)) => *existing = None,
            None => settled.push((name, form)),
        }
    }
    settled.into_boxed_slice()
}

struct Reader<'a> {
    db: &'a dyn Db,
    file: File,
    /// the name the module binds its `Library()` to
    library: &'a str,
    assignment: &'a ast::StmtAssign,
    /// how many statements that may not run, or not once, the one being read is inside
    conditional: usize,
    /// whether the library was used in a way that isn't a registration read here
    unread: bool,
    tags: Vec<(CompactString, Option<Tag>)>,
    filters: Vec<(CompactString, Option<Takes>)>,
}

/// which of `Library`'s methods a registration goes through
#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Filter,
    Tag,
    SimpleTag,
    InclusionTag,
    SimpleBlockTag,
}

impl Method {
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "filter" => Self::Filter,
            "tag" => Self::Tag,
            "simple_tag" => Self::SimpleTag,
            "inclusion_tag" => Self::InclusionTag,
            "simple_block_tag" => Self::SimpleBlockTag,
            _ => return None,
        })
    }

    /// how many positional arguments the method takes before the function, and
    /// whether the first of them is the name registered
    fn positional(self) -> (usize, bool) {
        match self {
            Self::Filter | Self::Tag => (1, true),
            Self::InclusionTag => (1, false),
            Self::SimpleTag | Self::SimpleBlockTag => (0, false),
        }
    }

    /// the keyword arguments that say nothing about the name or the function
    fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Filter => &["is_safe", "needs_autoescape", "expects_localtime"],
            Self::Tag => &[],
            Self::SimpleTag | Self::SimpleBlockTag => &[],
            Self::InclusionTag => &["filename"],
        }
    }
}

/// a call of one of the library's methods, as far as its arguments say
struct Registration {
    method: Method,
    /// the name the arguments give, where they give one
    name: Option<CompactString>,
    /// `end_name=`, for a `simple_block_tag`
    end: Option<CompactString>,
    /// `takes_context=`, `None` where it isn't written as `True`, `False` or `None`
    context: Option<bool>,
}

impl<'a> Reader<'a> {
    /// the method of the library `expr` names, as `register.filter` does
    fn method(&self, expr: &Expr) -> Option<Method> {
        let Expr::Attribute(attribute) = expr else {
            return None;
        };
        let Expr::Name(object) = &*attribute.value else {
            return None;
        };
        (object.id.as_str() == self.library)
            .then(|| Method::of(attribute.attr.as_str()))
            .flatten()
    }

    /// the registration `expr` writes: `register.filter` or `register.filter(...)`
    ///
    /// `function` says how many positional arguments name a function rather than
    /// what the decorator form takes. `None` where the arguments aren't written
    /// out, which leaves what is registered unknown
    fn registration(&self, expr: &Expr, function: usize) -> Option<Registration> {
        let Expr::Call(call) = expr else {
            return Some(Registration {
                method: self.method(expr)?,
                name: None,
                end: None,
                context: Some(false),
            });
        };
        let method = self.method(&call.func)?;
        let (positional, names) = method.positional();

        if call.arguments.args.len() != positional + function
            && !(function == 0 && call.arguments.args.is_empty())
        {
            return None;
        }

        let mut name = None;
        let mut end = None;
        let mut context = Some(false);
        if names && let Some(first) = call.arguments.args.first() {
            name = Some(string(first)?);
        }
        for keyword in &call.arguments.keywords {
            match keyword.arg.as_ref()?.as_str() {
                "name" if name.is_none() => name = Some(string(&keyword.value)?),
                "end_name" if method == Method::SimpleBlockTag => {
                    end = Some(string(&keyword.value)?);
                }
                "takes_context"
                    if matches!(
                        method,
                        Method::SimpleTag | Method::InclusionTag | Method::SimpleBlockTag
                    ) =>
                {
                    context = match &keyword.value {
                        Expr::BooleanLiteral(literal) => Some(literal.value),
                        Expr::NoneLiteral(_) => Some(false),
                        _ => None,
                    };
                }
                flag if method.flags().contains(&flag) => {}
                _ => return None,
            }
        }

        Some(Registration {
            method,
            name,
            end,
            context,
        })
    }

    /// `function` is the function the registration is handed, where it is one
    /// whose parameters are what django reads
    fn register(
        &mut self,
        registration: Registration,
        name: &str,
        takes: Option<Takes>,
        function: Option<&ast::StmtFunctionDef>,
    ) {
        let certain = self.conditional == 0;
        let name = registration
            .name
            .unwrap_or_else(|| name.to_compact_string());

        let tag = match registration.method {
            Method::Filter => {
                self.filters.push((name, takes.filter(|_| certain)));
                return;
            }
            Method::Tag => Some(Tag::Compiled),
            method => {
                // `Err` where the registration raises when the library is imported,
                // its function lacking the `context` or the `content` django hands it
                let parameters = match (registration.context, function) {
                    (Some(context), Some(function)) => Parameters::of(function, method, context)
                        .map(Some)
                        .ok_or(()),
                    _ => Ok(None),
                };
                parameters.ok().map(|parameters| match method {
                    Method::SimpleBlockTag => Tag::Block {
                        end: registration
                            .end
                            .unwrap_or_else(|| compact_str::format_compact!("end{name}")),
                        parameters,
                    },
                    _ => Tag::Simple {
                        assigns: method == Method::SimpleTag,
                        parameters,
                    },
                })
            }
        };
        self.tags.push((name, tag.filter(|_| certain)));
    }

    /// read the decorators of a function, each a registration or a wrapper
    fn function(&mut self, function: &'a ast::StmtFunctionDef) {
        let mut registrations = Vec::new();
        let mut transparent = true;

        // innermost first, the order python applies them in
        for decorator in function.decorator_list.iter().rev() {
            let registers = match &decorator.expression {
                Expr::Call(call) => self.method(&call.func),
                expr => self.method(expr),
            };
            if registers.is_none() {
                transparent &= defined_as(self.db, self.file, &decorator.expression)
                    .is_some_and(|(module, name)| (module.as_str(), name.as_str()) == STRINGFILTER);
                self.visit_decorator(decorator);
                continue;
            }
            match self.registration(&decorator.expression, 0) {
                // a registration that isn't given a name takes the `__name__` of what
                // it is handed, which a wrapper below it may have changed
                Some(registration) if registration.name.is_some() || transparent => {
                    registrations.push(registration);
                }
                _ => self.unread = true,
            }
        }

        let parameters = &function.parameters;
        let positional = || parameters.posonlyargs.iter().chain(&parameters.args);
        let most = positional().count();
        let takes = transparent.then(|| Takes {
            fewest: most
                - positional()
                    .filter(|parameter| parameter.default.is_some())
                    .count(),
            most,
        });

        // a function registered under two names carries only the last of them as
        // its `_filter_name`, which `{% filter %}` reads
        let takes = takes.filter(|_| registrations.len() == 1);
        for registration in registrations {
            self.register(
                registration,
                function.name.as_str(),
                takes,
                transparent.then_some(function),
            );
        }
    }
}

impl<'a> Visitor<'a> for Reader<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Assign(assign) if std::ptr::eq(assign, self.assignment) => {}
            Stmt::FunctionDef(function) => {
                self.function(function);
                self.visit_parameters(&function.parameters);
                if let Some(returns) = &function.returns {
                    self.visit_expr(returns);
                }
                // a body runs when the function is called, if it ever is
                self.conditional += 1;
                self.visit_body(&function.body);
                self.conditional -= 1;
            }
            // `register.filter("name", function)`, written as a statement
            Stmt::Expr(statement)
                if let Expr::Call(call) = &*statement.value
                    && self.method(&call.func).is_some() =>
            {
                match self.registration(&statement.value, 1) {
                    Some(registration)
                        if matches!(registration.method, Method::Filter | Method::Tag)
                            && registration.name.is_some()
                            && !call.arguments.args.is_empty() =>
                    {
                        self.register(registration, "", None, None);
                        for argument in call.arguments.args.iter().skip(1) {
                            self.visit_expr(argument);
                        }
                    }
                    _ => self.unread = true,
                }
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
        if let Expr::Name(name) = expr
            && name.id.as_str() == self.library
        {
            self.unread = true;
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
