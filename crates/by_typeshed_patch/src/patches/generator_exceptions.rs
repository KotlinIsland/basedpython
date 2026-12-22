//! carry what a generator does with a thrown-in exception into the context
//! managers `contextlib` builds from it
//!
//! a `with` statement asks its context manager's exit method what it swallows,
//! which an exit method says with a guard on the exception it is handed: it
//! swallows that exception by returning true. for `@contextmanager` that is
//! decided by the generator, which is handed the exception at its `yield` and
//! swallows what it catches there, as the `Yield` member of its `raises` clause
//! says. so this patch carries the generator's set across:
//!
//! - `contextmanager` / `asynccontextmanager` take the generator's set apart into
//!   type parameters: `Raised`, what it raises itself, and `MaySuppressed` and
//!   `Suppressed`, its `Yield` member's arguments. what a generator's set
//!   leaves out it does not do, so each defaults to `Never`
//! - `_GeneratorContextManager` / `_AsyncGeneratorContextManager` take them as
//!   class parameters: their enter and exit methods raise `Raised`, and the exit
//!   method's guard is `value is MaySuppressed else value is not Suppressed`
//! - `suppress` takes the same two: it always swallows a class written at the
//!   call, and only may swallow one given as a `type[...]` value, which can be any
//!   subclass of it, or unpacked from a collection, which can be empty
//!
//! what is always swallowed is among what may be, so `Suppressed` is bounded by
//! `MaySuppressed`, which is why it comes second
//!
//! a class parameter nothing is known about, as in a bare
//! `_GeneratorContextManager[None]`, defaults to `dynamic`: it may raise and
//! swallow anything, and accepts every context manager built from a generator
//!
//! every edit is skipped when the stub already carries it, so a second pass is a
//! no-op

use std::path::Path;

use ruff_python_ast::{Expr, ModModule, Stmt, StmtClassDef, StmtFunctionDef};
use ruff_python_parser::Parsed;
use ruff_text_size::{Ranged, TextSize};

use crate::{Edit, Expected, Patch};

pub struct GeneratorExceptions;

/// what a context manager nothing is known about raises or swallows
const UNKNOWN_SET: &str = "dynamic";

/// (decorator, the context manager class it returns, the arguments that class
/// takes before `Raised`, the class's enter and exit methods)
const DECORATORS: &[(&str, &str, &str, [&str; 2])] = &[
    (
        "contextmanager",
        "_GeneratorContextManager",
        "Element, None, None",
        ["__enter__", "__exit__"],
    ),
    (
        "asynccontextmanager",
        "_AsyncGeneratorContextManager",
        "Element, None",
        ["__aenter__", "__aexit__"],
    ),
];

impl Patch for GeneratorExceptions {
    fn name(&self) -> &'static str {
        "generator-exceptions"
    }

    fn target_symbols(&self) -> &'static [&'static str] {
        &[
            "contextlib.contextmanager",
            "contextlib.asynccontextmanager",
            "contextlib._GeneratorContextManager",
            "contextlib._AsyncGeneratorContextManager",
            "contextlib.suppress",
        ]
    }

    fn rewrite(&self, module_path: &Path, parsed: &Parsed<ModModule>, source: &str) -> Vec<Edit> {
        if crate::module_qualname(module_path).as_deref() != Some("contextlib") {
            return Vec::new();
        }
        let body = &parsed.syntax().body;
        let mut edits = Vec::new();
        import_yield(body, source, &mut edits);
        for stmt in body {
            match stmt {
                Stmt::ClassDef(class) => {
                    if let Some((_, _, _, methods)) = DECORATORS
                        .iter()
                        .find(|(_, manager, _, _)| class.name.as_str() == *manager)
                    {
                        thread_through_manager(class, methods, &mut edits);
                    } else if class.name.as_str() == "suppress" {
                        suppress_what_is_given(class, &mut edits);
                    }
                }
                Stmt::FunctionDef(function) => {
                    if let Some((_, manager, arguments, _)) = DECORATORS
                        .iter()
                        .find(|(decorator, _, _, _)| function.name.as_str() == *decorator)
                    {
                        take_the_generator_set(function, manager, arguments, &mut edits);
                    }
                }
                _ => {}
            }
        }
        edits
    }

    fn expected_text(&self) -> Vec<Expected> {
        [
            (
                "contextlib",
                "_GeneratorContextManager",
                "out Raised: BaseException = dynamic",
            ),
            (
                "contextlib",
                "_GeneratorContextManager",
                "is MaySuppressed else",
            ),
            ("contextlib", "_GeneratorContextManager", "raises Raised"),
            (
                "contextlib",
                "_AsyncGeneratorContextManager",
                "out Raised: BaseException = dynamic",
            ),
            (
                "contextlib",
                "_AsyncGeneratorContextManager",
                "is MaySuppressed else",
            ),
            (
                "contextlib",
                "_AsyncGeneratorContextManager",
                "raises Raised",
            ),
            ("contextlib", "contextmanager", "raises (Raised | Yield["),
            (
                "contextlib",
                "asynccontextmanager",
                "raises (Raised | Yield[",
            ),
            (
                "contextlib",
                "suppress",
                "out MaySuppressed: BaseException = dynamic",
            ),
            ("contextlib", "suppress", "-> suppress[Given, Given]"),
            ("contextlib", "suppress", "is MaySuppressed else"),
        ]
        .into_iter()
        .map(|(module, declaration, text)| Expected {
            module,
            declaration,
            text,
        })
        .collect()
    }
}

/// `from _basedpython_extensions import Yield`, after the last top-level import
fn import_yield(body: &[Stmt], source: &str, edits: &mut Vec<Edit>) {
    let already = body.iter().any(|stmt| {
        matches!(stmt, Stmt::ImportFrom(import)
            if import.module.as_deref() == Some("_basedpython_extensions")
                && import.names.iter().any(|alias| alias.name.as_str() == "Yield"))
    });
    if already {
        return;
    }
    let after_docstring = match body.first() {
        Some(Stmt::Expr(expr)) if expr.value.is_string_literal_expr() => &body[1..],
        _ => body,
    };
    let Some(last_import) = after_docstring
        .iter()
        .take_while(|stmt| matches!(stmt, Stmt::Import(_) | Stmt::ImportFrom(_)))
        .last()
    else {
        return;
    };
    let end = line_end(source, last_import.end());
    edits.push(insertion(
        end,
        "from _basedpython_extensions import Yield\n",
    ));
}

/// `class _GeneratorContextManager[..., out Raised = ..., out MaySuppressed = ..., in Suppressed: MaySuppressed = ...]`,
/// whose enter and exit methods raise `Raised`, and whose exit method swallows the exception in
/// flight as the generator does: always a `Suppressed`, and only a `MaySuppressed`
fn thread_through_manager(class: &StmtClassDef, methods: &[&str; 2], edits: &mut Vec<Edit>) {
    let Some(type_params) = class.type_params.as_deref() else {
        return;
    };
    if type_params
        .iter()
        .any(|param| param.name().as_str() == "Raised")
    {
        return;
    }
    edits.push(insertion(
        type_params.end() - TextSize::from(1),
        &format!(
            ", out Raised: BaseException = {UNKNOWN_SET}, out MaySuppressed: BaseException = {UNKNOWN_SET}, \
             in Suppressed: MaySuppressed = {UNKNOWN_SET}"
        ),
    ));
    let [enter, exit] = methods;
    for method in class.body.iter().filter_map(Stmt::as_function_def_stmt) {
        if method.name.as_str() == *exit {
            guard_the_exception(
                method,
                |exception| {
                    format!("{exception} is MaySuppressed else {exception} is not Suppressed")
                },
                edits,
            );
        }
        if method.name.as_str() == *enter || method.name.as_str() == *exit {
            add_raises(method, "Raised", edits);
        }
    }
}

/// `def contextmanager[..., Raised, MaySuppressed, Suppressed](func: (...) -> G raises (Raised | Yield[...])) -> (...) -> M[..., Raised, MaySuppressed, Suppressed]`:
/// the generator's own exceptions and what it does with one thrown in, taken apart
fn take_the_generator_set(
    function: &StmtFunctionDef,
    manager: &str,
    arguments: &str,
    edits: &mut Vec<Edit>,
) {
    let Some(type_params) = function.type_params.as_deref() else {
        return;
    };
    if type_params
        .iter()
        .any(|param| param.name().as_str() == "Raised")
    {
        return;
    }
    let Some(Expr::CallableType(generator)) = function
        .parameters
        .iter_non_variadic_params()
        .next()
        .and_then(|param| param.annotation())
    else {
        return;
    };
    let Some(Expr::CallableType(returned)) = function.returns.as_deref() else {
        return;
    };
    let Expr::Subscript(subscript) = returned.returns.as_ref() else {
        return;
    };
    if !matches!(subscript.value.as_ref(), Expr::Name(name) if name.id.as_str() == manager) {
        return;
    }

    edits.push(insertion(
        type_params.end() - TextSize::from(1),
        ", Raised: BaseException = Never, MaySuppressed: BaseException = Never, \
         Suppressed: MaySuppressed = Never",
    ));
    edits.push(insertion(
        generator.returns.end(),
        " raises (Raised | Yield[Suppresses=Suppressed, MaySuppress=MaySuppressed])",
    ));
    edits.push(Edit {
        start: subscript.slice.start().to_usize(),
        end: subscript.slice.end().to_usize(),
        replacement: format!("{arguments}, Raised, MaySuppressed, Suppressed"),
    });
}

/// `class suppress[out MaySuppressed = dynamic, in Suppressed: MaySuppressed = MaySuppressed]`,
/// whose exit method always swallows the classes written at the call and may swallow the rest
///
/// a written class is the class itself, which `type[final Given]` accepts and a `type[...]` value
/// does not: a value may be any subclass of its class, so it is only certain to swallow that
/// subclass. so a constructor overload taking only written classes swallows them all, and the one
/// taking anything else only may. an unpacked collection is not written classes either, and may be
/// empty
fn suppress_what_is_given(class: &StmtClassDef, edits: &mut Vec<Edit>) {
    if class.type_params.is_some() {
        return;
    }
    edits.push(insertion(
        class.name.end(),
        &format!(
            "[out MaySuppressed: BaseException = {UNKNOWN_SET}, \
             in Suppressed: MaySuppressed = MaySuppressed]"
        ),
    ));
    for method in class.body.iter().filter_map(Stmt::as_function_def_stmt) {
        match method.name.as_str() {
            "__init__" => edits.push(insertion(
                method.start(),
                "def __new__[Given: BaseException](cls, *exceptions: type[final Given]) \
                 -> suppress[Given, Given]\n    \
                 def __new__[Given: BaseException](cls, *exceptions: type[Given]) \
                 -> suppress[Given, Never]\n    ",
            )),
            "__exit__" => guard_the_exception(
                method,
                |exception| {
                    format!("{exception} is MaySuppressed else {exception} is not Suppressed")
                },
                edits,
            ),
            _ => {}
        }
    }
}

/// `guard` of the exception parameter in place of an exit method's `-> bool`: what its
/// result says about the exception in flight, which it swallows by returning true
fn guard_the_exception(
    method: &StmtFunctionDef,
    guard: impl Fn(&str) -> String,
    edits: &mut Vec<Edit>,
) {
    // `__exit__(self, type, value, traceback)`: the exception itself is the third
    let Some(exception) = method.parameters.iter_non_variadic_params().nth(2) else {
        return;
    };
    let Some(returns) = method.returns.as_deref() else {
        return;
    };
    if matches!(returns, Expr::Compare(_) | Expr::PredicateElse(_)) {
        return;
    }
    edits.push(Edit {
        start: returns.start().to_usize(),
        end: returns.end().to_usize(),
        replacement: guard(exception.parameter.name.as_str()),
    });
}

/// ` raises {set}` after `method`'s return annotation, unless it has a clause
fn add_raises(method: &StmtFunctionDef, set: &str, edits: &mut Vec<Edit>) {
    if method.raises.is_some() {
        return;
    }
    if let Some(returns) = method.returns.as_deref() {
        edits.push(insertion(returns.end(), &format!(" raises {set}")));
    }
}

fn insertion(at: TextSize, text: &str) -> Edit {
    Edit {
        start: at.to_usize(),
        end: at.to_usize(),
        replacement: text.to_string(),
    }
}

/// the offset just past the newline ending the line `offset` is on
fn line_end(source: &str, offset: TextSize) -> TextSize {
    let start = offset.to_usize();
    let end = source[start..]
        .find('\n')
        .map_or(source.len(), |newline| start + newline + 1);
    TextSize::try_from(end).unwrap_or(offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruff_python_ast::PySourceType;
    use ruff_python_parser::parse_unchecked_source;

    use crate::apply_edits;

    fn run(src: &str) -> String {
        let parsed = parse_unchecked_source(src, PySourceType::BasedPythonStub);
        let edits = GeneratorExceptions.rewrite(Path::new("contextlib.byi"), &parsed, src);
        apply_edits(src, edits)
    }

    #[test]
    fn threads_the_generator_set_through_contextmanager() {
        let src = "\
import abc
from types import TracebackType

class _GeneratorContextManager[out Element, in Send = None, out Return = None](ContextDecorator):
    override def __enter__(self) -> Element
    override def __exit__(self, typ: type[BaseException]?, value: BaseException?, traceback: TracebackType?) -> bool?

def contextmanager[Parameters: (*: *, **: *), Element](func: (**Parameters) -> Generator[Element, None, object]) -> (**Parameters) -> _GeneratorContextManager[Element]: ...
";
        let expected = "\
import abc
from types import TracebackType
from _basedpython_extensions import Yield

class _GeneratorContextManager[out Element, in Send = None, out Return = None, out Raised: BaseException = dynamic, out MaySuppressed: BaseException = dynamic, in Suppressed: MaySuppressed = dynamic](ContextDecorator):
    override def __enter__(self) -> Element raises Raised
    override def __exit__(self, typ: type[BaseException]?, value: BaseException?, traceback: TracebackType?) -> value is MaySuppressed else value is not Suppressed raises Raised

def contextmanager[Parameters: (*: *, **: *), Element, Raised: BaseException = Never, MaySuppressed: BaseException = Never, Suppressed: MaySuppressed = Never](func: (**Parameters) -> Generator[Element, None, object] raises (Raised | Yield[Suppresses=Suppressed, MaySuppress=MaySuppressed])) -> (**Parameters) -> _GeneratorContextManager[Element, None, None, Raised, MaySuppressed, Suppressed]: ...
";
        assert_eq!(run(src), expected);
        assert_eq!(run(&run(src)), expected);
    }

    #[test]
    fn suppress_suppresses_what_it_is_given() {
        let src = "\
import abc

class suppress(AbstractContextManager[None, bool]):
    init(self, *exceptions: type[BaseException])
    override def __exit__(self, exctype: type[BaseException]?, excinst: BaseException?, exctb: TracebackType?) -> bool
";
        let expected = "\
import abc
from _basedpython_extensions import Yield

class suppress[out MaySuppressed: BaseException = dynamic, in Suppressed: MaySuppressed = MaySuppressed](AbstractContextManager[None, bool]):
    def __new__[Given: BaseException](cls, *exceptions: type[final Given]) -> suppress[Given, Given]
    def __new__[Given: BaseException](cls, *exceptions: type[Given]) -> suppress[Given, Never]
    init(self, *exceptions: type[BaseException])
    override def __exit__(self, exctype: type[BaseException]?, excinst: BaseException?, exctb: TracebackType?) -> excinst is MaySuppressed else excinst is not Suppressed
";
        assert_eq!(run(src), expected);
        assert_eq!(run(&run(src)), expected);
    }

    #[test]
    fn imports_yield_after_a_module_docstring() {
        let src = "\
\"\"\"docs\"\"\"

import abc

class suppress(AbstractContextManager[None, bool]): ...
";
        assert!(run(src).starts_with(
            "\"\"\"docs\"\"\"\n\nimport abc\nfrom _basedpython_extensions import Yield\n"
        ));
    }

    #[test]
    fn leaves_other_modules_alone() {
        let src = "def contextmanager[T](func: () -> T) -> () -> T: ...\n";
        let parsed = parse_unchecked_source(src, PySourceType::BasedPythonStub);
        assert!(
            GeneratorExceptions
                .rewrite(Path::new("other.byi"), &parsed, src)
                .is_empty()
        );
    }
}
