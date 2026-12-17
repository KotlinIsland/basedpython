//! the marks code gives the functions and classes pytest collects tests from, beyond the marks
//! written as their decorators: what a decorator's body gives what it decorates or returns, and
//! what a module or class body gives what it binds, as `test_it.pytestmark = [...]`,
//! `TestIt = pytest.mark.slow(TestIt)` or `setattr(test_it, ...)` do
//!
//! a body is read by what its names may hold: a name bound to what reads another name may hold
//! what that one does, so a mark applied to `g` after `g = f`, or written to `t.pytestmark` in
//! `for t in [f]:`, is applied to `f`. a use of what a name holds that is not read, and that may
//! write its attributes, may give it any mark

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::statement_visitor::StatementVisitor;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, AnyNodeRef};
use rustc_hash::{FxHashMap, FxHashSet};
use ty_module_resolver::KnownModule;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::scope::ScopeId;
use ty_python_core::{ProgramFile, SemanticIndex, semantic_index};

use super::marks::{self, MarkReading};
use super::plugins::asyncio_accepts_mark;
use crate::Db;
use crate::types::{ClassBase, KnownClass, ProgramEnvironment, Type};

/// the marks something may be given
#[derive(Clone, Debug, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct AppliedMarks {
    /// whether one of them may have pytest skip a test before it sets the test's fixtures up (see
    /// [`super::mark_may_skip`])
    pub(super) may_skip: bool,
    /// whether one of them may be an `asyncio` mark pytest-asyncio refuses (see
    /// [`super::plugins::asyncio_accepts_mark`])
    pub(super) may_refuse_asyncio: bool,
    /// the names of the marks, sorted, `None` when they may be any
    names: Option<Box<[Name]>>,
}

impl Default for AppliedMarks {
    fn default() -> Self {
        Self {
            may_skip: false,
            may_refuse_asyncio: false,
            names: Some(Box::default()),
        }
    }
}

impl AppliedMarks {
    /// any mark, with any arguments
    pub(super) fn any() -> Self {
        Self {
            may_skip: true,
            may_refuse_asyncio: true,
            names: None,
        }
    }

    /// the names of the marks, `None` when they may be any
    pub(super) fn names(&self) -> Option<&[Name]> {
        self.names.as_deref()
    }

    /// leaves the names open, as marks that are not read may be any
    pub(super) fn open_names(&mut self) {
        self.names = None;
    }

    fn add_name(&mut self, name: &str) {
        if let Some(names) = &self.names
            && !names.iter().any(|known| known == name)
        {
            let mut names = names.to_vec();
            names.push(Name::new(name));
            names.sort();
            self.names = Some(names.into_boxed_slice());
        }
    }

    pub(super) fn add(&mut self, other: &Self) {
        self.may_skip |= other.may_skip;
        self.may_refuse_asyncio |= other.may_refuse_asyncio;
        match &other.names {
            Some(names) => {
                for name in names {
                    self.add_name(name);
                }
            }
            None => self.names = None,
        }
    }
}

/// the marks the mark `mark`, written in the scope of `definition`, gives, or `None` when it is
/// not a mark. a `parametrize` mark whose parameter sets may carry marks of their own may give any
/// name, as `-m` reads those apart from the test's
fn mark_applied<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    mark: &ast::Expr,
) -> Option<AppliedMarks> {
    let mut applied = AppliedMarks::default();
    let reading = marks::read_mark(db, env, definition, mark, &mut |name, arguments| {
        applied.may_skip |= super::arguments_may_skip(db, env, name, arguments);
        applied.may_refuse_asyncio |= name == "asyncio" && !asyncio_accepts_mark(arguments);
        applied.add_name(name);
        if name == "parametrize" && parameter_sets_may_carry_marks(db, arguments) {
            applied.open_names();
        }
    });
    match reading {
        MarkReading::NotAMark => None,
        MarkReading::Unreadable => Some(AppliedMarks::any()),
        MarkReading::Read => Some(applied),
    }
}

/// the marks applying `decorator` to the function or class `definition` defines gives it: those of
/// a mark, or else those the function it resolves to gives what it decorates (see
/// [`function_applied`]), or the function a call of one returns. `functools.partial(f, ...)` calls
/// `f` with what it decorates, and what else the standard library makes, such as what
/// `mock.patch(...)` gives, applies no pytest mark. what is not read may give any
pub(super) fn decorator_applied<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    decorator: &ast::Expr,
) -> AppliedMarks {
    if let Some(applied) = mark_applied(db, env, definition, decorator) {
        return applied;
    }
    if let ast::Expr::Call(call) = decorator
        && super::is_known_module_symbol(
            db,
            env,
            super::decorator_expression_type(db, definition, &call.func),
            KnownModule::Functools,
            "partial",
        )
    {
        return match call.arguments.args.first() {
            Some(wrapped) if !wrapped.is_starred_expr() => {
                decorator_applied(db, env, definition, wrapped)
            }
            _ => AppliedMarks::any(),
        };
    }
    if super::is_standard_library_value(
        db,
        env,
        super::decorator_expression_type(db, definition, decorator),
    ) {
        return AppliedMarks::default();
    }
    let Some(functions) = super::decorator_functions(db, definition, decorator, 0) else {
        return AppliedMarks::any();
    };
    let mut applied = AppliedMarks::default();
    for function in functions {
        applied.add(function_applied(db, function));
    }
    applied
}

/// the marks calling the function `function` defines gives what it is handed or returns: those
/// its body applies to a parameter or to what it returns, or to a name that may hold one, as
/// `wrapper.pytestmark = [...]` or a mark decorating a `def wrapper` it returns do. returning what
/// may be a mark may give any, and so does a function with no source to read, such as one a stub
/// alone declares
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| AppliedMarks::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn function_applied<'db>(db: &'db dyn Db, function: Definition<'db>) -> AppliedMarks {
    let _home = super::project::HomeComputation::enter("pytest::applied::function_applied");
    let DefinitionKind::Function(node) = function.kind(db) else {
        return AppliedMarks::any();
    };
    if function.file(db).is_stub(db) {
        return AppliedMarks::any();
    }
    let parsed = parsed_module(db, function.python_file(db)).load(db);
    let node = node.node(&parsed);
    let mut reading = Applications::new(db, function.program_file(db), Some(function));
    reading.read(&node.body);
    if reading.returns_mark {
        return AppliedMarks::any();
    }
    let mut returned = Vec::new();
    super::ReturnedValues {
        values: &mut returned,
    }
    .visit_body(&node.body);
    let mut subjects: Vec<Name> = node
        .parameters
        .iter()
        .map(|parameter| parameter.name().id.clone())
        .collect();
    for value in returned {
        subjects.extend(reading.subjects_of(value));
    }
    subjects.sort();
    subjects.dedup();
    let mut applied = AppliedMarks::default();
    for subject in &subjects {
        applied.add(&reading.marks_of(subject));
    }
    applied
}

/// the marks a module or class body gives what it binds, by name (see [`scope_applied`])
#[derive(Debug, Default, Eq, PartialEq, get_size2::GetSize, salsa::SalsaValue)]
pub(super) struct ScopeMarks {
    /// sorted by name, those given none left out
    marks: Box<[(Name, AppliedMarks)]>,
}

impl ScopeMarks {
    /// the marks the body gives what it binds to `name`
    pub(super) fn of(&self, name: &str) -> AppliedMarks {
        self.marks
            .binary_search_by(|(bound, _)| bound.as_str().cmp(name))
            .map(|index| self.marks[index].1.clone())
            .unwrap_or_default()
    }
}

/// the marks the module or class body `scope` gives what it binds, apart from the decorators of
/// its `def` and `class` statements: a `pytestmark` it writes to it, a mark it applies to it, or
/// what a function it is handed to gives it, through any name that may hold it. a call of a
/// statement of its own, which no definition types, may give what it is handed any mark
#[salsa::tracked(
    returns(ref),
    cycle_initial = |_, _, _, _| ScopeMarks::default(),
    heap_size = ruff_memory_usage::heap_size,
)]
pub(super) fn scope_applied<'db>(db: &'db dyn Db, scope: ScopeId<'db>) -> ScopeMarks {
    let _home = super::project::HomeComputation::enter("pytest::applied::scope_applied");
    let file = scope.program_file(db);
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let body = match scope.node(db).as_class() {
        Some(class) => &class.node(&parsed).body,
        None => parsed.suite(),
    };
    let mut reading = Applications::new(db, file, None);
    reading.read(body);
    let mut names: Vec<&Name> = reading.marks.keys().collect();
    names.sort();
    let mut marks = Vec::new();
    let mut bound: Vec<&Name> = reading.holds.keys().chain(names).collect();
    bound.sort();
    bound.dedup();
    for name in bound {
        let applied = reading.marks_of(name);
        if applied != AppliedMarks::default() {
            marks.push((name.clone(), applied));
        }
    }
    ScopeMarks {
        marks: marks.into_boxed_slice(),
    }
}

/// the marks the `pytestmark` a module or class body binds gives its tests: any when it is not
/// read, and any for an element that is not read as a mark
pub(super) fn pytestmark_applied<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    scope: ScopeId<'db>,
) -> AppliedMarks {
    let mut applied = AppliedMarks::default();
    let read = super::pytestmark_elements(db, scope, &mut |definition, mark| {
        applied.add(&mark_applied(db, env, definition, mark).unwrap_or_else(AppliedMarks::any));
    });
    if !read {
        return AppliedMarks::any();
    }
    applied
}

/// whether the parameter sets of a `parametrize` mark given `arguments` may carry marks of their
/// own, which `-m` reads apart from the test's: a set is read only where it is a literal, a tuple
/// or list display, or a `pytest.param` call that names no `marks` and passes no `*` or `**`
/// arguments
fn parameter_sets_may_carry_marks<'db>(
    db: &'db dyn Db,
    arguments: &marks::MarkArguments<'_, 'db>,
) -> bool {
    let Some((definition, argvalues)) = arguments.value("argvalues", 1) else {
        return true;
    };
    let sets = match argvalues {
        ast::Expr::List(list) => &list.elts,
        ast::Expr::Tuple(tuple) => &tuple.elts,
        _ => return true,
    };
    sets.iter().any(|set| match set {
        ast::Expr::Call(call) => {
            !super::is_pytest_param(db, definition, &call.func)
                || call.arguments.find_keyword("marks").is_some()
                || call
                    .arguments
                    .keywords
                    .iter()
                    .any(|keyword| keyword.arg.is_none())
                || call.arguments.args.iter().any(ast::Expr::is_starred_expr)
        }
        // anything else but a value written out may be a `pytest.param` that carries marks
        set => !set.is_literal_expr() && !matches!(set, ast::Expr::Tuple(_) | ast::Expr::List(_)),
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Phase {
    /// reading what each name may hold, until nothing more is found
    Holds,
    /// reading the marks given to what the names hold
    Marks,
}

/// reads a function, module or class body for the marks it gives what its names hold
struct Applications<'a, 'db> {
    db: &'db dyn Db,
    env: ProgramEnvironment<'db>,
    index: &'a SemanticIndex<'db>,
    /// the function whose body is read, which types its expressions, `None` for a module or class
    /// body, whose statements are typed by the definitions they make
    function: Option<Definition<'db>>,
    /// the definition the statement read types its expressions in, if any
    typing: Option<Definition<'db>>,
    /// the names each name may hold besides itself
    holds: FxHashMap<Name, FxHashSet<Name>>,
    /// the marks given to what each name holds
    marks: FxHashMap<Name, AppliedMarks>,
    /// whether the function returns what may be a mark
    returns_mark: bool,
    /// the names a module or class body binds by a `def`, `class` or `from` import statement,
    /// which may hold a test or a class pytest collects
    defined: FxHashSet<Name>,
    /// the names whose marks are read once what they hold is known: those `defined` and those
    /// that may hold one of them, `None` for every name, as in a function's body
    wanted: Option<FxHashSet<Name>>,
    phase: Phase,
    grew: bool,
}

impl<'db> Applications<'_, 'db> {
    fn new(db: &'db dyn Db, file: ProgramFile<'db>, function: Option<Definition<'db>>) -> Self {
        Self {
            db,
            env: ProgramEnvironment::from_file(file),
            index: semantic_index(db, file),
            function,
            typing: function,
            holds: FxHashMap::default(),
            marks: FxHashMap::default(),
            returns_mark: false,
            defined: FxHashSet::default(),
            wanted: None,
            phase: Phase::Holds,
            grew: false,
        }
    }

    fn read(&mut self, body: &[ast::Stmt]) {
        // what a name holds may come to hold more, so it is read to a fixpoint, which the finite
        // number of names bounds
        loop {
            self.grew = false;
            self.visit_body(body);
            if !self.grew {
                break;
            }
        }
        // a module or class body gives marks only to what pytest may collect, so what is given to
        // nothing else is not read
        if self.function.is_none() {
            let mut wanted = self.defined.clone();
            wanted.extend(
                self.holds
                    .iter()
                    .filter(|(_, held)| held.iter().any(|held| self.defined.contains(held)))
                    .map(|(name, _)| name.clone()),
            );
            self.wanted = Some(wanted);
        }
        self.phase = Phase::Marks;
        self.visit_body(body);
    }

    /// what the names `expression` reads may hold, themselves among it
    fn subjects_of(&self, expression: &ast::Expr) -> Vec<Name> {
        struct Names<'n> {
            names: Vec<&'n Name>,
        }
        impl<'n> Visitor<'n> for Names<'n> {
            fn visit_expr(&mut self, expression: &'n ast::Expr) {
                if let ast::Expr::Name(name) = expression {
                    self.names.push(&name.id);
                }
                walk_expr(self, expression);
            }
        }
        let mut names = Names { names: Vec::new() };
        names.visit_expr(expression);
        let mut subjects: Vec<Name> = Vec::new();
        for name in names.names {
            if !subjects.contains(name) {
                subjects.push(name.clone());
            }
            for held in self.holds.get(name).into_iter().flatten() {
                if !subjects.contains(held) {
                    subjects.push(held.clone());
                }
            }
        }
        if self.phase == Phase::Marks
            && let Some(wanted) = &self.wanted
        {
            subjects.retain(|subject| wanted.contains(subject));
        }
        subjects
    }

    /// the marks given to what `name` may hold
    fn marks_of(&self, name: &Name) -> AppliedMarks {
        let mut applied = self.marks.get(name).cloned().unwrap_or_default();
        for held in self.holds.get(name).into_iter().flatten() {
            if let Some(marks) = self.marks.get(held) {
                applied.add(marks);
            }
        }
        applied
    }

    /// has `target`, bound to a value reading `subjects`, hold them. an attribute or item bound to
    /// one makes what it is part of hold them
    fn hold(&mut self, target: &ast::Expr, subjects: &[Name]) {
        if self.phase != Phase::Holds || subjects.is_empty() {
            return;
        }
        match target {
            ast::Expr::Name(name) => {
                let held = self.holds.entry(name.id.clone()).or_default();
                for subject in subjects {
                    if *subject != name.id && held.insert(subject.clone()) {
                        self.grew = true;
                    }
                }
            }
            ast::Expr::Tuple(ast::ExprTuple { elts, .. })
            | ast::Expr::List(ast::ExprList { elts, .. }) => {
                for element in elts {
                    self.hold(element, subjects);
                }
            }
            ast::Expr::Starred(starred) => self.hold(&starred.value, subjects),
            ast::Expr::Attribute(attribute) => self.hold(&attribute.value, subjects),
            ast::Expr::Subscript(subscript) => self.hold(&subscript.value, subjects),
            _ => {}
        }
    }

    fn apply(&mut self, subjects: &[Name], applied: &AppliedMarks) {
        if self.phase != Phase::Marks || *applied == AppliedMarks::default() {
            return;
        }
        for subject in subjects {
            self.marks.entry(subject.clone()).or_default().add(applied);
        }
    }

    /// the definition a module or class body's statement binding `target` makes
    fn target_definition(&self, target: &ast::Expr) -> Option<Definition<'db>> {
        if self.function.is_some() {
            return self.function;
        }
        match target {
            ast::Expr::Tuple(ast::ExprTuple { elts, .. })
            | ast::Expr::List(ast::ExprList { elts, .. }) => elts
                .iter()
                .find_map(|element| self.target_definition(element)),
            ast::Expr::Starred(starred) => self.target_definition(&starred.value),
            target => self
                .index
                .try_definitions(self.db, AnyNodeRef::from(target))
                .and_then(|definitions| definitions.first().copied()),
        }
    }

    fn type_of(&self, definition: Definition<'db>, expression: &ast::Expr) -> Type<'db> {
        super::decorator_expression_type(self.db, definition, expression)
    }

    /// what writing `value` to `target` gives what `target` is part of: a `pytestmark` written to
    /// it gives the marks the value holds, and an item written to it any, as `vars(f)[...] = ...`
    /// may
    fn write(&mut self, target: &ast::Expr, value: Option<&ast::Expr>) {
        match target {
            ast::Expr::Attribute(attribute) => {
                let subjects = self.subjects_of(&attribute.value);
                if subjects.is_empty() || attribute.attr.as_str() != "pytestmark" {
                    return;
                }
                let applied = match (value, self.typing) {
                    (Some(value), Some(definition)) => self.pytestmark_value(definition, value),
                    _ => AppliedMarks::any(),
                };
                self.apply(&subjects, &applied);
            }
            ast::Expr::Subscript(subscript) => {
                let subjects = self.subjects_of(&subscript.value);
                self.apply(&subjects, &AppliedMarks::any());
            }
            ast::Expr::Tuple(ast::ExprTuple { elts, .. })
            | ast::Expr::List(ast::ExprList { elts, .. }) => {
                for element in elts {
                    self.write(element, None);
                }
            }
            ast::Expr::Starred(starred) => self.write(&starred.value, None),
            _ => {}
        }
    }

    /// the marks a `pytestmark` written `value` gives: those of a mark, or of each element of a
    /// list or tuple display of them, and any for what is not read as one
    fn pytestmark_value(&self, definition: Definition<'db>, value: &ast::Expr) -> AppliedMarks {
        let elements = match value {
            ast::Expr::List(list) => &list.elts[..],
            ast::Expr::Tuple(tuple) => &tuple.elts[..],
            mark => std::slice::from_ref(mark),
        };
        let mut applied = AppliedMarks::default();
        for element in elements {
            if element.is_starred_expr() {
                return AppliedMarks::any();
            }
            match mark_applied(self.db, &self.env, definition, element) {
                Some(marks) => applied.add(&marks),
                None => return AppliedMarks::any(),
            }
        }
        applied
    }

    /// what the call `call` gives what it is handed: a mark gives it its marks, a function or
    /// method of the project those its body gives (see [`function_applied`]), and a callable handed along with
    /// it those it gives what it may be called with. `setattr` and `delattr` may give it any, and
    /// so does a method of the standard library's `dict` called on what may hold it, as
    /// `f.__dict__.update(...)` is. anything else of the standard library gives none, and what is
    /// not read may give any
    fn call(&mut self, call: &ast::ExprCall) {
        let arguments: Vec<&ast::Expr> = call
            .arguments
            .args
            .iter()
            .chain(call.arguments.keywords.iter().map(|keyword| &keyword.value))
            .collect();
        let mut handed: Vec<Name> = Vec::new();
        for argument in &arguments {
            for subject in self.subjects_of(argument) {
                if !handed.contains(&subject) {
                    handed.push(subject);
                }
            }
        }
        let receiver = match call.func.as_ref() {
            ast::Expr::Attribute(attribute) => Some(attribute.value.as_ref()),
            _ => None,
        };
        let receiver_subjects = receiver.map(|receiver| self.subjects_of(receiver));
        let mut every: Vec<Name> = handed.clone();
        for subject in receiver_subjects.iter().flatten() {
            if !every.contains(subject) {
                every.push(subject.clone());
            }
        }
        if every.is_empty() {
            return;
        }
        let (db, env) = (self.db, self.env.clone());
        let Some(definition) = self.typing else {
            self.apply(&every, &AppliedMarks::any());
            return;
        };
        if let Some(applied) = mark_applied(db, &env, definition, &call.func) {
            // a mark called with keywords makes another mark, and applies none
            if call.arguments.keywords.is_empty() {
                self.apply(&handed, &applied);
            }
            return;
        }
        // a decorator made by a call, as `deco(...)(f)` applies one
        if matches!(call.func.as_ref(), ast::Expr::Call(_)) {
            let applied = decorator_applied(db, &env, definition, &call.func);
            self.apply(&handed, &applied);
            return;
        }
        for argument in &arguments {
            if matches!(argument, ast::Expr::Lambda(_)) {
                self.apply(&every, &AppliedMarks::any());
                return;
            }
            let function = match self.type_of(definition, argument) {
                Type::FunctionLiteral(function) => function.definition(db),
                Type::BoundMethod(method) => match method.function(db) {
                    Some(function) => function.definition(db),
                    None => continue,
                },
                _ => continue,
            };
            if !super::is_standard_library(db, function.program_file(db)) {
                let applied = function_applied(db, function).clone();
                self.apply(&every, &applied);
            }
        }
        let callee = self.type_of(definition, &call.func);
        if ["setattr", "delattr"].iter().any(|name| {
            super::is_known_module_symbol(db, &env, callee, KnownModule::Builtins, name)
        }) {
            self.apply(&every, &AppliedMarks::any());
            return;
        }
        let applied = match callee {
            Type::FunctionLiteral(function)
                if !super::is_standard_library(db, function.program_file(db)) =>
            {
                function_applied(db, function.definition(db)).clone()
            }
            // a method of the project is called with what it is bound to as its first parameter
            Type::BoundMethod(method)
                if let Some(function) = method.function(db)
                    && !super::is_standard_library(db, function.program_file(db)) =>
            {
                function_applied(db, function.definition(db)).clone()
            }
            Type::BoundMethod(method)
                if method.function(db).is_some_and(|function| {
                    super::is_standard_library(db, function.program_file(db))
                }) =>
            {
                let is_dict = receiver.is_some_and(|receiver| {
                    self.type_of(definition, receiver)
                        .nominal_class(db, &env)
                        .is_some_and(|class| {
                            class
                                .iter_mro(db)
                                .filter_map(ClassBase::into_class)
                                .any(|base| base.class_literal(db).is_known(db, KnownClass::Dict))
                        })
                });
                if is_dict {
                    self.apply(
                        receiver_subjects.as_deref().unwrap_or_default(),
                        &AppliedMarks::any(),
                    );
                }
                return;
            }
            callee if super::is_standard_library_value(db, &env, callee) => return,
            _ => AppliedMarks::any(),
        };
        self.apply(&every, &applied);
    }
}

impl<'ast> Visitor<'ast> for Applications<'_, '_> {
    fn visit_stmt(&mut self, statement: &'ast ast::Stmt) {
        if self.function.is_none() {
            self.typing = None;
        }
        match statement {
            // a body defined in the one read runs when it is called, and its decorators give
            // marks to what it binds, which the reading of a module or class body leaves to the
            // reading of the tests and classes
            ast::Stmt::FunctionDef(ast::StmtFunctionDef {
                name,
                decorator_list,
                ..
            })
            | ast::Stmt::ClassDef(ast::StmtClassDef {
                name,
                decorator_list,
                ..
            }) => {
                if self.function.is_none() {
                    if self.phase == Phase::Holds {
                        self.defined.insert(name.id.clone());
                    }
                    return;
                }
                if self.phase != Phase::Marks {
                    return;
                }
                let Some(definition) = self
                    .index
                    .try_definitions(self.db, AnyNodeRef::from(statement))
                    .and_then(|definitions| definitions.first().copied())
                else {
                    return;
                };
                let env = self.env.clone();
                let subjects = vec![name.id.clone()];
                for decorator in decorator_list {
                    let applied =
                        decorator_applied(self.db, &env, definition, &decorator.expression);
                    self.apply(&subjects, &applied);
                }
            }
            ast::Stmt::Assign(assign) => {
                self.typing = assign
                    .targets
                    .iter()
                    .find_map(|target| self.target_definition(target));
                let subjects = self.subjects_of(&assign.value);
                for target in &assign.targets {
                    self.hold(target, &subjects);
                    if self.phase == Phase::Marks {
                        self.write(target, Some(&assign.value));
                    }
                }
                self.visit_expr(&assign.value);
            }
            ast::Stmt::AnnAssign(assign) => {
                self.typing = self.target_definition(&assign.target);
                if let Some(value) = &assign.value {
                    let subjects = self.subjects_of(value);
                    self.hold(&assign.target, &subjects);
                    if self.phase == Phase::Marks {
                        self.write(&assign.target, Some(value));
                    }
                    self.visit_expr(value);
                }
            }
            ast::Stmt::AugAssign(assign) => {
                self.typing = self.target_definition(&assign.target);
                let subjects = self.subjects_of(&assign.value);
                self.hold(&assign.target, &subjects);
                let written = self.subjects_of(&assign.target);
                self.apply(&written, &AppliedMarks::any());
                self.visit_expr(&assign.value);
            }
            ast::Stmt::For(for_statement) => {
                self.typing = self.target_definition(&for_statement.target);
                let subjects = self.subjects_of(&for_statement.iter);
                self.hold(&for_statement.target, &subjects);
                self.visit_expr(&for_statement.iter);
                self.visit_body(&for_statement.body);
                self.visit_body(&for_statement.orelse);
            }
            ast::Stmt::With(with_statement) => {
                for item in &with_statement.items {
                    self.typing = item
                        .optional_vars
                        .as_deref()
                        .and_then(|target| self.target_definition(target));
                    if let Some(target) = &item.optional_vars {
                        let subjects = self.subjects_of(&item.context_expr);
                        self.hold(target, &subjects);
                    }
                    self.visit_expr(&item.context_expr);
                }
                self.visit_body(&with_statement.body);
            }
            ast::Stmt::Return(ast::StmtReturn {
                value: Some(value), ..
            }) => {
                if self.phase == Phase::Marks
                    && let Some(function) = self.function
                    && super::may_be_mark_decorator(
                        self.db,
                        &self.env,
                        self.type_of(function, value),
                    )
                {
                    self.returns_mark = true;
                }
                self.visit_expr(value);
            }
            ast::Stmt::ImportFrom(import) => {
                if self.function.is_none() && self.phase == Phase::Holds {
                    for alias in &import.names {
                        let bound = alias.asname.as_ref().unwrap_or(&alias.name);
                        self.defined.insert(bound.id.clone());
                    }
                }
            }
            statement => walk_stmt(self, statement),
        }
    }

    fn visit_expr(&mut self, expression: &'ast ast::Expr) {
        match expression {
            // a lambda's body runs where it is called, and a call handed one is read as one that
            // may do anything
            ast::Expr::Lambda(_) => {}
            ast::Expr::Named(named) => {
                let subjects = self.subjects_of(&named.value);
                self.hold(&named.target, &subjects);
                walk_expr(self, expression);
            }
            ast::Expr::ListComp(ast::ExprListComp { generators, .. })
            | ast::Expr::SetComp(ast::ExprSetComp { generators, .. })
            | ast::Expr::Generator(ast::ExprGenerator { generators, .. }) => {
                for generator in generators {
                    let subjects = self.subjects_of(&generator.iter);
                    self.hold(&generator.target, &subjects);
                }
                walk_expr(self, expression);
            }
            ast::Expr::DictComp(ast::ExprDictComp { generators, .. }) => {
                for generator in generators {
                    let subjects = self.subjects_of(&generator.iter);
                    self.hold(&generator.target, &subjects);
                }
                walk_expr(self, expression);
            }
            ast::Expr::Call(call) => {
                if self.phase == Phase::Marks {
                    self.call(call);
                }
                walk_expr(self, expression);
            }
            expression => walk_expr(self, expression),
        }
    }
}
