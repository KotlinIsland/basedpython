use crate::CliTest;
use insta_cmd::assert_cmd_snapshot;
use std::process::Command;

fn api_lockfile_command(case: &CliTest) -> Command {
    case.command_with_subcommand("generate-api-file")
}

#[test]
fn generates_lockfile_for_basic_module() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "module.py",
        r"
class SomeClass:
    def get_value(self, value: str) -> str:
        return value.upper()

CONST: int = 42

def public_func(x: int, y: str = 'hi') -> bool:
    return True

def _private() -> None:
    pass
",
    )?;

    assert_cmd_snapshot!(
        {
            let mut cmd = api_lockfile_command(&case);
            cmd.arg("--stdout");
            cmd
        },
        @"
    success: true
    exit_code: 0
    ----- stdout -----
    #api-lock:v=1
    #tool:by=[VERSION]
    #python:default
    #modules:1
    module.CONST:v=builtins.int
    module.SomeClass.get_value:d(self:module.SomeClass,value:builtins.str)->builtins.str
    module.SomeClass:c[]
    module.public_func:d(x:builtins.int,y:builtins.str=)->builtins.bool

    ----- stderr -----
    "
    );

    Ok(())
}

#[test]
fn renders_inheritance_and_reexports() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "base.py",
            r"
class Animal:
    def speak(self) -> str:
        return ''
",
        ),
        (
            "derived.py",
            r"
from base import Animal

class Dog(Animal):
    def speak(self) -> str:
        return 'woof'
",
        ),
    ])?;

    assert_cmd_snapshot!(
        {
            let mut cmd = api_lockfile_command(&case);
            cmd.arg("--stdout");
            cmd
        },
        @"
    success: true
    exit_code: 0
    ----- stdout -----
    #api-lock:v=1
    #tool:by=[VERSION]
    #python:default
    #modules:2
    base.Animal.speak:d(self:base.Animal)->builtins.str
    base.Animal:c[]
    derived.Animal:r=base.Animal
    derived.Dog.speak:d(self:derived.Dog)->builtins.str
    derived.Dog:c[base.Animal]

    ----- stderr -----
    "
    );

    Ok(())
}

#[test]
fn renders_complex_signatures() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "sigs.py",
        r"
def f(a: int, b: str = '', /, c: float = 0.0, *args: bytes, d: bool = False, **kwargs: int) -> None:
    pass
",
    )?;

    assert_cmd_snapshot!(
        {
            let mut cmd = api_lockfile_command(&case);
            cmd.arg("--stdout");
            cmd
        },
        @"
    success: true
    exit_code: 0
    ----- stdout -----
    #api-lock:v=1
    #tool:by=[VERSION]
    #python:default
    #modules:1
    sigs.f:d(a:builtins.int,b:builtins.str=,/,c:builtins.float | builtins.int=,*args:builtins.bytes,d:builtins.bool=,**kwargs:builtins.int)->None

    ----- stderr -----
    "
    );

    Ok(())
}

#[test]
fn renders_generic_class_variance() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "g.py",
        r"
class A[T]:
    def f(self) -> T: ...

class B[T]:
    def f(self, x: T) -> None: ...

class C[T]:
    x: T
    def get(self) -> T: ...
    def set(self, v: T) -> None: ...

class D[T, U]:
    def f(self) -> T: ...
    def g(self, x: U) -> None: ...
",
    )?;

    assert_cmd_snapshot!(
        {
            let mut cmd = api_lockfile_command(&case);
            cmd.arg("--stdout");
            cmd
        },
        @"
    success: true
    exit_code: 0
    ----- stdout -----
    #api-lock:v=1
    #tool:by=[VERSION]
    #python:default
    #modules:1
    g.A.f:d(self:Self)->T
    g.A:c<+T>[]
    g.B.f:d(self:Self,x:T)->None
    g.B:c<-T>[]
    g.C.get:d(self:Self)->T
    g.C.set:d(self:Self,v:T)->None
    g.C.x:v=T
    g.C:c<T>[]
    g.D.f:d(self:Self)->T
    g.D.g:d(self:Self,x:U)->None
    g.D:c<+T,-U>[]

    ----- stderr -----
    "
    );

    Ok(())
}

/// a frozen dataclass is read-only in its fields, so it locks as covariant while an
/// otherwise identical mutable dataclass locks as invariant
#[test]
fn renders_frozen_dataclass_variance() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "fr.py",
        r"
from dataclasses import dataclass

@dataclass(frozen=True)
class Frozen[T]:
    x: T

@dataclass
class Mutable[T]:
    x: T
",
    )?;

    assert_cmd_snapshot!(
        {
            let mut cmd = api_lockfile_command(&case);
            cmd.arg("--stdout");
            cmd
        },
        @"
    success: true
    exit_code: 0
    ----- stdout -----
    #api-lock:v=1
    #tool:by=[VERSION]
    #python:default
    #modules:1
    fr.Frozen.x:v=T
    fr.Frozen:c<+T>[]{dataclass}
    fr.Mutable.x:v=T
    fr.Mutable:c<T>[]{dataclass}
    fr.dataclass:r=dataclasses.dataclass

    ----- stderr -----
    "
    );

    Ok(())
}

#[test]
fn renders_explicit_typevar_variance() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "ex.py",
        r"
from typing import TypeVar, Generic

T_co = TypeVar('T_co', covariant=True)
T_contra = TypeVar('T_contra', contravariant=True)
T = TypeVar('T')

class Box(Generic[T_co]):
    def get(self) -> T_co: ...

class Sink(Generic[T_contra]):
    def put(self, v: T_contra) -> None: ...

class Cell(Generic[T]):
    x: T
",
    )?;

    assert_cmd_snapshot!(
        {
            let mut cmd = api_lockfile_command(&case);
            cmd.arg("--stdout");
            cmd
        },
        @"
    success: true
    exit_code: 0
    ----- stdout -----
    #api-lock:v=1
    #tool:by=[VERSION]
    #python:default
    #modules:1
    ex.Box.get:d(self:Self)->T_co
    ex.Box:c<+T_co>[typing.Generic[T_co]]
    ex.Cell.x:v=T
    ex.Cell:c<T>[typing.Generic[T]]
    ex.Generic:v=typing.Generic
    ex.Sink.put:d(self:Self,v:T_contra)->None
    ex.Sink:c<-T_contra>[typing.Generic[T_contra]]
    ex.T:v=TypeVar
    ex.T_co:v=TypeVar
    ex.T_contra:v=TypeVar
    ex.TypeVar:r=typing.TypeVar

    ----- stderr -----
    "
    );

    Ok(())
}

#[test]
fn renders_decorators_on_methods() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "deco.py",
        r"
from typing import final, overload
from abc import abstractmethod

class C:
    @classmethod
    def cm(cls) -> int: ...
    @staticmethod
    def sm(x: int) -> int: ...
    @final
    def fin(self) -> int: ...
    @abstractmethod
    def abs(self) -> int: ...
    @overload
    def ov(self, x: int) -> int: ...
    @overload
    def ov(self, x: str) -> str: ...
    def ov(self, x): ...
    async def coro(self) -> int: ...
",
    )?;

    assert_cmd_snapshot!({
        let mut cmd = api_lockfile_command(&case);
        cmd.arg("--stdout");
        cmd
    });

    Ok(())
}

#[test]
fn renders_qualifiers_on_variables() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "q.py",
        r"
from typing import Final, ClassVar

X: Final[int] = 1
Y: Final = 2

class C:
    a: ClassVar[int] = 0
    b: Final[str] = 'x'
    c: int = 3
",
    )?;

    assert_cmd_snapshot!({
        let mut cmd = api_lockfile_command(&case);
        cmd.arg("--stdout");
        cmd
    });

    Ok(())
}

#[test]
fn renders_class_kind_flags() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "kind.py",
        r"
from typing import Protocol, TypedDict, NamedTuple, final
from dataclasses import dataclass
from enum import Enum

@final
class F: ...

@dataclass
class D:
    x: int

class P(Protocol):
    def m(self) -> int: ...

class TD(TypedDict):
    name: str
    age: int

class NT(NamedTuple):
    x: int
    y: int

class Colors(Enum):
    RED = 1
    BLUE = 2
",
    )?;

    assert_cmd_snapshot!({
        let mut cmd = api_lockfile_command(&case);
        cmd.arg("--stdout");
        cmd
    });

    Ok(())
}

#[test]
fn renders_instance_attributes() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "ia.py",
        r"
class C:
    def __init__(self, x: int) -> None:
        self.x: int = x
        self.y = 'hi'
",
    )?;

    assert_cmd_snapshot!({
        let mut cmd = api_lockfile_command(&case);
        cmd.arg("--stdout");
        cmd
    });

    Ok(())
}

#[test]
fn renders_generic_type_alias() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "ta.py",
        r"
type Plain = int | str
type Wrapper[T] = list[T]
",
    )?;

    assert_cmd_snapshot!({
        let mut cmd = api_lockfile_command(&case);
        cmd.arg("--stdout");
        cmd
    });

    Ok(())
}

#[test]
fn honors_dunder_all() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "al.py",
        r"
__all__ = ['public_a', '_underscore_public']

def public_a() -> None: ...
def public_b() -> None: ...
def _underscore_public() -> None: ...
",
    )?;

    assert_cmd_snapshot!({
        let mut cmd = api_lockfile_command(&case);
        cmd.arg("--stdout");
        cmd
    });

    Ok(())
}

#[test]
fn renders_property_accessors() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "p.py",
        r"
class C:
    @property
    def ro(self) -> int: ...
    @property
    def rw(self) -> int: ...
    @rw.setter
    def rw(self, v: int) -> None: ...
",
    )?;

    assert_cmd_snapshot!({
        let mut cmd = api_lockfile_command(&case);
        cmd.arg("--stdout");
        cmd
    });

    Ok(())
}

#[test]
fn writes_to_file_by_default() -> anyhow::Result<()> {
    let case = CliTest::with_file("m.py", "X: int = 1\n")?;

    let status = api_lockfile_command(&case).status()?;
    assert!(status.success());

    let out_path = case.root().join("api.lock");
    let contents = std::fs::read_to_string(&out_path)?;
    // header carries tool version, python target and module count; assert
    // the format-version line, the module-count line and the body
    assert!(
        contents.starts_with("#api-lock:v=1\n"),
        "missing format header: {contents}"
    );
    assert!(
        contents.contains("#modules:1\n"),
        "missing module-count header: {contents}"
    );
    assert!(
        contents.ends_with("m.X:v=builtins.int\n"),
        "missing body line: {contents}"
    );

    Ok(())
}

/// the project's lockfile is in its root, wherever the command runs from
#[test]
fn writes_to_the_root_of_the_project_it_is_given() -> anyhow::Result<()> {
    let case = CliTest::with_file("project/m.py", "X: int = 1\n")?;

    let status = api_lockfile_command(&case)
        .args(["--project", "project"])
        .status()?;
    assert!(status.success());

    assert!(!case.root().join("api.lock").exists());
    let contents = std::fs::read_to_string(case.root().join("project/api.lock"))?;
    assert!(
        contents.ends_with("m.X:v=builtins.int\n"),
        "missing body line: {contents}"
    );

    Ok(())
}

fn stdout_of(command: &mut Command) -> anyhow::Result<String> {
    let output = command.output()?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    Ok(String::from_utf8(output.stdout)?)
}

/// a build output is recognised by the manifest the build leaves in it, not by its name: a
/// package the author calls `build` is part of the api, and what a build wrote is not
#[test]
fn a_package_named_build_is_described_and_a_build_output_is_not() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        ("mypkg/__init__.py", ""),
        ("mypkg/build/__init__.py", "def compile_it() -> None: ...\n"),
        ("out/.by-manifest", "mypkg/__init__.py\n"),
        ("out/mypkg/__init__.py", "def generated() -> None: ...\n"),
    ])?;

    let lockfile = stdout_of(api_lockfile_command(&case).arg("--stdout"))?;
    assert!(
        lockfile.contains("\nmypkg.build.compile_it:d()->None\n"),
        "{lockfile}"
    );
    assert!(!lockfile.contains("generated"), "{lockfile}");
    Ok(())
}

/// a module whose public api depends on the python it is read for
const VERSIONED: &str = "\
import sys

if sys.version_info >= (3, 11):
    X: int = 1
else:
    X: str = \"\"
";

/// without `--python-version`, the lockfile is regenerated for the python its header names
#[test]
fn regenerates_for_the_python_the_existing_lockfile_names() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        ("main.py", VERSIONED),
        (
            "api.lock",
            "#api-lock:v=1\n#tool:by=0.0.0\n#python:3.10\n#modules:1\nmain.X:v=builtins.int\n",
        ),
    ])?;

    let printed = stdout_of(api_lockfile_command(&case).arg("--stdout"))?;
    assert!(
        printed.contains("\n#python:3.10\n#modules:1\nmain.X:v=builtins.str\n"),
        "{printed}"
    );

    let status = api_lockfile_command(&case).status()?;
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(case.root().join("api.lock"))?,
        printed
    );

    let other =
        stdout_of(api_lockfile_command(&case).args(["--stdout", "--python-version", "3.12"]))?;
    assert!(
        other.contains("\n#python:3.12\n#modules:1\nmain.X:v=builtins.int\n"),
        "{other}"
    );
    Ok(())
}

/// a lockfile in another format is regenerated in this one, saying why every line differs
#[test]
fn says_when_the_lockfile_it_regenerates_is_in_another_format() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        ("main.py", "X: int = 1\n"),
        (
            "api.lock",
            "#api-lock:v=0\n#tool:by=0.0.0\n#python:default\n#modules:1\nmain.X:v=builtins.int\n",
        ),
    ])?;

    let output = api_lockfile_command(&case).output()?;
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("is written in format `v=0`, and this by writes `v=1`"),
        "{stderr}"
    );
    assert!(std::fs::read_to_string(case.root().join("api.lock"))?.starts_with("#api-lock:v=1\n"));

    let output = api_lockfile_command(&case).output()?;
    assert!(output.stderr.is_empty(), "{output:?}");
    Ok(())
}

/// a lockfile whose python is not known is not regenerated for a guess
#[test]
fn refuses_a_lockfile_whose_python_it_cannot_read() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        ("main.py", "X: int = 1\n"),
        ("api.lock", "#api-lock:v=1\n#python:three\n"),
    ])?;
    std::fs::write(case.root().join("public.lock"), b"#python:3.10\n\xff\n")?;

    let output = api_lockfile_command(&case).output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("names a python version by cannot read"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(case.root().join("api.lock"))?,
        "#api-lock:v=1\n#python:three\n"
    );

    let output = api_lockfile_command(&case)
        .args(["-o", "public.lock"])
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("--python-version"), "{stderr}");
    Ok(())
}

/// an anonymous named tuple is described by its fields, names included, so renaming one is
/// a change to the api. a class of the module's own is described by its name, whatever it is
/// called
#[test]
fn describes_an_anonymous_named_tuple_by_its_fields() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "shapes.by",
            "def point() -> (x: int, y: str):\n    return (1, \"a\")\n\n\
             def mixed() -> (int, name: str):\n    return (1, name=\"a\")\n",
        ),
        (
            "named.py",
            "from typing import NamedTuple\n\n\
             class _AnonNamedTuple_x(NamedTuple):\n    a: int\n\n\
             def own() -> _AnonNamedTuple_x: ...\n",
        ),
    ])?;

    let lockfile = stdout_of(api_lockfile_command(&case).arg("--stdout"))?;
    for line in [
        "shapes.point:d()->(x: builtins.int, y: builtins.str)\n",
        "shapes.mixed:d()->(builtins.int, name: builtins.str)\n",
        "named.own:d()->named._AnonNamedTuple_x\n",
    ] {
        assert!(lockfile.contains(line), "expected `{line}` in:\n{lockfile}");
    }
    Ok(())
}

/// a setting takes its type from the project's settings module, which `manage.py` names and the
/// checker `by check` registers for django finds, so the lockfile records the type `by check`
/// reads. django is written outside the project and reached through an extra search path, as an
/// installed package is
#[test]
fn records_a_django_setting_as_check_reads_it() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        ("ty.toml", "[environment]\nextra-paths = [\"../libs\"]\n"),
        (
            "manage.py",
            "import os\n\nos.environ.setdefault(\"DJANGO_SETTINGS_MODULE\", \"mysite.settings\")\n",
        ),
        ("mysite/__init__.py", ""),
        ("mysite/settings.py", "ROOT_URLCONF = \"mysite.urls\"\n"),
        (
            "mysite/urls.py",
            "from django.conf import settings\n\nURLCONF = settings.ROOT_URLCONF\n",
        ),
        ("../libs/django/__init__.py", ""),
        (
            "../libs/django/conf/__init__.py",
            "from typing import Any\n\n\nclass LazySettings:\n    \
             def __getattr__(self, name: str) -> Any: ...\n\n\nsettings = LazySettings()\n",
        ),
    ])?;

    let lockfile =
        stdout_of(api_lockfile_command(&case).args(["--stdout", "--python-version", "3.12"]))?;
    assert!(
        lockfile.contains("\nmysite.urls.URLCONF:v=builtins.str\n"),
        "{lockfile}"
    );
    Ok(())
}

/// a class becoming abstract, or no longer being it, changes what a caller may do with it
#[test]
fn renders_a_class_declared_abstract() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "module.by",
        "abstract class Shape:\n    name: str = \"shape\"\n\nclass Square(Shape)\n",
    )?;

    assert_cmd_snapshot!(
        {
            let mut cmd = api_lockfile_command(&case);
            cmd.arg("--stdout");
            cmd
        },
        @"
    success: true
    exit_code: 0
    ----- stdout -----
    #api-lock:v=1
    #tool:by=[VERSION]
    #python:default
    #modules:1
    module.Shape.name:v=builtins.str
    module.Shape:c[]{abstract}
    module.Square:c[module.Shape]

    ----- stderr -----
    "
    );

    Ok(())
}
