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

/// the modules under test, each a feature whose lowering reads a type of another module
const IMPORTING: &[(&str, &str)] = &[
    (
        "type_tests.by",
        "\
from shapes import Box, Round

def f(x: object) -> bool:
    return x is Round or x is list[Round] or x is Box[int]
",
    ),
    (
        "specializations.by",
        "\
from shapes import Box, made, same

def f() -> object:
    return (made[int](), same[int](1), Box[(int, str)], Box(1).kind())
",
    ),
    (
        "contexts.by",
        "\
from lib.values import Theme, rendered

def f(context theme: Theme) -> str:
    return rendered(\"a\")
",
    ),
    (
        "conversions.by",
        "\
from lib.values import Kelvin, heated, length, scaled

def f(k: Kelvin) -> (float, float, int):
    return (heated(1), scaled(k), length((1, 2)))
",
    ),
    (
        "extended.by",
        "\
import lib.ext

def f(xs: list[int]) -> (int, str):
    return (xs.second(), \"a\".shouty)
",
    ),
    (
        "enum_names.by",
        "\
from shapes import Color

a: Color = Red

def f(c: Color) -> str:
    match c:
        case Red:
            return \"red\"
        case Green | Blue:
            return \"other\"
",
    ),
    // an `enum class` of its own, and a union of types told apart by their arguments, are
    // rewritten before the types in the module are read
    (
        "enum_beside.by",
        "\
from shapes import Box, Round, made

enum class Own:
    case One, Two

def f(x: object) -> object:
    return (made[int](), Box[(int, str)], x is list[Round])
",
    ),
    (
        "erased.by",
        "\
from shapes import Box

def f(x: Box[int] | Box[str]) -> str:
    return \"int\" if x is Box[int] else \"str\"
",
    ),
    (
        "inherited.by",
        "\
from lib.calls import Base
from shapes import Store

class Derived(Base):
    override def f(self, a) -> int:
        return a

class Names(Store):
    override def get(self, key: int) -> str:
        return \"\"
",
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
    ),
    (
        "optionals.by",
        "\
from lib.calls import nested

def f() -> object:
    return nested() ?? 1
",
    ),
    (
        "witnesses.by",
        "\
import lib.conforming
from lib.interface import Shape

def f(s: Shape) -> int:
    return s.area()
",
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

#[test]
fn a_compiled_module_holds_the_python_of_the_interpreted_build() {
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
    for (name, source) in IMPORTED.iter().chain(IMPORTING) {
        write(name, source);
    }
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
    // a module the transpiler writes the same without the project says nothing here
    for (name, source) in IMPORTING {
        let name = Path::new(name).display().to_string();
        let blind = by_transforms::transpile_analysed_at(source, &config(), VERSION)
            .map(|python| without_rows(&python));
        assert_ne!(blind.as_ref(), Ok(&interpreted[&name]), "{name}");
    }
}
