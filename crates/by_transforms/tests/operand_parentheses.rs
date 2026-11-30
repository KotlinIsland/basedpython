//! every construct whose lowering copies an operand into text of its own, with every kind of
//! operand, checked to hold the operand the source wrote
//!
//! an expression's range stops inside its own parentheses, so one copied by its range is written
//! without them, and what is written beside it may be read as part of it: `(x or y) is None`
//! written as `x or y is None` parses, and means something else. so each operand is also
//! transpiled on its own, and the python of the construct has to hold an expression equal to it

use std::fmt::Write as _;

use by_transforms::{Config, PythonVersion, transpile};
use ruff_python_ast::comparable::ComparableExpr;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, OperatorPrecedence, Stmt, StmtFunctionDef};
use ruff_python_parser::parse_module;
use ruff_text_size::Ranged;

const DECLARATIONS: &str = r#"
from collections.abc import Awaitable

def number() -> int?:
    return 1

def text() -> str:
    return "a"

def numbers() -> list[int]:
    return [1]

def pair() -> (int, int):
    return (1, 2)

def anything() -> object:
    return 1

def wrapped() -> int??:
    return None

def same[T](x: T) -> T:
    return x

class Box[T]:
    init(let value: T)

class Keyed:
    def __getitem__(self, *, key: object) -> int:
        return 1

class UserId:
    init(let raw: str)

    @classmethod
    def __from__(cls, value: int?) -> Self:
        return cls(str(value))

class Holder: ...

def convert(u: UserId): ...

def tag(template: object) -> object:
    return template

def options(**kwargs: object) -> object:
    return kwargs

def run(fn: () -> object) -> object:
    return fn()

def once_run(once fn: () -> object) -> object:
    return fn()

extension list:
    def second(self) -> int:
        return 1

    @property
    def count_of(self) -> int:
        return 1

    def __matmul__(self, other: object) -> int:
        return 1

extension str:
    def shout(self, a: object, b: object = 1) -> str:
        return self

extension Holder:
    def __contains__(self, item: object) -> bool:
        return True
"#;

/// refused below 3.12
const REIFIED: &str = r#"
def reify[reified T](x: T) -> T:
    return x
"#;

const PARAMETERS: &str = "c: bool, n: int?, s: str, l: list[int], p: (int, int), o: object, \
                          t: type[int], f: (object) -> object, g: (object) -> object, \
                          w: int??, keyed: Keyed, send: int.(str) -> str, \
                          later: (object) -> Awaitable[object]";

/// each kind of operand, by how tightly it binds, of two atoms of one type
const OPERANDS: &[(OperatorPrecedence, &str)] = &[
    (OperatorPrecedence::Yield, "(yield A)"),
    (OperatorPrecedence::Yield, "(yield from [A])"),
    (OperatorPrecedence::Assign, "(v := A)"),
    (OperatorPrecedence::Assign, "(v :=\n        A  # why\n    )"),
    (OperatorPrecedence::Lambda, "(lambda: A)"),
    (OperatorPrecedence::IfElse, "(A if c else B)"),
    (OperatorPrecedence::Or, "(A or B)"),
    (OperatorPrecedence::Or, "((A or B))"),
    (
        OperatorPrecedence::Or,
        "(  # why\n        A  # a\n        or B  # b\n    )",
    ),
    (OperatorPrecedence::Or, "(A ?? B)"),
    (OperatorPrecedence::And, "(A and B)"),
    (OperatorPrecedence::Not, "(not A)"),
    (
        OperatorPrecedence::ComparisonsMembershipIdentity,
        "(A == B)",
    ),
    (
        OperatorPrecedence::ComparisonsMembershipIdentity,
        "(A in [B])",
    ),
    (
        OperatorPrecedence::ComparisonsMembershipIdentity,
        "(A === B)",
    ),
    (OperatorPrecedence::BitOr, "(A | B)"),
    (OperatorPrecedence::BitXor, "(A ^ B)"),
    (OperatorPrecedence::BitAnd, "(A & B)"),
    (OperatorPrecedence::LeftRightShift, "(A << B)"),
    (OperatorPrecedence::AddSub, "(A + B)"),
    (OperatorPrecedence::MulDivRemain, "(A * B)"),
    (OperatorPrecedence::PosNegBitNot, "(-A)"),
    (OperatorPrecedence::Exponent, "(A ** 2)"),
    (OperatorPrecedence::Await, "(await later(A))"),
    (OperatorPrecedence::CallAttribute, "(A\n        .__class__)"),
    (OperatorPrecedence::CallAttribute, "A.__class__"),
    (OperatorPrecedence::CallAttribute, "A?.real"),
    (OperatorPrecedence::CallAttribute, "(A!)"),
    (OperatorPrecedence::CallAttribute, "(A cast! int)"),
    (OperatorPrecedence::Atomic, "(A, B)"),
    (OperatorPrecedence::Atomic, "(q for q in [A])"),
    (OperatorPrecedence::Atomic, "[A]"),
];

/// where a construct puts its operand, and the two atoms the operand is made of
struct Construct {
    /// the body of a function, with `#` where the operand is
    body: &'static str,
    atoms: [&'static str; 2],
}

const fn construct(body: &'static str, atoms: [&'static str; 2]) -> Construct {
    Construct { body, atoms }
}

const NUMBER: [&str; 2] = ["number()", "n"];
const TEXT: [&str; 2] = ["text()", "s"];
const LIST: [&str; 2] = ["numbers()", "l"];
const PAIR: [&str; 2] = ["pair()", "p"];
const OBJECT: [&str; 2] = ["anything()", "o"];
const CALLABLE: [&str; 2] = ["f", "g"];
const CLASS: [&str; 2] = ["t", "t"];
const WRAPPED: [&str; 2] = ["wrapped()", "w"];

const CONSTRUCTS: &[Construct] = &[
    construct("r = # is None", NUMBER),
    construct("r = # is not None", NUMBER),
    construct("r = not # is None", NUMBER),
    construct("r = # is not None", WRAPPED),
    construct("r = # is int", NUMBER),
    construct("r = # is not int", NUMBER),
    construct("r = # is list[int]", OBJECT),
    construct("r = # is not list[int]", OBJECT),
    construct("r = # is int | list[int]", OBJECT),
    construct("r = # is not (int | list[int])", OBJECT),
    construct("r = # is True", OBJECT),
    construct("r = # is 'a'", OBJECT),
    construct("r = # is not 'a'", OBJECT),
    construct("r = # is type[int]", CLASS),
    construct("r = # is (int) -> str", OBJECT),
    construct("r = # is not str", TEXT),
    construct("assert # is None, 'm'", NUMBER),
    construct("if # is None:\n        pass", NUMBER),
    construct("while # is not None:\n        break", NUMBER),
    construct(
        "match o:\n        case 1 if # is None:\n            pass",
        NUMBER,
    ),
    construct("r = c and # is None", NUMBER),
    construct("r = 1 if # is not None else 2", NUMBER),
    construct("print(# is None)", NUMBER),
    construct("r = f'{# is None}'", NUMBER),
    construct("r = f'{# is None=}'", NUMBER),
    construct("r = # cast int", OBJECT),
    construct("r = # cast! int", OBJECT),
    construct("r = # cast? list[int]", OBJECT),
    construct("r = # ?? 1", NUMBER),
    construct("r = # ?? 1", WRAPPED),
    construct("r = n ?? #", NUMBER),
    construct("r = number() ?? #", NUMBER),
    construct("r = #?.real", NUMBER),
    construct("r = #?.bit_length()", NUMBER),
    construct("r = #?.real?.imag", NUMBER),
    construct("r = #?.real", WRAPPED),
    construct("r = #!", NUMBER),
    construct("r = #!.real", NUMBER),
    construct("r = #.second()", LIST),
    construct("r = #.count_of", LIST),
    construct("r = #.second", LIST),
    construct("r = s.shout(#)", TEXT),
    construct("r = s.shout(#, 1)", TEXT),
    construct("r = s.shout(1, #)", TEXT),
    construct("r = s.shout(1, b=#)", TEXT),
    construct("r = # @ 1", LIST),
    construct("r = l @ #", OBJECT),
    construct("r = # in Holder()", OBJECT),
    construct("r = #.0", PAIR),
    construct("convert(#)", NUMBER),
    construct("r: UserId = #", NUMBER),
    construct("r = keyed[key=#]", OBJECT),
    construct("r = options('a b'=#)", OBJECT),
    construct("r = options('a b'=1, *#)", OBJECT),
    construct("r = f'{#=}'", OBJECT),
    construct("r = tag'a {#}'", OBJECT),
    construct("r = # === None", OBJECT),
    construct("r = len(#)", TEXT),
    construct("r = #[0]", TEXT),
    construct("r = #.first", TEXT),
    construct("r = #.prefix(1)", TEXT),
    construct("r = 'a'.prefix(#)", NUMBER),
    construct("r = same[int](#)", NUMBER),
    construct("r = #[int](1)", ["same", "same"]),
    construct("r = reify(#)", NUMBER),
    construct("r = #(1)", ["reify", "reify"]),
    construct("r = #(1)", ["Box", "Box"]),
    construct("r = #[int](1)", ["Box", "Box"]),
    construct("r = send(1).send(#)", TEXT),
    construct("r = (1).send(#)", TEXT),
    construct("#:\n        pass", CALLABLE),
    construct("#():\n        pass", CALLABLE),
    construct("run(#):\n        pass", OBJECT),
    construct("for i in l:\n        r = lambda: (i, #)", OBJECT),
    construct("r = n ?? raise ValueError(#)", OBJECT),
    construct("r = 1 if # else raise ValueError()", OBJECT),
    construct(
        "r = match #:\n        case 1:\n            2\n        case _:\n            3",
        OBJECT,
    ),
    construct(
        "r = match o:\n        case 1:\n            #\n        case _:\n            3",
        OBJECT,
    ),
    construct(
        "r = for i in l:\n        break #\n    else:\n        3",
        OBJECT,
    ),
    construct("let (a, b) := #", OBJECT),
    construct(
        "let int(a) and int(b) := # else:\n        raise ValueError()",
        OBJECT,
    ),
    construct("if let int(a) := #:\n        pass", OBJECT),
    construct("if let int(a) and int(b) := #:\n        pass", OBJECT),
    construct(
        "if let int(a) := o:\n        pass\n    elif #:\n        pass",
        OBJECT,
    ),
    construct(
        "match #:\n        case int(a) and int(b):\n            pass",
        OBJECT,
    ),
    construct(
        "match o:\n        case int(a) and int(b) if #:\n            pass",
        OBJECT,
    ),
    construct("def inner(a: list[object] = #):\n        pass", OBJECT),
    construct("def inner(*, a: list[object] = #):\n        pass", OBJECT),
    construct("for i in #:\n        pass", LIST),
    construct("r: list[int] = #", LIST),
];

/// whether `operand` does not stand in `body` on its own: an optional chain runs on through what
/// is accessed on it, a trailing lambda is an argument of the call a block's header awaits, a
/// `lambda` awaits nothing, and before 3.12 a replacement field breaks no line
fn not_on_its_own(body: &str, operand: &str, version: PythonVersion) -> bool {
    let accessed = ["#.", "#?", "#[", "#(", "#!"]
        .iter()
        .any(|access| body.contains(access));
    (accessed && operand.contains("?."))
        || (body.starts_with("#:") && operand.contains("await"))
        || (body.contains("lambda") && operand.contains("await"))
        || (body.contains("f'") && operand.contains('\n') && version < PythonVersion::PY312)
}

#[derive(Default)]
struct Functions<'a>(Vec<&'a StmtFunctionDef>);

impl<'a> Visitor<'a> for Functions<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::FunctionDef(function) = stmt {
            self.0.push(function);
        }
        walk_stmt(self, stmt);
    }
}

struct Holds<'a> {
    wanted: ComparableExpr<'a>,
    found: bool,
}

impl<'a> Visitor<'a> for Holds<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        self.found |= ComparableExpr::from(expr) == self.wanted;
        walk_expr(self, expr);
    }
}

/// the python of every function of `bodies`, in one module
fn python_of(bodies: &[String], version: PythonVersion) -> Result<String, String> {
    let config = Config {
        min_version: version,
        ..Config::default()
    };
    let mut source = DECLARATIONS.to_owned();
    if version >= PythonVersion::PY312 {
        source.push_str(REIFIED);
    }
    for (index, body) in bodies.iter().enumerate() {
        let is_async = if body.contains("await") { "async " } else { "" };
        let _ = write!(
            source,
            "\n{is_async}def function{index}({PARAMETERS}):\n    {body}\n"
        );
    }
    let python = transpile(&source, &config)?;
    match parse_module(&python) {
        Ok(_) => Ok(python),
        Err(error) => Err(error.to_string()),
    }
}

/// the operands of `construct` the python of it does not hold, each with why
fn lost(
    Construct { body, atoms }: &Construct,
    operands: &[&str],
    version: PythonVersion,
) -> Vec<(String, String)> {
    let written: Vec<String> = operands
        .iter()
        .map(|operand| operand.replace('A', atoms[0]).replace('B', atoms[1]))
        .collect();
    // each operand alone, followed by each in the construct
    let bodies: Vec<String> = written
        .iter()
        .map(|operand| format!("alone = {operand}"))
        .chain(written.iter().map(|operand| body.replace('#', operand)))
        .collect();
    let python = match python_of(&bodies, version) {
        Ok(python) => python,
        // which of them it is
        Err(_) if operands.len() > 1 => {
            return operands
                .iter()
                .flat_map(|operand| {
                    lost(
                        &Construct {
                            body,
                            atoms: *atoms,
                        },
                        &[operand],
                        version,
                    )
                })
                .collect();
        }
        Err(error) => return vec![(operands.concat(), format!("refused: {error}"))],
    };
    let module = parse_module(&python)
        .expect("`python_of` parsed it")
        .into_syntax();
    let mut functions = Functions::default();
    functions.visit_body(&module.body);
    let function = |index: usize| {
        let name = format!("function{index}");
        *functions
            .0
            .iter()
            .find(|function| function.name.as_str() == name)
            .expect("every function is in the python")
    };
    operands
        .iter()
        .enumerate()
        .filter_map(|(index, operand)| {
            let used = function(operands.len() + index);
            let Some(Stmt::Assign(alone)) = function(index).body.last() else {
                return Some(((*operand).to_owned(), "it is not one expression".to_owned()));
            };
            let mut holds = Holds {
                wanted: ComparableExpr::from(&*alone.value),
                found: false,
            };
            holds.visit_body(&used.body);
            (!holds.found).then(|| ((*operand).to_owned(), python[used.range()].to_owned()))
        })
        .collect()
}

/// every construct with every operand, written for the oldest python and for one that needs no
/// polyfill
#[test]
#[ignore = "too slow for an unoptimized build: ci runs it in `cargo test (heavy transpiler tests)`"]
fn a_copied_operand_is_the_operand_written() {
    let mut failures = Vec::new();
    for version in [PythonVersion::PY310, PythonVersion::PY313] {
        for construct in CONSTRUCTS {
            let reified = construct.body.contains("reify") || construct.atoms.contains(&"reify");
            if reified && version < PythonVersion::PY312 {
                continue;
            }
            let operands: Vec<&str> = OPERANDS
                .iter()
                .map(|(_, operand)| *operand)
                .filter(|operand| !not_on_its_own(construct.body, operand, version))
                .collect();
            for (operand, why) in lost(construct, &operands, version) {
                failures.push(format!(
                    "{version} `{operand}` in `{}` of {:?}: {why}",
                    construct.body, construct.atoms
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} operands are lost:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
