//! how many places use each declaration of a document, and how many classes
//! subclass it or members override it: the counts an editor draws above each
//! declaration ("3 usages", "2 overrides"), for the whole document at once
//!
//! a count is what asking of the declaration's name answers, found by the same
//! code: [`crate::find_references()`] without the declaration for the usages,
//! less the imports of it, and [`crate::goto_implementation()`] less the
//! declaration itself for the subclasses and overrides. an import names the
//! declaration without using it: *find usages* still lists it, in the `import`
//! group [`crate::usage_kinds()`] puts it in, but it is not counted. so the
//! count over a declaration is the number of places its click goes to that are
//! not imports
//!
//! each of those is a search of every file of the project, which asked of each
//! declaration in turn reads every file once per declaration. the counts are
//! found instead with one pass over the files for all the declarations of the
//! document: each file is read once, and searched for each declaration whose
//! name it holds, with the same search, so each count is the same
//!
//! the declarations counted are the document's outline ([`crate::document_symbols()`])
//! at the depth a reader scans a module at: its classes and functions, and the
//! methods and properties of those classes. a dunder method is counted for its
//! overrides alone, `__eq__` overridden like any method: its usages are not
//! counted, since the language calls it rather than its name. a constructor and
//! the methods it calls (`__init__`, `__new__`, `__post_init__`,
//! `__init_subclass__`) are left out, since a subclass's is no override of its
//! base's: it takes what its own class needs, and neither the override checks
//! nor `by/documentSuperMembers` hold it to the one it replaces. a module's
//! dunder function is left out, and so is an `extension` block, which names a
//! class it does not declare. a nested function or a class inside a class is not
//! counted
//!
//! a test the file's runner collects has no usages counted: it is run, not used.
//! nor has a class it collects tests under, nor a method pytest collects as a test
//! through a class deriving from the one it is written in. neither has an autouse
//! fixture, which pytest asks for on behalf of every test it serves. a fixture a test asks for is used where it is asked for: a parameter
//! naming it, and a string naming it in a `usefixtures` mark or a
//! `request.getfixturevalue` call. what reads a test's parameter in its body reads
//! the test's own local, not the fixture (see [`crate::find_references()`])

use ruff_db::parsed::parsed_module;
use ruff_python_ast::AnyNodeRef;
use ruff_python_ast::find_node::covering_node;
use ruff_python_ast::helpers::is_dunder;
use ruff_text_size::TextRange;
use rustc_hash::FxHashSet;
use ty_python_core::{ProgramFile, semantic_index};
use ty_python_semantic::types::ide_support::{
    class_member_definitions, is_constructor_like_method, overridden_members,
};
use ty_python_semantic::{is_autouse_fixture, is_collected_by_pytest};

use crate::declaration::ClassName;
use crate::find_references::find_references_to_each;
use crate::goto_implementation::implementations_at_each;
use crate::symbols::symbols_for_file;
use crate::test_runner::{TestRunner, collected_tests, test_runner};
use crate::usage_kinds::is_import;
use crate::{Db, NavigationTarget, SymbolKind};

/// which counts to work out: each is a search of the workspace
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageCountKinds {
    /// how many places use each declaration
    pub references: bool,
    /// how many classes subclass each class, and how many members override each
    /// method
    pub implementations: bool,
}

/// what a declaration is, for the counts it has: a function is neither
/// subclassed nor overridden
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclarationKind {
    Class,
    Function,
    /// a method or a property of a class
    Method,
}

/// a declaration of the document, and its counts
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarationUsages {
    pub name: String,
    pub kind: DeclarationKind,
    /// the whole declaration, its decorators included
    pub full_range: TextRange,
    /// its name where it is declared
    pub name_range: TextRange,
    /// how many places use it, neither the declaration itself nor an import of
    /// it among them. `None` when not asked for, for a dunder method, for a test
    /// or a class tests are collected under, and for an autouse fixture
    pub references: Option<usize>,
    /// how many classes subclass a class, directly or not, and how many members
    /// of those override a method. `None` when not asked for, and for a function
    pub implementations: Option<usize>,
    /// whether a method is abstract, an `@abstractmethod` or a protocol member
    /// with no body, so that what overrides it implements it
    pub is_abstract: bool,
    /// what `implementations` counts, in the order `textDocument/implementation`
    /// answers them: each subclass of a class, or each member overriding a
    /// method, with the class it is in. empty when not asked for
    pub implementors: Vec<Implementor>,
}

/// a subclass of a counted class, or a member overriding a counted method
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Implementor {
    /// the subclass, or the class whose member overrides the method. `None` for
    /// one in no class
    pub class: Option<ClassName>,
    /// the subclass or the overriding member, where a click on it goes
    pub target: NavigationTarget,
}

/// the declarations of `file` with the counts `kinds` asks for, in source order
pub fn document_usage_counts(
    db: &dyn Db,
    file: ProgramFile<'_>,
    kinds: UsageCountKinds,
) -> Vec<DeclarationUsages> {
    let declarations = counted_declarations(db, file);
    if !kinds.references && !kinds.implementations {
        return declarations;
    }
    let source_file = file.file(db);
    let mut declarations = declarations;

    if kinds.references {
        // the language calls a dunder, not its name, and pytest runs a test and an autouse
        // fixture by themselves
        let run = run_declarations(db, file, &declarations);
        let (offsets, counted): (Vec<_>, Vec<_>) = declarations
            .iter()
            .enumerate()
            .filter(|(_, declaration)| {
                !is_dunder(&declaration.name) && !run.contains(&declaration.name_range)
            })
            .map(|(index, declaration)| (declaration.name_range.start(), index))
            .unzip();
        let found = find_references_to_each(db, file, &offsets, false);
        for (index, references) in counted.into_iter().zip(found) {
            declarations[index].references = Some(references.map_or(0, |references| {
                references
                    .iter()
                    .filter(|reference| !is_import(db, file, reference))
                    .count()
            }));
        }
    }
    if kinds.implementations {
        // a function is neither subclassed nor overridden
        let (offsets, counted): (Vec<_>, Vec<_>) = declarations
            .iter()
            .enumerate()
            .filter(|(_, declaration)| declaration.kind != DeclarationKind::Function)
            .map(|(index, declaration)| (declaration.name_range.start(), index))
            .unzip();
        let found = implementations_at_each(db, file, &offsets);
        for (index, implementations) in counted.into_iter().zip(found) {
            let declaration = &mut declarations[index];
            declaration.implementors = implementations
                .unwrap_or_default()
                .into_iter()
                // the declaration is its own first implementation
                .filter(|implementation| {
                    implementation.target.file() != source_file
                        || implementation.target.focus_range() != declaration.name_range
                })
                .map(|implementation| Implementor {
                    class: implementation.class,
                    target: implementation.target,
                })
                .collect();
            declaration.implementations = Some(declaration.implementors.len());
        }
    }

    // abstract or not only changes how a method's overrides are named, so it is
    // only worked out for one that has some
    if declarations.iter().any(|declaration| {
        declaration.kind == DeclarationKind::Method
            && declaration.implementations.is_some_and(|count| count > 0)
    }) {
        let members = class_member_definitions(db, file);
        for declaration in &mut declarations {
            if declaration.kind == DeclarationKind::Method
                && declaration.implementations.is_some_and(|count| count > 0)
            {
                declaration.is_abstract = members
                    .iter()
                    .filter(|member| member.name_range == declaration.name_range)
                    .any(|member| overridden_members(db, member).is_abstract);
            }
        }
    }
    declarations
}

/// the names of the declarations of `file`, among `declarations`, that are run rather than used:
/// the tests its runner collects and the classes it collects them under, and its autouse fixtures
///
/// under pytest that is wherever pytest collects them, a method of a class it does not collect
/// among them when a class deriving from that class collects it
fn run_declarations(
    db: &dyn Db,
    file: ProgramFile<'_>,
    declarations: &[DeclarationUsages],
) -> FxHashSet<TextRange> {
    let mut run: FxHashSet<TextRange> = FxHashSet::default();
    for test in collected_tests(db, file) {
        run.insert(test.focus_range);
        run.extend(test.classes.iter().map(|class| class.focus_range));
    }
    let is_pytest = test_runner(db, file.file(db)) == TestRunner::Pytest;
    let module = parsed_module(db, file.python_file(db)).load(db);
    let index = semantic_index(db, file);
    for declaration in declarations {
        let definition = match covering_node(module.syntax().into(), declaration.full_range).node()
        {
            AnyNodeRef::StmtFunctionDef(function) => index.expect_single_definition(db, function),
            AnyNodeRef::StmtClassDef(class) => index.expect_single_definition(db, class),
            _ => continue,
        };
        if is_autouse_fixture(db, definition) || is_pytest && is_collected_by_pytest(db, definition)
        {
            run.insert(declaration.name_range);
        }
    }
    run
}

/// the declarations of `file` that are counted, with no counts yet
fn counted_declarations(db: &dyn Db, file: ProgramFile<'_>) -> Vec<DeclarationUsages> {
    let module = parsed_module(db, file.python_file(db)).load(db);
    let symbols = symbols_for_file(db, file).to_hierarchical();
    let mut declarations = Vec::new();

    let mut add = |name: &str, kind, full_range, name_range| {
        // a dunder is only counted for its overrides, which a function has none of, and a
        // constructor overrides nothing
        let counted = match kind {
            DeclarationKind::Method => !is_constructor_like_method(name),
            DeclarationKind::Class | DeclarationKind::Function => !is_dunder(name),
        };
        if counted {
            declarations.push(DeclarationUsages {
                name: name.to_string(),
                kind,
                full_range,
                name_range,
                references: None,
                implementations: None,
                is_abstract: false,
                implementors: Vec::new(),
            });
        }
    };

    for (id, symbol) in symbols.iter() {
        match symbol.kind {
            SymbolKind::Function => {
                add(
                    &symbol.name,
                    DeclarationKind::Function,
                    symbol.full_range,
                    symbol.name_range,
                );
            }
            SymbolKind::Class => {
                let is_extension = matches!(
                    covering_node(module.syntax().into(), symbol.full_range).node(),
                    AnyNodeRef::StmtClassDef(class) if class.is_extension()
                );
                if !is_extension {
                    add(
                        &symbol.name,
                        DeclarationKind::Class,
                        symbol.full_range,
                        symbol.name_range,
                    );
                }
                for (_, member) in symbols.children(id) {
                    if matches!(
                        member.kind,
                        SymbolKind::Method | SymbolKind::Constructor | SymbolKind::Property
                    ) {
                        add(
                            &member.name,
                            DeclarationKind::Method,
                            member.full_range,
                            member.name_range,
                        );
                    }
                }
            }
            _ => {}
        }
    }
    declarations.sort_by_key(|declaration| declaration.full_range.start());
    declarations
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use crate::tests::SitePackagesCursorTestBuilder;
    use crate::tests::{CursorTest, cursor_test};
    use insta::assert_snapshot;
    use ruff_db::source::source_text;
    use ruff_source_file::LineIndex;

    use super::{DeclarationKind, UsageCountKinds, document_usage_counts};

    impl CursorTest {
        /// one line per declaration of the cursor's file: its kind, its name,
        /// the line its name is on, then `refs=` and `impls=` with each count
        /// asked for, `<class file:line>` for each implementor, and
        /// `(abstract)` for an abstract method
        fn usage_counts(&self) -> String {
            let file = self.cursor.file;
            let source = source_text(&self.db, file);
            let index = LineIndex::from_source_text(&source);
            let declarations = document_usage_counts(
                &self.db,
                self.program_file(file),
                UsageCountKinds {
                    references: true,
                    implementations: true,
                },
            );
            if declarations.is_empty() {
                return "[]".to_string();
            }
            declarations
                .iter()
                .map(|declaration| {
                    let kind = match declaration.kind {
                        DeclarationKind::Class => "class",
                        DeclarationKind::Function => "function",
                        DeclarationKind::Method => "method",
                    };
                    let mut line = format!(
                        "{kind} {} {}",
                        declaration.name,
                        index.line_index(declaration.name_range.start())
                    );
                    if let Some(references) = declaration.references {
                        let _ = write!(line, " refs={references}");
                    }
                    if let Some(implementations) = declaration.implementations {
                        let _ = write!(line, " impls={implementations}");
                    }
                    for implementor in &declaration.implementors {
                        let file = implementor.target.file();
                        let target_source = source_text(&self.db, file);
                        let _ = write!(
                            line,
                            " <{} {}:{}>",
                            implementor.class.as_ref().map_or("?", |class| class
                                .qualified_name
                                .as_deref()
                                .unwrap_or(&class.name)),
                            file.path(&self.db).as_str(),
                            LineIndex::from_source_text(&target_source)
                                .line_index(implementor.target.focus_range().start())
                        );
                    }
                    if declaration.is_abstract {
                        line.push_str(" (abstract)");
                    }
                    line
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    #[test]
    fn each_declaration_is_counted() {
        let test = cursor_test(
            "<CURSOR>
from abc import ABC, abstractmethod

class Animal(ABC):
    @abstractmethod
    def speak(self) -> str: ...

    def name(self) -> str:
        return 'animal'

class Dog(Animal):
    def speak(self) -> str:
        return 'woof'

class Puppy(Dog):
    def speak(self) -> str:
        return 'yip'

def make(animal: Animal) -> str:
    return animal.speak() + animal.name()

make(Dog())
make(Puppy())
",
        );
        assert_snapshot!(test.usage_counts(), @"
        class Animal 4 refs=2 impls=2 <main.Dog /main.py:11> <main.Puppy /main.py:15>
        method speak 6 refs=1 impls=2 <main.Dog /main.py:12> <main.Puppy /main.py:16> (abstract)
        method name 8 refs=1 impls=0
        class Dog 11 refs=2 impls=1 <main.Puppy /main.py:15>
        method speak 12 refs=0 impls=1 <main.Puppy /main.py:16>
        class Puppy 15 refs=1 impls=0
        method speak 16 refs=0 impls=0
        function make 19 refs=2
        ");
    }

    #[test]
    fn usages_in_other_files_are_counted() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                "<CURSOR>
class Shape:
    def area(self) -> float:
        return 0.0

def unused() -> None: ...
",
            )
            .source(
                "main.py",
                "
from lib import Shape

class Square(Shape):
    def area(self) -> float:
        return 1.0

print(Shape().area(), Square().area())
",
            )
            .build();
        assert_snapshot!(test.usage_counts(), @"
        class Shape 2 refs=2 impls=1 <main.Square /main.py:4>
        method area 3 refs=1 impls=1 <main.Square /main.py:5>
        function unused 6 refs=0
        ");
    }

    /// an import names a declaration without using it, and is not counted, though *find usages*
    /// lists it. what writes the name outside the scope that declares it does use it, and is
    /// counted: an assignment through the module or through an instance, one from another method,
    /// and a function's `global` statement and its assignment
    #[test]
    fn an_import_is_not_counted_and_a_write_from_elsewhere_is() {
        let test = CursorTest::builder()
            .source(
                "lib.py",
                "<CURSOR>
class Shape:
    def area(self) -> float:
        return 0.0

    def freeze(self) -> None:
        self.area = lambda: 1.0

def make() -> Shape:
    return Shape()

def reset() -> None:
    global make
    make = lambda: Shape()
",
            )
            .source(
                "main.py",
                "
import lib
from lib import Shape, make
from lib import make as build

lib.make = build
shape = Shape()
shape.area = lambda: 2.0
",
            )
            .build();
        assert_snapshot!(test.usage_counts(), @"
        class Shape 2 refs=4 impls=0
        method area 3 refs=2 impls=0
        method freeze 6 refs=0 impls=0
        function make 9 refs=3
        function reset 12 refs=0
        ");
    }

    /// a decorated method is counted by its own `def`: what the decorator hands back is defined
    /// elsewhere, and is neither an override of the method nor overridden by it
    #[test]
    fn a_decorated_method_is_counted_as_its_def() {
        let test = cursor_test(
            "<CURSOR>
def logged(func):
    def wrapper(*args, **kwargs):
        return func(*args, **kwargs)
    return wrapper

class Shape:
    def area(self) -> float:
        return 0.0

class Circle(Shape):
    @logged
    def area(self) -> float:
        return 1.0
",
        );
        assert_snapshot!(test.usage_counts(), @"
        function logged 2 refs=1
        class Shape 7 refs=1 impls=1 <main.Circle /main.py:11>
        method area 8 refs=0 impls=1 <main.Circle /main.py:13>
        class Circle 11 refs=0 impls=0
        method area 13 refs=0 impls=0
        ");
    }

    #[test]
    fn nested_functions_extensions_and_module_dunders_are_not_counted() {
        let test = CursorTest::builder()
            .source(
                "main.by",
                "<CURSOR>
class A:
    def f(self) -> None:
        def inner() -> None: ...
        inner()

extension list:
    def second(self) -> int:
        return 0

def __getattr__(name: str) -> int:
    return 0
",
            )
            .build();
        assert_snapshot!(test.usage_counts(), @"
        class A 2 refs=0 impls=0
        method f 3 refs=0 impls=0
        method second 8 refs=0 impls=0
        ");
    }

    /// a dunder method is counted for the methods overriding it, but not for its usages: the
    /// language calls it, not its name. a constructor, and a method it calls, is not counted at
    /// all: a subclass's is no override of its base's
    #[test]
    fn a_dunder_method_is_counted_for_its_overrides_alone_and_a_constructor_not_at_all() {
        let test = cursor_test(
            "<CURSOR>
class Shape:
    def __init__(self, name: str) -> None:
        self.name = name

    def __new__(cls, *args: object) -> 'Shape':
        return super().__new__(cls)

    def __init_subclass__(cls) -> None: ...

    def __eq__(self, other: object) -> bool:
        return False

class Circle(Shape):
    def __init__(self) -> None:
        super().__init__('circle')

    def __new__(cls, *args: object) -> 'Circle':
        return super().__new__(cls)

    def __eq__(self, other: object) -> bool:
        return True

Circle() == Shape('shape')
",
        );
        assert_snapshot!(test.usage_counts(), @"
        class Shape 2 refs=3 impls=1 <main.Circle /main.py:14>
        method __eq__ 11 impls=1 <main.Circle /main.py:21>
        class Circle 14 refs=2 impls=0
        method __eq__ 21 impls=0
        ");
    }

    /// pytest, installed with what the checker reads of its fixtures and marks
    fn pytest_builder() -> SitePackagesCursorTestBuilder {
        let mut builder = CursorTest::builder().with_site_packages();
        builder
            .site_packages("_pytest/__init__.pyi", "")
            .site_packages(
                "_pytest/config/__init__.py",
                "default_plugins = ()\nbuiltin_plugins = {*default_plugins}\n",
            )
            .site_packages("_pytest/mark/__init__.pyi", "")
            .site_packages(
                "_pytest/mark/structures.pyi",
                "class MarkDecorator:\n    \
                 def __call__(self, *args: object, **kwargs: object) -> object: ...\n\n\
                 class MarkGenerator:\n    usefixtures: MarkDecorator\n    \
                 parametrize: MarkDecorator\n",
            )
            .site_packages(
                "_pytest/fixtures.pyi",
                "from typing import Any, Callable\n\n\
                 def fixture(\n    function: Callable[..., Any] | None = ...,\n    *,\n    \
                 autouse: bool = ...,\n    name: str | None = ...,\n) -> Any: ...\n\n\
                 class FixtureRequest:\n    def getfixturevalue(self, argname: str) -> Any: ...\n",
            )
            .site_packages(
                "pytest/__init__.pyi",
                "from _pytest.fixtures import fixture as fixture\n\
                 from _pytest.mark.structures import MarkGenerator\n\n\
                 mark: MarkGenerator\n",
            );
        builder
    }

    /// a test pytest collects, and an autouse fixture, is run rather than used, and has no usages
    /// counted. a fixture a test asks for is counted where it is asked for: by a parameter, a
    /// `usefixtures` mark or a `getfixturevalue` call, but not where a test reads its parameter
    #[test]
    fn a_fixture_is_counted_by_its_requests_and_a_test_not_at_all() {
        let test = pytest_builder()
            .source(
                "test_example.py",
                r#"<CURSOR>
import pytest

@pytest.fixture
def backend() -> str:
    return "sqlite"

@pytest.fixture
def user(backend):
    return {"name": backend}

@pytest.fixture(autouse=True)
def reset(): ...

def helper() -> None: ...

def test_backend(backend, user):
    print(backend, backend)
    helper()

@pytest.mark.usefixtures("backend")
def test_marked(): ...

def test_dynamic(request):
    request.getfixturevalue("backend")

class TestGroup:
    def test_method(self, backend): ...

    def helper(self) -> None: ...
"#,
            )
            .build();
        assert_snapshot!(test.usage_counts(), @"
        function backend 5 refs=5
        function user 9 refs=1
        function reset 13
        function helper 15 refs=1
        function test_backend 17
        function test_marked 22
        function test_dynamic 24
        class TestGroup 27 impls=0
        method test_method 28 impls=0
        method helper 30 refs=0 impls=0
        ");
    }

    /// a `usefixtures` mark of a class applies to every test the class collects, one it inherits
    /// from a class pytest does not collect among them, and is looked up from that class. a mark
    /// held by a name applies to every test it marks, each looking it up from where it is
    /// collected. a name a `parametrize` mark passes directly is not looked up among the fixtures,
    /// whether a parameter or `getfixturevalue` asks for it
    #[test]
    fn a_fixture_is_counted_by_the_marks_of_every_test_they_apply_to() {
        let test = pytest_builder()
            .source(
                "test_example.py",
                r#"<CURSOR>
import pytest

@pytest.fixture
def cfg() -> str: ...

@pytest.fixture
def db() -> int: ...

uses_db = pytest.mark.usefixtures("db")

class BackendTests:
    def test_query(self): ...

@pytest.mark.usefixtures("cfg")
class TestSqlite(BackendTests): ...

class TestPg(BackendTests):
    pytestmark = [pytest.mark.usefixtures("cfg")]

@uses_db
def test_module(): ...

class TestOwn:
    @pytest.fixture
    def db(self) -> bytes: ...

    @uses_db
    def test_in_class(self): ...

@pytest.mark.parametrize("cfg", ["a"])
def test_direct(request, cfg):
    request.getfixturevalue("cfg")

@pytest.mark.parametrize("db", [1])
@pytest.mark.usefixtures("db")
def test_marked_direct(): ...
"#,
            )
            .build();
        assert_snapshot!(test.usage_counts(), @"
        function cfg 5 refs=2
        function db 8 refs=1
        class BackendTests 12 refs=2 impls=2 <test_example.TestSqlite /src/test_example.py:16> <test_example.TestPg /src/test_example.py:18>
        method test_query 13 impls=0
        class TestSqlite 16 impls=0
        class TestPg 18 impls=0
        function test_module 22
        class TestOwn 24 impls=0
        method db 26 refs=1 impls=0
        method test_in_class 29 impls=0
        function test_direct 32
        function test_marked_direct 37
        ");
    }

    /// a fixture registered under an explicit name is used where it is asked for by that name,
    /// though the name its function is written by is another
    #[test]
    fn a_fixture_is_counted_by_its_explicit_name() {
        let test = pytest_builder()
            .source(
                "test_example.py",
                r#"<CURSOR>
import pytest

@pytest.fixture(name="renamed")
def _renamed_impl() -> bytes: ...

def test_parameter(renamed): ...

@pytest.mark.usefixtures("renamed")
def test_marked(): ...
"#,
            )
            .build();
        assert_snapshot!(test.usage_counts(), @"
        function _renamed_impl 5 refs=2
        function test_parameter 7
        function test_marked 10
        ");
    }

    /// an autouse fixture declared under an `if` or a `try` is run like any other
    #[test]
    fn an_autouse_fixture_under_a_condition_is_not_counted() {
        let test = pytest_builder()
            .source(
                "test_example.py",
                r#"<CURSOR>
import sys

import pytest

if sys.version_info >= (3, 8):
    @pytest.fixture(autouse=True)
    def in_if() -> None: ...

try:
    @pytest.fixture(autouse=True)
    def in_try() -> None: ...
except ImportError:
    pass

def test_nothing(): ...
"#,
            )
            .build();
        assert_snapshot!(test.usage_counts(), @"
        function in_if 8
        function in_try 12
        function test_nothing 16
        ");
    }
}
