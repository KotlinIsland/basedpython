//! the reads of a local that a binding later in the same statement overwrites
//!
//! python evaluates an operand when it reaches it, so in `j + (j := 5)` the left operand is
//! the `j` from before the walrus. a compiled frame reads a local by naming its register, and
//! names it again only where the operation that takes the operand is made, after every
//! operand has been evaluated: the walrus has written the register by then. so a read that a
//! binding further on in the statement may overwrite is copied out of the register as it is
//! evaluated. one that nothing overwrites afterwards is left a plain read, which is every read
//! of a frame that binds no name inside an expression
//!
//! a statement's own target, as `a, b = b, a` binds it, is not one of these bindings: every
//! value of the statement is taken before the first target is written

use std::collections::{HashMap, HashSet};

use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::TextRange;

/// the reads in `body`, a frame's statements, that a binding later in the same statement
/// overwrites, by the range of the expression read
pub(crate) fn reads_rebound_later(body: &[Stmt]) -> HashSet<TextRange> {
    let mut walrus = BindsInExpressions::default();
    walrus.visit_body(body);
    let mut found = HashSet::new();
    if !walrus.found {
        return found;
    }
    let mut statements = Statements { found: &mut found };
    statements.visit_body(body);
    found
}

/// whether a frame binds a name anywhere inside an expression, which is the only way one of
/// its operands can be overwritten before it is taken
#[derive(Default)]
struct BindsInExpressions {
    found: bool,
}

impl<'a> Visitor<'a> for BindsInExpressions {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            // what a nested function or class body binds is bound in a frame of its own, and
            // what its header evaluates is bound in this one
            Stmt::FunctionDef(node) => {
                for decorator in &node.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                self.defaults(&node.parameters);
            }
            Stmt::ClassDef(node) => {
                for decorator in &node.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                if let Some(arguments) = &node.arguments {
                    self.visit_arguments(arguments);
                }
            }
            // a target a loop, a `with` or a `match` binds is written after the header's
            // operands are taken, and those can be held across it
            Stmt::For(_) | Stmt::With(_) | Stmt::Match(_) => {
                self.found = true;
            }
            _ => visitor::walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Named(_) => self.found = true,
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    self.defaults(parameters);
                }
            }
            _ => visitor::walk_expr(self, expr),
        }
    }
}

impl BindsInExpressions {
    fn defaults(&mut self, parameters: &ast::Parameters) {
        for parameter in parameters.iter_non_variadic_params() {
            if let Some(default) = &parameter.default {
                self.visit_expr(default);
            }
        }
    }
}

/// every statement of the frame, each read in the order python evaluates it
struct Statements<'f> {
    found: &'f mut HashSet<TextRange>,
}

impl Statements<'_> {
    fn unit<'a>(&mut self, read: impl FnOnce(&mut Order<'a>)) {
        let mut order = Order::default();
        read(&mut order);
        order.settle(self.found);
    }
}

impl<'a> Visitor<'a> for Statements<'_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            // what a nested function or class body reads is read in a frame of its own
            Stmt::FunctionDef(node) => self.unit(|order| {
                for decorator in &node.decorator_list {
                    order.visit_expr(&decorator.expression);
                }
                for parameter in node.parameters.iter_non_variadic_params() {
                    if let Some(default) = &parameter.default {
                        order.visit_expr(default);
                    }
                }
            }),
            Stmt::ClassDef(node) => self.unit(|order| {
                for decorator in &node.decorator_list {
                    order.visit_expr(&decorator.expression);
                }
                if let Some(arguments) = &node.arguments {
                    order.visit_arguments(arguments);
                }
            }),
            Stmt::Assign(node) => self.unit(|order| {
                order.visit_expr(&node.value);
                for target in &node.targets {
                    order.target(target, false);
                }
            }),
            Stmt::AnnAssign(node) => self.unit(|order| {
                if let Some(value) = &node.value {
                    order.visit_expr(value);
                }
                order.target(&node.target, false);
            }),
            // the target is read before the value is evaluated
            Stmt::AugAssign(node) => self.unit(|order| {
                match node.target.as_ref() {
                    Expr::Name(name) => order.read(name.id.as_str(), name.range),
                    target => order.target(target, false),
                }
                order.visit_expr(&node.value);
            }),
            Stmt::For(node) => {
                self.unit(|order| {
                    order.visit_expr(&node.iter);
                    order.target(&node.target, true);
                });
                self.visit_body(&node.body);
                self.visit_body(&node.orelse);
            }
            Stmt::With(node) => {
                self.unit(|order| {
                    for item in &node.items {
                        order.visit_expr(&item.context_expr);
                        if let Some(target) = &item.optional_vars {
                            order.target(target, true);
                        }
                    }
                });
                self.visit_body(&node.body);
            }
            Stmt::Match(node) => {
                self.unit(|order| {
                    order.visit_expr(&node.subject);
                    for case in &node.cases {
                        order.visit_pattern(&case.pattern);
                        if let Some(guard) = &case.guard {
                            order.visit_expr(guard);
                        }
                    }
                });
                for case in &node.cases {
                    self.visit_body(&case.body);
                }
            }
            Stmt::If(node) => {
                self.unit(|order| order.visit_expr(&node.test));
                self.visit_body(&node.body);
                for clause in &node.elif_else_clauses {
                    if let Some(test) = &clause.test {
                        self.unit(|order| order.visit_expr(test));
                    }
                    self.visit_body(&clause.body);
                }
            }
            Stmt::While(node) => {
                self.unit(|order| order.visit_expr(&node.test));
                self.visit_body(&node.body);
                self.visit_body(&node.orelse);
            }
            Stmt::Try(node) => {
                self.visit_body(&node.body);
                for handler in &node.handlers {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    if let Some(class) = &handler.type_ {
                        self.unit(|order| order.visit_expr(class));
                    }
                    self.visit_body(&handler.body);
                }
                self.visit_body(&node.orelse);
                self.visit_body(&node.finalbody);
            }
            Stmt::Let(node) => {
                self.unit(|order| {
                    order.visit_expr(&node.value);
                    order.visit_pattern(&node.pattern);
                });
                self.visit_body(&node.orelse);
            }
            stmt => self.unit(|order| visitor::walk_stmt(order, stmt)),
        }
    }
}

/// one statement's reads and bindings, in the order python makes them
#[derive(Default)]
struct Order<'a> {
    /// each read so far, by name, with the range of what was read
    reads: HashMap<&'a str, Vec<TextRange>>,
    found: HashSet<TextRange>,
}

impl<'a> Order<'a> {
    fn read(&mut self, name: &'a str, range: TextRange) {
        self.reads.entry(name).or_default().push(range);
    }

    /// `name` is bound here, so every read of it so far may be overwritten before it is taken
    fn bind(&mut self, name: &'a str) {
        if let Some(reads) = self.reads.get(name) {
            self.found.extend(reads.iter().copied());
        }
    }

    /// an assignment target: what it reads, then what it binds, where `binds` says a name it
    /// stands for is one. a target the statement itself writes is written after every value
    /// the statement takes, so it is not
    fn target(&mut self, target: &'a Expr, binds: bool) {
        match target {
            Expr::Name(name) => {
                if binds {
                    self.bind(name.id.as_str());
                }
            }
            Expr::Tuple(tuple) => {
                for element in &tuple.elts {
                    self.target(element, binds);
                }
            }
            Expr::List(list) => {
                for element in &list.elts {
                    self.target(element, binds);
                }
            }
            Expr::Starred(starred) => self.target(&starred.value, binds),
            target => self.visit_expr(target),
        }
    }

    fn settle(self, found: &mut HashSet<TextRange>) {
        found.extend(self.found);
    }
}

impl<'a> Visitor<'a> for Order<'a> {
    fn visit_stmt(&mut self, _stmt: &'a Stmt) {}

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) if name.ctx == ExprContext::Load => {
                self.read(name.id.as_str(), name.range);
            }
            // the value, then the binding, and the walrus answers what it bound
            Expr::Named(named) => {
                self.visit_expr(&named.value);
                if let Expr::Name(target) = named.target.as_ref() {
                    self.bind(target.id.as_str());
                    self.read(target.id.as_str(), named.range);
                }
            }
            // only the defaults are evaluated where a lambda stands
            Expr::Lambda(lambda) => {
                if let Some(parameters) = &lambda.parameters {
                    for parameter in parameters.iter_non_variadic_params() {
                        if let Some(default) = &parameter.default {
                            self.visit_expr(default);
                        }
                    }
                }
            }
            Expr::ListComp(node) => self.comprehension(&node.generators, &[&node.elt]),
            Expr::SetComp(node) => self.comprehension(&node.generators, &[&node.elt]),
            Expr::Generator(node) => self.comprehension(&node.generators, &[&node.elt]),
            Expr::DictComp(node) => match &node.key {
                Some(key) => self.comprehension(&node.generators, &[key, &node.value]),
                None => self.comprehension(&node.generators, &[&node.value]),
            },
            _ => visitor::walk_expr(self, expr),
        }
    }

    fn visit_arguments(&mut self, arguments: &'a ast::Arguments) {
        // every positional argument, starred ones among them, before any keyword
        for argument in &arguments.args {
            self.visit_expr(argument);
        }
        for keyword in &arguments.keywords {
            self.visit_expr(&keyword.value);
        }
    }

    fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
        visitor::walk_pattern(self, pattern);
        match pattern {
            ast::Pattern::MatchAs(ast::PatternMatchAs {
                name: Some(name), ..
            })
            | ast::Pattern::MatchStar(ast::PatternMatchStar {
                name: Some(name), ..
            })
            | ast::Pattern::MatchMapping(ast::PatternMatchMapping {
                rest: Some(name), ..
            }) => self.bind(name.as_str()),
            _ => {}
        }
    }
}

impl<'a> Order<'a> {
    /// a comprehension: the first iterable where it stands, then each clause's target, tests
    /// and iterable, then the element, as one iteration takes them
    fn comprehension(&mut self, generators: &'a [ast::Comprehension], elements: &[&'a Expr]) {
        for generator in generators {
            self.visit_expr(&generator.iter);
            self.target(&generator.target, true);
            for test in &generator.ifs {
                self.visit_expr(test);
            }
        }
        for element in elements {
            self.visit_expr(element);
        }
    }
}
