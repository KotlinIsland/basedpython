//! Runtime divergence tests for the **pep 695 polyfill** target.
//!
//! The other runtime tests transpile for the interpreter they run on, which reaches
//! the polyfill only on an interpreter older than 3.12. These run it on purpose, at
//! targets below 3.12 — the default output target (`--min-version 3.10`), the one a
//! user gets without passing a flag, among them. Three separate lowerings reached it
//! emitting python that raised on import while `by check` reported nothing:
//!
//! - a callable arrow (`(T) -> R`) rendered `Callable[[T], R]`, keeping the
//!   pre-polyfill parameter names while the polyfill bound `_T` / `_R`
//! - a `type` alias over a variadic emitted `type_params=(_T, Unpack[_Ts])`,
//!   which `TypeAliasType` rejects
//! - a keyword subscript or a `*Ts` inside an alias value or a type-parameter
//!   bound reached the output in its `.by` spelling
//!
//! Asserting on the lowered *text* is what let all three through, so these
//! tests execute it instead.

use std::process::Command;

use by_transforms::{Config, PythonVersion, transpile};

mod common;
mod interpreters;
use interpreters::Interpreter;

/// exercises the polyfill's typevar rename across every position that renders
/// replacement text rather than patching source bytes
const RENAMES: &str = r#"
def apply[T, R](fn: (T) -> R, t: T) -> R:
    return fn(t)

class Holder[T, R]:
    def apply(self, fn: (T) -> R, t: T) -> R:
        return fn(t)

class Deco[**P, R]:
    def __init__(self, fn: (**P) -> R) -> None:
        self.fn = fn

    def call(self, *args: P.args, **kwargs: P.kwargs) -> R:
        return self.fn(*args, **kwargs)

assert apply(str, 1) == "1", "arrow parameter and return rename together"
assert Holder[int, str]().apply(str, 2) == "2", "a method's arrow renames too"
assert Deco(str).call(3) == "3", "a parameters-spec arrow renames too"

# the annotation has to survive introspection, not merely import: at 3.9 the
# module is emitted with `from __future__ import annotations`, so a stale name
# raises here rather than at import
import typing
assert set(typing.get_type_hints(apply)) == {"fn", "t", "return"}, "annotations resolve"

print("ok")
"#;

/// a type naming the type parameters of two generics, one inside the other, which other lowerings
/// write: local and evaluated, in a base, and as an alias's value
const NESTED_RENAMES: &str = r#"
import typing

class Base[B]:
    pass

class Outer[Z](Base[(Z) -> int]):
    type Alias[Q] = (map[Q], Z) -> Q
    type Plain = (Z) -> list[Z]

    def local[X](self, a: X) -> X:
        v: ((X) -> Z) | None = None
        w: dict[str, (X) -> (Z) -> X] = {}
        return a if v is None and not w else a

    def signature[X](self, a: X, k: (X) -> Z, j: list[(Z, (X) -> Z)]) -> Z:
        type Inner[W] = ((X, W) -> Z)?
        return k(a)

    def evaluated[X](self, a: X, k: (X, (Z) -> X)? = None) -> X:
        class Held:
            held: list[(X) -> Z] = []
        return a if not Held().held else a

    def innermost[X](self, a: X, k: (X, Z) -> X) -> X:
        def inner[W](w: W, k: (X, W) -> (Z) -> W) -> W:
            return w
        return inner(a, lambda x, w: lambda z: w)

def outer[Z](z: Z) -> Z:
    class Local:
        def g[X](self, a: X) -> X:
            v: dict[str, (X) -> Z] = {}
            return a if v else a
    assert Local().g(1) == 1
    return z

box = Outer[int]()
assert box.local("a") == "a", "in a local annotation"
assert box.signature("ab", len, []) == 2, "in a signature"
assert box.evaluated(1) == 1, "in an evaluated type"
assert box.innermost("s", lambda x, z: x) == "s", "of three generics"
assert outer("z") == "z", "in a class a generic function declares"

hints: dynamic = typing.get_type_hints(Outer.signature)
assert hints["k"] == typing.Callable[[hints["a"]], hints["return"]], "each by its own name"

print("ok")
"#;

/// a name spelled like a type parameter that another scope binds nearer it, and a parameter of a
/// generic class read in a generic class nested in it
const SHADOWED_NAMES: &str = r#"
import typing
from typing import Annotated

class Outer[X, Y]:
    class Inner[W]:
        def m(self, x: X? = None, w: W? = None) -> str:
            return "inner"

        def n[Z](self, z: Z, x: ((X, Z) -> W)? = None) -> Z:
            return z

    def local[Z](self, z: Z) -> object:
        class X: ...
        def f(v: (X, Y) -> Z, w: X, u: (X, Y), t: {"k": (X, Z)}): ...
        hints: dynamic = f.__annotations__
        assert typing.get_args(hints["v"])[0][0] == X, hints
        assert typing.get_args(hints["u"])[0] == X, hints
        type Pair = (X, Z)
        assert typing.get_args(Pair.__value__)[0] == X, Pair.__value__
        return hints["w"] == X

    def argument[Z](self, z: Z) -> Z:
        def g(X: int, f: (Y) -> Z) -> int:
            h: dict[str, (Y) -> Z] = {}
            return X + len(h)
        assert g(1, lambda y: z) == 1
        return z

    def values[Z](self, z: Z) -> Z:
        def f(v: (Annotated[Z, (lambda X: X + 1)(3), [X for X in (1, 2)]], Y)): ...
        hints: dynamic = f.__annotations__["v"]
        assert typing.get_args(hints)[0].__metadata__ == (4, [1, 2]), hints
        return z

    def generic[X: int](self, x: X, f: ((X) -> X)? = None) -> X:
        return x if f is None else f(x)

assert Outer.Inner().m() == "inner"
assert Outer.Inner().n(1) == 1
assert Outer().local(1)
assert Outer().argument("a") == "a"
assert Outer().values("a") == "a"
assert Outer().generic(2, lambda x: x) == 2

print("ok")
"#;

/// a type broken over lines where it is written into a string or a class, two spellings of one
/// type, the metadata of an `Annotated` and of a decorated type, a fold beside another type, a
/// body of an extension's accessor, and an unpacked type alias
const WRITTEN_ELSEWHERE: &str = r#"
import typing
from typing import Annotated, Annotated as Renamed

type Event = {
    "id": str
        | int,  # why
    "of": (list[int]
        | None)
}
type Spelled = {"a": (int | str) | None}
type SpelledAgain = {"a": int | str
    | None}

def event(e: Event, n: (a: int
    | str, b: Later
    | None), p: protocol(real: int
    | bool)) -> None: ...

class Later: ...

class Declared:
    init(let a: int
        | str, let b: (int, Later
        | None))

e: Event = {"id": 1, "of": None}
assert e == {"id": 1, "of": None}
assert Declared(1, (1, None)).a == 1
spelled: dynamic = Spelled
assert spelled.__value__ == SpelledAgain.__value__, "one type is one class"
hints: dynamic = typing.get_type_hints(event)
assert typing.get_type_hints(hints["n"])["b"] == typing.Union[Later, None]
o: object = 1
assert (o cast! (int
    | str)) == 1

pair: dynamic = tuple[int, typing.Literal[1]]

def marked(x: object): return x

def meta(
    a: (Annotated[int, list[(int, 1)], "a", (1, 2)], str),
    b: Renamed[int, list[(int, 1)], "a", (1, 2)],
    c: @marked(list[(int, 1)]) int,
    d: (dict[1 + 1, dynamic]) -> dict[1 + 1, "q"],
): ...

hints = meta.__annotations__
for annotated in [typing.get_args(hints["a"])[0], hints["b"]]:
    assert annotated.__metadata__ == (list[pair], "a", (1, 2)), annotated
assert hints["c"].__metadata__ == (list[pair],), hints["c"]
assert typing.get_args(hints["d"])[1] == dict[typing.Literal[2], typing.Literal["q"]], hints["d"]

class Box[T]:
    def __init__(self) -> None: ...

extension int:
    let made: object
        get():
            def check(x: object) -> (x is int):
                return isinstance(x, int)
            return (list[(int, 1)], check(1), Box[(int, 1)]() is None)
    let short: object
        get() = [list[(int, 1)], list[int?]]

assert (3).made == (list[pair], True, False), (3).made
assert (3).short == [list[pair], list[int | None]], (3).short

type Alias = (int, 1)

def unpacked(x: (int, *Alias), y: tuple[int, *Alias]): ...

assert len(unpacked.__annotations__) == 2

print("ok")
"#;

/// the alias / bound positions, where the polyfill re-renders a whole statement
/// and has to splice in what the other passes rewrote inside it
const ALIASES: &str = r#"
class Pair[A, B]:
    def __init__(self) -> None:
        self.tag = "pair"

type Named = Pair[int, B=str]
type Starred[T, *Ts] = tuple[T, *Ts]

def bounded[T: Pair[int, B=str]](t: T) -> str:
    return t.tag

class Bounded[T: Pair[int, B=str]]:
    def tag(self, t: T) -> str:
        return t.tag

assert bounded(Pair()) == "pair", "a keyword subscript in a bound lowers"
assert Bounded[Pair]().tag(Pair()) == "pair", "and in a class's bound"
assert Starred.__type_params__ != (), "the variadic reached `type_params`"

print("ok")
"#;

/// a bound or default naming another type parameter. the `TypeVar` call evaluates both, so an
/// unmangled name here is a `NameError` at import — which a text assertion on the lowered output
/// cannot see, because the text it asserts on is what raises
const DEPENDENT_BOUNDS: &str = r#"
def pick[T, R: T](t: T, r: R) -> R:
    return r

def fallback[T, R = T](t: T, r: R) -> R:
    return r

class Owner[T]:
    def narrow[U: T](self, u: U) -> U:
        return u

assert pick(object(), 1) == 1, "a bound naming an earlier parameter imports"
assert fallback(object(), 1) == 1, "so does a default naming one"
assert Owner().narrow(2) == 2, "and a bound naming an enclosing list's parameter"

# the bound has to resolve to the very TypeVar the earlier parameter emitted, not to some
# other object that merely happens to be in scope
import typing
hints = typing.get_type_hints(pick)
assert hints["r"].__bound__ == hints["t"], "the bound resolves to the earlier parameter"

print("ok")
"#;

/// `some T` declares a type parameter named after its parameter, which python writes nowhere
/// in a type-parameter list, so it is a `TypeVar` at every version. the signature reads the
/// hole under the parameter's name and the body reads the parameter under it
const SOME_PARAMETERS: &str = r#"
def inc(n: some int) -> int:
    return n + 1

def echo(n: some int) -> n:
    return n

def pair[T](x: T, n: some int) -> n:
    def inner() -> None:
        assert n == 3, "the body reads the parameter, not the type parameter"
    inner()
    return n

assert inc(1) == 2, "the parameter list survives"
assert echo(2) == 2, "the return type names the hole"
assert pair("a", 3) == 3, "a hole beside a written type parameter"

import typing
hints = typing.get_type_hints(echo)
assert hints["return"] == hints["n"], "the return type is the parameter's type parameter"

print("ok")
"#;

/// every place a type is evaluated where it is written, holding a union. `A | B` calls
/// `type.__or__`, which python only grew in 3.10, so below it each has to be spelled
/// `Union[A, B]` — whether the author wrote the union with `|`, `or` or `?`, and at any
/// depth in the type
const EVALUATED_UNIONS: &str = r#"
import typing
from typing import cast

Optionals = list[int?]
Values = dict[str, int | None]
Either = list[int or str]
Pairs = list[(int, str | None)]
Handlers = list[(int | None) -> str]
Bound = typing.TypeVar("Bound", bound=int | str)

class Items(list[int | str]):
    pass

def bounded[T: int | str](t: T) -> T:
    return t

class Holder[T: list[int?]]:
    pass

def annotated(a: list[int?], b: int or str) -> int?:
    return None

assert Optionals == list[typing.Optional[int]], "an optional inside a value subscript"
assert Values == dict[str, typing.Optional[int]], "a union inside a value subscript"
assert Either == list[typing.Union[int, str]], "a keyword union"
assert Pairs == list[tuple[int, typing.Optional[str]]], "a union in a tuple type"
assert Handlers == list[typing.Callable[[typing.Optional[int]], str]], "a union in an arrow"
assert Bound.__bound__ == typing.Union[int, str], "a typing construct's type argument"
assert Items.__orig_bases__ == (list[typing.Union[int, str]],), "a class base"
assert cast(int | str, 1) == 1 and cast(list[int?], [2]) == [2], "a cast target"
assert bounded(3) == 3, "a polyfilled bound"
assert Holder[list[int]]() is not None, "a polyfilled class bound"
hints = typing.get_type_hints(annotated)
assert hints["a"] == list[typing.Optional[int]], "an optional the lowering spelled"
assert hints["b"] == typing.Union[int, str], "a keyword union the lowering spelled"
assert isinstance(None, int?) and not isinstance("a", int?), "an optional as a classinfo"
assert isinstance(None, int? | str) and isinstance(None, (bytes, float?)), "nested in a classinfo"
assert isinstance("a", (int | str)?) and issubclass(bool, int?), "around a union, and in issubclass"
assert isinstance(1, (bytes, (float, int | str))), "in a tuple nested in the classinfo"
from builtins import isinstance as is_instance
assert is_instance(1, int | str), "an isinstance reached by another name"

print("ok")
"#;

/// the evaluated unions that need `typing_extensions` below 3.13: an alias is a
/// `TypeAliasType`, and a type parameter with a default a `TypeVar` that takes one
const EVALUATED_UNIONS_EXTENSIONS: &str = r#"
import typing

type Alias = list[int?] | str

def defaulted[T = int | None]() -> None:
    pass

assert Alias.__value__ == typing.Union[list[typing.Optional[int]], str], "an alias value"
print("ok")
"#;

/// a module that binds the names of the constructors the polyfill calls. its own
/// `from typing import TypeVar` takes no `default=` below 3.13, and its `Generic` is the
/// module's to bind
const OWN_CONSTRUCTORS: &str = r#"
from typing import TypeVar

U = TypeVar("U")

class Generic:
    pass

def defaulted[T = int](t: T) -> T:
    return t

class Box[T = str]:
    pass

class Deco[**P]:
    pass

assert defaulted(1) == 1, "a defaulted function"
assert Box.__parameters__[0].__default__ == str, "a defaulted class"
assert len(Deco.__parameters__) == 1, "a parameter specification"
assert U.__name__ == "U" and Generic.__module__ == "__main__", "the module's own names"
print("ok")
"#;

/// a module that binds the names of the type variables the polyfill declares its type
/// parameters as. each declaration is written into the scope the generic stands in, so one
/// under a name the module binds would overwrite it
const OWN_TYPE_VARIABLES: &str = r#"
import typing
from typing import TypeVar

_T = TypeVar("_T", bound=int)

def legacy(x: _T) -> _T:
    return x

def modern[T](x: T) -> T:
    return x

class Holder:
    _U = "a class attribute"

    def method[U](self, x: U) -> U:
        return x

if len("a") == 2:
    def skipped[S](x: S) -> S:
        return x

def later[S](x: S) -> S:
    return x

assert _T.__bound__ === int, "the module's own type variable keeps its bound"
assert typing.get_type_hints(legacy)["x"] === _T, "and a function declared over it reads it"
assert typing.get_type_hints(modern)["x"] !== _T, "a type parameter is a type variable of its own"
assert Holder._U == "a class attribute", "a class body keeps its own name"
assert typing.get_type_hints(later)["x"].__bound__ === None, "a declaration in an `if` not taken"
print("ok")
"#;

/// a default on a parameter specification or a variadic. python rejects a parameter without
/// a default after one with a default, so dropping either default fails the class at import
const DEFAULTED_PACKS: &str = r#"
class Box[T = str, **P = [int]]:
    pass

class Row[T = str, *Ts = *tuple[int, str]]:
    pass

class Shaped[T = str, P: (*: *, **: *) = (int, bytes)]:
    pass

def call[T = int, **P = [str]](x: T) -> T:
    return x

def defaults(cls: type) -> list[object]:
    # `typing_extensions` before 4.12 keeps a parameter list default as a tuple, and from 3.12
    # its `Unpack` is `typing`'s, so the value is compared rather than its container or module
    return [
        list(default) if isinstance(default, tuple) else default
        for default in (parameter.__default__ for parameter in getattr(cls, "__parameters__"))
    ]

assert defaults(Box) == [str, [int]], "a parameter specification's default"
assert repr(defaults(Row)[1]).rpartition(".")[2] in ("Unpack[tuple[int, str]]", "*tuple[int, str]"), "a variadic's"
assert defaults(Shaped) == [str, [int, bytes]], "a parameter list, as a list"
assert call(1) == 1, "a defaulted function"
print("ok")
"#;

/// a method's type variable, and a nested function's, is declared at module scope, where
/// `typing.get_type_hints` resolves the annotations that name it: in the function's module
/// namespace, which a class body or an enclosing function's locals are not part of
const METHOD_TYPE_VARIABLES: &str = r#"
import typing

class Box:
    def put[T](self, x: T) -> T:
        return x

def outer():
    def inner[U](y: U) -> U:
        return y
    return inner

hints = typing.get_type_hints(Box.put)
assert hints["x"] === hints["return"], "a method's annotations resolve"
nested = typing.get_type_hints(outer())
assert nested["y"] === nested["return"], "and a nested function's"
assert Box().put(1) == 1
print("ok")
"#;

/// a class body runs its annotations as the class is made, in a loop or a `with` as anywhere
/// else, so each has to read the type variable the polyfill declared
const COMPOUND_STATEMENT_RENAMES: &str = r#"
import contextlib
import typing

class Box[T]:
    for _i in range(1):
        looped: list[T]
    with contextlib.nullcontext() as _f:
        opened: T
    try:
        tried: T
    except Exception:
        pass

hints = typing.get_type_hints(Box)
declared = Box.__parameters__[0]
assert hints["looped"] == list[declared], hints
assert hints["opened"] === declared, hints
assert hints["tried"] === declared, hints
print("ok")
"#;

/// type modifiers in a type parameter's bound, tuple bound, constraints and default. `literal
/// str` is `LiteralString`, the one modifier python can spell, so the runtime `TypeVar` carries
/// it; the others have no spelling and erase to the type they modify, and a lower bound has none
/// either, so a range is its upper end
const MODIFIED_BOUNDS: &str = r#"
import sys
import typing

if sys.version_info >= (3, 11):
    from typing import LiteralString
else:
    from typing_extensions import LiteralString

def bounded[T: literal str](t: T) -> T:
    return t

def in_a_tuple[T: (literal str, literal int)](t: T) -> T:
    return t

def constrained[T in (literal str, literal int)](t: T) -> T:
    return t

def defaulted[T: literal int = literal int](t: T) -> T:
    return t

def ranged[T: literal int..object](t: T) -> T:
    return t

class Box[T: literal str]:
    def get(self, t: T) -> T:
        return t

type Alias[T: literal str] = list[T]

def parameter(f: object) -> typing.Any:
    return typing.get_type_hints(f)["t"]

assert parameter(bounded).__bound__ === LiteralString, parameter(bounded).__bound__
assert parameter(in_a_tuple).__bound__ == tuple[LiteralString, int], parameter(in_a_tuple).__bound__
assert parameter(constrained).__constraints__ == (LiteralString, int), (
    parameter(constrained).__constraints__
)
assert parameter(defaulted).__bound__ === int, parameter(defaulted).__bound__
assert parameter(defaulted).__default__ === int, parameter(defaulted).__default__
assert parameter(ranged).__bound__ === object, parameter(ranged).__bound__
assert parameter(Box.get).__bound__ === LiteralString, parameter(Box.get).__bound__
assert Alias.__type_params__[0].__bound__ === LiteralString, Alias.__type_params__
print("ok")
"#;

/// a method whose bound reads a name of its class. the declaration reads it through the class,
/// so it is at module scope with the others: `typing.get_type_hints` finds it, and so does a
/// function nested in the method, whose annotations are evaluated when the method runs on a
/// target that does not defer them
const CLASS_LEVEL_BOUNDS: &str = r#"
import typing

class C:
    class Inner:
        pass

    def m[T: Inner, U: T](self, x: T, y: U) -> T:
        def nested[V](v: V, t: T) -> V:
            return v
        return nested(x, y)

hints = typing.get_type_hints(C.m)
assert hints["x"] === hints["return"] and hints["y"].__bound__ === hints["x"]
assert typing.get_type_hints(C.m)["x"].__bound__.__forward_arg__ == "C.Inner"
inner = C.Inner()
assert C().m(inner, inner) === inner
print("ok")
"#;

/// a type moved out of its generic to module scope — an inline protocol, an anonymous named
/// tuple — names the type variable the polyfill declared for the generic's parameter. an earlier
/// generic declaring a parameter of the same name differently takes the first name, so a guess
/// at it reads that one instead. where the type parameters stay native syntax, the parameter
/// exists only in its generic's scope, so the hoisted type reads it off the generic
const HOISTED_TYPES: &str = r#"
import typing

class Bounded[T: int]:
    pass

class Holder[T]:
    def takes(self, p: protocol(a: T)) -> None:
        pass

    def gives(self, t: T) -> (x: T, y: int):
        return (t, 1)

parameter = getattr(Holder, "__parameters__")[0]
hoisted = typing.get_type_hints(Holder.takes)["p"]
assert typing.get_type_hints(hoisted)["a"] === parameter, "an inline protocol names its generic's"
named = typing.get_type_hints(Holder.gives)["return"]
assert typing.get_type_hints(named)["x"] === parameter, "and so does an anonymous named tuple"
print("ok")
"#;

/// type parameters named as the typing names and builtins the polyfill and the other lowerings
/// read. each parameter is declared as a type variable whose name starts with `_`, which is the
/// kind of name a lowering reads such a name under too, so the two are kept apart
const TYPE_PARAMETERS_NAMED_AS_WHAT_LOWERINGS_READ: &str = r#"
import typing

class A[TypeVar]:
    def get(self, v: TypeVar) -> TypeVar:
        return v

class Box[Generic]:
    def get(self, v: Generic) -> Generic:
        return v

def same[str](a: str, b: object) -> bool:
    return b is "x"

assert A[int]().get(1) == 1 and Box[int]().get(2) == 2
assert same(1, "x"), "the `is` reads the builtin `str`, not the type parameter"
assert not same(1, "y")
hints = typing.get_type_hints(A.get)
assert hints["v"] === hints["return"] and type(hints["v"]) === typing.TypeVar
print("ok")
"#;

/// a module that binds, as values of its own, the names of the typing constructs the lowerings
/// write. each lowering reads the construct it means under a name the module does not spell,
/// and the module keeps its own
const OWN_TYPING_NAMES: &str = r#"
import typing

Union = Callable = Literal = Any = Protocol = NamedTuple = "mine"
cast = overload = Final = ClassVar = final = override = "mine"
abstractmethod = Annotated = TypeIs = NewType = TypeVar = Generic = "mine"

class Base:
    def name(self) -> str:
        return "base"

final class Derived(Base):
    override def name(self) -> str:
        return "derived"

class Counter:
    class var count: int = 0

protocol Named:
    def name(self) -> str: ...

let limit: int = 3

def is_int(x: object) -> x is int:
    return type(x) === int

def first[T](xs: list[T]) -> T:
    return xs[0]

def call(f: (int) -> str) -> str:
    return f(1)

def pick(x: "a" | "b") -> dynamic:
    return x

def opt(x: int?) -> list[int?]:
    return [x]

def shape(p: protocol(a: int)) -> (x: int, y: str):
    return (p.a, "s")

newtype UserId = int

class HasA:
    a: int = 3

assert Derived().name() == "derived" and Counter.count == 0 and limit == 3
assert first([1]) == 1 and call(str) == "1" and pick("a") == "a" and opt(None) == [None]
assert shape(HasA()).x == 3 and UserId(3) == 3 and is_int(1) and (5 cast! int) == 5
assert typing.get_type_hints(opt)["x"] == typing.Optional[int], "a union the lowering spelled"
assert typing.get_type_hints(pick)["x"] == typing.Literal["a", "b"], "a literal type"
assert typing.get_type_hints(call)["f"] == typing.Callable[[int], str], "an arrow"
assert Union == Callable == Literal == Any == Protocol == NamedTuple == "mine"
assert cast == overload == Final == ClassVar == final == override == "mine"
assert abstractmethod == Annotated == TypeIs == NewType == TypeVar == Generic == "mine"
print("ok")
"#;

/// generic callable types, `[T](t: T) -> T`, each written as a protocol whose `__call__` is generic
/// over the list. below 3.12 the list is declared as `TypeVar`s, which have to be declared after
/// whatever their bounds name, and a list kept as native syntax evaluates a bound when it is read
const GENERIC_CALLABLES: &str = r#"
import sys
import typing

b: [F: (x: int) -> int](f: F) -> F
constrained: [F in ((x: int) -> int, (y: str) -> str)](f: F) -> F
tuple_bound: [T: (int, str)](t: T) -> T
type Id = [T](t: T) -> T
type Bounded[U] = [T: U](t: T) -> T

class Holder:
    type Inner = [T](t: T) -> T
    type Bounded[U] = [T: U](t: T) -> T

def identity[T](t: T) -> T:
    return t

f: [T](t: T) -> T = identity
assert f(1) == 1, "a generic callable type holds a generic function"

def twice() -> [T](t: T) -> (T, T):
    return lambda t: (t, t)

assert twice()(2) == (2, 2), "a function returns one"

def resolves(protocol):
    call = protocol.__call__
    params = getattr(call, "__type_params__", ())
    for param in params:
        param.__bound__
        param.__constraints__
    # `get_type_hints` reads a function's own list from python 3.13
    if not params or sys.version_info >= (3, 13):
        typing.get_type_hints(call)
    return params

def local():
    type Local = [T](t: T) -> T
    return Local

hints = typing.get_type_hints(sys.modules[__name__])
resolves(hints["b"])
for param in resolves(hints["constrained"]):
    assert param.__bound__ is None and len(param.__constraints__) == 2, "a constraint list"
for param in resolves(hints["tuple_bound"]):
    assert param.__bound__ is not None and param.__constraints__ == (), "a tuple bound"
resolves(Id.__value__)
resolves(Bounded.__value__)
resolves(Holder.Inner.__value__)
resolves(Holder.Bounded.__value__)
resolves(local().__value__)
print("ok")
"#;

/// run `program`, transpiled for `target`, on the oldest interpreter found that runs what it is
/// transpiled for, and say which one ran it. `extensions` asks for one with
/// `typing_extensions`. none is a skip, said so
fn run_on_oldest(program: &str, target: PythonVersion, extensions: bool) {
    let (probe, needs) = if extensions {
        ("import typing_extensions", "with `typing_extensions`")
    } else {
        ("", "")
    };
    if let Some(interpreter) = interpreters::oldest(target, probe, needs) {
        run_at(&interpreter, program, target);
    }
}

/// run `program`, transpiled for the version of the interpreter it runs on, which is the pinned
/// one when there is one. see [`common::python`]
fn run_at_its_own_version(program: &str) {
    if let Some(interpreter) = common::python(PythonVersion::PY39) {
        run_at(&interpreter, program, interpreter.version);
    }
}

/// [`run_at_its_own_version`] for a program whose output imports `typing_extensions` below
/// 3.13, which the pinned interpreter runs only when it has the package there
fn run_at_its_own_version_with_extensions(program: &str) {
    if let Some(interpreter) =
        common::python_with_typing_extensions_below(PythonVersion::PY39, PythonVersion::PY313)
    {
        run_at(&interpreter, program, interpreter.version);
    }
}

/// the target the polyfill lowers for on `interpreter`: 3.10, the one a user gets without
/// asking, or the interpreter's own version when that is older
fn polyfill_target(interpreter: &Interpreter) -> PythonVersion {
    interpreter.version.min(PythonVersion::PY310)
}

/// run `program`, lowered by the polyfill, on the oldest interpreter found with
/// `typing_extensions`, which the polyfill's output imports below 3.13
fn run_polyfilled_with_extensions(program: &str) {
    if let Some(interpreter) = interpreters::oldest(
        PythonVersion::PY39,
        "import typing_extensions",
        "with `typing_extensions`",
    ) {
        run_at(&interpreter, program, polyfill_target(&interpreter));
    }
}

/// run `program` on every interpreter found that has what its output imports, as it is transpiled
/// for that interpreter and for 3.10
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn run_at_every_version(program: &str) {
    let found = interpreters::interpreters();
    let able: Vec<&Interpreter> = found
        .iter()
        .filter(|interpreter| {
            interpreter.version >= PythonVersion::PY310
                && (interpreter.typing_extensions || interpreter.version >= PythonVersion::PY313)
        })
        .collect();
    if able.is_empty() {
        eprintln!(
            "skipping: no interpreter of python 3.10 or later with `typing_extensions` found"
        );
    }
    for interpreter in able {
        run_at(interpreter, program, interpreter.version);
        if interpreter.typing_extensions {
            run_at(interpreter, program, PythonVersion::PY310);
        }
    }
}

fn run_at(interpreter: &Interpreter, program: &str, min_version: PythonVersion) {
    let config = Config {
        min_version,
        ..Config::default()
    };
    let transpiled = transpile(program, &config).expect("transpile should succeed");
    let output = Command::new(&interpreter.command)
        .arg("-c")
        .arg(&transpiled)
        .output()
        .expect("failed to spawn python");

    assert!(
        output.status.success(),
        "program transpiled for {min_version} failed on {interpreter}:\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- transpiled ---\n{transpiled}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ok");
    interpreters::ran(interpreter, min_version);
}

#[test]
fn polyfilled_type_parameters_rename_everywhere() {
    run_on_oldest(RENAMES, PythonVersion::PY310, false);
}

#[test]
fn polyfilled_type_parameters_of_nested_generics_rename_together() {
    run_polyfilled_with_extensions(NESTED_RENAMES);
}

#[test]
fn a_name_is_renamed_only_where_it_reads_the_type_parameter() {
    run_at_every_version(SHADOWED_NAMES);
}

#[test]
fn a_type_is_lowered_wherever_it_is_written() {
    run_at_every_version(WRITTEN_ELSEWHERE);
}

#[test]
fn polyfilled_aliases_and_bounds_run() {
    run_polyfilled_with_extensions(ALIASES);
}

#[test]
fn polyfilled_dependent_bounds_run() {
    run_polyfilled_with_extensions(DEPENDENT_BOUNDS);
}

#[test]
fn generic_callable_types_run() {
    run_at_every_version(GENERIC_CALLABLES);
}

#[test]
fn some_parameters_run_at_every_version() {
    run_on_oldest(SOME_PARAMETERS, PythonVersion::PY310, false);
    run_at_its_own_version(SOME_PARAMETERS);
}

/// an interpreter without `type.__or__` is the only one that can tell a union spelled for
/// it from one that is not, so each one found runs the unions transpiled for 3.9
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn evaluated_unions_run_below_python_310() {
    let found = interpreters::interpreters();
    let older: Vec<&Interpreter> = found
        .iter()
        .filter(|interpreter| {
            (PythonVersion::PY39..PythonVersion::PY310).contains(&interpreter.version)
        })
        .collect();
    if older.is_empty() {
        eprintln!("skipping: no interpreter of python 3.9 found");
    }
    for interpreter in older {
        run_at(interpreter, EVALUATED_UNIONS, PythonVersion::PY39);
        if interpreter.typing_extensions {
            run_at(
                interpreter,
                EVALUATED_UNIONS_EXTENSIONS,
                PythonVersion::PY39,
            );
        } else {
            eprintln!(
                "skipping the aliases and defaults: {interpreter} has no `typing_extensions`"
            );
        }
    }
}

/// the `TypeVar` a default needs is `typing_extensions`' below 3.13, so every interpreter older
/// than that is one that can tell it from the module's own
#[test]
#[expect(
    clippy::print_stderr,
    reason = "a skipped test must say why it skipped, or it reads as a pass"
)]
fn a_module_binding_the_constructors_runs() {
    let found = interpreters::interpreters();
    let older: Vec<&Interpreter> = found
        .iter()
        .filter(|interpreter| {
            interpreter.typing_extensions
                && (PythonVersion::PY39..PythonVersion::PY313).contains(&interpreter.version)
        })
        .collect();
    if older.is_empty() {
        eprintln!("skipping: no interpreter of python 3.9 to 3.12 with `typing_extensions` found");
    }
    for interpreter in older {
        run_at(interpreter, OWN_CONSTRUCTORS, PythonVersion::PY39);
    }
}

#[test]
fn a_module_binding_the_type_variables_runs() {
    run_on_oldest(OWN_TYPE_VARIABLES, PythonVersion::PY39, false);
}

#[test]
fn defaulted_parameter_specifications_and_variadics_run() {
    run_polyfilled_with_extensions(DEFAULTED_PACKS);
    run_at_its_own_version_with_extensions(DEFAULTED_PACKS);
}

#[test]
fn a_hoisted_type_names_its_generics_type_variable() {
    run_on_oldest(HOISTED_TYPES, PythonVersion::PY39, false);
    run_at_its_own_version(HOISTED_TYPES);
}

#[test]
fn type_parameters_named_as_what_the_lowerings_read_run() {
    run_on_oldest(
        TYPE_PARAMETERS_NAMED_AS_WHAT_LOWERINGS_READ,
        PythonVersion::PY39,
        false,
    );
}

#[test]
fn a_module_binding_the_typing_names_runs() {
    run_on_oldest(OWN_TYPING_NAMES, PythonVersion::PY39, true);
    run_at_its_own_version_with_extensions(OWN_TYPING_NAMES);
}

#[test]
fn a_method_type_variable_resolves_in_type_hints() {
    run_on_oldest(METHOD_TYPE_VARIABLES, PythonVersion::PY39, false);
}

#[test]
fn a_type_variable_read_in_a_compound_statement_resolves() {
    run_on_oldest(COMPOUND_STATEMENT_RENAMES, PythonVersion::PY39, false);
    run_at_its_own_version(COMPOUND_STATEMENT_RENAMES);
}

/// below 3.12 the polyfill writes each `TypeVar` itself, and from 3.12 python does
#[test]
fn a_modified_bound_is_the_type_it_means_at_runtime() {
    run_polyfilled_with_extensions(MODIFIED_BOUNDS);
    run_at_its_own_version_with_extensions(MODIFIED_BOUNDS);
}

/// 3.10 and 3.11 evaluate annotations when the function is defined, which a nested function
/// is each time the method runs
#[test]
fn a_bound_reading_a_class_level_name_resolves() {
    run_on_oldest(CLASS_LEVEL_BOUNDS, PythonVersion::PY39, false);
    run_on_oldest(CLASS_LEVEL_BOUNDS, PythonVersion::PY310, false);
}
