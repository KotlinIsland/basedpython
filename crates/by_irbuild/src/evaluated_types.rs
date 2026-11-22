//! the type expressions a compiled frame evaluates
//!
//! most type expressions are annotations, which a frame never runs. a few are values: the type
//! arguments of a specialization, `Box[int](1)`, and the ones a typing construct is handed,
//! `cast(list[int], xs)` and `NewType("D", int)`. python evaluates each of those where it stands
//! as ordinary code — `int` is a read of the name, and the object it answers is the class
//!
//! the checker reads one as a *type*, and says so of every node in it: the `int` in `Box[int]`
//! has the type an `int` has, not the type of the class. so nothing in one may be laid out by
//! its checked type, and each is lowered as the object python makes of it
//!
//! a `.by` type expression is the surface syntax, and what runs is the python the transpiler
//! writes for it: `Box[(int, str)]` is written `Box[tuple[int, str]]`, `map[int]` is a call of a
//! helper, and a name bound further down is quoted. so one is lowered only where the transpiler
//! leaves it as it is written, which is asked of the transpile rather than worked out here

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};

use by_ir::function::TwinImport;
use by_ir::ops::ExactClass;
use by_transforms::columns::{ColumnOrigin, Columns, LineColumns};
use by_transforms::runtime;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, PythonVersion, Stmt};
use ruff_source_file::{LineIndex, OneIndexed};
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_python_semantic::types::call_type_forms::CallTypeForm;
use ty_python_semantic::types::ide_support::{ImportAliasResolution, definitions_for_name};
use ty_python_semantic::types::{SpecialFormType, Type};
use ty_python_semantic::{
    HasType, LoweringModel, ParametricIsPlan, RuntimeSpelling, SemanticModel, TargetSpelling,
};

use crate::Language;
use crate::mapper::{Decline, Lowered};

/// what only a [`LoweringModel`] answers, whose lifetime a frame being lowered cannot name
trait LoweringQuestions {
    fn type_test_plan(&self, value: &Expr, target: &Expr) -> Option<ParametricIsPlan>;

    fn erases_type_arguments(&self, value: &Expr, python_version: PythonVersion) -> bool;
}

impl LoweringQuestions for LoweringModel<'_> {
    fn type_test_plan(&self, value: &Expr, target: &Expr) -> Option<ParametricIsPlan> {
        self.parametric_is_plan(value, target)
    }

    fn erases_type_arguments(&self, value: &Expr, python_version: PythonVersion) -> bool {
        self.subscript_erases_type_arguments(value, python_version)
    }
}

/// what the module's type expressions are evaluated as
pub(crate) struct EvaluatedTypes<'a> {
    model: &'a SemanticModel<'a>,
    lowering: &'a dyn LoweringQuestions,
    language: Language,
    /// the module's text
    source: &'a str,
    suite: &'a [Stmt],
    /// the version the module is analysed at, which its interpreted build is transpiled for
    python_version: PythonVersion,
    /// what the transpile leaves as it is written, asked for the first time a type expression
    /// is lowered. `None` where the transpile fails
    written: OnceCell<Option<LeftAsWritten>>,
    /// what a frame reads to reach each module it reads that the source need not import
    imported: RefCell<BTreeMap<String, String>>,
}

/// the test python makes of a value for `x is T`
pub(crate) enum TypeTest {
    /// nothing asked of the value: the types say
    Settled(bool),
    /// `x is None`
    None,
    /// `x is T`, of a `T` that names one value
    Identity(TestTarget),
    /// `isinstance(x, T)`
    Instance(TestTarget),
    /// `type(x) is bool and x == value`, of one of the two values a `bool` has
    Bool(bool),
    /// `type(x) is class and x == value`, of a literal
    Equal(ExactClass, Expr),
    /// the first of these that holds
    Any(Vec<TypeTest>),
}

/// one question of the several a [`TypeTest::Any`] asks
pub(crate) enum Arm<'t> {
    Alone(&'t TypeTest),
    /// `type(x) is class and (x == one or x == another …)`
    Equal(ExactClass, Vec<&'t Expr>),
}

impl<'t> Arm<'t> {
    /// the questions of `arms` in the order python asks them, with the literals of one class
    /// that stand beside each other asked of after a single test of the class
    ///
    /// a comparison with a literal runs nothing of the value's once its class is known, so
    /// which of the literals beside each other comes first cannot be told
    pub(crate) fn gathered(arms: &'t [TypeTest]) -> Vec<Self> {
        let mut gathered = Vec::new();
        let mut beside = 0;
        for arm in arms {
            let TypeTest::Equal(class, literal) = arm else {
                gathered.push(Self::Alone(arm));
                beside = gathered.len();
                continue;
            };
            let of_the_class = gathered[beside..].iter_mut().find_map(|arm| match arm {
                Self::Equal(other, literals) if other == class => Some(literals),
                _ => None,
            });
            match of_the_class {
                Some(literals) => literals.push(literal),
                None => gathered.push(Self::Equal(*class, vec![literal])),
            }
        }
        gathered
    }
}

/// what a [`TypeTest`] asks about
pub(crate) enum TestTarget {
    /// the expression the source writes after the `is`
    Written,
    /// a name, and the attributes read off it
    Named(Vec<String>),
}

impl<'a> EvaluatedTypes<'a> {
    /// the type expressions of the module `model` reads, whose text is `source`, analysed at
    /// `python_version`
    pub(crate) fn of(
        model: &'a LoweringModel<'_>,
        language: Language,
        source: &'a str,
        suite: &'a [Stmt],
        python_version: PythonVersion,
    ) -> Self {
        Self {
            model,
            lowering: model,
            language,
            source,
            suite,
            python_version,
            written: OnceCell::new(),
            imported: RefCell::default(),
        }
    }

    fn written(&self) -> Option<&LeftAsWritten> {
        self.written
            .get_or_init(|| {
                let config = by_transforms::Config {
                    min_version: self.python_version,
                    // an import is read for the module it names and what it binds it under,
                    // whenever it is made
                    lazy_imports: false,
                    ..by_transforms::Config::default()
                };
                // the transpile asks for the project again only where it rewrites the module
                // before it reads the types in it, and then reads a module that stands alone
                let alone = Cell::new(false);
                let rebuild = || {
                    alone.set(true);
                    None
                };
                let (python, lines, columns, _) = by_transforms::transpile_typed_with_report(
                    self.model.db(),
                    self.model.file(),
                    &config,
                    Some(&rebuild),
                )
                .ok()?;
                let alone = alone.get() && self.imports_beyond_the_standard_library();
                LeftAsWritten::of(self.source, &python, &lines, &columns, alone)
            })
            .as_ref()
    }

    /// whether the module imports one a module standing alone does not see
    fn imports_beyond_the_standard_library(&self) -> bool {
        struct Imports<'a, 'db> {
            model: &'a SemanticModel<'db>,
            found: bool,
        }
        impl Imports<'_, '_> {
            fn import(&mut self, module: Option<&str>, level: u32) {
                let db = self.model.db();
                self.found |= self
                    .model
                    .resolve_module(module, level)
                    .is_some_and(|module| {
                        module
                            .file(db)
                            .is_none_or(|file| !file.path(db).is_vendored_path())
                    });
            }
        }
        impl<'a> Visitor<'a> for Imports<'_, '_> {
            fn visit_stmt(&mut self, stmt: &'a Stmt) {
                match stmt {
                    Stmt::Import(node) => {
                        for alias in &node.names {
                            self.import(Some(alias.name.as_str()), 0);
                        }
                    }
                    Stmt::ImportFrom(node) => {
                        self.import(node.module.as_deref(), node.level);
                    }
                    _ => walk_stmt(self, stmt),
                }
            }
        }
        let mut imports = Imports {
            model: self.model,
            found: false,
        };
        imports.visit_body(self.suite);
        imports.found
    }

    /// refuse `expr`, a type expression, where the python that runs is not the text the source
    /// holds
    pub(crate) fn refuse_rewritten(&self, expr: &Expr) -> Lowered<()> {
        if self.language == Language::Python {
            return Ok(());
        }
        if self.left_as_written(expr)?.alone && !self.names_only_the_standard_library(expr) {
            return Err(Decline::new(
                "a type expression naming something of the project is not lowered in a module \
                 the transpiler rewrites before it reads the types in it",
            ));
        }
        Ok(())
    }

    /// what the transpile left as it is written, `expr` among it
    fn left_as_written(&self, expr: &Expr) -> Lowered<&LeftAsWritten> {
        let Some(written) = self.written() else {
            return Err(Decline::new(
                "a type expression is not lowered in a module the transpiler does not write",
            ));
        };
        if !written.expressions.contains(&expr.range()) {
            return Err(Decline::new(
                "a type expression the transpiler writes as other python is not lowered",
            ));
        }
        Ok(written)
    }

    fn names_only_the_standard_library(&self, expr: &Expr) -> bool {
        struct Names<'a, 'db> {
            model: &'a SemanticModel<'db>,
            elsewhere: bool,
        }
        impl<'a> Visitor<'a> for Names<'_, '_> {
            fn visit_expr(&mut self, expr: &'a Expr) {
                if let Expr::Name(name) = expr {
                    let db = self.model.db();
                    let definitions = definitions_for_name(
                        self.model,
                        name.id.as_str(),
                        name.into(),
                        ImportAliasResolution::ResolveAliases,
                    );
                    self.elsewhere |= definitions.is_empty()
                        || definitions.iter().any(|definition| {
                            let file = definition.focus_range(db).file();
                            !file.path(db).is_vendored_path()
                        });
                }
                walk_expr(self, expr);
            }
        }
        let mut names = Names {
            model: self.model,
            elsewhere: false,
        };
        names.visit_expr(expr);
        !names.elsewhere
    }

    /// the test python makes for `node`, a type test, or `None` where it is an ordinary
    /// comparison
    pub(crate) fn type_test(&self, node: &ast::ExprCompare) -> Lowered<Option<TypeTest>> {
        if !node.has_type_test(self.language.source_type()) {
            return Ok(None);
        }
        let Some((value, _, target)) = node.as_single() else {
            return Err(Decline::new("a chained type test is not lowered"));
        };
        let Some(plan) = self.lowering.type_test_plan(value, target) else {
            return Err(Decline::new(UNLOWERED_TEST));
        };
        self.test_of(&plan, target).map(Some)
    }

    fn test_of(&self, plan: &ParametricIsPlan, target: &Expr) -> Lowered<TypeTest> {
        Ok(match plan {
            ParametricIsPlan::Fold(holds) => TypeTest::Settled(*holds),
            // nothing at runtime says, which the checker reports, and the python asks nothing
            ParametricIsPlan::ErasedTarget(_) => TypeTest::Settled(false),
            ParametricIsPlan::IsNone => TypeTest::None,
            ParametricIsPlan::Identity(spelling) => {
                TypeTest::Identity(self.test_target(spelling, target)?)
            }
            ParametricIsPlan::Isinstance(spelling) => {
                TypeTest::Instance(self.test_target(spelling, target)?)
            }
            ParametricIsPlan::Equality { class, value } => {
                let value = match value {
                    TargetSpelling::Written => target.clone(),
                    TargetSpelling::Rebuilt(spelling) => {
                        spelled(spelling).ok_or_else(|| Decline::new(UNLOWERED_TEST))?
                    }
                };
                match (&value, ExactClass::from_name(class)) {
                    (Expr::BooleanLiteral(literal), None) => TypeTest::Bool(literal.value),
                    (_, Some(class)) => TypeTest::Equal(class, value),
                    _ => return Err(Decline::new(UNLOWERED_TEST)),
                }
            }
            ParametricIsPlan::Union(arms) => TypeTest::Any(
                arms.iter()
                    .map(|arm| self.test_of(arm, target))
                    .collect::<Lowered<_>>()?,
            ),
            _ => return Err(Decline::new(UNLOWERED_TEST)),
        })
    }

    fn test_target(&self, spelling: &TargetSpelling, target: &Expr) -> Lowered<TestTarget> {
        match spelling {
            // the plan was made knowing the project, and it passes this text through
            TargetSpelling::Written => {
                self.left_as_written(target)?;
                Ok(TestTarget::Written)
            }
            TargetSpelling::Rebuilt(spelling) => self.rebuilt(spelling),
        }
    }

    /// what `spelling` reads, where it is a name and attributes of one
    fn rebuilt(&self, spelling: &RuntimeSpelling) -> Lowered<TestTarget> {
        let unnamed =
            || Decline::new("a type test against a type that is not read by a name is not lowered");
        let path = parsed(spelling)
            .as_ref()
            .and_then(dotted)
            .ok_or_else(unnamed)?;
        let Some(module) = spelling.modules().next() else {
            return Ok(TestTarget::Named(path));
        };
        let read_off_it = module
            .split('.')
            .try_fold(path.as_slice(), |path, part| match path {
                [first, rest @ ..] if first == part => Some(rest),
                _ => None,
            })
            .ok_or_else(unnamed)?;
        let local = self.imported(module);
        Ok(TestTarget::Named(
            local
                .split('.')
                .map(str::to_owned)
                .chain(read_off_it.iter().cloned())
                .collect(),
        ))
    }

    /// what a frame reads to reach `module`, which the module's twin then imports it under
    ///
    /// the interpreted build's transpile imports the module once, ahead of the module's body,
    /// under a name of the module's own where that is what it already binds. which name it is
    /// says whether the rest of the program can put another object there
    fn imported(&self, module: &str) -> String {
        if let Some(local) = self.imported.borrow().get(module) {
            return local.clone();
        }
        let local = self
            .written()
            .and_then(|written| written.imports.get(module).cloned())
            .unwrap_or_else(|| self.unspelled(module));
        self.imported
            .borrow_mut()
            .insert(module.to_owned(), local.clone());
        local
    }

    /// a name for `module` that nothing in this module spells, for one whose transpile read the
    /// types in it without the project, and so says nothing of the modules they are in
    fn unspelled(&self, module: &str) -> String {
        let stem = module.replace('.', "_");
        let defined = runtime::definition_lines();
        let mut number = 2;
        loop {
            let name = format!("{stem}{number}");
            if !self.source.contains(&name) && !defined.contains_key(name.as_str()) {
                return name;
            }
            number += 1;
        }
    }

    /// the imports the module's twin makes for what the frames lowered so far read
    pub(crate) fn twin_imports(&self) -> Vec<TwinImport> {
        self.imported
            .borrow()
            .iter()
            .map(|(module, local)| TwinImport {
                module: module.clone(),
                local: local.clone(),
            })
            .collect()
    }

    /// whether subscripting `value` specializes it, so that the checker reads the slice as type
    /// expressions
    pub(crate) fn specializes(&self, value: &Expr) -> bool {
        self.model.subscript_specializes(value)
            || matches!(
                value.inferred_type(self.model),
                Some(Type::FunctionLiteral(_) | Type::BoundMethod(_))
            )
    }

    /// whether a subscript of `value` is one the transpiler writes as `value` alone, because
    /// `value` is a function that keeps no type arguments
    pub(crate) fn erases(&self, value: &Expr) -> bool {
        self.language == Language::BasedPython
            && self
                .lowering
                .erases_type_arguments(value, self.python_version)
    }

    /// whether subscripting `value` is `Annotated[...]`, whose first argument alone is a type
    pub(crate) fn annotates(&self, value: &Expr) -> bool {
        matches!(
            value.inferred_type(self.model),
            Some(Type::SpecialForm(SpecialFormType::Annotated))
        )
    }

    /// the arguments of `call` the checker reads as type expressions, because what it calls is
    /// a typing construct
    pub(crate) fn arguments<'e>(&self, call: &'e ast::ExprCall) -> Vec<&'e Expr> {
        match call.func.inferred_type(self.model) {
            Some(Type::SpecialForm(SpecialFormType::TypeForm)) => {
                call.arguments.args.iter().collect()
            }
            Some(callee) => CallTypeForm::of(self.model.db(), callee)
                .map(|form| form.type_expressions(&call.arguments))
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// whether the checker reads `expr` as a type expression because of what it is handed to,
    /// as it does the first argument of `cast`
    pub(crate) fn is_type_form(&self, expr: &Expr) -> bool {
        is_a_type_form_shape(expr)
            && matches!(expr.inferred_type(self.model), Some(Type::TypeForm(_)))
    }
}

const UNLOWERED_TEST: &str =
    "a type test that is not an identity, an instance check or a test of a literal is not lowered";

/// the expression `spelling` writes, where it is one the source could have written
fn spelled(spelling: &RuntimeSpelling) -> Option<Expr> {
    if spelling.modules().next().is_some() {
        return None;
    }
    parsed(spelling)
}

/// the expression `spelling` writes, with each module it reads under its own name
fn parsed(spelling: &RuntimeSpelling) -> Option<Expr> {
    if spelling.helpers().next().is_some() {
        return None;
    }
    ruff_python_parser::parse_expression(&spelling.source())
        .ok()
        .map(|parsed| *parsed.into_syntax().body)
}

/// the name `expr` reads and the attributes it reads off that, where that is all it does
fn dotted(expr: &Expr) -> Option<Vec<String>> {
    match expr {
        Expr::Name(name) => Some(vec![name.id.to_string()]),
        Expr::Attribute(attribute) => {
            let mut path = dotted(&attribute.value)?;
            path.push(attribute.attr.to_string());
            Some(path)
        }
        _ => None,
    }
}

/// whether `expr` is written as a type expression may be, rather than as a value of type
/// `TypeForm` the program computed. a subscript is either, and what it subscripts says which
fn is_a_type_form_shape(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Name(_)
            | Expr::Attribute(_)
            | Expr::BinOp(_)
            | Expr::UnaryOp(_)
            | Expr::BoolOp(_)
            | Expr::Tuple(_)
            | Expr::List(_)
            | Expr::Dict(_)
    )
}

/// the expressions a transpile left as the source holds them, by where the source holds them
struct LeftAsWritten {
    expressions: HashSet<TextRange>,
    /// whether the transpile read the module without the project modules it imports, so that it
    /// says nothing of an expression that names one
    alone: bool,
    /// what the python reads to reach each module the transpile imports for a lowering of its
    /// own, by the dotted name of the module
    imports: HashMap<String, String>,
}

impl LeftAsWritten {
    /// `lines` holds the line of `source` each line of `python` comes of, and `None` for a line
    /// the transpile wrote, numbered by `\n` alone
    fn of(
        source: &str,
        python: &str,
        lines: &[Option<u32>],
        columns: &Columns,
        alone: bool,
    ) -> Option<Self> {
        let parsed = ruff_python_parser::parse_module(python).ok()?;
        let written_by_the_transpile = |import: &ast::StmtImport| {
            let above = &python[..import.start().to_usize()];
            lines
                .get(above.matches('\n').count())
                .is_some_and(Option::is_none)
        };
        let imports = parsed
            .suite()
            .iter()
            .filter_map(|stmt| match stmt {
                Stmt::Import(import) if written_by_the_transpile(import) => Some(&import.names),
                _ => None,
            })
            .flatten()
            .map(|alias| {
                let local = alias.asname.as_ref().unwrap_or(&alias.name);
                (alias.name.to_string(), local.to_string())
            })
            .collect();
        let mut collect = Collect {
            origins: Origins {
                source,
                source_lines: LineIndex::from_source_text(source),
                python,
                python_lines: LineIndex::from_source_text(python),
                columns,
            },
            left: Self {
                expressions: HashSet::new(),
                alone,
                imports,
            },
        };
        collect.visit_body(parsed.suite());
        Some(collect.left)
    }
}

struct Collect<'a> {
    origins: Origins<'a>,
    left: LeftAsWritten,
}

impl<'a> Visitor<'a> for Collect<'_> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Some(range) = self.origins.of(expr.range()) {
            self.left.expressions.insert(range);
        }
        walk_expr(self, expr);
    }
}

/// where the text of the python a transpile wrote is copied from
struct Origins<'a> {
    source: &'a str,
    source_lines: LineIndex,
    python: &'a str,
    python_lines: LineIndex,
    columns: &'a Columns,
}

impl Origins<'_> {
    /// the range of the source `range` of the python is a copy of, with nothing put in or left
    /// out between its ends
    fn of(&self, range: TextRange) -> Option<TextRange> {
        let first = self.python_lines.line_index(range.start());
        let last = self.python_lines.line_index(range.end());
        let mut copied: Option<(TextRange, usize)> = None;
        for number in first.to_zero_indexed()..=last.to_zero_indexed() {
            let line = OneIndexed::from_zero_indexed(number);
            let held = self.python_lines.line_range(line, self.python);
            let within = held.intersect(range)?;
            let within = trimmed(self.python, within);
            if within.is_empty() {
                return None;
            }
            let (source_line, start) = copied_from(
                self.columns.get(number)?,
                (within.start() - held.start()).to_u32(),
                (within.end() - held.start()).to_u32(),
            )?;
            let start = self
                .source_lines
                .line_start(OneIndexed::from_zero_indexed(source_line), self.source)
                + TextSize::new(start);
            let piece = TextRange::at(start, within.len());
            // the columns number lines by `\n` alone, so a source holding another line break is
            // one they may place differently
            if self.source.get(piece.to_std_range())? != &self.python[within.to_std_range()] {
                return None;
            }
            copied = Some(match copied {
                None => (piece, source_line),
                // a line break and the indentation after it are the only text between one
                // line's copy and the next's
                Some((so_far, above))
                    if above + 1 == source_line
                        && self
                            .source
                            .get(TextRange::new(so_far.end(), piece.start()).to_std_range())?
                            .trim()
                            .is_empty() =>
                {
                    (TextRange::new(so_far.start(), piece.end()), source_line)
                }
                Some(_) => return None,
            });
        }
        copied.map(|(range, _)| range)
    }
}

/// `range` of `text` without the whitespace at its ends
fn trimmed(text: &str, range: TextRange) -> TextRange {
    let held = &text[range.to_std_range()];
    let start = range.start() + TextSize::of(held) - TextSize::of(held.trim_start());
    TextRange::at(start, TextSize::of(held.trim()))
}

/// the line and column the bytes `start..end` of a line are copied from, in one piece
fn copied_from(line: &LineColumns, start: u32, end: u32) -> Option<(usize, u32)> {
    let mut from: Option<(u32, u32)> = None;
    let mut reached = start;
    for segment in line {
        if segment.end <= reached {
            continue;
        }
        if segment.start > reached {
            return None;
        }
        let ColumnOrigin::Copied { line, column } = segment.origin else {
            return None;
        };
        let at = column + (reached - segment.start);
        match from {
            None => from = Some((line, at)),
            Some((first_line, first)) if first_line == line && first + (reached - start) == at => {}
            Some(_) => return None,
        }
        reached = segment.end;
        if reached >= end {
            let (line, column) = from?;
            return Some((line as usize, column));
        }
    }
    None
}
