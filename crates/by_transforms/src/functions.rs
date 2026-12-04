//! the functions a transpile writes or renames, and what each stands for in the `.by`
//!
//! python takes a function's name from the code it compiles, so a function the transpiler wrote
//! runs under the transpiler's name: a trailing lambda's block is `_trailing_lambda_0`, an
//! `init(...)` is `__init__`, a `private def helper` is `__helper`. the transpile keeps them so,
//! and says beside its output which functions they are and what the author wrote for each, for a
//! reader of a frame — a test reporter, a debugger — to name it as the author would
//!
//! a transform that writes a function's name, or the `lambda` of a lambda, records what the
//! function stands for as it writes it (`FunctionRecord`), and the text is marked with the
//! record as it is carried through the transpile (`columns::RunOrigin::Function`).
//! once the output is written, every `def` it holds is either one whose name is text copied from
//! the `.by` or one a mark says was recorded, and a `def` that is neither is a transpile error
//! (`resolve`): a transform that writes a function and does not say what it stands for fails
//! every transpile that writes it, rather than leaving its frames unnamed. a lambda is told by
//! its mark alone, and one with none is the author's

use ruff_python_ast::token::{TokenKind, Tokens};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, PySourceType, Stmt, StmtFunctionDef};
use ruff_python_parser::parse_unchecked_source;
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use crate::columns::{CopiedPlaces, LineRuns, RunOrigin};
use crate::source_map::Replacement;
use crate::{TranspileError, TranspileErrorKind};

/// what a transform records of a function it writes or renames, by ranges of the source it reads
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FunctionRecord {
    /// a block the author wrote, which the transpiler wraps in a function of its own: the block
    /// of a trailing lambda, the `get` or `set` block of a property. `of` is the call or construct
    /// the block belongs to
    Block { of: TextRange },
    /// a function the author wrote, which the transpiler writes again, under the name the
    /// author gave it or another: `init(...)`, a `private` or `protected` method, a function
    /// sharing its name with a module-level `private` one, an extension's member, a `decorator
    /// def`'s overloads and dispatcher. `name` is the name the author wrote
    Renamed { name: TextRange },
    /// a function the transpiler writes for itself: a runtime helper, the lambda a checked cast
    /// tests its value in
    Helper,
}

/// a place in the `.by`: a zero-based line and the byte columns `start..end` of it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByPlace {
    pub line: u32,
    pub start: u32,
    pub end: u32,
}

/// what a function the transpiler wrote or renamed stands for
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunctionKind {
    /// a block the author wrote, wrapped in a function: `of` is where the `.by` writes the call
    /// or construct it belongs to, `None` where that is text the `.by` does not spell
    Block { of: Option<ByPlace> },
    /// a function the author wrote, which the transpiler writes again, under the name the
    /// author gave it or another: `name` is where the `.by` writes the name the author gave it,
    /// `None` where that is text the `.by` does not spell
    Renamed { name: Option<ByPlace> },
    /// a function of the transpiler's own
    Helper,
}

/// a function the output defines that the transpiler wrote or renamed
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeneratedFunction {
    /// the zero-based line of the output its `def`, `async` or `lambda` keyword is on
    pub line: u32,
    /// the byte column of that keyword, which is where python says the function is made
    pub column: u32,
    pub kind: FunctionKind,
    /// where the `.by` writes the name of the nearest function around it whose name the author
    /// wrote: one whose name is the `.by`'s text, or a renamed one's name. `None` where none is
    /// around it, or where that name is text the `.by` does not spell
    pub by_function: Option<ByPlace>,
}

/// every function the output defines that the transpiler wrote or renamed, in the order the
/// output defines them
pub type Functions = Vec<GeneratedFunction>;

/// what each of `records` stands for, the ranges of `source` it names placed in the `.by`
/// through `columns`, the columns of `source` against the `.by`
pub(crate) fn kinds(
    records: &[FunctionRecord],
    source: &str,
    columns: &[LineRuns],
) -> Vec<FunctionKind> {
    let places = CopiedPlaces::new(columns, source);
    let place = |range: &TextRange| {
        places
            .place(range.to_std_range())
            .map(|(line, start, end)| ByPlace { line, start, end })
    };
    records
        .iter()
        .map(|record| match record {
            FunctionRecord::Block { of } => FunctionKind::Block { of: place(of) },
            FunctionRecord::Renamed { name } => FunctionKind::Renamed { name: place(name) },
            FunctionRecord::Helper => FunctionKind::Helper,
        })
        .collect()
}

/// what defines a function in python's syntax, as the output is read
enum Defined<'a> {
    Def(&'a StmtFunctionDef),
    Lambda(TextRange),
}

/// a function around the one being read, as [`resolve`] tells the name of the nearest one the
/// author named
#[derive(Clone, Copy)]
enum Around {
    /// a function whose name the author wrote, where the `.by` writes it
    Named(Option<ByPlace>),
    /// a lambda, or a function the transpiler named for itself
    Unnamed,
}

/// the functions `output` defines that the transpiler wrote or renamed, each told by the mark
/// `columns`, the output's columns against the `.by`, carries on its name, or on the `lambda` of
/// a lambda: the index of what it stands for in `kinds`. a function whose name is copied from the
/// `.by` whole is the author's
///
/// `Err` names a `def` with neither, which a transform wrote without recording it. a lambda with
/// no mark is taken to be the author's, copied or not: the lowerings of type expressions write an
/// author's lambda back as text of their own, with no copied run to tell it by
pub(crate) fn resolve(
    output: &str,
    columns: &[LineRuns],
    kinds: &[FunctionKind],
) -> Result<Functions, TranspileError> {
    let parsed = parse_unchecked_source(output, PySourceType::Python);
    let mut resolver = Resolver {
        tokens: parsed.tokens(),
        line_starts: std::iter::once(0)
            .chain(output.match_indices('\n').map(|(index, _)| index + 1))
            .collect(),
        columns,
        kinds,
        around: Vec::new(),
        functions: Vec::new(),
        error: None,
    };
    resolver.visit_body(parsed.suite());
    match resolver.error {
        Some(error) => Err(error),
        None => Ok(resolver.functions),
    }
}

struct Resolver<'a> {
    tokens: &'a Tokens,
    line_starts: Vec<usize>,
    columns: &'a [LineRuns],
    kinds: &'a [FunctionKind],
    /// the functions whose bodies hold the node being read, the nearest last
    around: Vec<Around>,
    functions: Functions,
    error: Option<TranspileError>,
}

impl Resolver<'_> {
    fn position(&self, offset: TextSize) -> (u32, u32) {
        let offset = usize::from(offset);
        let line = self
            .line_starts
            .partition_point(|&start| start <= offset)
            .saturating_sub(1);
        let to_u32 = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
        (to_u32(line), to_u32(offset - self.line_starts[line]))
    }

    /// what describes `range`, a name or a `lambda` on one line of the output, whole: the record
    /// a mark over it names, or the `.by` place it is copied from
    fn described(&self, range: TextRange) -> NameOrigin {
        let (line, start) = self.position(range.start());
        let end = start + u32::from(range.len());
        let Some(runs) = self.columns.get(line as usize) else {
            return NameOrigin::Written;
        };
        for run in runs {
            if run.start > start || run.end < end {
                continue;
            }
            match run.origin {
                RunOrigin::Function(index) => return NameOrigin::Recorded(index),
                RunOrigin::Copied { line, column } => {
                    let from = column + (start - run.start);
                    return NameOrigin::Copied(ByPlace {
                        line,
                        start: from,
                        end: from + (end - start),
                    });
                }
                RunOrigin::Qualifier => {}
            }
        }
        NameOrigin::Written
    }

    /// the offset of the `def` keyword of `function`, or of the `async` in front of it: where
    /// python says a function is made, after its decorators
    fn keyword(&self, function: &StmtFunctionDef) -> TextSize {
        let after = function
            .decorator_list
            .last()
            .map_or(function.start(), Ranged::end);
        self.tokens
            .after(after)
            .iter()
            .find(|token| matches!(token.kind(), TokenKind::Def | TokenKind::Async))
            .map_or(function.start(), Ranged::start)
    }

    fn by_function(&self) -> Option<ByPlace> {
        self.around.iter().rev().find_map(|around| match around {
            Around::Named(place) => Some(*place),
            Around::Unnamed => None,
        })?
    }

    fn define(&mut self, defined: &Defined) -> Around {
        let (keyword, marked, what) = match defined {
            Defined::Def(function) => (
                self.keyword(function),
                function.name.range(),
                format!("the function `{}`", function.name.as_str()),
            ),
            Defined::Lambda(range) => (
                range.start(),
                TextRange::at(range.start(), "lambda".text_len()),
                "a lambda".to_owned(),
            ),
        };
        match self.described(marked) {
            NameOrigin::Copied(place) => match defined {
                Defined::Def(_) => Around::Named(Some(place)),
                Defined::Lambda(_) => Around::Unnamed,
            },
            NameOrigin::Recorded(index) => {
                let Some(kind) = self.kinds.get(index as usize).copied() else {
                    self.fail(&what, marked);
                    return Around::Unnamed;
                };
                let (line, column) = self.position(keyword);
                self.functions.push(GeneratedFunction {
                    line,
                    column,
                    kind,
                    by_function: self.by_function(),
                });
                match kind {
                    FunctionKind::Renamed { name } => Around::Named(name),
                    FunctionKind::Block { .. } | FunctionKind::Helper => Around::Unnamed,
                }
            }
            NameOrigin::Written => {
                if matches!(defined, Defined::Def(_)) {
                    self.fail(&what, marked);
                }
                Around::Unnamed
            }
        }
    }

    fn fail(&mut self, what: &str, range: TextRange) {
        if self.error.is_some() {
            return;
        }
        let (line, _) = self.position(range.start());
        self.error = Some(TranspileError {
            message: format!(
                "the transpiler wrote {what} at line {} of its python without recording what it \
                 stands for",
                line + 1
            ),
            output_range: Some(range),
            by_range: None,
            kind: TranspileErrorKind::Bug,
        });
    }
}

/// what describes a function's name, or a lambda's `lambda`, in the output
enum NameOrigin {
    /// a mark naming the record at this index
    Recorded(u32),
    /// text copied from the `.by` at this place
    Copied(ByPlace),
    /// text the transpiler wrote and recorded nothing of
    Written,
}

/// a function's decorators, defaults and annotations are evaluated where it is defined, and
/// only its body is in it
impl<'a> Visitor<'a> for Resolver<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        let Stmt::FunctionDef(function) = stmt else {
            walk_stmt(self, stmt);
            return;
        };
        let around = self.define(&Defined::Def(function));
        for decorator in &function.decorator_list {
            self.visit_decorator(decorator);
        }
        if let Some(type_params) = &function.type_params {
            self.visit_type_params(type_params);
        }
        self.visit_parameters(&function.parameters);
        if let Some(returns) = &function.returns {
            self.visit_annotation(returns);
        }
        self.around.push(around);
        self.visit_body(&function.body);
        self.around.pop();
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        let Expr::Lambda(lambda) = expr else {
            walk_expr(self, expr);
            return;
        };
        let around = self.define(&Defined::Lambda(lambda.range()));
        if let Some(parameters) = &lambda.parameters {
            self.visit_parameters(parameters);
        }
        if let Some(returns) = &lambda.returns {
            self.visit_annotation(returns);
        }
        self.around.push(around);
        self.visit_expr(&lambda.body);
        self.around.pop();
    }
}

/// the index, in the record of a transpile's functions, of a function of the transpiler's own,
/// which every step of the transpile marks a helper it writes with, whichever step records the
/// rest
pub(crate) const HELPER: u32 = 0;

/// `text`, python statements the transpiler writes whole for itself — the runtime's definitions
/// pasted into a module — standing for the construct at `anchor`, with the name of each function
/// it defines, and the `lambda` of each lambda, marked as a helper ([`HELPER`])
pub(crate) fn helper_definitions(text: &str, anchor: usize) -> Replacement {
    let parsed = parse_unchecked_source(text, PySourceType::Python);
    let mut marked = Marked { ranges: Vec::new() };
    marked.visit_body(parsed.suite());
    marked.ranges.sort_by_key(Ranged::start);
    let mut written = Replacement::default();
    let mut at = 0;
    for range in marked.ranges {
        let range = range.to_std_range();
        if range.start < at {
            continue;
        }
        written.push_generated(&text[at..range.start], anchor);
        written.push_function(&text[range.clone()], anchor, HELPER);
        at = range.end;
    }
    written.push_generated(&text[at..], anchor);
    written
}

/// the names of the functions a module defines, and the `lambda` of each lambda in it
struct Marked {
    ranges: Vec<TextRange>,
}

impl<'a> Visitor<'a> for Marked {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::FunctionDef(function) = stmt {
            self.ranges.push(function.name.range());
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Lambda(lambda) = expr {
            self.ranges
                .push(TextRange::at(lambda.start(), "lambda".text_len()));
        }
        walk_expr(self, expr);
    }
}

#[cfg(test)]
mod tests {
    use ruff_db::files::{File, system_path_to_file};
    use ruff_db::system::DbWithWritableSystem as _;
    use ty_project::TestDb;

    use super::*;
    use crate::Config;
    use crate::columns::{ColumnOrigin, Run, RunOrigin, edited};

    /// each function the transpile of `source` tells of, one line each: its python from the
    /// keyword up to its parameters, what it stands for with the `.by` text of each place, and
    /// the `.by` text of the function around it the author named
    fn told(source: &str, config: &Config) -> Vec<String> {
        let (db, file) = crate::make_in_memory_db(source);
        told_of(&db, file, source, config)
    }

    /// [`told`], of the transpile of `file`, whose text is `source`
    fn told_of(db: &TestDb, file: File, source: &str, config: &Config) -> Vec<String> {
        let report = crate::transpile_typed_with_report(db, file, config, None)
            .unwrap_or_else(|error| panic!("{}", error.message));
        let by: Vec<&str> = source.lines().collect();
        let python: Vec<&str> = report.python.lines().collect();
        let text = |place: Option<ByPlace>| {
            place.map_or_else(
                || "-".to_owned(),
                |place| {
                    by[place.line as usize][place.start as usize..place.end as usize].to_owned()
                },
            )
        };
        report
            .functions
            .iter()
            .map(|function| {
                let head: String = python[function.line as usize][function.column as usize..]
                    .chars()
                    .take_while(|c| !matches!(c, '(' | ':'))
                    .collect();
                let kind = match function.kind {
                    FunctionKind::Block { of } => format!("block of {}", text(of)),
                    FunctionKind::Renamed { name } => format!("renamed {}", text(name)),
                    FunctionKind::Helper => "helper".to_owned(),
                };
                format!("{head} | {kind} | in {}", text(function.by_function))
            })
            .collect()
    }

    fn told_by_default(source: &str) -> Vec<String> {
        told(source, &Config::test_default())
    }

    #[test]
    fn a_function_the_author_wrote_as_it_runs_is_not_told() {
        assert_eq!(
            told_by_default("def f(x: int) -> int:\n    g = lambda y: y\n    return g(x)\n"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_trailing_lambda_s_block_is_the_block_of_its_call() {
        assert_eq!(
            told_by_default(concat!(
                "def run(f: () -> None) -> None:\n",
                "    f()\n",
                "def once_run(once f: () -> None) -> None:\n",
                "    f()\n",
                "def main() -> None:\n",
                "    run:\n",
                "        print(1)\n",
                "    once_run:\n",
                "        print(2)\n",
            )),
            vec![
                "def _trailing_lambda_0 | block of run | in main",
                "def _trailing_lambda_1 | block of once_run | in main",
            ]
        );
    }

    #[test]
    fn a_property_s_accessor_is_the_block_of_its_property() {
        assert_eq!(
            told_by_default(concat!(
                "class A:\n",
                "    var age: int = 0\n",
                "        get() = field\n",
                "        set(value):\n",
                "            field = value\n",
            )),
            vec![
                "def __init__ | helper | in -",
                "def age | block of age | in -",
                "def age | block of age | in -",
            ]
        );
    }

    #[test]
    fn a_renamed_function_is_told_by_the_name_the_author_wrote() {
        assert_eq!(
            told_by_default(concat!(
                "class A:\n",
                "    init(let x: int)\n",
                "    private def secret(self) -> int:\n",
                "        return self.x\n",
                "    protected def shared(self) -> int:\n",
                "        return self.secret()\n",
                "private def hidden() -> int:\n",
                "    return 1\n",
                "extension list:\n",
                "    def second(self) -> int:\n",
                "        return 2\n",
                "decorator def tag(fn: (...) -> object) -> int:\n",
                "    return 1\n",
            )),
            vec![
                "def _by_ext__list__second | renamed second | in -",
                "def __init__ | renamed init | in -",
                "def __secret | renamed secret | in -",
                "def _shared | renamed shared | in -",
                "def _hidden | renamed hidden | in -",
                // the two overload stubs and the dispatcher, and what the dispatcher hands back
                "def tag | renamed tag | in -",
                "def tag | renamed tag | in -",
                "def tag | renamed tag | in -",
                "def inner | helper | in tag",
            ]
        );
    }

    /// a function written without `private` that binds a name the module declares `private`
    /// runs under the name the `private` one does
    #[test]
    fn a_function_sharing_its_name_with_a_module_private_one_is_renamed() {
        assert_eq!(
            told_by_default(concat!(
                "from typing import overload\n",
                "@overload\n",
                "def f(x: int) -> int: ...\n",
                "@overload\n",
                "def f(x: str) -> str: ...\n",
                "private def f(x: int | str) -> int | str:\n",
                "    return x\n",
            )),
            vec![
                "def _f | renamed f | in -",
                "def _f | renamed f | in -",
                "def _f | renamed f | in -",
            ]
        );
        assert_eq!(
            told_by_default(concat!(
                "import sys\n",
                "if sys.platform == \"win32\":\n",
                "    private def helper() -> int:\n",
                "        return 1\n",
                "else:\n",
                "    def helper() -> int:\n",
                "        return 2\n",
            )),
            vec![
                "def _helper | renamed helper | in -",
                "def _helper | renamed helper | in -",
            ]
        );
        assert_eq!(
            told_by_default(concat!(
                "private def f() -> int:\n",
                "    return 1\n",
                "if True:\n",
                "    pass\n",
                "def f() -> int:\n",
                "    return 2\n",
                "print(f())\n",
            )),
            vec!["def _f | renamed f | in -", "def _f | renamed f | in -"]
        );
        assert_eq!(
            told_by_default(concat!(
                "private f: int = 1\n",
                "def f() -> int:\n",
                "    return 2\n",
            )),
            vec!["def _f | renamed f | in -"]
        );
    }

    /// the same in a stub, which is transpiled to one of python's
    #[test]
    fn a_stub_s_function_sharing_its_name_with_a_module_private_one_is_renamed() {
        let source = concat!(
            "import sys\n",
            "if sys.platform == \"win32\":\n",
            "    private def helper() -> int: ...\n",
            "else:\n",
            "    def helper() -> int: ...\n",
        );
        let (mut db, _) = crate::make_in_memory_db("");
        db.write_file("/stub.byi", source)
            .expect("write file failed");
        let file = system_path_to_file(&db, "/stub.byi").expect("file not in db");
        assert_eq!(
            told_of(&db, file, source, &Config::test_default()),
            vec![
                "def _helper | renamed helper | in -",
                "def _helper | renamed helper | in -",
            ]
        );
    }

    /// a module-level `private` name that already starts with `_` is written as the author
    /// wrote it, so nothing renamed it
    #[test]
    fn a_module_private_function_named_with_an_underscore_is_the_author_s() {
        assert_eq!(
            told_by_default(concat!(
                "private def _helper() -> int:\n",
                "    return 1\n",
                "private _shared: int = 1\n",
                "def _shared() -> int:\n",
                "    return 2\n",
            )),
            Vec::<String>::new()
        );
    }

    /// a property of an extension is a property as one of a class is
    #[test]
    fn an_extension_property_s_accessor_is_the_block_of_its_property() {
        assert_eq!(
            told_by_default(concat!(
                "class Widget: ...\n",
                "extension Widget:\n",
                "    let size: int\n",
                "        get() = 1\n",
            )),
            vec!["def _by_ext__Widget__size | block of size | in -"]
        );
    }

    /// the preamble goes in past a BOM, partway into the module's first line, which keeps its
    /// columns where it lands, and the preamble's functions are helpers
    #[test]
    fn a_preamble_written_past_a_bom_keeps_the_columns_of_the_line_it_goes_into() {
        let source = "\u{feff}def g(a: list[int] = []) -> int:\n    return len(a)\nprint(g())\n";
        let (db, file) = crate::make_in_memory_db(source);
        let report = crate::transpile_typed_with_report(&db, file, &Config::test_default(), None)
            .unwrap_or_else(|error| panic!("{}", error.message));
        assert!(report.python.starts_with('\u{feff}'), "{}", report.python);
        assert!(
            !report.functions.is_empty()
                && report
                    .functions
                    .iter()
                    .all(|function| function.kind == FunctionKind::Helper),
            "{:?}",
            report.functions
        );
        let (line, python) = report
            .python
            .lines()
            .enumerate()
            .find(|(_, line)| line.starts_with("def g("))
            .expect("the module's own def");
        let column = python.find('g').expect("its name");
        let run = report.columns[line]
            .iter()
            .find(|run| run.start as usize <= column && column < run.end as usize)
            .expect("a run over the name");
        let ColumnOrigin::Copied { line, column: from } = run.origin else {
            panic!("the name is not copied: {run:?}");
        };
        // the `.by` column counts the BOM, three bytes of the first line, then `def `
        let column = u32::try_from(column).expect("a short line");
        assert_eq!((line, from + (column - run.start)), (0, 7));
        assert_eq!(
            told_by_default("\u{feff}x: list[int] = [1]\nfor v in x:\n    print(v)\n")
                .into_iter()
                .filter(|function| !function.ends_with("| helper | in -"))
                .collect::<Vec<_>>(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_function_the_transpiler_writes_for_itself_is_a_helper() {
        let told = told_by_default(concat!(
            "def main() -> None:\n",
            "    fns = []\n",
            "    for i in range(2):\n",
            "        fns.append(lambda: i)\n",
            "def check(a: object) -> None:\n",
            "    b = a cast! list[int]\n",
        ));
        // the cast's runtime is pasted above the module, every function of it a helper with no
        // function of the author's around it
        let (runtime, written): (Vec<String>, Vec<String>) = told
            .into_iter()
            .partition(|function| function.ends_with("| helper | in -"));
        assert!(
            runtime
                .iter()
                .any(|function| function.starts_with("def _checked_cast_pred ")),
            "{runtime:?}"
        );
        assert_eq!(
            written,
            vec![
                "lambda i | helper | in main",
                "lambda _by_cast_value | helper | in check",
            ]
        );
    }

    /// the runtime a lowering pastes into the module is the transpiler's own
    #[test]
    fn a_pasted_runtime_helper_is_a_helper() {
        let config = Config {
            min_version: ruff_python_ast::PythonVersion::PY39,
            ..Config::test_default()
        };
        assert_eq!(
            told(
                concat!(
                    "def first(x: list[int]) -> int?:\n",
                    "    match x:\n",
                    "        case [a, *_]:\n",
                    "            return a\n",
                    "        case _:\n",
                    "            return None\n",
                ),
                &config
            ),
            vec!["def _by_match_seq | helper | in -"]
        );
    }

    /// what the transpiler writes into a module under `defs` and how it describes it
    fn resolved(output: &str, edits: &[(usize, usize, Replacement)]) -> Result<Functions, String> {
        let (text, runs) = edited(output, edits);
        let kinds = [FunctionKind::Helper];
        resolve(&text, &runs, &kinds).map_err(|error| error.message)
    }

    /// a transform that writes a `def` and records nothing of it fails the transpile, which is
    /// what keeps the record whole
    #[test]
    fn a_def_written_without_a_record_is_refused() {
        let source = "x = 1\n";
        let written = Replacement::generated("def made():\n    pass\n", 0);
        assert_eq!(
            resolved(source, &[(0, 0, written)]),
            Err(
                "the transpiler wrote the function `made` at line 1 of its python without \
                 recording what it stands for"
                    .to_owned()
            )
        );

        let mut recorded = Replacement::generated("def ", 0);
        recorded.push_function("made", 0, HELPER);
        recorded.push_generated("():\n    pass\n", 0);
        assert_eq!(
            resolved(source, &[(0, 0, recorded)]),
            Ok(vec![GeneratedFunction {
                line: 0,
                column: 0,
                kind: FunctionKind::Helper,
                by_function: None,
            }])
        );
    }

    /// a lambda is told by its mark alone: one written with none is taken to be the author's
    #[test]
    fn a_lambda_written_without_a_mark_is_the_author_s() {
        let source = "x = 1\n";
        let written = Replacement::generated("y = lambda: 1\n", 0);
        assert_eq!(resolved(source, &[(0, 0, written)]), Ok(Vec::new()));
    }

    /// a mark names its record by index, and the record holds what it stands for
    #[test]
    fn a_mark_tells_what_its_record_stands_for() {
        let output = "def f():\n    g = lambda: 1\n";
        let mut runs = crate::columns::identity(output);
        runs[1] = vec![
            Run {
                start: 0,
                end: 8,
                origin: RunOrigin::Copied { line: 1, column: 0 },
            },
            Run {
                start: 8,
                end: 14,
                origin: RunOrigin::Function(1),
            },
        ];
        let block = FunctionKind::Block {
            of: Some(ByPlace {
                line: 0,
                start: 0,
                end: 3,
            }),
        };
        assert_eq!(
            resolve(output, &runs, &[FunctionKind::Helper, block]).map_err(|e| e.message),
            Ok(vec![GeneratedFunction {
                line: 1,
                column: 8,
                kind: block,
                by_function: Some(ByPlace {
                    line: 0,
                    start: 4,
                    end: 5,
                }),
            }])
        );
    }
}
