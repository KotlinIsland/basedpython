//! Runtime tests for the visibility modifiers, and for the `__all__` a module that does not
//! bind one itself is given.
//!
//! `__all__` is the one visibility artefact with teeth at runtime: `from m
//! import *` reads it and looks every entry up, so a name in it that the module
//! does not have raises `AttributeError` at import. That makes it the place
//! where a disagreement between the list and the emitted names is fatal rather
//! than cosmetic — `private` renames its symbol, and a name bound under a
//! condition may not be bound at all where the module runs.
//!
//! The transform unit tests pin the text of the emitted `__all__`. These tests
//! close the loop by importing the module the way `__all__` is for.
//!
//! Each program is transpiled for whichever interpreter runs it, and one that needs
//! `typing_extensions` there runs on an interpreter that has it; if none is found the test
//! skips, and says so, rather than fails.

use std::path::Path;
use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile, transpile_typed};
use ruff_db::files::system_path_to_file;
use ruff_db::system::{DbWithWritableSystem, SystemPathBuf};
use ty_project::{ProjectMetadata, TestDb};

use common::{python, python_with_typing_extensions_below};

mod common;
mod interpreters;

/// Every visibility shape `__all__` reads, in both keyword orders.
const PROGRAM: &str = r#"
import json
from json import dumps
from json export loads

private def helper() -> int:
    return 1

private class Hidden:
    pass

def api() -> int:
    return helper()

public class Shown:
    pass

def _internal() -> int:
    return 2

let limit = 3
"#;

/// Import the transpiled module the way `import *` does, and report what the
/// module actually offers so a mismatch names both sides.
const IMPORTER: &str = r#"
import importlib, sys
m = importlib.import_module("emitted")
missing = [n for n in m.__all__ if not hasattr(m, n)]
assert not missing, f"__all__ names {missing}, which the module does not have"
from emitted import *
assert m.__all__ == ["loads", "api", "Shown", "limit"], f"unexpected __all__: {m.__all__}"
assert not hasattr(m, "helper") and hasattr(m, "_helper"), "`private` still renames"
assert not hasattr(m, "Hidden") and hasattr(m, "_Hidden")
assert loads("[1]") == [1] and api() == 1 and limit == 3
print("ok")
"#;

#[test]
fn every_exported_name_exists_at_runtime() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };

    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(PROGRAM, &config).expect("transpile should succeed");

    // `import *` needs a real module on the path, not a `-c` script
    let dir = tempfile::tempdir().expect("failed to create a temp dir");
    std::fs::write(dir.path().join("emitted.py"), &transpiled).expect("failed to write the module");

    let output = Command::new(&python.command)
        .arg("-c")
        .arg(IMPORTER)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "importing the transpiled module failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}

/// Names a module binds only on some platforms or python versions, only if a `try`
/// completes, only until a `del`, and only once a function that deletes one runs — with
/// a deferred `from` import under a condition among them, which the lazy-import polyfill
/// binds nothing for in the module's namespace until it is read.
const CONDITIONAL: &str = r#"
import sys

if sys.platform == "win32":
    SEP = "\\"
    def windows_only() -> str:
        return "win"
else:
    SEP = "/"

if sys.version_info >= (3, 14):
    NEWEST = 314
    from json export loads

if sys.version_info < (3, 0):
    NEVER = 0

try:
    from tomllib import loads as toml_loads
    from tomllib export TOMLDecodeError
except ImportError:
    pass

gone = 1
del gone

cache = {}

def reset() -> None:
    global cache
    del cache

def always() -> int:
    return 1
"#;

/// Read the module's `__all__` under the platform the importer patches `sys.platform` to
/// before the import, and check that `import *` binds every name in it.
const CONDITIONAL_IMPORTER: &str = r#"
import sys
platform = sys.argv[1]
sys.platform = platform
from emitted import *
import emitted
expected = ["reset", "always", "SEP"]
if platform == "win32":
    expected.append("windows_only")
if sys.version_info >= (3, 14):
    expected += ["NEWEST", "loads"]
if sys.version_info >= (3, 11):
    expected.append("TOMLDecodeError")
expected.append("cache")
assert emitted.__all__ == expected, f"{emitted.__all__} != {expected}"
assert SEP == ("\\" if platform == "win32" else "/")
if sys.version_info >= (3, 14):
    assert loads("[1]") == [1]
print("ok")
"#;

#[test]
fn a_name_the_module_may_not_bind_is_listed_where_it_does() {
    let found: Vec<_> = interpreters::interpreters()
        .into_iter()
        .filter(|interpreter| interpreter.version >= PythonVersion::PY39)
        .collect();
    assert!(
        !found.is_empty() || std::env::var_os("PYTHON").is_none(),
        "no interpreter of python 3.9 or later found"
    );
    for interpreter in &found {
        for lazy_imports in [true, false] {
            let config = Config {
                min_version: interpreter.version,
                lazy_imports,
                ..Config::default()
            };
            let transpiled = transpile(CONDITIONAL, &config).expect("transpile should succeed");
            let dir = tempfile::tempdir().expect("failed to create a temp dir");
            std::fs::write(dir.path().join("emitted.py"), &transpiled)
                .expect("failed to write the module");
            for platform in ["linux", "win32", "darwin"] {
                let output = Command::new(&interpreter.command)
                    .args(["-c", CONDITIONAL_IMPORTER, platform])
                    .current_dir(dir.path())
                    .output()
                    .expect("failed to spawn python");
                assert!(
                    output.status.success(),
                    "importing the transpiled module on {platform} failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                );
            }
        }
        interpreters::ran(interpreter, interpreter.version);
    }
}

/// a package whose `__init__` re-exports everything two of its modules export, one with
/// a hand-written `__all__` and one that is given one, beside a plain star import, whose
/// names the package does not export
const STAR_PACKAGE: [(&str, &str); 4] = [
    (
        "pkg/__init__.py",
        r#"
from .shapes export *
from .colors export *
from json import *

def area() -> int:
    return 1
"#,
    ),
    (
        "pkg/shapes.py",
        r#"
import sys

class Circle:
    pass

if sys.platform == "win32":
    class Window:
        pass

def _private() -> None:
    pass
"#,
    ),
    (
        "pkg/colors.py",
        r#"
RED = "red"
BLUE = "blue"
__all__ = ["RED"]
"#,
    ),
    (
        "main.py",
        r#"
import sys
sys.platform = sys.argv[1]
from pkg import *
import pkg
expected = ["area", "Circle"]
if sys.argv[1] == "win32":
    expected.append("Window")
expected.append("RED")
assert pkg.__all__ == expected, f"{pkg.__all__} != {expected}"
assert Circle and RED == "red"
assert "loads" not in pkg.__all__, "a plain star import exports nothing"
print("ok")
"#,
    ),
];

#[test]
fn a_star_export_re_exports_what_its_module_exports() {
    let found: Vec<_> = interpreters::interpreters()
        .into_iter()
        .filter(|interpreter| interpreter.version >= PythonVersion::PY39)
        .collect();
    for interpreter in &found {
        for lazy_imports in [true, false] {
            let config = Config {
                min_version: interpreter.version,
                lazy_imports,
                ..Config::default()
            };
            let dir = tempfile::tempdir().expect("failed to create a temp dir");
            write_program(dir.path(), &STAR_PACKAGE, &config);
            for platform in ["linux", "win32"] {
                let output = Command::new(&interpreter.command)
                    .args(["main.py", platform])
                    .current_dir(dir.path())
                    .output()
                    .expect("failed to spawn python");
                assert!(
                    output.status.success(),
                    "running the transpiled package on {platform} failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- __init__ ---\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                    std::fs::read_to_string(dir.path().join("pkg/__init__.py")).unwrap_or_default(),
                );
            }
        }
        interpreters::ran(interpreter, interpreter.version);
    }
}

/// a package whose star exports run, or not, as the package runs: one in a `try` that raises,
/// whose module is missing, the one its handler runs instead, one under an `if` that never
/// runs, and a module that binds the builtins the generated `__all__` is worked out with, and
/// the names python's star import of a module with no `__all__` binds, as a star import
/// rebinds them in the package. the package's modules re-export each other's names in a cycle,
/// so each is star imported while it runs, before it has an `__all__`, its namespace holding
/// what its lowering binds: `annotations`, the `Final` a `let` reads, and the module an `import`
/// binds without exporting, in a module the checker reads through a stub
const STAR_PACKAGE_AS_IT_RUNS: [(&str, &str); 8] = [
    (
        "pkg/__init__.by",
        r#"
try:
    from .fast_impl_missing export *
except ImportError:
    from .slow export *
if False:
    from .never export *
from .shadows export *
from .cycle_a export *
from .stubbed_a export *
"#,
    ),
    (
        "pkg/slow.by",
        r#"
def run() -> int:
    return 1
"#,
    ),
    (
        "pkg/shadows.by",
        r#"
globals = 0
getattr = 0
vars = 0
dict = 0
isinstance = 0
globals2 = 0
getattr2 = 0
"#,
    ),
    (
        "pkg/cycle_a.by",
        r#"
from .cycle_b export *

let limit = 3

def fa() -> int:
    return 1
"#,
    ),
    (
        "pkg/cycle_b.by",
        r#"
from .cycle_a export *

def fb() -> int:
    return 2
"#,
    ),
    (
        "pkg/stubbed_a.by",
        r#"
import os
from .stubbed_b export *

def sa() -> int:
    return 3
"#,
    ),
    (
        "pkg/stubbed_a.byi",
        r#"
from .stubbed_b export *

def sa() -> int: ...
"#,
    ),
    (
        "pkg/stubbed_b.by",
        r#"
from .stubbed_a export *

def sb() -> int:
    return 4
"#,
    ),
];

const STAR_PACKAGE_AS_IT_RUNS_MAIN: &str = r#"
import pkg
from pkg import *
from pkg import cycle_a, cycle_b, stubbed_a, stubbed_b
expected = ["run", "globals", "getattr", "vars", "dict", "isinstance", "globals2", "getattr2", "limit", "fa", "fb", "sa", "sb"]
assert pkg.__all__ == expected, f"{pkg.__all__} != {expected}"
assert cycle_a.__all__ == ["limit", "fa", "fb"], cycle_a.__all__
assert cycle_b.__all__ == ["fb"], cycle_b.__all__
assert stubbed_a.__all__ == ["sa", "sb"], stubbed_a.__all__
assert stubbed_b.__all__ == ["sb"], stubbed_b.__all__
assert run() == 1 and fa() == 1 and fb() == 2 and sa() == 3 and sb() == 4
print("ok")
"#;

#[test]
fn a_star_export_re_exports_what_it_bound_as_it_ran() {
    let found: Vec<_> = interpreters::interpreters()
        .into_iter()
        .filter(|interpreter| interpreter.version >= PythonVersion::PY39)
        .collect();
    for interpreter in &found {
        for lazy_imports in [true, false] {
            let config = Config {
                min_version: interpreter.version,
                lazy_imports,
                ..Config::default()
            };
            let dir = tempfile::tempdir().expect("failed to create a temp dir");
            write_typed_program(dir.path(), &STAR_PACKAGE_AS_IT_RUNS, &config);
            std::fs::write(dir.path().join("main.py"), STAR_PACKAGE_AS_IT_RUNS_MAIN)
                .expect("failed to write the entry");
            let output = Command::new(&interpreter.command)
                .arg("main.py")
                .current_dir(dir.path())
                .output()
                .expect("failed to spawn python");
            assert!(
                output.status.success(),
                "running the transpiled package failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- __init__ ---\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                std::fs::read_to_string(dir.path().join("pkg/__init__.py")).unwrap_or_default(),
            );
        }
        interpreters::ran(interpreter, interpreter.version);
    }
}

/// transpile each of `files`, the path of a `.by` file of one project and its source, into the
/// `.py` beside it under `dir`, with what the checker reads of the project's other modules. a
/// `.byi` among them is one the checker reads alone
fn write_typed_program(dir: &Path, files: &[(&str, &str)], config: &Config) {
    let mut db = TestDb::new(ProjectMetadata::new(
        ruff_python_ast::name::Name::new_static(""),
        SystemPathBuf::from("/"),
    ));
    db.init_program().expect("program init failed");
    for (path, source) in files {
        db.write_file(format!("/{path}"), source)
            .expect("write file failed");
    }
    for (path, _) in files
        .iter()
        .filter(|(path, _)| Path::new(path).extension().is_none_or(|ext| ext != "byi"))
    {
        let file = system_path_to_file(&db, format!("/{path}")).expect("file not in db");
        let transpiled = transpile_typed(&db, file, config, None)
            .unwrap_or_else(|error| panic!("transpile of {path} should succeed: {error}"));
        let target = dir.join(path.replace(".by", ".py"));
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("failed to create a package dir");
        }
        std::fs::write(target, transpiled).expect("failed to write a module");
    }
}

/// transpile each of `files`, a path and its basedpython source, into `dir`
fn write_program(dir: &Path, files: &[(&str, &str)], config: &Config) {
    for (path, source) in files {
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("failed to create a package dir");
        }
        let transpiled = transpile(source, config).expect("transpile should succeed");
        std::fs::write(target, transpiled).expect("failed to write a module");
    }
}

/// Every class-member shape a visibility keyword renames, read back from the
/// places allowed to reach it.
const MEMBERS: &str = r#"
class Counter:
    protected step: int = 2
    private total: int = 0

    init(private let label: str, protected let limit: int)

    private def bump(self) -> int:
        self.total = self.total + self.step
        return self.total

    def run(self) -> str:
        while self.total < self.limit:
            self.bump()
        return f"{self.label}:{self.total}"


class Loud(Counter):
    def describe(self) -> str:
        return f"{self.step}/{self.limit}"
"#;

/// The emitted names are what python actually stores, so the check is made
/// against `vars()` as well as against the values: a rename that lands on the
/// wrong spelling still reads back correctly from inside the class, and only
/// the stored name gives it away.
const MEMBER_IMPORTER: &str = r#"
import importlib
m = importlib.import_module("emitted")
c = m.Counter("a", 5)
assert c.run() == "a:6", c.run()
assert m.Loud("b", 3).describe() == "2/3"

stored = vars(c)
assert "_Counter__label" in stored, stored
assert "_limit" in stored, stored
assert "_Counter__total" in stored, stored
assert not hasattr(c, "label") and not hasattr(c, "total"), "a private member is mangled"
assert c._step == 2 and c._Counter__total == 6
assert not hasattr(c, "bump") and callable(c._Counter__bump)
print("ok")
"#;

#[test]
fn a_renamed_member_is_the_same_attribute_from_every_place_that_may_reach_it() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };

    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(MEMBERS, &config).expect("transpile should succeed");

    let dir = tempfile::tempdir().expect("failed to create a temp dir");
    std::fs::write(dir.path().join("emitted.py"), &transpiled).expect("failed to write the module");

    let output = Command::new(&python.command)
        .arg("-c")
        .arg(MEMBER_IMPORTER)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "importing the transpiled module failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}

/// A module-level `private` variable and a `private` class variable, reached
/// from every place that may reach each — and a parameter and a class attribute
/// that share the module variable's name, which are other bindings entirely.
const VARIABLES: &str = r#"
private count: int = 0

def bump() -> int:
    global count
    count += 1
    return count

def shadow(count: int) -> int:
    return count * 10

class Holder:
    count = 5

    def module_count(self) -> int:
        return count

class Registry:
    private class var made: int = 0

    init():
        Registry.made += 1

    @classmethod
    def total(cls) -> int:
        return cls.made
"#;

const VARIABLE_IMPORTER: &str = r#"
import importlib
m = importlib.import_module("emitted")
assert m.bump() == 1 and m.bump() == 2
assert m.shadow(3) == 30, "a parameter that shares the name is its own binding"
assert m.Holder.count == 5, "so is a class attribute"
assert m.Holder().module_count() == 2, "a method reads past its class body to the module"
assert hasattr(m, "_count") and not hasattr(m, "count"), "the module variable is renamed"
m.Registry()
m.Registry()
assert m.Registry.total() == 2
assert "_Registry__made" in vars(m.Registry) and not hasattr(m.Registry, "made")
print("ok")
"#;

#[test]
fn a_renamed_variable_is_the_same_binding_wherever_it_is_the_symbol() {
    let Some(python) = python(PythonVersion::PY39) else {
        return;
    };

    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(VARIABLES, &config).expect("transpile should succeed");

    let dir = tempfile::tempdir().expect("failed to create a temp dir");
    std::fs::write(dir.path().join("emitted.py"), &transpiled).expect("failed to write the module");

    let output = Command::new(&python.command)
        .arg("-c")
        .arg(VARIABLE_IMPORTER)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "importing the transpiled module failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}

/// Every place a class body can declare a member, every list of member names,
/// and every statement that rebinds a module-level `private` name — each read
/// back the way python reads it.
const SHAPES: &str = r#"
private last: int = 0
private err: Exception | None = None
private def loads(s: str) -> int:
    return 0
from json import loads

try:
    raise ValueError("boom")
except ValueError as err:
    pass

match 7:
    case last:
        pass

class Shape:
    if True:
        private sides: int = 3
    private scale: int = 2
    doubled = scale * 2

    private class Inner:
        pass

    @staticmethod
    private def make() -> int:
        return 4

    def area(self) -> int:
        return self.sides * self.scale + self.make()

    def inner(self) -> object:
        return Shape.Inner()

class Slotted:
    __slots__ = ("x",)
    private x: int

    def __init__(self, x: int):
        self.x = x

    def get(self) -> int:
        return self.x

class Point:
    __match_args__ = ("x",)
    private x: int

    def __init__(self, x: int):
        self.x = x

    def unpack(self) -> int:
        match self:
            case Point(x=v):
                return v
        return -1

class Base:
    protected def hook(self) -> int:
        return 1

class Child(Base):
    protected override def hook(self) -> int:
        return super().hook() + 1

    def pick(self, o: Child | Other) -> int:
        return o.hook()

class Other(Base): ...
"#;

const SHAPE_IMPORTER: &str = r#"
import importlib
m = importlib.import_module("emitted")
s = m.Shape()
assert s.area() == 10 and m.Shape.doubled == 4
assert type(s.inner()).__name__ == "__Inner"
assert m._last == 7, "a match capture binds the renamed variable"
assert m._loads("[1]") == [1], "so does an import"
assert not hasattr(m, "loads") and not hasattr(m, "last") and not hasattr(m, "err")
slotted = m.Slotted(5)
assert slotted.get() == 5 and not hasattr(slotted, "__dict__"), "the slot is the member"
assert m.Point(9).unpack() == 9, "a class pattern's keyword reads `__match_args__`'s name"
c = m.Child()
assert c.pick(c) == 2 and c.pick(m.Other()) == 1
print("ok")
"#;

#[test]
fn a_renamed_name_is_read_back_wherever_python_looks_it_up() {
    // an `override` is `typing_extensions`' before 3.12
    let Some(python) =
        python_with_typing_extensions_below(PythonVersion::PY39, PythonVersion::PY312)
    else {
        return;
    };

    let config = Config {
        min_version: python.version,
        ..Config::default()
    };
    let transpiled = transpile(SHAPES, &config).expect("transpile should succeed");

    let dir = tempfile::tempdir().expect("failed to create a temp dir");
    std::fs::write(dir.path().join("emitted.py"), &transpiled).expect("failed to write the module");

    let output = Command::new(&python.command)
        .arg("-c")
        .arg(SHAPE_IMPORTER)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "importing the transpiled module failed on {python}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
}

/// module-level `private` symbols whose underscored name the module already has: a runtime
/// helper's (`_force_unwrap`, which `x!` calls), the author's own (`_shadowed`, `_theme`), and
/// ones a lowering takes for itself (the `_T` a polyfilled type parameter is declared under, the
/// `_MISSING` a mutable default is replaced by). each renamed symbol has to go somewhere else,
/// and every place that names it has to follow
const TAKEN_NAMES: &str = r#"
_shadowed = 7
_theme = "light"

private def force_unwrap(x: int) -> int:
    return x + 100

private def shadowed() -> int:
    return 1

private type T = int

def ident[T](x: T) -> T:
    return x

def holder(v: T):
    pass

def count(xs: list[int] = []) -> int:
    return len(xs)

private let MISSING: int = 5

private context let theme = "dark"

def paint(context theme: str) -> str:
    return theme

def first(x: int | None) -> int:
    return x!

def calls() -> tuple[int, int, int, int, int, str]:
    return (first(1), force_unwrap(1), shadowed(), count(), MISSING, paint())
"#;

const TAKEN_NAMES_IMPORTER: &str = r#"
import importlib, typing
m = importlib.import_module("emitted")
assert m.calls() == (1, 101, 1, 0, 5, "dark"), m.calls()
assert m._shadowed == 7 and m._theme == "light", "the author's own names keep their values"
assert typing.get_type_hints(m.holder)["v"].__value__ is int, "`T` is still the private alias"
assert m.ident(2) == 2
print("ok")
"#;

#[test]
fn a_renamed_symbol_never_takes_a_name_the_module_already_has() {
    let Some(interpreter) = interpreters::oldest(
        PythonVersion::PY39,
        "import typing_extensions",
        "with `typing_extensions`",
    ) else {
        return;
    };
    // the oldest target the interpreter runs, where the type parameter is polyfilled
    let target = interpreter.version.min(PythonVersion::PY311);
    let config = Config {
        min_version: target,
        ..Config::default()
    };
    let transpiled = transpile(TAKEN_NAMES, &config).expect("transpile should succeed");

    let dir = tempfile::tempdir().expect("failed to create a temp dir");
    std::fs::write(dir.path().join("emitted.py"), &transpiled).expect("failed to write the module");

    let output = Command::new(&interpreter.command)
        .arg("-c")
        .arg(TAKEN_NAMES_IMPORTER)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "importing the transpiled module failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
    interpreters::ran(&interpreter, target);
}

/// class members `protected` renames to the names the lowerings of the same class body would
/// read a builtin under: `staticmethod`, which a `static def` is decorated with, and
/// `sentinel`, which a `sentinel` declaration calls on python 3.15 and later
const MEMBERS_NAMED_AS_BUILTINS: &str = r#"
class A:
    protected staticmethod: int = 3
    protected sentinel: int = 1
    sentinel MISSING

    static def helper() -> int:
        return 1

    def read(self) -> int:
        return self.staticmethod + self.sentinel

assert A.helper() == 1 and A().read() == 4 and A.MISSING === A.MISSING
print("ok")
"#;

#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn a_renamed_member_never_takes_the_name_a_builtin_is_read_under() {
    let found = interpreters::interpreters();
    // 3.15 calls the builtin `sentinel`, and an older version `typing_extensions.Sentinel`
    let able: Vec<&interpreters::Interpreter> = found
        .iter()
        .filter(|interpreter| {
            interpreter.version >= PythonVersion::PY315 || interpreter.typing_extensions
        })
        .collect();
    if able.is_empty() {
        eprintln!("skipping: no interpreter of python 3.15 or later, or with `typing_extensions`");
    }
    for interpreter in able {
        let config = Config {
            min_version: interpreter.version,
            ..Config::default()
        };
        let transpiled =
            transpile(MEMBERS_NAMED_AS_BUILTINS, &config).expect("transpile should succeed");
        let output = Command::new(&interpreter.command)
            .arg("-c")
            .arg(&transpiled)
            .output()
            .expect("failed to spawn python");
        assert!(
            output.status.success(),
            "the transpiled program failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
        interpreters::ran(interpreter, interpreter.version);
    }
}

/// a module-level `private` class named by the checks a lowering writes from a type rather
/// than from the source: the soundness checks on a loop, an assignment, a return, an
/// argument and a projection — through a container, through a private type alias, from a
/// method of another class, and against a private generic's specialization, by a public
/// argument and by a private one
const SOUNDNESS_CHECKS: &str = r#"
from typing import Any

private class Kept:
    init(let n: int)

private class Box[T]:
    init(let v: T)

private type Alias = Kept

private var kept: list[Kept] = [Kept(1), Kept(2)]

def dynamic(value: object) -> Any:
    return value

def looped() -> int:
    var sum = 0
    for one in kept:
        sum += one.n
    return sum

def assigned() -> int:
    k: Kept = dynamic(Kept(3))
    return k.n

def returned() -> Kept:
    return dynamic(Kept(4))

def takes(k: Kept) -> int:
    return k.n

def argument() -> int:
    return takes(dynamic(Kept(5)))

def projected() -> int:
    nested: dict[str, list[Kept]] = {"a": [Kept(6)]}
    return nested["a"][0].n

def aliased() -> int:
    a: Alias = dynamic(Kept(7))
    return a.n

class Reader:
    def read(self) -> int:
        var sum = 0
        for one in kept:
            sum += one.n
        return sum

def boxed() -> int:
    boxes: list[Box[int]] = [Box[int](8)]
    var sum = 0
    for box in boxes:
        sum += box.v
    return sum

def kept_boxes() -> int:
    boxes: list[Box[Kept]] = [Box[Kept](Kept(9))]
    var sum = 0
    for box in boxes:
        sum += box.v.n
    return sum

def results() -> list[int]:
    return [looped(), assigned(), returned().n, argument(), projected(), aliased(), Reader().read(), boxed(), kept_boxes()]
"#;

const SOUNDNESS_CHECKS_IMPORTER: &str = r#"
import importlib
m = importlib.import_module("emitted")
assert m.results() == [3, 3, 4, 5, 6, 7, 3, 8, 9], m.results()
m.dynamic = lambda value: "not kept"
try:
    m.returned()
except TypeError as error:
    assert "_Kept" in str(error), error
else:
    raise AssertionError("the return check let a `str` through")
assert not hasattr(m, "Kept") and not hasattr(m, "Box")
print("ok")
"#;

#[test]
fn a_soundness_check_names_a_private_class_by_its_renamed_binding() {
    // the program declares a generic class with pep 695 syntax
    let Some(interpreter) = interpreters::oldest(PythonVersion::PY312, "", "") else {
        return;
    };
    let target = interpreter.version.min(PythonVersion::PY313);
    let config = Config {
        min_version: target,
        ..Config::default()
    };
    let transpiled = transpile(SOUNDNESS_CHECKS, &config).expect("transpile should succeed");

    let dir = tempfile::tempdir().expect("failed to create a temp dir");
    std::fs::write(dir.path().join("emitted.py"), &transpiled).expect("failed to write the module");

    let output = Command::new(&interpreter.command)
        .arg("-c")
        .arg(SOUNDNESS_CHECKS_IMPORTER)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "importing the transpiled module failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
    interpreters::ran(&interpreter, target);
}

/// a module-level `private` class named by the other lowerings that write a type out at
/// runtime: an `is` type test against a class, a generic, a protocol's member and an enum
/// member, the checked casts, the specialization a reified generic and an erased union are
/// called with, the guard a `raises` clause is checked by, and the annotation inferred for
/// a class attribute, which python evaluates as the class body runs
const RUNTIME_TYPES: &str = r#"
from enum import Enum
from typing import Protocol

private class Kept:
    init(let n: int)

private class Box[T]:
    init(let v: T)

private class Oops(Exception):
    pass

class Holder[T]:
    init(let v: T)

    def kind(self) -> object:
        return T

def kind_of[T](value: T) -> object:
    return T

def is_kept(value: object) -> bool:
    return value is Kept

def is_int_box(value: object) -> bool:
    return value is Box[int]

private class HasKept(Protocol):
    k: Kept

    def get(self, other: Kept) -> Kept: ...

class Shaped:
    k: Kept = Kept(6)

    def get(self, other: Kept) -> Kept:
        return other

def has_kept(value: object) -> bool:
    return value is HasKept

private class Color(Enum):
    RED = 1
    BLUE = 2

def is_red(value: object) -> bool:
    return value is Color.RED

def count(values: list[Kept] | list[int]) -> int:
    return len(values)

def counted() -> int:
    return count([Kept(7), Kept(8)])

def checked(value: object) -> int:
    return (value cast! Kept).n

def tried(value: object) -> Kept?:
    return value cast? Kept

def held() -> object:
    return Holder(Kept(1)).kind()

def called() -> object:
    return kind_of(Kept(2))

def fails() -> int raises Oops:
    raise Oops()

def rethrow[reified E: Exception](error: E) raises E | Oops:
    raise error

def made() -> Kept:
    return Kept(5)

class Shelf:
    var item = made()
"#;

const RUNTIME_TYPES_IMPORTER: &str = r#"
import importlib
m = importlib.import_module("emitted")
kept = m._Kept(3)
assert m.is_kept(kept) and not m.is_kept(3)
assert m.is_int_box(m._Box[int](4)) and not m.is_int_box(m._Box[str]("4"))
assert m.has_kept(m.Shaped()) and not m.has_kept(object())
assert m.is_red(m._Color.RED) and not m.is_red(m._Color.BLUE)
assert m.counted() == 2
assert m.checked(kept) == 3
try:
    m.checked(3)
except TypeError:
    pass
else:
    raise AssertionError("`cast!` let an `int` through")
assert m.tried(kept) is kept and m.tried(3) is None
assert m.held() is m._Kept and m.called() is m._Kept
try:
    m.fails()
except m._Oops:
    pass
# the guard reads `E` off the specialization, and tests `(E, _Oops)` rather than the
# ceiling `Exception`, which would let the `KeyError` through
for raised in (ValueError("v"), m._Oops()):
    try:
        m.rethrow[ValueError](raised)
    except type(raised):
        pass
try:
    m.rethrow[ValueError](KeyError("k"))
except AssertionError as error:
    assert "rethrow raised KeyError" in str(error), error
else:
    raise AssertionError("the `raises` guard let a `KeyError` through")
assert m.Shelf.__annotations__["item"] is m._Kept
print("ok")
"#;

#[test]
fn a_type_written_out_at_runtime_names_a_private_class_by_its_renamed_binding() {
    // the program declares a generic class with pep 695 syntax
    let Some(interpreter) = interpreters::oldest(PythonVersion::PY312, "", "") else {
        return;
    };
    let target = interpreter.version.min(PythonVersion::PY313);
    let config = Config {
        min_version: target,
        runtime_raises_checks: true,
        ..Config::default()
    };
    let transpiled = transpile(RUNTIME_TYPES, &config).expect("transpile should succeed");

    let dir = tempfile::tempdir().expect("failed to create a temp dir");
    std::fs::write(dir.path().join("emitted.py"), &transpiled).expect("failed to write the module");

    let output = Command::new(&interpreter.command)
        .arg("-c")
        .arg(RUNTIME_TYPES_IMPORTER)
        .current_dir(dir.path())
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "importing the transpiled module failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
    interpreters::ran(&interpreter, target);
}
