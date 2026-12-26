//! the python a compiled module holds is the python the interpreted build has for it
//!
//! a definition the compiler declines runs from the python its module holds, so declining is only
//! always right where that is the python the interpreted build runs. what the transpiler writes
//! depends on the whole project, and each module here is one it would write differently if it
//! knew nothing of the modules it imports

use std::collections::BTreeMap;
use std::path::Path;

use by_build::Options;
use by_stage::emit::{CheckGate, Emit, check_and_transpile};
use by_stage::project::{BY_SOURCES, DiscoveredProject, build_project_db_for, module_roots};
use by_transforms::{Config, PythonVersion, RuntimeRequirements};
use ruff_db::diagnostic::Severity;
use ruff_db::parsed::parsed_module;
use ty_python_semantic::{Db as _, LoweringModel};

/// the modules the ones under test import from
const IMPORTED: &[(&str, &str)] = &[
    (
        "shapes.by",
        "\
class Circle:
    class Edge: ...

type Round = Circle | Circle.Edge

class Box[T]:
    init(var x: T)
    def kind(self) -> object:
        return T

class Store[K, V]:
    def get(self, key: K) -> V:
        raise NotImplementedError

def made[T]() -> object:
    return T

def same[T](x: T) -> T:
    return x

enum class Color:
    case Red, Green, Blue
",
    ),
    ("lib/__init__.by", ""),
    (
        "lib/values.by",
        "\
class Scaled:
    init(let degrees: float)

class Kelvin:
    init(let degrees: float)
    @classmethod
    def __from__(cls, value: int) -> Self:
        return cls(float(value))
    def __into__(self) -> Scaled:
        return Scaled(self.degrees)

class Vec:
    init(let x: int, let y: int)
    @classmethod
    def __of__(cls, value: (int, int)) -> Self:
        return cls(*value)

class Theme:
    init(let name: str)

def rendered(text: str, context theme: Theme) -> str:
    return text + theme.name

def heated(k: Kelvin) -> float:
    return k.degrees

def scaled(s: Scaled) -> float:
    return s.degrees

def length(v: Vec) -> int:
    return v.x + v.y
",
    ),
    (
        "lib/ext.by",
        "\
extension list:
    def second(self) -> Element:
        return self[1]

extension str:
    @property
    def shouty(self) -> str:
        return self.upper()
",
    ),
    (
        "lib/calls.by",
        "\
class Base:
    def f(self, a = 1) -> int:
        return a

class Point:
    __match_args__ = (\"x\", \"y\", \"z\")
    init(let x: int, let y: int, let z: int)

def applied(fn: int.(str) -> None) -> None:
    fn(1, \"a\")

def nested() -> int??:
    return None

class Guarded:
    protected def inner(self) -> int:
        return 1

def text() -> str:
    return \"a\"
",
    ),
    (
        "lib/ops.by",
        "\
from shapes import Circle

extension Circle:
    def __add__(self, other: Circle) -> int:
        return 2
",
    ),
    (
        "lib/interface.by",
        "\
protocol Shape:
    def area(self) -> int: ...

class Square:
    init(let side: int)
",
    ),
    (
        "lib/conforming.by",
        "\
from lib.interface import Shape, Square

extension Square(Shape):
    def area(self) -> int:
        return self.side * self.side
",
    ),
    (
        "untyped.py",
        "def things() -> \"list[int]\":\n    return ['a']\n",
    ),
];

/// the modules under test: each a feature the transpiler lowers by a type of another module, and
/// python it is only written as knowing that module
const IMPORTING: &[(&str, &str, &str)] = &[
    (
        "alias_test.by",
        "\
from shapes import Round

def f(x: object) -> bool:
    return x is Round
",
        "isinstance(x, shapes.Circle) or isinstance(x, shapes.Circle.Edge)",
    ),
    (
        "generic_test.by",
        "\
from shapes import Box, Round

def f(x: object) -> bool:
    return x is Box[Round]
",
        "_parametric_is(x, Box[Round], (0,))",
    ),
    (
        "box_test.by",
        "\
from shapes import Box

def f(x: object) -> bool:
    return x is Box[int]
",
        "_parametric_is(x, Box[int], (0,))",
    ),
    (
        "erased_call.by",
        "\
from shapes import same

def f() -> object:
    return same[int](1)
",
        "return same(1)",
    ),
    (
        "tuple_argument.by",
        "\
from shapes import Box

def f() -> object:
    return Box[(int, str)]
",
        "return Box[tuple[int, str]]",
    ),
    (
        "solved.by",
        "\
from shapes import Box

def f() -> object:
    return Box(1)
",
        "return Box[int](1)",
    ),
    (
        "conv_from.by",
        "\
from lib.values import heated

def f() -> float:
    return heated(1)
",
        "heated(_by_conv__lib_dvalues__Kelvin.__from__(1))",
    ),
    (
        "conv_into.by",
        "\
from lib.values import Kelvin, scaled

def f(k: Kelvin) -> float:
    return scaled(k)
",
        "scaled((k).__into__())",
    ),
    (
        "conv_of.by",
        "\
from lib.values import length

def f() -> int:
    return length((1, 2))
",
        "length(_by_conv__lib_dvalues__Vec.__of__((1, 2)))",
    ),
    (
        "conv_default.by",
        "\
from lib.values import Kelvin

class Warm:
    k: Kelvin = 3
",
        "k: Kelvin = _by_conv__lib_dvalues__Kelvin.__from__(3)",
    ),
    (
        "narrowed.by",
        "\
from lib.values import Kelvin

def f() -> Kelvin:
    return 3
",
        "return _by_conv__lib_dvalues__Kelvin.__from__(3)",
    ),
    (
        "ext_method.by",
        "\
import lib.ext

def f(xs: list[int]) -> int:
    return xs.second()
",
        "_by_ext__list__second(xs)",
    ),
    (
        "ext_property.by",
        "\
import lib.ext

def f() -> str:
    return \"a\".shouty
",
        "return _by_ext__str__shouty(\"a\")",
    ),
    (
        "ext_operator.by",
        "\
import lib.ops
from shapes import Circle

def f(a: Circle, b: Circle) -> int:
    return a + b
",
        "return _by_ext__Circle____add__(a, b)",
    ),
    (
        "enum_value.by",
        "\
from shapes import Color

a: Color = Red
",
        "a: Color = Color.Red",
    ),
    (
        "enum_case.by",
        "\
from shapes import Color

def f(c: Color) -> str:
    match c:
        case Red:
            return \"red\"
        case Green | Blue:
            return \"other\"
",
        "case Color.Green | Color.Blue:",
    ),
    (
        "inherited_default.by",
        "\
from lib.calls import Base

class Derived(Base):
    override def f(self, a) -> int:
        return a
",
        "def f(self, a=1) -> int:",
    ),
    (
        "base_args.by",
        "\
from shapes import Store

class Names(Store):
    override def get(self, key: int) -> str:
        return \"\"
",
        "class Names(Store[int, str]):",
    ),
    (
        "protected_member.by",
        "\
from lib.calls import Guarded

class Derived(Guarded):
    def f(self) -> int:
        return self.inner()
",
        "return self._inner()",
    ),
    (
        "character.by",
        "\
from lib.calls import text

def f() -> int:
    return text().character_count
",
        "len(_by_graphemes(text()))",
    ),
    (
        "propagate.by",
        "\
from lib.calls import nested

def f() -> int?:
    return nested()^
",
        "__by_prop_0__.value",
    ),
    (
        "operand.by",
        "\
from shapes import Circle

class Placed:
    def __add__(self, other: Circle) -> int:
        return 1
",
        "if not isinstance(other, Circle): return NotImplemented",
    ),
    (
        "attribute.by",
        "\
from lib.calls import text

class Labelled:
    label = text()
",
        "label: str = text()",
    ),
    (
        "context_arg.by",
        "\
from lib.values import Theme, rendered

def f(context theme: Theme) -> str:
    return rendered(\"a\")
",
        "rendered(\"a\", theme=theme)",
    ),
    (
        "witness.by",
        "\
import lib.conforming
from lib.interface import Shape

def f(s: Shape) -> int:
    return s.area()
",
        "_by_witness(s, _by_conv__lib_dinterface__Shape, \"area\")()",
    ),
    (
        "soundcall.by",
        "\
from shapes import same
from untyped import things

def f() -> int:
    return same(things()[0])
",
        "same(_soundness_check(things()[0], int))",
    ),
    (
        "patterns.by",
        "\
from lib.calls import Point

def f(p: Point) -> object:
    match p:
        case Point(a, *_, b):
            return (a, b)
",
        "case Point(a, _, b):",
    ),
    (
        "receivers.by",
        "\
from lib.calls import applied

def f(out: list[object]) -> None:
    applied:
        out.append(imag)
        out.append(it)
",
        "out.append(_by_self.imag)",
    ),
    (
        "enum_beside.by",
        "\
from shapes import Box, Round, made

enum class Own:
    case One, Two

def f(x: object) -> object:
    return (made[int](), Box[(int, str)], x is Box[Round])
",
        "Box[tuple[int, str]], _parametric_is(x, Box[Round], (0,))",
    ),
    (
        "erased.by",
        "\
from shapes import Box

def f(x: Box[int] | Box[str]) -> str:
    return \"int\" if x is Box[int] else \"str\"
",
        "_parametric_is(x, Box[int], (0,))",
    ),
    (
        "optionals.by",
        "\
from lib.calls import nested

def f() -> object:
    return nested() ?? 1
",
        "__by_t_0__.value if (__by_t_0__ := nested()) is not None else 1",
    ),
    (
        "checks.by",
        "\
from untyped import things

def f() -> int:
    total = 0
    for x in things():
        total += x
    return total
",
        "for x in _soundness_iter(things(), int):",
    ),
];

const VERSION: PythonVersion = PythonVersion::PY313;

/// what both builds transpile a module with, but for where the interpreted build has its helpers
/// and what it defers
fn config() -> Config {
    Config {
        min_version: VERSION,
        defer_from_imports: false,
        told_in_module: true,
        ..Config::default()
    }
}

/// the python of the program's, without what it says of the classes of a stub: a module the
/// interpreted build puts its helpers in says what the whole program reads, and a compiled one
/// says what it reads itself
fn without_rows(python: &str) -> String {
    python
        .lines()
        .filter(|line| !line.starts_with("_by_told("))
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// what the interpreted build writes for each module of the project at `root`
fn interpreted(root: &Path) -> BTreeMap<String, String> {
    let project = DiscoveredProject::discover(root).expect("a project");
    let (db, sources, rebuilder, root) =
        build_project_db_for(&project, BY_SOURCES, None, None, Some(VERSION), None)
            .expect("a project database");
    let mut written = BTreeMap::new();
    let emitted = check_and_transpile(
        &db,
        &sources,
        &mut Emit {
            config: &config(),
            gate: CheckGate::ParseErrorsOnly,
            answers_for: None,
            rebuilder: &rebuilder,
            requirements: &mut RuntimeRequirements::default(),
            runtime: None,
            roots: &module_roots(&db, &root),
            root: &root,
        },
        |module| {
            let name = module.by_path.strip_prefix(&root)?;
            written.insert(name.display().to_string(), without_rows(module.python));
            Ok(())
        },
    )
    .expect("the project is transpiled");
    let errors: Vec<String> = emitted
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity() >= Severity::Error)
        .map(|diagnostic| diagnostic.concise_message().to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
    written
}

/// what each module of the project at `root` holds when it is compiled
fn held(root: &Path) -> BTreeMap<String, String> {
    let project = DiscoveredProject::discover(root).expect("a project");
    let (db, sources, _, root) =
        build_project_db_for(&project, BY_SOURCES, None, None, Some(VERSION), None)
            .expect("a project database");
    sources
        .into_iter()
        .map(|(path, file)| {
            let program_file = db.program_file(file);
            let parsed = parsed_module(&*db, program_file.python_file(&*db)).load(&*db);
            let model = LoweringModel::new(&*db, program_file);
            let module = by_irbuild::build_module(
                &*db,
                &model.program_environment(),
                &model,
                parsed.suite(),
                "module",
                Options::default().lowering(),
            );
            assert_eq!(module.untranspiled, None, "{}", path.display());
            let name = path.strip_prefix(&root).expect("a file of the project");
            let python = module.fallback_source.expect("the module transpiles");
            (name.display().to_string(), without_rows(&python))
        })
        .collect()
}

/// the project of [`IMPORTED`] and [`IMPORTING`], written into a fresh directory
fn project() -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("a directory");
    let write = |name: &str, source: &str| {
        let path = root.path().join(name);
        std::fs::create_dir_all(path.parent().expect("a file is in a directory"))
            .expect("the directory is made");
        std::fs::write(path, source).expect("the module is written");
    };
    write(
        "pyproject.toml",
        "[project]\nname = \"p\"\nversion = \"0\"\n",
    );
    for (name, source) in IMPORTED {
        write(name, source);
    }
    for (name, source, _) in IMPORTING {
        write(name, source);
    }
    root
}

#[test]
fn a_compiled_module_holds_the_python_of_the_interpreted_build() {
    let root = project();
    let interpreted = interpreted(root.path());
    let held = held(root.path());
    assert_eq!(
        held.keys().collect::<Vec<_>>(),
        interpreted.keys().collect::<Vec<_>>()
    );
    for (name, python) in &held {
        let expected = &interpreted[name];
        assert_eq!(python, expected, "{name}");
    }
    let unlike: Vec<String> = IMPORTING
        .iter()
        .filter_map(|(name, _, written)| {
            let python = &interpreted[&Path::new(name).display().to_string()];
            (!python.contains(written))
                .then(|| format!("{name} is not written with `{written}`: {python}"))
        })
        .collect();
    assert!(unlike.is_empty(), "{}", unlike.join("\n"));
}

/// the modules of `modules` the transpiler writes as it writes them in the project, knowing
/// nothing of the modules they import. each transpiles in a database of its own, so the modules
/// under test are split over two tests to keep each short
fn written_the_same_without_the_project<'m>(modules: &[(&'m str, &str, &str)]) -> Vec<&'m str> {
    modules
        .iter()
        .filter(|(_, source, written)| {
            by_transforms::transpile_analysed_at(source, &config(), VERSION)
                .is_ok_and(|blind| without_rows(&blind).contains(written))
        })
        .map(|(name, _, _)| *name)
        .collect()
}

#[test]
fn the_first_modules_under_test_are_written_otherwise_without_the_project() {
    let (first, _) = IMPORTING.split_at(IMPORTING.len() / 2);
    assert_eq!(
        written_the_same_without_the_project(first),
        Vec::<&str>::new()
    );
}

#[test]
fn the_last_modules_under_test_are_written_otherwise_without_the_project() {
    let (_, last) = IMPORTING.split_at(IMPORTING.len() / 2);
    assert_eq!(
        written_the_same_without_the_project(last),
        Vec::<&str>::new()
    );
}
