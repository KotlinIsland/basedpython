//! what the interpreted build runs, read against the source a frame is lowered from
//!
//! a compiled frame is lowered from the basedpython the module holds, and the interpreted build
//! runs the python the transpiler writes for it. where the two are the same text they mean the
//! same thing, and where they are not, some pass rewrote the source: `A(1)` is written
//! `A[int](1)`, `x is int` is written `isinstance(x, int)`, and a name is bound under another.
//! a lowering that does not make what that rewrite makes answers a different program
//!
//! so every definition is read beside the definition of it in the module's
//! [twin](crate::twin), one syntax tree against the other, and is lowered only where each
//! difference between them is one this module *claims*: a rewrite some lowering here makes, and
//! which is checked to be the one that lowering makes. what the claims are made of is what the
//! lowering reads, so a rewrite the lowering would make and the transpiler did not is a
//! difference as much as one the other way round
//!
//! nothing here knows what passes the transpiler has. a rewrite no claim reads is refused by
//! being one, whichever pass wrote it, so a pass the transpiler gains is refused until a
//! lowering makes what it writes and claims it
//!
//! | claim | the source | the python |
//! | ---- | ---- | ---- |
//! | a declaration | `let x = v` | `x: Final = v` |
//! | a destructuring | `let P := v`, `for P in xs:` | a `match` of one case |
//! | a conjunction of patterns | `P and Q` | a `match` of one case within another |
//! | a starred class pattern | `C(a, *_, b)` | a wildcard for each the star stands for |
//! | a `=` field of an f-string | `f"{x=}"` | the text, and the value beside it |
//! | a type test | `x is T` | the test the plan of it names |
//! | a type argument kept by nothing | `f[int](x)` | `f(x)` |
//! | a soundness check | a checked value or iterable | a call of the helper that checks it |
//! | a loop's own bindings | a closure a loop makes | the closure given the values it was made with |
//! | a default evaluated per call | `def f(x=[])` | a marker, and a test for it in the body |
//! | a repeated `_` | `def f(_, _)` | a numbered name |
//! | the test of an operand | an operator dunder | a guard that returns `NotImplemented` |
//! | a module's `private` symbol | the name as declared | the name it is bound under |
//! | a specialization the checker solved | `A(1)` | `A[int](1)` |
//! | the `super` keyword | `super.f()` | `super().f()` |
//! | what a class's type parameters vary by | `class A[out T]` | a decorator telling the runtime |
//! | a modifier | `static def`, `data class` | the decorator the lowering applies or stands for |
//! | an accessor block | `var v: int = 0` with a `get` | a `property`, and an `__init__` storing the value |
//! | a statement that does nothing | a body left out | `pass`, `...` |
//!
//! an annotation is never read. one is resolved by the checker rather than lowered, and the
//! annotations of a nested function are taken from the twin itself — see [`crate::annotations`]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::mem::{Discriminant, discriminant};

use by_ir::function::Decorator;
use by_transforms::{SoundnessSites, WrittenNames};
use ruff_python_ast::comparable::ComparableExpr;
use ruff_python_ast::{self as ast, CmpOp, Expr, ParameterWithDefault, Pattern, Stmt};
use ruff_text_size::{Ranged, TextRange};
use ty_python_semantic::types::soundness::CheckKind;
use ty_python_semantic::types::soundness_sites::SiteCheck;
use ty_python_semantic::{ParametricIsPlan, RuntimeSpelling, SemanticModel, TargetSpelling};

use crate::closures::Nested;
use crate::comprehension_scopes;
use crate::evaluated_types::{EvaluatedTypes, TestTarget, TypeTest};
use crate::mapper::{Decline, Lowered};
use crate::module_private::ModulePrivate;
use crate::twin::Twin;
use crate::{Modifier, class_modifier, function_modifier, is_written_decorator, mangled};

/// the helpers the python calls where a claim says so. each is a name of the transpiler's own,
/// which it refuses a module that binds
mod helper {
    pub(super) const CHECK: &str = "_soundness_check";
    pub(super) const ITER: &str = "_soundness_iter";
    pub(super) const AITER: &str = "_soundness_aiter";
    pub(super) const ONCE_BOUND: &str = "_soundness_once_bound";
    pub(super) const LOOP_BIND: &str = "_by_loop_bind";
    pub(super) const VARIANCE: &str = "_by_variance";
    pub(super) const DATACLASS_SLOTS: &str = "_by_dataclass_slots";
}

/// what the python of each definition says of lowering it
#[derive(Default)]
pub(crate) struct Rewrites {
    /// why the definition at each of these ranges is not lowered
    refused: HashMap<TextRange, String>,
    /// the names each closure is given the values of as it is made, by the closure's range
    per_iteration: HashMap<TextRange, BTreeSet<String>>,
    made: Made,
}

/// what the lowering makes because the python does
#[derive(Default)]
struct Made {
    /// the type arguments each of these callees is called with, by the callee's range
    specialized: HashMap<TextRange, Expr>,
    /// the names that are the `super` keyword
    supers: HashSet<TextRange>,
    values: Checks,
    elements: Checks,
}

/// the soundness checks the python makes other than where the checker says of the source, each
/// by the range of what is checked
///
/// a module declaring an `enum class` is rewritten before its types are read, so what is checked
/// of one of its own enums is said of the python's class
#[derive(Default)]
pub(crate) struct Checks {
    /// the classes each is checked against
    made: HashMap<TextRange, Expr>,
    /// those not checked
    left_out: HashSet<TextRange>,
}

impl Checks {
    /// the classes what is at `range` is checked against, as python
    pub(crate) fn made_at(&self, range: TextRange) -> Option<&Expr> {
        self.made.get(&range)
    }

    /// whether a check the checker says to make of what is at `range` is not made
    pub(crate) fn leaves_out(&self, range: TextRange) -> bool {
        self.left_out.contains(&range)
    }
}

impl Rewrites {
    /// the checks of a value as it is produced
    pub(crate) fn values(&self) -> &Checks {
        &self.made.values
    }

    /// the checks of each element a loop draws
    pub(crate) fn elements(&self) -> &Checks {
        &self.made.elements
    }

    /// the type arguments the callee at `range` is subscripted by as it is called, as python
    pub(crate) fn specialized(&self, range: TextRange) -> Option<&Expr> {
        self.made.specialized.get(&range)
    }

    /// whether the name at `range` is a call of `super` with no arguments
    pub(crate) fn is_super(&self, range: TextRange) -> bool {
        self.made.supers.contains(&range)
    }

    /// refuse the module-level definition at `range`, where it is not lowered
    pub(crate) fn allow(&self, range: TextRange) -> Lowered<()> {
        match self.refused.get(&range) {
            Some(reason) => Err(Decline::new(reason.as_str())),
            None => Ok(()),
        }
    }

    /// refuse a frame making `closures`, where the names of `per_iteration` one of them captures
    /// are not those the python gives it the values of as it is made
    pub(crate) fn same_bindings(
        &self,
        closures: &[Nested],
        per_iteration: &HashSet<String>,
    ) -> Lowered<()> {
        let none = BTreeSet::new();
        for closure in closures {
            let range = closure
                .lambda
                .or(closure.generator_expression)
                .unwrap_or(closure.def.range);
            let frozen: BTreeSet<&str> = closure
                .captures
                .iter()
                .filter(|name| per_iteration.contains(*name))
                .map(|name| comprehension_scopes::written(name))
                .collect();
            // the reading of a definition stops where it is refused
            if self
                .refused
                .keys()
                .any(|refused| refused.contains_range(range))
            {
                continue;
            }
            let given = self.per_iteration.get(&range).unwrap_or(&none);
            if !frozen.iter().copied().eq(given.iter().map(String::as_str)) {
                return Err(Decline::new(format!(
                    "a closure is given the values of {} as it is made, and would be lowered with {}",
                    listed(given.iter().map(String::as_str)),
                    listed(frozen.iter().copied()),
                )));
            }
        }
        Ok(())
    }
}

/// `names` as a reason lists them
fn listed<'n>(names: impl Iterator<Item = &'n str>) -> String {
    let names: Vec<String> = names.map(|name| format!("`{name}`")).collect();
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}

/// what the lowering reads of the module, which a claim is checked against
pub(crate) struct Questions<'a> {
    pub(crate) db: &'a dyn ty_python_semantic::Db,
    pub(crate) model: &'a SemanticModel<'a>,
    pub(crate) source: &'a str,
    pub(crate) written: WrittenNames<'a>,
    pub(crate) soundness: &'a SoundnessSites,
    pub(crate) private: &'a ModulePrivate<'a>,
    pub(crate) types: &'a EvaluatedTypes<'a>,
}

impl Rewrites {
    /// read every module-level definition of `suite` against the definition of it in `twin`
    pub(crate) fn of(questions: Questions<'_>, suite: &[Stmt], twin: &Twin) -> Self {
        let Some(python) = twin.parsed() else {
            return Self::refusing_all(suite, "the python written for the module does not parse");
        };
        let reading = Reading {
            questions,
            python: &twin.python,
            per_iteration: RefCell::default(),
            made: RefCell::default(),
            type_parameters: RefCell::default(),
        };
        let mut refused = HashMap::new();
        for statement in suite {
            let name = match statement {
                Stmt::FunctionDef(function) => &function.name,
                Stmt::ClassDef(class) => &class.name,
                _ => continue,
            };
            let emitted = reading.questions.private.bound_as(name.as_str());
            let mut standing = python.suite().iter().filter(|other| match other {
                Stmt::FunctionDef(function) => function.name.as_str() == emitted,
                Stmt::ClassDef(class) => class.name.as_str() == emitted,
                _ => false,
            });
            // one a definition of the same name follows is refused as that
            let (Some(written), None) = (standing.next(), standing.next()) else {
                refused.insert(
                    statement.range(),
                    format!("the python written for the module defines `{name}` more than once, or not at all"),
                );
                continue;
            };
            let read = match (statement, written) {
                (Stmt::FunctionDef(function), Stmt::FunctionDef(written)) => {
                    reading.function(function, written, Frame::Module)
                }
                (Stmt::ClassDef(class), Stmt::ClassDef(written)) => reading.class(class, written),
                _ => Err(reading.differs(statement.range(), Some(written.range()))),
            };
            if let Err(decline) = read {
                refused.insert(statement.range(), decline.reason);
            }
        }
        Self {
            refused,
            per_iteration: reading.per_iteration.into_inner(),
            made: reading.made.into_inner(),
        }
    }

    pub(crate) fn refusing_all(suite: &[Stmt], reason: &str) -> Self {
        Self {
            refused: suite
                .iter()
                .map(|statement| (statement.range(), reason.to_owned()))
                .collect(),
            ..Self::default()
        }
    }
}

/// what a function stands in
#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    Module,
    Class,
    Function,
}

/// the statements a body is given ahead of its own, none of which the source holds
#[derive(Default)]
struct Prologue<'s> {
    /// the parameter each marker stands at, for a default evaluated per call
    defaults: Vec<(String, String)>,
    /// the same, for a parameter required after one that is not
    required: Vec<(String, String)>,
    /// the parameters a soundness check is made of
    checked: Vec<(&'s str, &'s SiteCheck)>,
    /// the operand an operator dunder tests, and the test it makes
    operand: Option<(String, ParametricIsPlan)>,
    /// the parameter `_` is bound to, where the body mentions it
    underscore: Option<String>,
}

impl Prologue<'_> {
    fn is_empty(&self) -> bool {
        self.defaults.is_empty()
            && self.required.is_empty()
            && self.checked.is_empty()
            && self.operand.is_none()
    }
}

struct Reading<'a> {
    questions: Questions<'a>,
    python: &'a str,
    per_iteration: RefCell<HashMap<TextRange, BTreeSet<String>>>,
    made: RefCell<Made>,
    /// the type parameters in scope, which no name a frame reads from the module is
    type_parameters: RefCell<Vec<String>>,
}

type Same = Lowered<()>;

impl Reading<'_> {
    /// the refusal of `source`, a piece of the module, for which `python` is written
    fn differs(&self, source: TextRange, python: Option<TextRange>) -> Decline {
        let source = one_line(self.questions.source, source);
        match python.map(|python| one_line(self.python, python)) {
            Some(python) if !python.is_empty() && python != source => Decline::new(format!(
                "`{source}` is written as `{python}`, which is not what lowering it makes"
            )),
            _ => Decline::new(format!(
                "`{source}` is written as other python, which is not what lowering it makes"
            )),
        }
    }

    fn same(&self, same: bool, source: impl Ranged, python: impl Ranged) -> Same {
        if same {
            Ok(())
        } else {
            Err(self.differs(source.range(), Some(python.range())))
        }
    }

    // ── definitions ─────────────────────────────────────────────────────────

    fn class(&self, source: &ast::StmtClassDef, python: &ast::StmtClassDef) -> Same {
        self.within(source.type_params.as_deref(), || {
            self.class_within(source, python)
        })
    }

    fn within(&self, parameters: Option<&ast::TypeParams>, read: impl FnOnce() -> Same) -> Same {
        let outside = self.type_parameters.borrow().len();
        self.type_parameters.borrow_mut().extend(
            parameters
                .into_iter()
                .flat_map(|parameters| parameters.iter())
                .map(|parameter| parameter.name().to_string()),
        );
        let same = read();
        self.type_parameters.borrow_mut().truncate(outside);
        same
    }

    fn class_within(&self, source: &ast::StmtClassDef, python: &ast::StmtClassDef) -> Same {
        self.class_decorators(source, python)?;
        self.class_header(source, python)?;
        let (_, is_data) = self.class_markers(source)?;
        let mut methods = python
            .body
            .iter()
            .filter_map(|statement| match statement {
                Stmt::FunctionDef(method) => Some(method),
                _ => None,
            })
            .peekable();
        let storage =
            crate::accessor_storage_defaults(self.questions.db, self.questions.model, source);
        // what an accessor block's storage starts as is written by an `__init__` the source has not
        if !storage.is_empty()
            && let Some(init) = methods.next_if(|method| method.name.as_str() == "__init__")
        {
            self.storing_init(source, &storage, init)?;
        }
        for statement in &source.body {
            let Stmt::FunctionDef(method) = statement else {
                continue;
            };
            let Some(written) = methods.next_if(|written| written.name.id == method.name.id) else {
                return Err(self.differs(
                    method.range,
                    methods.peek().map(|written| written.name.range()),
                ));
            };
            self.function(method, written, Frame::Class)?;
        }
        if let Some(written) = methods.next() {
            return Err(self.differs(source.name.range(), Some(written.range())));
        }
        self.class_statements(source, python)?;
        self.class_bindings(source, python, is_data, &storage)
    }

    /// what the class body runs besides. module init takes what that binds off the class the
    /// python made, so what a statement holds is not read, but that each is there is
    fn class_statements(&self, source: &ast::StmtClassDef, python: &ast::StmtClassDef) -> Same {
        let run = |body: &'_ [Stmt]| -> Vec<(Discriminant<Stmt>, Option<String>, TextRange)> {
            effective(body)
                .into_iter()
                .filter(|statement| !is_string(statement))
                .filter_map(|statement| match statement {
                    Stmt::FunctionDef(_) | Stmt::AnnAssign(_) | Stmt::Assign(_) => None,
                    Stmt::ClassDef(class) => Some((
                        discriminant(statement),
                        Some(class.name.to_string()),
                        class.range,
                    )),
                    other => Some((discriminant(other), None, other.range())),
                })
                .collect()
        };
        let mut written = run(&python.body).into_iter();
        for (kind, name, range) in run(&source.body) {
            match written.next() {
                Some((other, other_name, _)) if kind == other && name == other_name => {}
                other => return Err(self.differs(range, other.map(|(_, _, range)| range))),
            }
        }
        match written.next() {
            Some((_, _, range)) => Err(self.differs(source.name.range(), Some(range))),
            None => Ok(()),
        }
    }

    /// what the class body binds besides its methods. module init takes each of these off the
    /// class the python made, so what one is worth is not read. what the lowering reads of a
    /// value is whether it is a literal, and a data class's defaults
    fn class_bindings(
        &self,
        source: &ast::StmtClassDef,
        python: &ast::StmtClassDef,
        is_data: bool,
        storage: &[(&ast::ExprName, &Expr)],
    ) -> Same {
        let is_storage = |target: &Expr| {
            matches!(target, Expr::Name(name)
                if storage.iter().any(|(declared, _)| std::ptr::eq(*declared, name)))
        };
        let mut written = class_targets(&python.body).into_iter();
        for (target, value, range) in class_targets(&source.body) {
            if is_storage(target) {
                continue;
            }
            let Some((other, written_value, written_range)) = written.next() else {
                return Err(self.differs(range, None));
            };
            let named = match (target, other) {
                (Expr::Name(target), Expr::Name(other)) => target.id == other.id,
                (target, other) => !target.is_name_expr() && !other.is_name_expr(),
            };
            match (value, written_value) {
                _ if !named => return Err(self.differs(range, Some(written_range))),
                (None, None) => {}
                (Some(value), Some(written)) => {
                    let read = self.expr(value, written);
                    if is_data || crate::plainly_not_a_descriptor(value) {
                        read?;
                    }
                }
                _ => return Err(self.differs(range, Some(written_range))),
            }
        }
        match written.next() {
            Some((_, _, range)) => Err(self.differs(source.name.range(), Some(range))),
            None => Ok(()),
        }
    }

    /// the `__init__` the python gives `source` to store what its accessor blocks start as
    fn storing_init(
        &self,
        source: &ast::StmtClassDef,
        storage: &[(&ast::ExprName, &Expr)],
        python: &ast::StmtFunctionDef,
    ) -> Same {
        let differs = || self.differs(source.name.range(), Some(python.range()));
        let parameters: Vec<_> = python.parameters.iter().collect();
        let [receiver] = parameters.as_slice() else {
            return Err(differs());
        };
        let body = effective(&python.body);
        if body.len() != storage.len() {
            return Err(differs());
        }
        for ((name, value), statement) in storage.iter().zip(body) {
            let Stmt::AnnAssign(ast::StmtAnnAssign {
                target,
                value: Some(written),
                ..
            }) = statement
            else {
                return Err(differs());
            };
            let Expr::Attribute(attribute) = target.as_ref() else {
                return Err(differs());
            };
            if !is_name(&attribute.value, receiver.name().as_str())
                || mangled(Some(&source.name), &attribute.attr)
                    != mangled(Some(&source.name), &name.id)
            {
                return Err(differs());
            }
            self.expr(value, written)?;
        }
        Ok(())
    }

    /// the decorators of a class that stand for what the class is, and whether it is a data class
    fn class_markers(&self, source: &ast::StmtClassDef) -> Lowered<(Vec<Modifier>, bool)> {
        let Questions { db, model, .. } = self.questions;
        let modifiers = source
            .decorator_list
            .iter()
            .map(|decorator| class_modifier(db, model, decorator))
            .collect::<Lowered<Vec<_>>>()?;
        let is_data = modifiers
            .iter()
            .any(|modifier| matches!(modifier, Modifier::DataClass));
        Ok((modifiers, is_data))
    }

    fn class_decorators(&self, source: &ast::StmtClassDef, python: &ast::StmtClassDef) -> Same {
        let (modifiers, _) = self.class_markers(source)?;
        // what the runtime is told of a class with type parameters, module init tells it of the
        // emitted one
        let mut written = python.decorator_list.iter().filter(|decorator| {
            !(source.type_params.is_some() && calls(&decorator.expression, helper::VARIANCE))
        });
        for (decorator, modifier) in source.decorator_list.iter().zip(modifiers) {
            let same = match modifier {
                Modifier::Erased => continue,
                Modifier::DataClass => {
                    let frozen = is_name(&decorator.expression, "frozen_data_class");
                    // below 3.13 the slots of a class whose body can reach `__class__` are the
                    // runtime's to add, over a dataclass that adds none
                    match written.next() {
                        Some(slots) if is_name(&slots.expression, helper::DATACLASS_SLOTS) => {
                            written.next().is_some_and(|written| {
                                is_data_class(&written.expression, frozen, false)
                            })
                        }
                        Some(written) => is_data_class(&written.expression, frozen, true),
                        None => false,
                    }
                }
                Modifier::Apply(applied) => written
                    .next()
                    .is_some_and(|written| reads(&written.expression, &applied)),
                Modifier::Written(_) => written.next().is_some_and(|written| {
                    self.expr(&decorator.expression, &written.expression)
                        .is_ok()
                }),
            };
            if !same {
                return Err(self.differs(decorator.range(), None));
            }
        }
        match written.next() {
            Some(extra) => Err(self.differs(source.name.range(), Some(extra.range()))),
            None => Ok(()),
        }
    }

    fn class_header(&self, source: &ast::StmtClassDef, python: &ast::StmtClassDef) -> Same {
        // before python 3.12 a class with type parameters is written with a `Generic` base for
        // them, which module init gives the emitted class
        let spelled_out = source.type_params.is_some() && python.type_params.is_none();
        let bases: Vec<&Expr> = python
            .bases()
            .iter()
            .filter(|base| {
                !(spelled_out
                    && matches!(base, Expr::Subscript(node) if is_name(&node.value, "Generic")))
            })
            .collect();
        if bases.len() != source.bases().len() {
            return Err(self.differs(source.name.range(), Some(python.name.range())));
        }
        for (base, written) in source.bases().iter().zip(bases) {
            self.expr(base, written)?;
        }
        self.keywords(source.keywords(), python.keywords(), source.name.range())
    }

    fn function(
        &self,
        source: &ast::StmtFunctionDef,
        python: &ast::StmtFunctionDef,
        frame: Frame,
    ) -> Same {
        if source.is_async != python.is_async {
            return Err(self.differs(source.name.range(), Some(python.name.range())));
        }
        self.function_decorators(source, python, frame)?;
        let mut prologue = self.parameters(&source.parameters, &python.parameters)?;
        let Questions {
            model,
            written,
            soundness,
            ..
        } = &self.questions;
        prologue.checked = soundness
            .parameters(source)
            .iter()
            .map(|(name, check)| (name.as_str(), check))
            .collect();
        prologue.operand = model.operand_guard(source).map(|(operand, plan)| {
            let name = by_transforms::python_parameter_name(&source.parameters, operand, *written);
            (name.to_string(), plan)
        });
        prologue.underscore = crate::underscore_bound_at_entry(&source.parameters, *written);
        self.within(source.type_params.as_deref(), || {
            self.body(&source.body, &python.body, prologue, source)
        })
    }

    fn function_decorators(
        &self,
        source: &ast::StmtFunctionDef,
        python: &ast::StmtFunctionDef,
        frame: Frame,
    ) -> Same {
        let Questions { db, model, .. } = self.questions;
        let mut written = python.decorator_list.as_slice();
        // the innermost, which is given the function before anything the source wrote is
        if frame == Frame::Function
            && let [rest @ .., innermost] = written
            && let Some(given) = given_to_a_definition(&innermost.expression)
        {
            self.per_iteration.borrow_mut().insert(source.range, given);
            written = rest;
        }
        let mut written = written.iter();
        if frame == Frame::Class
            && source
                .decorator_list
                .iter()
                .any(|decorator| crate::forwards_to_an_implementation(db, model, decorator))
        {
            let wrapper = Decorator::name(by_transforms::runtime::abstract_member_wrapper());
            if !written
                .next()
                .is_some_and(|written| reads(&written.expression, &wrapper))
            {
                return Err(self.differs(source.name.range(), None));
            }
        }
        for decorator in &source.decorator_list {
            let same = if is_written_decorator(db, model, decorator)
                || decorator.expression.is_attribute_expr()
            {
                written.next().is_some_and(|written| {
                    self.expr(&decorator.expression, &written.expression)
                        .is_ok()
                })
            } else {
                match function_modifier(db, model, decorator)? {
                    Modifier::Erased | Modifier::DataClass => continue,
                    Modifier::Apply(applied) | Modifier::Written(applied) => written
                        .next()
                        .is_some_and(|written| reads(&written.expression, &applied)),
                }
            };
            if !same {
                return Err(self.differs(decorator.range(), None));
            }
        }
        match written.next() {
            Some(extra) => Err(self.differs(source.name.range(), Some(extra.range()))),
            None => Ok(()),
        }
    }

    /// the parameters, and what the python evaluates of them in the body
    fn parameters(
        &self,
        source: &ast::Parameters,
        python: &ast::Parameters,
    ) -> Lowered<Prologue<'_>> {
        let written = self.questions.written;
        let differs = || self.differs(source.range, Some(python.range));
        let named = |parameter: &ast::Parameter, other: &ast::Parameter| {
            by_transforms::python_parameter_name(source, parameter, written) == other.name.id
        };
        let mut prologue = Prologue::default();
        let positional: Vec<_> = source.posonlyargs.iter().chain(&source.args).collect();
        let written_positional: Vec<_> = python.posonlyargs.iter().chain(&python.args).collect();
        if positional.len() != written_positional.len()
            || source.kwonlyargs.len() != python.kwonlyargs.len()
            || by_transforms::positional_only_count(source, written) != python.posonlyargs.len()
        {
            return Err(differs());
        }
        for (parameter, other) in positional
            .into_iter()
            .zip(written_positional)
            .chain(source.kwonlyargs.iter().zip(&python.kwonlyargs))
        {
            if !named(&parameter.parameter, &other.parameter) {
                return Err(differs());
            }
            self.default(parameter, other, &mut prologue)?;
        }
        for (parameter, other) in [
            (&source.vararg, &python.vararg),
            (&source.kwarg, &python.kwarg),
        ] {
            match (parameter, other) {
                (None, None) => {}
                (Some(parameter), Some(other)) if named(parameter, other) => {}
                _ => return Err(differs()),
            }
        }
        Ok(prologue)
    }

    fn default(
        &self,
        source: &ParameterWithDefault,
        python: &ParameterWithDefault,
        prologue: &mut Prologue<'_>,
    ) -> Same {
        let differs = || self.differs(source.range, Some(python.range));
        let name = python.parameter.name.to_string();
        let marker = match python.default.as_deref() {
            Some(Expr::Name(marker)) => Some(marker.id.to_string()),
            _ => None,
        };
        match (source.default.as_deref(), python.default.as_deref()) {
            (None, None) => Ok(()),
            (None, Some(written)) => {
                match crate::inherited_default(self.questions.model, source)? {
                    Some(inherited)
                        if crate::literal_value(written).as_ref() == Some(&inherited) =>
                    {
                        Ok(())
                    }
                    // a call that leaves the argument out is handed to the interpreted
                    // definition, which raises, so what it raises is not read
                    None if let Some(marker) = marker => {
                        prologue.required.push((name, marker));
                        Ok(())
                    }
                    _ => Err(differs()),
                }
            }
            (Some(_), None) => Err(differs()),
            (Some(default), Some(written)) => {
                if ast::helpers::is_immutable_scalar_default(default) {
                    return self.expr(default, written);
                }
                // a call that leaves the argument out is handed to the interpreted definition,
                // which evaluates the default, so what it is written as is not read
                let marker = marker.ok_or_else(differs)?;
                prologue.defaults.push((name, marker));
                Ok(())
            }
        }
    }

    // ── statements ──────────────────────────────────────────────────────────

    fn body(
        &self,
        source: &[Stmt],
        python: &[Stmt],
        mut prologue: Prologue<'_>,
        function: &ast::StmtFunctionDef,
    ) -> Same {
        let mut source = effective(source);
        let mut python = effective(python);
        if let Some(docstring) = source.first().copied().filter(|first| is_string(first)) {
            let written = python
                .first()
                .copied()
                .ok_or_else(|| self.differs(docstring.range(), None))?;
            self.stmt(docstring, &[written])?;
            source.remove(0);
            python.remove(0);
        }
        let mut python = python.as_slice();
        while !prologue.is_empty() {
            let Some((first, rest)) = python.split_first() else {
                return Err(self.differs(function.name.range(), None));
            };
            if !self.takes(&mut prologue, first) {
                return Err(self.differs(function.name.range(), Some(first.range())));
            }
            python = rest;
        }
        if let Some((first, rest)) = python.split_first()
            && prologue.underscore.is_some()
            && self.takes(&mut prologue, first)
        {
            python = rest;
        }
        self.stmts(&source, python)
    }

    /// whether `statement` is one of those `prologue` expects, which it then no longer does
    fn takes(&self, prologue: &mut Prologue<'_>, statement: &Stmt) -> bool {
        match statement {
            Stmt::If(node) if node.elif_else_clauses.is_empty() => {
                let [body] = node.body.as_slice() else {
                    return false;
                };
                // `if x is _MISSING: …`
                if let Some((name, marker)) = identity_test(&node.test) {
                    let at = |expected: &[(String, String)]| {
                        expected
                            .iter()
                            .position(|(other, of)| other == name && of == marker)
                    };
                    return match body {
                        Stmt::Assign(assign)
                            if let [target] = assign.targets.as_slice()
                                && is_name(target, name)
                                && let Some(at) = at(&prologue.defaults) =>
                        {
                            prologue.defaults.remove(at);
                            true
                        }
                        Stmt::Raise(_) if let Some(at) = at(&prologue.required) => {
                            prologue.required.remove(at);
                            true
                        }
                        _ => false,
                    };
                }
                // `if not isinstance(other, int): return NotImplemented`
                let returns = matches!(body, Stmt::Return(node)
                    if node.value.as_deref().is_some_and(|value| is_name(value, "NotImplemented")));
                let found = returns
                    && prologue.operand.as_ref().is_some_and(|(operand, plan)| {
                        self.tests_operand(&node.test, operand, plan)
                    });
                if found {
                    prologue.operand = None;
                }
                found
            }
            Stmt::Assign(assign)
                if let [target] = assign.targets.as_slice()
                    && is_name(target, "_")
                    && let Some(parameter) = &prologue.underscore
                    && is_name(&assign.value, parameter) =>
            {
                prologue.underscore = None;
                true
            }
            Stmt::Expr(node) => {
                let found = prologue.checked.iter().position(|(name, check)| {
                    self.checked_by(&node.value, helper::CHECK, check)
                        .is_some_and(|value| is_name(value, name))
                });
                match found {
                    Some(at) => {
                        prologue.checked.remove(at);
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        }
    }

    /// whether `test` is `not isinstance(operand, C)` of the class `plan` names
    fn tests_operand(&self, test: &Expr, operand: &str, plan: &ParametricIsPlan) -> bool {
        let Expr::UnaryOp(negated) = test else {
            return false;
        };
        let ParametricIsPlan::Isinstance(TargetSpelling::Rebuilt(class)) = plan else {
            return false;
        };
        negated.op == ast::UnaryOp::Not
            && matches!(arguments_of(&negated.operand, "isinstance"), Some([tested, against])
                if is_name(tested, operand) && self.spells(class, against))
    }

    fn block(&self, source: &[Stmt], python: &[Stmt]) -> Same {
        self.stmts(&effective(source), &effective(python))
    }

    fn stmts(&self, source: &[&Stmt], mut python: &[&Stmt]) -> Same {
        for statement in source {
            let taken = self.stmt(statement, python)?;
            python = &python[taken..];
        }
        match (source.last(), python.first()) {
            (_, None) => Ok(()),
            (Some(last), Some(extra)) => Err(self.differs(last.range(), Some(extra.range()))),
            (None, Some(extra)) => Err(Decline::new(format!(
                "`{}` is written where the source holds nothing",
                one_line(self.python, extra.range())
            ))),
        }
    }

    /// how many of the statements `python` begins with are `source`
    fn stmt(&self, source: &Stmt, python: &[&Stmt]) -> Lowered<usize> {
        if let Stmt::Let(node) = source {
            return self.let_statement(node, python);
        }
        if let Stmt::Match(node) = source
            && node
                .cases
                .iter()
                .any(|case| conjuncts(&case.pattern).len() > 1)
        {
            return self.conjunctive_match(node, python);
        }
        let Some(first) = python.first() else {
            return Err(self.differs(source.range(), None));
        };
        self.one(source, first)?;
        Ok(1)
    }

    fn let_statement(&self, source: &ast::StmtLet, python: &[&Stmt]) -> Lowered<usize> {
        let differs = |at: usize| self.differs(source.range, python.get(at).map(Ranged::range));
        if source.orelse.is_empty() {
            let (taken, node, subject) = match python {
                // a value more than one pattern is matched against is held under a name
                [
                    Stmt::Assign(held),
                    Stmt::Match(node),
                    Stmt::Delete(dropped),
                    ..,
                ] if let [Expr::Name(name)] = held.targets.as_slice()
                    && is_name(&node.subject, &name.id)
                    && matches!(dropped.targets.as_slice(), [target] if is_name(target, &name.id)) =>
                {
                    (3, node, &held.value)
                }
                [Stmt::Match(node), ..] => (1, node, &node.subject),
                _ => return Err(differs(0)),
            };
            self.expr(&source.value, subject)?;
            let body = self.only_case(source.range, &source.pattern, node)?;
            return if effective(body).is_empty() {
                Ok(taken)
            } else {
                Err(differs(0))
            };
        }
        // the `else` runs where the pattern did not match, which a name says
        let [
            Stmt::Assign(unmatched),
            Stmt::Match(node),
            Stmt::If(otherwise),
            Stmt::Delete(dropped),
            ..,
        ] = python
        else {
            return Err(differs(0));
        };
        let [Expr::Name(selector)] = unmatched.targets.as_slice() else {
            return Err(differs(0));
        };
        self.expr(&source.value, &node.subject)?;
        let body = self.only_case(source.range, &source.pattern, node)?;
        let sets = matches!(effective(body).as_slice(), [Stmt::Assign(assign)]
            if matches!(assign.targets.as_slice(), [target] if is_name(target, &selector.id))
                && is_int(&assign.value, 1));
        let drops = matches!(dropped.targets.as_slice(), [target] if is_name(target, &selector.id));
        if !is_int(&unmatched.value, 0) || !sets || !selects(otherwise, &selector.id, 0) || !drops {
            return Err(differs(2));
        }
        self.block(&source.orelse, &otherwise.body)?;
        Ok(4)
    }

    /// the body of the one case `node` has, which matches `pattern`, with each pattern of a
    /// conjunction matched by a `match` of its own in the body of the one before it
    fn only_case<'p>(
        &self,
        source: TextRange,
        pattern: &Pattern,
        node: &'p ast::StmtMatch,
    ) -> Lowered<&'p [Stmt]> {
        match self.matched(source, pattern, node)? {
            (body, None) => Ok(body),
            (_, Some(_)) => Err(self.differs(source, Some(node.range))),
        }
    }

    /// the body and the guard of the innermost `match` of those that match `pattern`
    fn matched<'p>(
        &self,
        source: TextRange,
        pattern: &Pattern,
        mut node: &'p ast::StmtMatch,
    ) -> Lowered<(&'p [Stmt], Option<&'p Expr>)> {
        let conjuncts = conjuncts(pattern);
        for (at, conjunct) in conjuncts.iter().enumerate() {
            let [case] = node.cases.as_slice() else {
                break;
            };
            self.pattern(conjunct, &case.pattern)?;
            if at + 1 == conjuncts.len() {
                return Ok((&case.body, case.guard.as_deref()));
            }
            match (&*node.subject, case.body.as_slice()) {
                (Expr::Name(subject), [Stmt::Match(next)])
                    if case.guard.is_none() && is_name(&next.subject, &subject.id) =>
                {
                    node = next;
                }
                _ => break,
            }
        }
        Err(self.differs(source, Some(node.range)))
    }

    /// a `match` one of whose cases is a conjunction, which is written as a case after another
    /// and a name saying which of them matched
    fn conjunctive_match(&self, source: &ast::StmtMatch, python: &[&Stmt]) -> Lowered<usize> {
        let differs = || self.differs(source.range, python.first().map(Ranged::range));
        let [
            Stmt::Assign(held),
            Stmt::Assign(unmatched),
            Stmt::If(cases),
            Stmt::Delete(selector_dropped),
            Stmt::Delete(subject_dropped),
            ..,
        ] = python
        else {
            return Err(differs());
        };
        let ([Expr::Name(subject)], [Expr::Name(selector)]) =
            (held.targets.as_slice(), unmatched.targets.as_slice())
        else {
            return Err(differs());
        };
        let drops = |dropped: &ast::StmtDelete, name: &ast::ExprName| matches!(dropped.targets.as_slice(), [target] if is_name(target, &name.id));
        let always = matches!(&*cases.test, Expr::BooleanLiteral(test) if test.value)
            && cases.elif_else_clauses.is_empty();
        let body = effective(&cases.body);
        if !always
            || !is_int(&unmatched.value, 0)
            || !drops(selector_dropped, selector)
            || !drops(subject_dropped, subject)
            || body.len() != 2 * source.cases.len()
        {
            return Err(differs());
        }
        self.expr(&source.subject, &held.value)?;
        let (steps, _) = body.as_chunks::<2>();
        for ((case, at), steps) in source.cases.iter().zip(1_usize..).zip(steps) {
            let [Stmt::If(tried), Stmt::If(chosen)] = steps else {
                return Err(differs());
            };
            let [Stmt::Match(node)] = tried.body.as_slice() else {
                return Err(differs());
            };
            if !is_name(&node.subject, &subject.id)
                || !selects(tried, &selector.id, 0)
                || !selects(chosen, &selector.id, at)
            {
                return Err(differs());
            }
            let (matched, guard) = self.matched(case.pattern.range(), &case.pattern, node)?;
            self.option(case.guard.as_deref(), guard, case.range)?;
            let sets = matches!(matched, [Stmt::Assign(assign)]
                if matches!(assign.targets.as_slice(), [target] if is_name(target, &selector.id))
                    && is_int(&assign.value, at));
            if !sets {
                return Err(differs());
            }
            self.block(&case.body, &chosen.body)?;
        }
        Ok(5)
    }

    fn one(&self, source: &Stmt, python: &Stmt) -> Same {
        let differs = || self.differs(source.range(), Some(python.range()));
        match (source, python) {
            (Stmt::Expr(source), Stmt::Expr(python)) => self.expr(&source.value, &python.value),
            (Stmt::Return(source), Stmt::Return(python)) => self.option(
                source.value.as_deref(),
                python.value.as_deref(),
                source.range,
            ),
            (Stmt::Assign(source), Stmt::Assign(python)) => {
                self.exprs(&source.targets, &python.targets, source.range)?;
                self.expr(&source.value, &python.value)
            }
            (Stmt::Assign(source), Stmt::AnnAssign(python))
                if let [target] = source.targets.as_slice()
                    && let Some(value) = &python.value =>
            {
                self.expr(target, &python.target)?;
                self.expr(&source.value, value)
            }
            (Stmt::AnnAssign(source), Stmt::AnnAssign(python)) => {
                self.expr(&source.target, &python.target)?;
                self.option(
                    source.value.as_deref(),
                    python.value.as_deref(),
                    source.range,
                )
            }
            (Stmt::AnnAssign(source), Stmt::Assign(python))
                if let [target] = python.targets.as_slice()
                    && let Some(value) = &source.value =>
            {
                self.expr(&source.target, target)?;
                self.expr(value, &python.value)
            }
            (Stmt::AugAssign(source), Stmt::AugAssign(python)) => {
                self.same(source.op == python.op, source, python)?;
                self.expr(&source.target, &python.target)?;
                self.expr(&source.value, &python.value)
            }
            (Stmt::Delete(source), Stmt::Delete(python)) => {
                self.exprs(&source.targets, &python.targets, source.range)
            }
            (Stmt::Raise(source), Stmt::Raise(python)) => {
                self.option(source.exc.as_deref(), python.exc.as_deref(), source.range)?;
                self.option(
                    source.cause.as_deref(),
                    python.cause.as_deref(),
                    source.range,
                )
            }
            (Stmt::Assert(source), Stmt::Assert(python)) => {
                self.expr(&source.test, &python.test)?;
                self.option(source.msg.as_deref(), python.msg.as_deref(), source.range)
            }
            (Stmt::Global(source), Stmt::Global(python)) => self.same(
                source.names.len() == python.names.len()
                    && source.names.iter().zip(&python.names).all(|(name, other)| {
                        self.questions.private.bound_as(name) == other.as_str()
                    }),
                source,
                python,
            ),
            (Stmt::Nonlocal(source), Stmt::Nonlocal(python)) => self.same(
                identifiers(&source.names) == identifiers(&python.names),
                source,
                python,
            ),
            (Stmt::Import(source), Stmt::Import(python)) => self.same(
                aliases(&source.names) == aliases(&python.names),
                source,
                python,
            ),
            (Stmt::ImportFrom(source), Stmt::ImportFrom(python)) => self.same(
                source.module.as_deref() == python.module.as_deref()
                    && source.level == python.level
                    && aliases(&source.names) == aliases(&python.names),
                source,
                python,
            ),
            (Stmt::Break(source), Stmt::Break(_)) => {
                if source.value.is_none() {
                    Ok(())
                } else {
                    Err(differs())
                }
            }
            (Stmt::Continue(_), Stmt::Continue(_)) => Ok(()),
            (Stmt::If(source), Stmt::If(python)) => self.if_statement(source, python),
            (Stmt::While(source), Stmt::While(python)) => {
                self.expr(&source.test, &python.test)?;
                self.block(&source.body, &python.body)?;
                self.block(&source.orelse, &python.orelse)
            }
            (Stmt::For(source), Stmt::For(python)) => self.for_statement(source, python),
            (Stmt::With(source), Stmt::With(python)) => {
                if source.is_async != python.is_async || source.items.len() != python.items.len() {
                    return Err(differs());
                }
                for (item, other) in source.items.iter().zip(&python.items) {
                    self.expr(&item.context_expr, &other.context_expr)?;
                    self.option(
                        item.optional_vars.as_deref(),
                        other.optional_vars.as_deref(),
                        item.range,
                    )?;
                }
                self.block(&source.body, &python.body)
            }
            (Stmt::Try(source), Stmt::Try(python)) => {
                if source.is_star != python.is_star
                    || source.handlers.len() != python.handlers.len()
                {
                    return Err(differs());
                }
                self.block(&source.body, &python.body)?;
                for (handler, other) in source.handlers.iter().zip(&python.handlers) {
                    let ast::ExceptHandler::ExceptHandler(handler) = handler;
                    let ast::ExceptHandler::ExceptHandler(other) = other;
                    self.same(
                        handler.name.as_deref() == other.name.as_deref(),
                        handler,
                        other,
                    )?;
                    self.option(
                        handler.type_.as_deref(),
                        other.type_.as_deref(),
                        handler.range,
                    )?;
                    self.block(&handler.body, &other.body)?;
                }
                self.block(&source.orelse, &python.orelse)?;
                self.block(&source.finalbody, &python.finalbody)
            }
            (Stmt::Match(source), Stmt::Match(python)) => {
                self.expr(&source.subject, &python.subject)?;
                if source.cases.len() != python.cases.len() {
                    return Err(differs());
                }
                for (case, other) in source.cases.iter().zip(&python.cases) {
                    self.pattern(&case.pattern, &other.pattern)?;
                    self.option(case.guard.as_deref(), other.guard.as_deref(), case.range)?;
                    self.block(&case.body, &other.body)?;
                }
                Ok(())
            }
            (Stmt::FunctionDef(source), Stmt::FunctionDef(python)) => {
                self.same(source.name.id == python.name.id, &source.name, &python.name)?;
                self.function(source, python, Frame::Function)
            }
            _ => Err(differs()),
        }
    }

    fn if_statement(&self, source: &ast::StmtIf, python: &ast::StmtIf) -> Same {
        self.expr(&source.test, &python.test)?;
        self.block(&source.body, &python.body)?;
        if source.elif_else_clauses.len() != python.elif_else_clauses.len() {
            return Err(self.differs(source.range, Some(python.range)));
        }
        for (clause, other) in source
            .elif_else_clauses
            .iter()
            .zip(&python.elif_else_clauses)
        {
            self.option(clause.test.as_ref(), other.test.as_ref(), clause.range)?;
            self.block(&clause.body, &other.body)?;
        }
        Ok(())
    }

    fn for_statement(&self, source: &ast::StmtFor, python: &ast::StmtFor) -> Same {
        self.same(source.is_async == python.is_async, source, python)?;
        self.expr(&source.target, &python.target)?;
        self.iterable(&source.iter, &python.iter, source.is_async)?;
        let mut body = effective(&python.body);
        if let Some(pattern) = source.pattern.as_deref() {
            // the element is matched at the top of the body, and the name it was held under
            // dropped
            let differs = || self.differs(pattern.range(), Some(python.target.range()));
            let Expr::Name(binder) = source.target.as_ref() else {
                return Err(differs());
            };
            let [Stmt::Match(node), Stmt::Delete(dropped), ..] = body.as_slice() else {
                return Err(differs());
            };
            let drops =
                matches!(dropped.targets.as_slice(), [target] if is_name(target, &binder.id));
            if !is_name(&node.subject, &binder.id)
                || !drops
                || !effective(self.only_case(pattern.range(), pattern, node)?).is_empty()
            {
                return Err(differs());
            }
            body.drain(..2);
        }
        self.stmts(&effective(&source.body), &body)?;
        self.block(&source.orelse, &python.orelse)
    }

    // ── patterns ────────────────────────────────────────────────────────────

    fn pattern(&self, source: &Pattern, python: &Pattern) -> Same {
        let differs = || self.differs(source.range(), Some(python.range()));
        match (source, python) {
            (Pattern::MatchValue(source), Pattern::MatchValue(python)) => {
                self.expr(&source.value, &python.value)
            }
            (Pattern::MatchSingleton(source), Pattern::MatchSingleton(python)) => {
                self.same(source.value == python.value, source, python)
            }
            (Pattern::MatchSequence(source), Pattern::MatchSequence(python)) => {
                self.patterns(&source.patterns, &python.patterns, source.range)
            }
            (Pattern::MatchOr(source), Pattern::MatchOr(python)) => {
                self.patterns(&source.patterns, &python.patterns, source.range)
            }
            (Pattern::MatchStar(source), Pattern::MatchStar(python)) => self.same(
                source.name.as_deref() == python.name.as_deref(),
                source,
                python,
            ),
            (Pattern::MatchAs(source), Pattern::MatchAs(python)) => {
                self.same(
                    source.name.as_deref() == python.name.as_deref(),
                    source,
                    python,
                )?;
                match (source.pattern.as_deref(), python.pattern.as_deref()) {
                    (None, None) => Ok(()),
                    (Some(source), Some(python)) => self.pattern(source, python),
                    _ => Err(differs()),
                }
            }
            (Pattern::MatchMapping(source), Pattern::MatchMapping(python)) => {
                self.same(
                    source.find_rest().map(ast::Identifier::as_str)
                        == python.find_rest().map(ast::Identifier::as_str),
                    source,
                    python,
                )?;
                let (source_keys, source_patterns): (Vec<_>, Vec<_>) =
                    source.key_pattern_pairs().unzip();
                let (python_keys, python_patterns): (Vec<_>, Vec<_>) =
                    python.key_pattern_pairs().unzip();
                if source_keys.len() != python_keys.len() {
                    return Err(self.differs(source.range, None));
                }
                for (source_key, python_key) in source_keys.into_iter().zip(python_keys) {
                    self.expr(source_key, python_key)?;
                }
                self.pattern_refs(&source_patterns, &python_patterns, source.range)
            }
            (Pattern::MatchClass(source), Pattern::MatchClass(python)) => {
                self.expr(&source.cls, &python.cls)?;
                let source_positionals: Vec<_> = source.arguments.iter_positionals().collect();
                let python_positionals: Vec<_> = python.arguments.iter_positionals().collect();
                let written = without_wildcards(&source_positionals, &python_positionals);
                self.pattern_refs(
                    &source
                        .arguments
                        .iter_positionals()
                        .filter(|pattern| !pattern.is_match_star())
                        .collect::<Vec<_>>(),
                    &written,
                    source.range,
                )?;
                if source.arguments.iter_keywords().count()
                    != python.arguments.iter_keywords().count()
                {
                    return Err(differs());
                }
                for (keyword, other) in source
                    .arguments
                    .iter_keywords()
                    .zip(python.arguments.iter_keywords())
                {
                    self.same(keyword.attr.id == other.attr.id, keyword, other)?;
                    self.pattern(&keyword.pattern, &other.pattern)?;
                }
                Ok(())
            }
            _ => Err(differs()),
        }
    }

    fn patterns(&self, source: &[Pattern], python: &[Pattern], range: TextRange) -> Same {
        self.pattern_refs(
            &source.iter().collect::<Vec<_>>(),
            &python.iter().collect::<Vec<_>>(),
            range,
        )
    }

    fn pattern_refs(&self, source: &[&Pattern], python: &[&Pattern], range: TextRange) -> Same {
        if source.len() != python.len() {
            return Err(self.differs(range, None));
        }
        source
            .iter()
            .zip(python)
            .try_for_each(|(source, python)| self.pattern(source, python))
    }

    // ── expressions ─────────────────────────────────────────────────────────

    fn exprs(&self, source: &[Expr], python: &[Expr], range: TextRange) -> Same {
        if source.len() != python.len() {
            return Err(self.differs(range, None));
        }
        source
            .iter()
            .zip(python)
            .try_for_each(|(source, python)| self.expr(source, python))
    }

    fn option(&self, source: Option<&Expr>, python: Option<&Expr>, range: TextRange) -> Same {
        match (source, python) {
            (None, None) => Ok(()),
            (Some(source), Some(python)) => self.expr(source, python),
            (source, python) => Err(self.differs(
                source.map_or(range, Ranged::range),
                python.map(Ranged::range),
            )),
        }
    }

    /// what a loop draws from, with the check of each element the lowering makes
    fn iterable(&self, source: &Expr, python: &Expr, is_async: bool) -> Same {
        let helper = if is_async {
            helper::AITER
        } else {
            helper::ITER
        };
        let check = self.questions.soundness.elements(source);
        let drawn = self.checked(source, python, helper, check, |made| &mut made.elements);
        self.expr(source, drawn)
    }

    /// what `python` checks through `helper`, where what it is written for is to be checked as
    /// `check` says. a check other than that is noted, and the lowering makes the python's
    fn checked<'e>(
        &self,
        source: &Expr,
        python: &'e Expr,
        helper: &str,
        check: Option<&SiteCheck>,
        noted: impl Fn(&mut Made) -> &mut Checks,
    ) -> &'e Expr {
        if let Some(check) = check {
            if let Some(value) = self.checked_by(python, helper, check) {
                return value;
            }
            // which no lowering makes, and refuses
            if matches!(check.plan, CheckKind::Parametric { .. }) {
                return python;
            }
            noted(&mut self.made.borrow_mut())
                .left_out
                .insert(source.range());
        }
        if let Some([value, classes]) = arguments_of(python, helper)
            && self.names_classes(classes)
        {
            noted(&mut self.made.borrow_mut())
                .made
                .insert(source.range(), classes.clone());
            return value;
        }
        python
    }

    /// whether `python` is what a soundness check is made against: a class read from the module,
    /// `type(None)`, or several of them
    fn names_classes(&self, python: &Expr) -> bool {
        match python {
            Expr::Name(_) | Expr::Attribute(_) => self.evaluates_from_the_module(python),
            Expr::Tuple(node) => node.elts.iter().all(|class| self.names_classes(class)),
            _ => is_none_type(python),
        }
    }

    /// the value `python` checks through `helper`, where it makes `check`
    fn checked_by<'e>(
        &self,
        python: &'e Expr,
        helper: &str,
        check: &SiteCheck,
    ) -> Option<&'e Expr> {
        let (value, target) = if check.once_bound.is_empty() {
            let [value, target] = arguments_of(python, helper)? else {
                return None;
            };
            (value, target)
        } else {
            let [_, value, through, Expr::Lambda(target)] =
                arguments_of(python, helper::ONCE_BOUND)?
            else {
                return None;
            };
            is_name(through, helper).then_some(())?;
            (value, &*target.body)
        };
        let CheckKind::Isinstance(classes) = &check.plan else {
            return None;
        };
        self.spells(&classes.spelling(), target).then_some(value)
    }

    /// whether `python` is `spelling`, with each module in it under its own name
    fn spells(&self, spelling: &RuntimeSpelling, python: &Expr) -> bool {
        let spelled = spelling.spelled(
            |symbol| self.questions.private.bound_as(symbol).to_owned(),
            |_| String::new(),
            ToOwned::to_owned,
        );
        ruff_python_parser::parse_expression(&spelled)
            .is_ok_and(|parsed| ComparableExpr::from(parsed.expr()) == ComparableExpr::from(python))
    }

    fn expr(&self, source: &Expr, python: &Expr) -> Same {
        let check = self.questions.soundness.value(source);
        let value = self.checked(source, python, helper::CHECK, check, |made| {
            &mut made.values
        });
        self.value(source, value)
    }

    fn value(&self, source: &Expr, python: &Expr) -> Same {
        let differs = || self.differs(source.range(), Some(python.range()));
        match (source, python) {
            (Expr::Name(source), Expr::Name(python)) => {
                self.same(self.name(source) == python.id.as_str(), source, python)
            }
            (Expr::Subscript(node), _) if self.questions.types.erases(&node.value) => {
                self.expr(&node.value, python)
            }
            (Expr::Compare(node), _)
                if let Some(test) = self.questions.types.type_test(node)? =>
            {
                self.type_test(node, &test, python)
            }
            (Expr::Lambda(_) | Expr::Generator(_), Expr::Call(call))
                if let Some((closure, given)) = given_to_an_expression(call) =>
            {
                self.per_iteration
                    .borrow_mut()
                    .insert(source.range(), given);
                self.value(source, closure)
            }
            (Expr::Attribute(source), Expr::Attribute(python)) => {
                self.same(
                    source.attr.id == python.attr.id && !source.optional,
                    &source.attr,
                    &python.attr,
                )?;
                self.expr(&source.value, &python.value)
            }
            (Expr::Subscript(source), Expr::Subscript(python)) => {
                self.expr(&source.value, &python.value)?;
                self.expr(&source.slice, &python.slice)
            }
            // `super.f` is `super().f`
            (Expr::Name(node), Expr::Call(call))
                if node.id.as_str() == "super"
                    && is_name(&call.func, "super")
                    && call.arguments.is_empty() =>
            {
                self.made.borrow_mut().supers.insert(source.range());
                Ok(())
            }
            (Expr::Call(source), Expr::Call(python)) => {
                self.callee(&source.func, &python.func)?;
                self.exprs(
                    &source.arguments.args,
                    &python.arguments.args,
                    source.range(),
                )?;
                self.keywords(
                    &source.arguments.keywords,
                    &python.arguments.keywords,
                    source.range(),
                )
            }
            (Expr::BinOp(source), Expr::BinOp(python)) => {
                self.same(source.op == python.op, source, python)?;
                self.expr(&source.left, &python.left)?;
                self.expr(&source.right, &python.right)
            }
            (Expr::UnaryOp(source), Expr::UnaryOp(python)) => {
                self.same(source.op == python.op, source, python)?;
                self.expr(&source.operand, &python.operand)
            }
            (Expr::BoolOp(source), Expr::BoolOp(python)) => {
                self.same(source.op == python.op, source, python)?;
                self.exprs(&source.values, &python.values, source.range)
            }
            (Expr::Compare(source), Expr::Compare(python)) => {
                self.same(source.ops == python.ops, source, python)?;
                self.exprs(&source.operands, &python.operands, source.range)
            }
            (Expr::If(source), Expr::If(python)) => {
                self.expr(&source.test, &python.test)?;
                self.expr(&source.body, &python.body)?;
                self.expr(&source.orelse, &python.orelse)
            }
            (Expr::Named(source), Expr::Named(python)) => {
                self.expr(&source.target, &python.target)?;
                self.expr(&source.value, &python.value)
            }
            (Expr::Lambda(source), Expr::Lambda(python)) => {
                let none = ast::Parameters::default();
                let prologue = self.parameters(
                    source.parameters.as_deref().unwrap_or(&none),
                    python.parameters.as_deref().unwrap_or(&none),
                )?;
                if !prologue.is_empty() {
                    return Err(differs());
                }
                self.expr(&source.body, &python.body)
            }
            (Expr::Tuple(source), Expr::Tuple(python)) => {
                self.exprs(&source.elts, &python.elts, source.range)
            }
            (Expr::List(source), Expr::List(python)) => {
                self.exprs(&source.elts, &python.elts, source.range)
            }
            (Expr::Set(source), Expr::Set(python)) => {
                self.exprs(&source.elts, &python.elts, source.range)
            }
            (Expr::Dict(source), Expr::Dict(python)) => {
                if source.items.len() != python.items.len() {
                    return Err(differs());
                }
                source
                    .items
                    .iter()
                    .zip(&python.items)
                    .try_for_each(|(item, other)| {
                        self.option(item.key.as_ref(), other.key.as_ref(), item.range())?;
                        self.expr(&item.value, &other.value)
                    })
            }
            (Expr::ListComp(source), Expr::ListComp(python)) => {
                self.generators(&source.generators, &python.generators, source.range)?;
                self.expr(&source.elt, &python.elt)
            }
            (Expr::SetComp(source), Expr::SetComp(python)) => {
                self.generators(&source.generators, &python.generators, source.range)?;
                self.expr(&source.elt, &python.elt)
            }
            (Expr::Generator(source), Expr::Generator(python)) => {
                self.generators(&source.generators, &python.generators, source.range)?;
                self.expr(&source.elt, &python.elt)
            }
            (Expr::DictComp(source), Expr::DictComp(python)) => {
                self.generators(&source.generators, &python.generators, source.range)?;
                self.option(source.key.as_deref(), python.key.as_deref(), source.range)?;
                self.expr(&source.value, &python.value)
            }
            (Expr::Await(source), Expr::Await(python)) => self.expr(&source.value, &python.value),
            (Expr::Yield(source), Expr::Yield(python)) => self.option(
                source.value.as_deref(),
                python.value.as_deref(),
                source.range,
            ),
            (Expr::YieldFrom(source), Expr::YieldFrom(python)) => {
                self.expr(&source.value, &python.value)
            }
            (Expr::Starred(source), Expr::Starred(python)) => {
                self.expr(&source.value, &python.value)
            }
            (Expr::Slice(source), Expr::Slice(python)) => {
                self.option(
                    source.lower.as_deref(),
                    python.lower.as_deref(),
                    source.range,
                )?;
                self.option(
                    source.upper.as_deref(),
                    python.upper.as_deref(),
                    source.range,
                )?;
                self.option(source.step.as_deref(), python.step.as_deref(), source.range)
            }
            (Expr::FString(source), Expr::FString(python)) => self.pieces(
                &fstring_pieces(source),
                &fstring_pieces(python),
                source.range,
            ),
            (
                Expr::StringLiteral(_)
                | Expr::BytesLiteral(_)
                | Expr::NumberLiteral(_)
                | Expr::BooleanLiteral(_)
                | Expr::NoneLiteral(_)
                | Expr::EllipsisLiteral(_),
                _,
            ) => self.same(
                ComparableExpr::from(source) == ComparableExpr::from(python),
                source,
                python,
            ),
            _ => Err(differs()),
        }
    }

    /// what a call calls, which the checker may have solved type arguments for
    fn callee(&self, source: &Expr, python: &Expr) -> Same {
        let Expr::Subscript(specialized) = python else {
            return self.expr(source, python);
        };
        if !matches!(source, Expr::Name(_) | Expr::Attribute(_))
            || self.expr(source, python).is_ok()
        {
            return self.expr(source, python);
        }
        self.expr(source, &specialized.value)?;
        if !self.evaluates_from_the_module(&specialized.slice) {
            return Err(self.differs(source.range(), Some(python.range())));
        }
        self.made
            .borrow_mut()
            .specialized
            .insert(source.range(), (*specialized.slice).clone());
        Ok(())
    }

    /// whether `python`, the type arguments of a specialization, is a type expression each name
    /// in which is read from the module
    fn evaluates_from_the_module(&self, python: &Expr) -> bool {
        match python {
            Expr::Name(name) => !self
                .type_parameters
                .borrow()
                .iter()
                .any(|parameter| parameter == name.id.as_str()),
            Expr::Attribute(node) => self.evaluates_from_the_module(&node.value),
            Expr::Subscript(node) => {
                self.evaluates_from_the_module(&node.value)
                    && self.evaluates_from_the_module(&node.slice)
            }
            Expr::Tuple(node) => node
                .elts
                .iter()
                .all(|element| self.evaluates_from_the_module(element)),
            Expr::BinOp(node) if node.op == ast::Operator::BitOr => {
                self.evaluates_from_the_module(&node.left)
                    && self.evaluates_from_the_module(&node.right)
            }
            Expr::Call(call) => {
                call.arguments.keywords.is_empty()
                    && self.evaluates_from_the_module(&call.func)
                    && call
                        .arguments
                        .args
                        .iter()
                        .all(|argument| self.evaluates_from_the_module(argument))
            }
            literal => literal.is_literal_expr(),
        }
    }

    /// the name a frame reads for `source`
    fn name<'n>(&'n self, source: &'n ast::ExprName) -> &'n str {
        let Questions { model, private, .. } = &self.questions;
        let name = source.id.as_str();
        if private.declares(name) && model.resolves_to_module_scope(source) == Some(true) {
            private.bound_as(name)
        } else {
            name
        }
    }

    fn keywords(&self, source: &[ast::Keyword], python: &[ast::Keyword], range: TextRange) -> Same {
        if source.len() != python.len() {
            return Err(self.differs(range, None));
        }
        source.iter().zip(python).try_for_each(|(source, python)| {
            self.same(
                source.arg.as_deref() == python.arg.as_deref(),
                source,
                python,
            )?;
            self.expr(&source.value, &python.value)
        })
    }

    fn generators(
        &self,
        source: &[ast::Comprehension],
        python: &[ast::Comprehension],
        range: TextRange,
    ) -> Same {
        if source.len() != python.len() {
            return Err(self.differs(range, None));
        }
        source.iter().zip(python).try_for_each(|(source, python)| {
            self.same(source.is_async == python.is_async, source, python)?;
            self.expr(&source.target, &python.target)?;
            self.iterable(&source.iter, &python.iter, source.is_async)?;
            self.exprs(&source.ifs, &python.ifs, source.range)
        })
    }

    fn pieces(&self, source: &[Piece<'_>], python: &[Piece<'_>], range: TextRange) -> Same {
        if source.len() != python.len() {
            return Err(self.differs(range, None));
        }
        for (source, python) in source.iter().zip(python) {
            match (source, python) {
                (Piece::Text(source), Piece::Text(python)) if source == python => {}
                (Piece::Field(source), Piece::Field(python)) => {
                    self.same(conversion(source) == conversion(python), *source, *python)?;
                    self.expr(&source.expression, &python.expression)?;
                    let spec = |field: &ast::InterpolatedElement| {
                        field.format_spec.as_ref().map(|spec| spec.elements.clone())
                    };
                    match (spec(source), spec(python)) {
                        (None, None) => {}
                        (Some(one), Some(other)) => {
                            self.pieces(&pieces(one.iter()), &pieces(other.iter()), source.range)?;
                        }
                        _ => return Err(self.differs(source.range, Some(python.range))),
                    }
                }
                _ => return Err(self.differs(range, None)),
            }
        }
        Ok(())
    }

    // ── type tests ──────────────────────────────────────────────────────────

    /// `python` against the test the lowering makes of `source`
    fn type_test(&self, source: &ast::ExprCompare, test: &TypeTest, python: &Expr) -> Same {
        let differs = || self.differs(source.range, Some(python.range()));
        let Some((value, op, target)) = source.as_single() else {
            return Err(differs());
        };
        let negated = *op == CmpOp::IsNot;
        let effect_free = value.is_name_expr() || value.is_literal_expr();
        if let TypeTest::Settled(holds) = test {
            // what the value does is done, and what it is not asked
            let settled = |python: &Expr| matches!(python, Expr::BooleanLiteral(literal) if literal.value == (*holds != negated));
            return match python {
                Expr::Subscript(node)
                    if let Expr::Tuple(pair) = node.value.as_ref()
                        && let [evaluated, answer] = pair.elts.as_slice()
                        && is_int(&node.slice, 1)
                        && settled(answer) =>
                {
                    self.expr(value, evaluated)
                }
                _ if settled(python) && effect_free => Ok(()),
                _ => Err(differs()),
            };
        }
        // `x is not None`
        if negated
            && let Expr::Compare(written) = python
            && let Some((left, CmpOp::IsNot, right)) = written.as_single()
        {
            self.expr(value, left)?;
            return match test {
                TypeTest::None if right.is_none_literal_expr() => Ok(()),
                TypeTest::Identity(named) => self.test_target(named, target, right),
                _ => Err(differs()),
            };
        }
        let python = match python {
            Expr::UnaryOp(node) if negated && node.op == ast::UnaryOp::Not => &*node.operand,
            _ if negated => return Err(differs()),
            python => python,
        };
        // a value the test reads more than once is held under a name
        if let Expr::Call(call) = python
            && let Expr::Lambda(lambda) = call.func.as_ref()
            && let [held] = &*call.arguments.args
            && call.arguments.keywords.is_empty()
            && let Some([parameter]) = lambda
                .parameters
                .as_deref()
                .map(|parameters| &*parameters.args)
            && parameter.default.is_none()
        {
            self.expr(value, held)?;
            let holds =
                |python: &Expr| self.same(is_name(python, parameter.name()), source, python);
            return self.tested(test, target, &lambda.body, &holds, source);
        }
        let evaluated = Cell::new(0_usize);
        let evaluates = |python: &Expr| {
            evaluated.set(evaluated.get() + 1);
            self.expr(value, python)
        };
        self.tested(test, target, python, &evaluates, source)?;
        if effect_free || evaluated.get() == 1 {
            Ok(())
        } else {
            Err(differs())
        }
    }

    fn tested(
        &self,
        test: &TypeTest,
        target: &Expr,
        python: &Expr,
        value: &dyn Fn(&Expr) -> Same,
        source: &ast::ExprCompare,
    ) -> Same {
        let differs = || self.differs(source.range, Some(python.range()));
        match test {
            TypeTest::Settled(holds) => match python {
                Expr::BooleanLiteral(literal) if literal.value == *holds => Ok(()),
                _ => Err(differs()),
            },
            TypeTest::None | TypeTest::Identity(_) => {
                let Expr::Compare(written) = python else {
                    return Err(differs());
                };
                let Some((left, CmpOp::Is, right)) = written.as_single() else {
                    return Err(differs());
                };
                value(left)?;
                match test {
                    TypeTest::Identity(named) => self.test_target(named, target, right),
                    _ if right.is_none_literal_expr() => Ok(()),
                    _ => Err(differs()),
                }
            }
            TypeTest::Instance(named) => {
                let Some([left, right]) = arguments_of(python, "isinstance") else {
                    return Err(differs());
                };
                value(left)?;
                self.test_target(named, target, right)
            }
            TypeTest::Bool(literal) => self.equal(python, value, "bool", source, |written| {
                matches!(written, Expr::BooleanLiteral(written) if written.value == *literal)
            }),
            TypeTest::Equal(class, literal) => {
                self.equal(python, value, class.name(), source, |written| {
                    ComparableExpr::from(literal) == ComparableExpr::from(written)
                })
            }
            TypeTest::Any(tests) => match python {
                Expr::BoolOp(node)
                    if node.op == ast::BoolOp::Or && node.values.len() == tests.len() =>
                {
                    tests.iter().zip(&node.values).try_for_each(|(test, python)| {
                        self.tested(test, target, python, value, source)
                    })
                }
                python if let [test] = tests.as_slice() => {
                    self.tested(test, target, python, value, source)
                }
                _ => Err(differs()),
            },
        }
    }

    /// `type(x) is class and x == value`
    fn equal(
        &self,
        python: &Expr,
        value: &dyn Fn(&Expr) -> Same,
        class: &str,
        source: &ast::ExprCompare,
        is_the_value: impl Fn(&Expr) -> bool,
    ) -> Same {
        let differs = || self.differs(source.range, Some(python.range()));
        let Expr::BoolOp(node) = python else {
            return Err(differs());
        };
        let (ast::BoolOp::And, [Expr::Compare(of), Expr::Compare(compared)]) =
            (node.op, node.values.as_slice())
        else {
            return Err(differs());
        };
        match (of.as_single(), compared.as_single()) {
            (Some((made, CmpOp::Is, class_read)), Some((left, CmpOp::Eq, right)))
                if let Some([argument]) = arguments_of(made, "type")
                    && is_name(class_read, class)
                    && is_the_value(right) =>
            {
                value(argument)?;
                value(left)
            }
            _ => Err(differs()),
        }
    }

    fn test_target(&self, named: &TestTarget, target: &Expr, python: &Expr) -> Same {
        match named {
            TestTarget::Written => self.expr(target, python),
            TestTarget::Named(path) => {
                let read = crate::evaluated_types::dotted(python);
                let same = match (
                    path.split_first(),
                    read.as_deref().and_then(<[_]>::split_first),
                ) {
                    (Some((root, attributes)), Some((read, off_it))) => {
                        self.questions.private.bound_as(root) == read && attributes == off_it
                    }
                    _ => false,
                };
                self.same(same, target, python)
            }
        }
    }
}

/// `text[range]` on one line, short enough to be read in a reason
fn one_line(text: &str, range: TextRange) -> String {
    const LONGEST: usize = 60;
    let held = text.get(range.to_std_range()).unwrap_or_default();
    let mut line = held.lines().next().unwrap_or_default().trim().to_owned();
    if let Some((end, _)) = line.char_indices().nth(LONGEST) {
        line.truncate(end);
        line.push('…');
    }
    line
}

/// what each assignment of a class body assigns to, the value it assigns, and where it is
fn class_targets(body: &[Stmt]) -> Vec<(&Expr, Option<&Expr>, TextRange)> {
    let mut found = Vec::new();
    for statement in body {
        match statement {
            Stmt::AnnAssign(node) => {
                found.push((node.target.as_ref(), node.value.as_deref(), node.range));
            }
            Stmt::Assign(node) => found.extend(
                node.targets
                    .iter()
                    .map(|target| (target, Some(&*node.value), node.range)),
            ),
            _ => {}
        }
    }
    found
}

/// the statements of `body` that do anything
fn effective(body: &[Stmt]) -> Vec<&Stmt> {
    body.iter()
        .filter(|statement| match statement {
            Stmt::Pass(_) => false,
            Stmt::Expr(node) => !node.value.is_ellipsis_literal_expr(),
            _ => true,
        })
        .collect()
}

fn is_string(statement: &Stmt) -> bool {
    matches!(statement, Stmt::Expr(node) if node.value.is_string_literal_expr())
}

fn is_name(expr: &Expr, name: &str) -> bool {
    matches!(expr, Expr::Name(node) if node.id.as_str() == name)
}

fn is_int(expr: &Expr, value: usize) -> bool {
    matches!(expr, Expr::NumberLiteral(node)
        if matches!(&node.value, ast::Number::Int(int) if int.as_usize() == Some(value)))
}

/// whether `statement` runs its body where the name `selector` is `value`, and nothing otherwise
fn selects(statement: &ast::StmtIf, selector: &str, value: usize) -> bool {
    let tests = match &*statement.test {
        Expr::Compare(compare) => matches!(compare.as_single(), Some((left, CmpOp::Eq, right))
            if is_name(left, selector) && is_int(right, value)),
        _ => false,
    };
    tests && statement.elif_else_clauses.is_empty()
}

/// the patterns that each have to match where `pattern` does
fn conjuncts(pattern: &Pattern) -> Vec<&Pattern> {
    match pattern {
        Pattern::MatchAnd(node) => node.patterns.iter().flat_map(conjuncts).collect(),
        pattern => vec![pattern],
    }
}

/// `python`, the positions of a class pattern, without the wildcards standing where the star of
/// `source` does
fn without_wildcards<'p>(source: &[&Pattern], python: &[&'p Pattern]) -> Vec<&'p Pattern> {
    let Some(star) = source.iter().position(|pattern| pattern.is_match_star()) else {
        return python.to_vec();
    };
    let wildcards = (python.len() + 1).saturating_sub(source.len());
    let is_wildcard = |pattern: &Pattern| matches!(pattern, Pattern::MatchAs(node) if node.name.is_none() && node.pattern.is_none());
    python
        .iter()
        .enumerate()
        .filter(|(at, pattern)| !((star..star + wildcards).contains(at) && is_wildcard(pattern)))
        .map(|(_, pattern)| *pattern)
        .collect()
}

fn identifiers(names: &[ast::Identifier]) -> Vec<&str> {
    names.iter().map(ast::Identifier::as_str).collect()
}

fn aliases(names: &[ast::Alias]) -> Vec<(&str, Option<&str>)> {
    names
        .iter()
        .map(|alias| {
            (
                alias.name.as_str(),
                alias.asname.as_ref().map(ast::Identifier::as_str),
            )
        })
        .collect()
}

/// whether `expr` reads what `decorator` names
fn reads(expr: &Expr, decorator: &Decorator) -> bool {
    let Decorator::Path {
        root, attributes, ..
    } = decorator;
    crate::evaluated_types::dotted(expr)
        .is_some_and(|path| path.first() == Some(root) && path[1..] == attributes[..])
}

/// whether `expr` is the decorator a `data class`, or a `frozen` one, is written with, where
/// that decorator adds the class's slots or leaves them to `_by_dataclass_slots`
fn is_data_class(expr: &Expr, frozen: bool, slots: bool) -> bool {
    if !frozen && !slots && is_name(expr, "dataclass") {
        return true;
    }
    let Expr::Call(call) = expr else {
        return false;
    };
    let mut expected = Vec::new();
    if slots {
        expected.push("slots");
    }
    if frozen {
        expected.push("frozen");
    }
    let mut written: Vec<&str> = call
        .arguments
        .keywords
        .iter()
        .filter(|keyword| matches!(&keyword.value, Expr::BooleanLiteral(literal) if literal.value))
        .filter_map(|keyword| keyword.arg.as_deref())
        .collect();
    written.sort_unstable();
    expected.sort_unstable();
    is_name(&call.func, "dataclass")
        && call.arguments.args.is_empty()
        && call.arguments.keywords.iter().count() == written.len()
        && written == expected
}

/// whether `expr` is `type(None)`
pub(crate) fn is_none_type(expr: &Expr) -> bool {
    matches!(arguments_of(expr, "type"), Some([Expr::NoneLiteral(_)]))
}

/// whether `expr` is a call of `callee`
fn calls(expr: &Expr, callee: &str) -> bool {
    matches!(expr, Expr::Call(call) if is_name(&call.func, callee))
}

/// the arguments of `expr`, a call of `callee` with no keywords
fn arguments_of<'e>(expr: &'e Expr, callee: &str) -> Option<&'e [Expr]> {
    match expr {
        Expr::Call(call) if is_name(&call.func, callee) && call.arguments.keywords.is_empty() => {
            Some(&call.arguments.args)
        }
        _ => None,
    }
}

/// the name and the marker of `x is _MISSING`
fn identity_test(expr: &Expr) -> Option<(&str, &str)> {
    let Expr::Compare(compare) = expr else {
        return None;
    };
    match compare.as_single() {
        Some((Expr::Name(name), CmpOp::Is, Expr::Name(marker))) => {
            Some((name.id.as_str(), marker.id.as_str()))
        }
        _ => None,
    }
}

/// the names `(lambda i: closure)(i)` gives `closure`, and `closure`
fn given_to_an_expression(call: &ast::ExprCall) -> Option<(&Expr, BTreeSet<String>)> {
    let Expr::Lambda(lambda) = call.func.as_ref() else {
        return None;
    };
    let parameters = lambda.parameters.as_deref()?;
    let names: Vec<&str> = parameters
        .args
        .iter()
        .filter(|parameter| parameter.default.is_none())
        .map(|parameter| parameter.name().as_str())
        .collect();
    let plain = parameters.len() == names.len()
        && call.arguments.keywords.is_empty()
        && call.arguments.args.len() == names.len()
        && names
            .iter()
            .zip(&call.arguments.args)
            .all(|(name, given)| is_name(given, name));
    plain.then(|| {
        (
            &*lambda.body,
            names.into_iter().map(str::to_owned).collect(),
        )
    })
}

/// the names `@_by_loop_bind(i=i)` gives the function below it
fn given_to_a_definition(decorator: &Expr) -> Option<BTreeSet<String>> {
    let Expr::Call(call) = decorator else {
        return None;
    };
    if !is_name(&call.func, helper::LOOP_BIND) || !call.arguments.args.is_empty() {
        return None;
    }
    call.arguments
        .keywords
        .iter()
        .map(|keyword| {
            let name = keyword.arg.as_ref()?.as_str();
            is_name(&keyword.value, name).then(|| name.to_owned())
        })
        .collect()
}

/// a piece of an f-string
enum Piece<'a> {
    /// the literal text between two fields
    Text(String),
    Field(&'a ast::InterpolatedElement),
}

fn fstring_pieces(node: &ast::ExprFString) -> Vec<Piece<'_>> {
    let mut found = Vec::new();
    for part in &node.value {
        match part {
            ast::FStringPartRef::Literal(literal) => push_text(&mut found, &literal.value),
            ast::FStringPartRef::FString(part) => extend(&mut found, part.elements.iter()),
        }
    }
    found
}

fn pieces<'a>(
    elements: impl Iterator<Item = &'a ast::InterpolatedStringElement>,
) -> Vec<Piece<'a>> {
    let mut found = Vec::new();
    extend(&mut found, elements);
    found
}

fn extend<'a>(
    found: &mut Vec<Piece<'a>>,
    elements: impl Iterator<Item = &'a ast::InterpolatedStringElement>,
) {
    for element in elements {
        match element {
            ast::InterpolatedStringElement::Literal(literal) => push_text(found, &literal.value),
            ast::InterpolatedStringElement::Interpolation(field) => {
                // a `=` field prints its text ahead of its value
                if let Some(text) = &field.debug_text {
                    push_text(found, text.as_str());
                }
                found.push(Piece::Field(field));
            }
        }
    }
}

/// the conversion the value of `field` is printed with, which a `=` field that names neither one
/// nor a format has python's own
fn conversion(field: &ast::InterpolatedElement) -> ast::ConversionFlag {
    if field.debug_text.is_some() && field.conversion.is_none() && field.format_spec.is_none() {
        ast::ConversionFlag::Repr
    } else {
        field.conversion
    }
}

fn push_text(found: &mut Vec<Piece<'_>>, text: &str) {
    if text.is_empty() {
        return;
    }
    match found.last_mut() {
        Some(Piece::Text(so_far)) => so_far.push_str(text),
        _ => found.push(Piece::Text(text.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use by_transforms::{Config, SoundnessPositions, WrittenNames};
    use ruff_python_ast::Stmt;
    use ruff_text_size::Ranged;

    use super::{Questions, Rewrites};
    use crate::evaluated_types::EvaluatedTypes;
    use crate::module_private::ModulePrivate;
    use crate::single_file::with_source;
    use crate::twin::Twin;
    use crate::{Database, Language};

    /// why each definition of `source` is refused, where `python` is what the transpiler writes
    /// for it, or the python it does write where there is none
    fn refused(source: &str, python: Option<&str>) -> Vec<String> {
        read(source, python, |rewrites, suite| {
            suite
                .iter()
                .filter(|statement| matches!(statement, Stmt::FunctionDef(_) | Stmt::ClassDef(_)))
                .filter_map(|statement| rewrites.allow(statement.range()).err())
                .map(|decline| decline.reason)
                .collect()
        })
    }

    /// how many soundness checks `python` makes other than where the checker says of `source`,
    /// and how many it leaves out
    fn noted(source: &str, python: &str) -> (usize, usize) {
        read(source, Some(python), |rewrites, _| {
            let checks = [rewrites.values(), rewrites.elements()];
            (
                checks.iter().map(|checks| checks.made.len()).sum(),
                checks.iter().map(|checks| checks.left_out.len()).sum(),
            )
        })
    }

    fn read<T>(source: &str, python: Option<&str>, ask: impl FnOnce(&Rewrites, &[Stmt]) -> T) -> T {
        with_source(source, |db, _, model, suite| {
            let version = model.program_file().python_version(db);
            let twin = match python {
                Some(python) => Twin::holding(python),
                None => Twin::of(
                    Database::from(db),
                    model,
                    suite,
                    &Config::default(),
                    version,
                )
                .expect("the module transpiles"),
            };
            let underscores = by_transforms::repeated_underscore_lowerings(model, suite);
            let written = WrittenNames::new(source).with_lowerings(&underscores);
            let soundness = by_transforms::soundness_sites(
                model,
                written,
                suite,
                SoundnessPositions::defaults(),
            );
            let private = ModulePrivate::of(model, source, suite, Some(&twin));
            let types =
                EvaluatedTypes::of(model, Language::BasedPython, source, version, Some(&twin));
            let rewrites = Rewrites::of(
                Questions {
                    db,
                    model,
                    source,
                    written,
                    soundness: &soundness,
                    private: &private,
                    types: &types,
                },
                suite,
                &twin,
            );
            ask(&rewrites, suite)
        })
    }

    /// `source` is read as what the transpiler writes for it, and not as `other`, which differs
    /// from that in what one claim is about
    #[track_caller]
    fn claimed(source: &str, other: &str) {
        assert_eq!(refused(source, None), Vec::<String>::new(), "{source}");
        assert_eq!(refused(source, Some(other)).len(), 1, "{other}");
    }

    #[test]
    fn python_no_claim_reads_is_refused_whichever_pass_wrote_it() {
        for (source, python) in [
            // in each place an expression may stand
            ("def f(x): return x\n", "def f(x): return made(x)\n"),
            ("def f(x): return x + 1\n", "def f(x): return x - 1\n"),
            ("def f(x): return x.a\n", "def f(x): return x._a\n"),
            ("def f(x): return x(1)\n", "def f(x): return x(1, 2)\n"),
            ("def f(x): return x(a=1)\n", "def f(x): return x(b=1)\n"),
            ("def f(x): return x[1]\n", "def f(x): return x.get(1)\n"),
            ("def f(x): return [x]\n", "def f(x): return (x,)\n"),
            ("def f(x): return {x: 1}\n", "def f(x): return {x: 2}\n"),
            (
                "def f(x): return f\"{x}\"\n",
                "def f(x): return f\"{x!r}\"\n",
            ),
            (
                "def f(x): return f\"{x:>3}\"\n",
                "def f(x): return f\"{x:>4}\"\n",
            ),
            (
                "def f(x): return lambda: x\n",
                "def f(x): return lambda: 1\n",
            ),
            ("def f(x): return \"a\"\n", "def f(x): return \"b\"\n"),
            ("def f(x): return x < 1\n", "def f(x): return x <= 1\n"),
            (
                "def f(x): return 1 if x else 2\n",
                "def f(x): return 2 if x else 1\n",
            ),
            (
                "def f(x): return [y for y in x]\n",
                "def f(x): return [y for y in x if y]\n",
            ),
            (
                "async def f(x): return await x\n",
                "async def f(x): return x\n",
            ),
            // in each place a statement may
            ("def f(x):\n    g(x)\n", "def f(x):\n    g(x)\n    g(x)\n"),
            (
                "def f(x):\n    g(x)\n    h(x)\n",
                "def f(x):\n    h(x)\n    g(x)\n",
            ),
            ("def f(x):\n    g(x)\n", "def f(x):\n    pass\n"),
            ("def f(x):\n    x.a = 1\n", "def f(x):\n    x.a = made(1)\n"),
            ("def f(x):\n    x += 1\n", "def f(x):\n    x = made(x, 1)\n"),
            ("def f(x):\n    del x\n", "def f(x):\n    pass\n"),
            (
                "def f(x):\n    if x: g()\n",
                "def f(x):\n    if x: g()\n    else: h()\n",
            ),
            (
                "def f(x):\n    with x as y: g()\n",
                "def f(x):\n    with x: g()\n",
            ),
            (
                "def f(x):\n    try: g()\n    except ValueError: h()\n",
                "def f(x):\n    try: g()\n    except TypeError: h()\n",
            ),
            (
                "def f(x):\n    match x:\n        case 1: g()\n",
                "def f(x):\n    match x:\n        case 2: g()\n",
            ),
            // and of the definition itself
            ("def f(x): return x\n", "@made\ndef f(x): return x\n"),
            ("def f(x): return x\n", "def f(x, y): return x\n"),
            ("def f(x): return x\n", "def f(x, /): return x\n"),
            ("def f(x=1): return x\n", "def f(x=2): return x\n"),
            ("def f(x): return x\n", "async def f(x): return x\n"),
            ("def f(x): return x\n", "def _f(x): return x\n"),
            ("class C: ...\n", "@made\nclass C: ...\n"),
            ("class C(B): ...\n", "class C(B[int]): ...\n"),
            ("class C(a=1): ...\n", "class C: ...\n"),
            ("class C:\n    x = 1\n", "class C:\n    x = made(1)\n"),
            ("class C:\n    x = 1\n", "class C:\n    _x = 1\n"),
            ("class C: ...\n", "class C:\n    made()\n"),
            (
                "class C:\n    def m(self): return 1\n",
                "class C:\n    def m(self): return 2\n",
            ),
            (
                "class C:\n    def m(self): return 1\n",
                "class C:\n    def m(self): return 1\n    def n(self): return 1\n",
            ),
        ] {
            assert_eq!(
                refused(source, Some(source)),
                Vec::<String>::new(),
                "{source}"
            );
            assert_eq!(refused(source, Some(python)).len(), 1, "{source}{python}");
        }
    }

    #[test]
    fn a_declaration_is_the_assignment_it_makes() {
        claimed(
            "def f(v):\n    let x = v\n    return x\n",
            "def f(v):\n    x: Final = made(v)\n    return x\n",
        );
    }

    #[test]
    fn a_destructuring_is_the_match_it_makes() {
        claimed(
            "def f(v):\n    let (a, b) := v\n    return a\n",
            "def f(v):\n    match v:\n        case (a, b, _):\n            pass\n    return a\n",
        );
        claimed(
            "def f(v):\n    let (a, b) := v else:\n        return 0\n    return a\n",
            "def f(v):\n    match v:\n        case (a, b):\n            pass\n    return a\n",
        );
        claimed(
            "def f(v):\n    for (a, [b]) in v:\n        g(a, b)\n",
            "def f(v):\n    for (a, [b]) in v:\n        g(a, b, 1)\n",
        );
    }

    #[test]
    fn a_conjunction_is_a_match_within_a_match() {
        let source = "def f(v):\n    let [a, _] and [1, b] := v\n    return (a, b)\n";
        claimed(
            source,
            "def f(v):\n    s = v\n    match s:\n        case [a, _]:\n            match s:\n                case [2, b]:\n                    pass\n    del s\n    return (a, b)\n",
        );
        let source = "def f(v):\n    match v:\n        case [a, _] and [1, b] if a: return b\n        case int() and n: return n\n        case _: return 0\n";
        claimed(
            source,
            "def f(v):\n    match v:\n        case [a, _]: return b\n        case int(): return n\n        case _: return 0\n",
        );
    }

    #[test]
    fn a_star_in_a_class_pattern_is_the_wildcards_it_stands_for() {
        let class = "class C:\n    __match_args__ = (\"x\", \"y\", \"z\")\n";
        let source = format!(
            "{class}def f(v):\n    match v:\n        case C(a, *_, b): return (a, b)\n        case C(*_): return 1\n"
        );
        claimed(
            &source,
            &format!(
                "{class}def f(v):\n    match v:\n        case C(a, 1, b): return (a, b)\n        case C(): return 1\n"
            ),
        );
    }

    #[test]
    fn a_debug_field_prints_its_text_and_its_value() {
        let source = "def f(xs: list[int]):\n    return f\"{xs[0] = } {xs[0]=:>3} {xs=}\"\n";
        claimed(
            source,
            "def f(xs: list[int]):\n    return f\"xs[0] = {_soundness_check(xs[0], int)} xs[0]={_soundness_check(xs[0], int):>3} {xs=}\"\n",
        );
    }

    #[test]
    fn a_type_test_is_the_test_its_plan_names() {
        claimed(
            "def f(x: object):\n    return x is int\n",
            "def f(x: object):\n    return isinstance(x, str)\n",
        );
        claimed(
            "def f(x: object):\n    return x is not int | None\n",
            "def f(x: object):\n    return isinstance(x, int) or x is None\n",
        );
        claimed(
            "def f(x: object):\n    return x is 1\n",
            "def f(x: object):\n    return x == 1\n",
        );
        claimed(
            "def f(g):\n    return g() is int?\n",
            "def f(g):\n    return isinstance(g(), int) or g() is None\n",
        );
    }

    #[test]
    fn a_soundness_check_is_made_where_the_python_makes_it() {
        let source = "def f(xs: list[int]):\n    for x in xs:\n        g(xs[0])\n";
        let checks = |drawn: &str, value: &str| {
            format!("def f(xs: list[int]):\n    for x in {drawn}:\n        g({value})\n")
        };
        claimed(
            source,
            &checks(
                "_soundness_iter(xs, int)",
                "_soundness_check(xs[0], made())",
            ),
        );
        claimed(
            source,
            &checks(
                "_soundness_iter(xs, int, 1)",
                "_soundness_check(xs[0], int)",
            ),
        );
        // the lowering follows the python where the two say other checks
        for (drawn, value) in [
            ("xs", "xs[0]"),
            ("xs", "_soundness_check(xs[0], int)"),
            (
                "_soundness_iter(xs, int)",
                "_soundness_check(xs[0], (str, type(None)))",
            ),
        ] {
            assert_eq!(
                refused(source, Some(&checks(drawn, value))),
                Vec::<String>::new()
            );
        }
        let (made, left_out) = noted(source, &checks("xs", "_soundness_check(xs[0], str)"));
        assert_eq!((made, left_out), (1, 2));
        let (made, left_out) = noted(
            source,
            &checks("_soundness_iter(xs, int)", "_soundness_check(xs[0], int)"),
        );
        assert_eq!((made, left_out), (0, 0));
        let (made, left_out) = noted(
            "def f(x: int):\n    return x\n",
            "def f(x: int):\n    return _soundness_check(x, int)\n",
        );
        assert_eq!((made, left_out), (1, 0));
    }

    #[test]
    fn a_default_is_evaluated_where_the_python_evaluates_it() {
        claimed(
            "def f(x=[]):\n    return x\n",
            "def f(x=[]):\n    return x\n",
        );
        claimed(
            "def f(x=[]):\n    return x\n",
            "def f(x=_MISSING):\n    return x\n",
        );
    }

    #[test]
    fn a_solved_specialization_is_read_from_the_module() {
        let source = "\
class A[T]:
    def __init__(self, x: T):
        self.x = x

def f():
    return A(1)
";
        claimed(source, &source.replace("A(1)", "A[lambda: int](1)"));
        // one the frame's own type parameter solves is no name of the module
        assert_eq!(
            refused(
                "def f[T](x: T):\n    return A(x)\n",
                Some("def f[T](x: T):\n    return A[T](x)\n"),
            )
            .len(),
            1
        );
    }

    #[test]
    fn a_class_is_the_class_its_modifiers_make() {
        claimed(
            "frozen data class C:\n    x: int = 1\n",
            "@dataclass(slots=True)\nclass C:\n    x: int = 1\n",
        );
        claimed(
            "class C:\n    static def m(): return 1\n",
            "class C:\n    def m(): return 1\n",
        );
        claimed(
            "class C:\n    var v: int = 0\n        get() = field\n        set(value):\n            field = value\n",
            "class C:\n    def __init__(self) -> None:\n        self.__v: int = 1\n    @property\n    def v(self) -> int:\n        return self.__v\n    @v.setter\n    def v(self, value: int) -> None:\n        self.__v = value\n",
        );
        claimed(
            "class C:\n    def __add__(self, other: int) -> int: return other\n",
            "class C:\n    def __add__(self, other: int) -> int: return other\n",
        );
    }

    #[test]
    fn a_data_class_is_read_with_the_slots_the_runtime_adds() {
        // what the transpiler writes below 3.13 for a body that can reach `__class__`
        for (source, python) in [
            (
                "data class C:\n    x: int\n",
                "@_by_dataclass_slots\n@dataclass\nclass C:\n    x: int\n",
            ),
            (
                "frozen data class C:\n    x: int\n",
                "@_by_dataclass_slots\n@dataclass(frozen=True)\nclass C:\n    x: int\n",
            ),
        ] {
            assert_eq!(
                refused(source, Some(python)),
                Vec::<String>::new(),
                "{python}"
            );
        }
        for python in [
            "@_by_dataclass_slots\n@dataclass(frozen=True)\nclass C:\n    x: int\n",
            "@_by_dataclass_slots\n@dataclass(slots=True)\nclass C:\n    x: int\n",
            "@_by_dataclass_slots\nclass C:\n    x: int\n",
            "@dataclass\nclass C:\n    x: int\n",
        ] {
            assert_eq!(
                refused("data class C:\n    x: int\n", Some(python)).len(),
                1,
                "{python}"
            );
        }
    }

    #[test]
    fn a_repeated_underscore_takes_the_name_the_python_gives_it() {
        claimed(
            "def f(_: int, _: str): return 1\n",
            "def f(_: int, _3: str, /): return 1\n",
        );
    }
}
