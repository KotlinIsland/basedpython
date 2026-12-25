//! marks the stdlib functions that are written in C
//!
//! a stub declares every function with a `def`, and python makes a method of one only where it
//! is written in python: a class attribute holding `len` is `len` itself on an instance too.
//! `@builtin_function` says which of the two a `def` is
//!
//! which functions those are is asked of the interpreters rather than decided here.
//! `scripts/generate_builtin_functions.py` writes the list

use std::path::Path;

use ruff_python_ast::{Expr, ModModule, Stmt, StmtFunctionDef};
use ruff_python_parser::Parsed;
use ruff_text_size::Ranged;

use crate::{Edit, Patch, import_from_extensions_core};

const MARKER: &str = "builtin_function";

/// `module.function` on each line, sorted
const FUNCTIONS: &str = include_str!("builtin_functions.txt");

pub struct BuiltinFunctions;

impl Patch for BuiltinFunctions {
    fn name(&self) -> &'static str {
        "builtin-functions"
    }

    fn target_symbols(&self) -> &'static [&'static str] {
        // the list is regenerated rather than kept in step by hand
        &[]
    }

    fn rewrite(&self, module_path: &Path, parsed: &Parsed<ModModule>, source: &str) -> Vec<Edit> {
        let Some(module) = crate::module_qualname(module_path) else {
            return Vec::new();
        };
        let body = &parsed.syntax().body;
        let mut declared = Vec::new();
        module_functions(body, &mut declared);
        let mut edits: Vec<Edit> = declared
            .into_iter()
            .filter(|function| is_listed(&module, function.name.as_str()) && !is_marked(function))
            .map(|function| mark(function, source))
            .collect();
        if !edits.is_empty() {
            // after the marks: of two edits at one offset, the later is written first
            edits.extend(import_from_extensions_core(body, source, MARKER));
        }
        edits
    }
}

fn is_listed(module: &str, function: &str) -> bool {
    FUNCTIONS
        .lines()
        .filter_map(|line| line.rsplit_once('.'))
        .any(|listed| listed == (module, function))
}

/// the functions declared in `body` outside of any class, whichever version or platform has them
fn module_functions<'a>(body: &'a [Stmt], found: &mut Vec<&'a StmtFunctionDef>) {
    for stmt in body {
        match stmt {
            Stmt::FunctionDef(function) => found.push(function),
            Stmt::If(node) => {
                module_functions(&node.body, found);
                for clause in &node.elif_else_clauses {
                    module_functions(&clause.body, found);
                }
            }
            _ => {}
        }
    }
}

fn is_marked(function: &StmtFunctionDef) -> bool {
    function.decorator_list.iter().any(
        |decorator| matches!(&decorator.expression, Expr::Name(name) if name.id.as_str() == MARKER),
    )
}

/// the marker on a line of its own above the declaration and the decorators it has
fn mark(function: &StmtFunctionDef, source: &str) -> Edit {
    let first = function
        .decorator_list
        .first()
        .map_or_else(|| function.start(), Ranged::start)
        .to_usize();
    let line_start = source[..first].rfind('\n').map_or(0, |newline| newline + 1);
    let indent = &source[line_start..first];
    Edit {
        start: line_start,
        end: line_start,
        replacement: format!("{indent}@{MARKER}\n"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use ruff_python_ast::PySourceType;
    use ruff_python_parser::parse_unchecked_source;

    use super::{BuiltinFunctions, FUNCTIONS, module_functions};
    use crate::{Patch, apply_edits};

    #[track_caller]
    fn run(module: &str, source: &str) -> String {
        let parsed = parse_unchecked_source(source, PySourceType::BasedPythonStub);
        let edits = BuiltinFunctions.rewrite(Path::new(&format!("{module}.byi")), &parsed, source);
        apply_edits(source, edits)
    }

    #[test]
    fn a_listed_function_is_marked_and_the_marker_imported() {
        assert_eq!(
            run(
                "builtins",
                "\"\"\"doc\"\"\"\n\nimport sys\n\ndef len(obj: Sized, /) -> int\n"
            ),
            "\"\"\"doc\"\"\"\n\nimport sys\nfrom _basedpython_extensions import builtin_function\n\n\
             @builtin_function\ndef len(obj: Sized, /) -> int\n"
        );
    }

    #[test]
    fn a_module_with_no_imports() {
        assert_eq!(
            run(
                "builtins",
                "\"\"\"doc\"\"\"\n\ndef len(obj: Sized, /) -> int\n"
            ),
            "\"\"\"doc\"\"\"\n\nfrom _basedpython_extensions import builtin_function\n\n\
             @builtin_function\ndef len(obj: Sized, /) -> int\n"
        );
        assert_eq!(
            run("builtins", "def len(obj: Sized, /) -> int\n"),
            "from _basedpython_extensions import builtin_function\n\n\
             @builtin_function\ndef len(obj: Sized, /) -> int\n"
        );
    }

    #[test]
    fn every_overload_and_every_version_branch_is_marked_above_its_decorators() {
        assert_eq!(
            run(
                "builtins",
                "import sys\nif sys.version_info >= (3, 11):\n    @overload\n    \
                 def len(obj: int, /) -> int\n    def len(obj: str, /) -> int\n"
            ),
            "import sys\nfrom _basedpython_extensions import builtin_function\n\
             if sys.version_info >= (3, 11):\n    @builtin_function\n    @overload\n    \
             def len(obj: int, /) -> int\n    @builtin_function\n    def len(obj: str, /) -> int\n"
        );
    }

    #[test]
    fn a_method_and_an_unlisted_function_are_left_alone() {
        let source = "class A:\n    def len(self) -> int\n\ndef help(request: object) -> None\n";
        assert_eq!(run("builtins", source), source);
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let once = run("builtins", "def len(obj: Sized, /) -> int\n");
        assert_eq!(run("builtins", &once), once);
    }

    #[test]
    fn every_listed_function_is_declared() {
        let stdlib =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../ty_vendored/vendor/typeshed/stdlib");
        let listed: Vec<(&str, &str)> = FUNCTIONS
            .lines()
            .map(|line| line.rsplit_once('.').unwrap())
            .collect();
        for functions in listed.chunk_by(|(left, _), (right, _)| left == right) {
            let module: PathBuf = functions[0].0.split('.').collect();
            let source = std::fs::read_to_string(stdlib.join(&module).join("__init__.byi"))
                .or_else(|_| std::fs::read_to_string(stdlib.join(module.with_extension("byi"))))
                .unwrap();
            let parsed = parse_unchecked_source(&source, PySourceType::BasedPythonStub);
            let mut declared = Vec::new();
            module_functions(&parsed.syntax().body, &mut declared);
            for (module, name) in functions {
                assert!(
                    declared
                        .iter()
                        .any(|function| function.name.as_str() == *name),
                    "no stub declares `{module}.{name}`: run `scripts/generate_builtin_functions.py` again"
                );
            }
        }
    }
}
