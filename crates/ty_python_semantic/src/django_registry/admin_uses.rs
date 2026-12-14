//! where the code of a module uses an admin class of the project's
//!
//! ```py
//! class BookAdmin(admin.ModelAdmin): ...
//!
//! admin.site.register(Book, BookAdmin)
//! install(BookAdmin)
//! ```
//!
//! an admin site makes an instance of an admin class for the models a registration hands it with
//! the class, and only code that holds the class can hand it over. a registration of a model with
//! `BookAdmin` is made by code given `BookAdmin`: here `admin.site.register`, and whatever
//! `install` does with it, which may be to register it for any model, or to keep it where other
//! code does. so each use of the class is read as one of the registrations it is the admin class
//! of, as a use that hands it to nothing, or as one that hands it over

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, CmpOp, Expr, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;
use ty_python_core::definition::Definition;

use crate::declaration::{callee, expression_definitions};
use crate::types::ide_support::{ImportAliasResolution, ResolvedDefinition};
use crate::{Db, HasDefinition, SemanticModel};

/// an admin class, by the file declaring it and the range of its name there
pub(super) type AdminKey = (File, TextRange);

/// the calls a class is handed to without being kept or handed on: `isinstance(x, A)` and
/// `issubclass(x, A)` test against it, `super(A, self)` looks up past it
const CLASS_CHECKS: [&str; 2] = ["builtins.isinstance", "builtins.issubclass"];
const SUPER: &str = "builtins.super";

/// how a piece of code uses an admin class
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdminUse {
    /// as the admin class of the call at this range, the registration it makes if it is one, or
    /// as the class a decorator at this range is given
    Registration(TextRange),
    /// in a way that hands it to code that may keep it, or register it for any model
    HandOver,
}

/// what a module does with the admin classes of the project's
pub(super) struct AdminUses<'db> {
    /// each use of an admin class that isn't one the class is handed to nothing by
    pub(super) uses: Vec<(AdminKey, AdminUse)>,
    /// the `class` statement making each admin class the module declares
    pub(super) classes: Vec<(AdminKey, Definition<'db>)>,
}

/// each `from module import name as alias` of `file`, as the name and the alias
pub(super) fn import_aliases(db: &dyn Db, file: File) -> Vec<(Name, Name)> {
    struct Aliases(Vec<(Name, Name)>);
    impl<'ast> Visitor<'ast> for Aliases {
        fn visit_stmt(&mut self, statement: &'ast Stmt) {
            if let Stmt::ImportFrom(import) = statement {
                for alias in &import.names {
                    if let Some(name) = &alias.asname {
                        self.0.push((alias.name.id.clone(), name.id.clone()));
                    }
                }
            }
            walk_stmt(self, statement);
        }
    }
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let mut aliases = Aliases(Vec::new());
    aliases.visit_body(parsed.suite());
    aliases.0
}

/// the uses `file` makes of the admin classes `admins`, wherever python may run them: its top
/// level, the bodies of its classes, and the bodies of its functions, which may be called at any
/// time. `names` holds every name the classes may be bound to in it, as declared or imported
pub(super) fn admin_uses<'db>(
    db: &'db dyn Db,
    file: File,
    admins: &FxHashSet<AdminKey>,
    names: &FxHashSet<Name>,
) -> AdminUses<'db> {
    let program_file = db.program_file(file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let model = SemanticModel::new(db, program_file);
    let mut visitor = UsesVisitor {
        db,
        file,
        model: &model,
        admins,
        names,
        parents: Vec::new(),
        statement: None,
        annotation: 0,
        uses: AdminUses {
            uses: Vec::new(),
            classes: Vec::new(),
        },
    };
    visitor.visit_body(parsed.suite());
    visitor.uses
}

struct UsesVisitor<'a, 'ast, 'db> {
    db: &'db dyn Db,
    file: File,
    model: &'a SemanticModel<'db>,
    admins: &'a FxHashSet<AdminKey>,
    names: &'a FxHashSet<Name>,
    /// the expressions holding the one being read, innermost last, up to its statement
    parents: Vec<&'ast Expr>,
    /// the innermost statement holding the expression being read
    statement: Option<&'ast Stmt>,
    /// how many annotations hold the expression being read
    annotation: usize,
    uses: AdminUses<'db>,
}

impl<'ast> UsesVisitor<'_, 'ast, '_> {
    /// the admin classes of `admins` among those `expr` may name
    fn admins_named(&self, expr: &Expr) -> Vec<AdminKey> {
        let name = match expr {
            Expr::Name(name) if name.ctx == ExprContext::Load => &name.id,
            Expr::Attribute(attribute) if attribute.ctx == ExprContext::Load => &attribute.attr.id,
            _ => return Vec::new(),
        };
        if !self.names.contains(name) {
            return Vec::new();
        }
        expression_definitions(
            self.model,
            expr.into(),
            ImportAliasResolution::ResolveAliases,
        )
        .unwrap_or_default()
        .into_iter()
        .filter_map(|resolved| {
            let ResolvedDefinition::Definition(definition) = resolved else {
                return None;
            };
            let file = definition.file(self.db);
            let module = parsed_module(self.db, definition.python_file(self.db)).load(self.db);
            let key = (file, definition.focus_range(self.db, &module).range());
            self.admins.contains(&key).then_some(key)
        })
        .collect()
    }

    /// how `expr`, which names an admin class, uses it: `None` where it hands it to nothing
    fn use_of(&self, expr: &'ast Expr) -> Option<AdminUse> {
        if self.annotation > 0 {
            return None;
        }
        let Some((parent, outer)) = self.parents.split_last() else {
            // a base of a class statement, which python hands the new class rather than the base
            return match self.statement {
                Some(Stmt::ClassDef(class))
                    if class.arguments.as_ref().is_some_and(|arguments| {
                        arguments.args.iter().any(|base| std::ptr::eq(base, expr))
                    }) =>
                {
                    None
                }
                _ => Some(AdminUse::HandOver),
            };
        };
        match parent {
            // an attribute read off the class, unless it is a method called, which a
            // `classmethod` is handed the class by
            Expr::Attribute(attribute) if std::ptr::eq(attribute.value.as_ref(), expr) => {
                match outer.last() {
                    Some(Expr::Call(call)) if std::ptr::eq(call.func.as_ref(), *parent) => {
                        Some(AdminUse::HandOver)
                    }
                    _ => None,
                }
            }
            Expr::Call(call) if !std::ptr::eq(call.func.as_ref(), expr) => {
                self.argument_use(call, expr)
            }
            Expr::Tuple(_) => match outer.last() {
                Some(Expr::Call(call))
                    if call
                        .arguments
                        .find_positional(1)
                        .is_some_and(|tested| std::ptr::eq(tested, *parent))
                        && self.calls_one_of(call, &CLASS_CHECKS) =>
                {
                    None
                }
                _ => Some(AdminUse::HandOver),
            },
            Expr::Compare(compare)
                if compare
                    .ops
                    .iter()
                    .all(|op| matches!(op, CmpOp::Is | CmpOp::IsNot)) =>
            {
                None
            }
            _ => Some(AdminUse::HandOver),
        }
    }

    /// how `call` uses the admin class its argument `expr` names
    fn argument_use(&self, call: &ast::ExprCall, expr: &Expr) -> Option<AdminUse> {
        let is_argument = |position: usize| {
            call.arguments
                .find_positional(position)
                .is_some_and(|argument| std::ptr::eq(argument, expr))
        };
        if (is_argument(1) && self.calls_one_of(call, &CLASS_CHECKS))
            || (is_argument(0) && self.calls_one_of(call, &[SUPER]))
        {
            return None;
        }
        // the admin class argument of `AdminSite.register(model_or_iterable, admin_class)`,
        // which is a registration where the call is one
        if call
            .arguments
            .find_argument_value("admin_class", 1)
            .is_some_and(|admin| std::ptr::eq(admin, expr))
        {
            return Some(AdminUse::Registration(call.range()));
        }
        Some(AdminUse::HandOver)
    }

    fn calls_one_of(&self, call: &ast::ExprCall, functions: &[&str]) -> bool {
        callee(self.db, self.model, call).is_some_and(|callee| functions.contains(&&*callee))
    }

    /// the `class` statement of an admin class: python hands the class it makes to each of its
    /// decorators
    fn class_statement(&mut self, class: &'ast ast::StmtClassDef) {
        if !self.names.contains(&class.name.id) {
            return;
        }
        let key = (self.file, class.name.range());
        if !self.admins.contains(&key) {
            return;
        }
        self.uses.classes.push((key, class.definition(self.model)));
        for decorator in &class.decorator_list {
            let used = match &decorator.expression {
                Expr::Call(call) => AdminUse::Registration(call.range()),
                _ => AdminUse::HandOver,
            };
            self.uses.uses.push((key, used));
        }
    }
}

impl<'ast> Visitor<'ast> for UsesVisitor<'_, 'ast, '_> {
    fn visit_stmt(&mut self, statement: &'ast Stmt) {
        if let Stmt::ClassDef(class) = statement {
            self.class_statement(class);
        }
        let parents = std::mem::take(&mut self.parents);
        let outer = self.statement.replace(statement);
        walk_stmt(self, statement);
        self.statement = outer;
        self.parents = parents;
    }

    fn visit_annotation(&mut self, expr: &'ast Expr) {
        self.annotation += 1;
        self.visit_expr(expr);
        self.annotation -= 1;
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        let admins = self.admins_named(expr);
        if !admins.is_empty()
            && let Some(used) = self.use_of(expr)
        {
            self.uses
                .uses
                .extend(admins.into_iter().map(|admin| (admin, used)));
        }
        self.parents.push(expr);
        walk_expr(self, expr);
        self.parents.pop();
    }
}
