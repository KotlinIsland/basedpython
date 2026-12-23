"""the definitions the checker itself gives the typing features basedpython adds

the checker infers some of these types on its own, where nothing imports them, and a `.by` file
uses some without importing them, so they are declared here whether or not anything is
installed. nothing imports this module: a program imports these names from
`basedpython_extensions`, the [`basedpython-extensions`
package](https://pypi.org/project/basedpython-extensions/), whose definitions the checker reads
as these
"""

from collections.abc import Mapping
from typing import Any, ClassVar, Final, Generic, Literal, _SpecialForm, final

# `Unknown` is part of the language a user reads and writes, not an internal of the checker.
# `ty_extensions._internal` declares it, so this re-export is what makes it public rather than a
# second declaration
from ty_extensions._internal import Unknown as Unknown
from typing_extensions import Never, TypeVar

# ----------------
# Return value use
# ----------------

def ignorable_return_value[T](declaration: T, /) -> T:
    """the result of a call to this function may be thrown away.

    basedpython reports a discarded result by default, which is what makes
    `parse(text)` on a line of its own a mistake worth hearing about. some
    results genuinely are optional — `list.pop()` called to shorten a list,
    a fluent method returning `self` — and this marks them.

    on a class it marks every method the class body defines, and constructing
    the class. `must_use_return_value` puts one member back.
    """

def must_use_return_value[T](declaration: T, /) -> T:
    """the result of a call to this function must be used.

    this is already the default, so it says something new only where a call
    would otherwise go unreported: inside a class marked
    `ignorable_return_value`, where the terminal operation of a fluent builder
    is the result the whole chain was for, and on a function that hands back
    what it was given, such as `copy.copy`, which is otherwise judged by what
    it was given.
    """

# -------------------
# Constructor promise
# -------------------

def required_init[T](declaration: T, /) -> T:
    """every subclass of the class this marks can be built with the class's arguments.

    a subclass may take more, a wider type for a parameter or a new optional
    one, but never less: narrowing a parameter, adding a required one or
    dropping one is reported as `incompatible-constructor-override`. that is the
    promise a call through `type[A]`, `type(a)(...)`, `cls(...)` or
    `dataclasses.replace(a, ...)` relies on, since any of them may be building a
    subclass. the promise binds every descendant.

    on a class it marks the class. on the class's own `__init__` or `__new__` it
    marks the class too, the way the `required` keyword does in a `.by` file.
    """

# ----------------------
# Functions written in C
# ----------------------

def builtin_function[T](declaration: T, /) -> T:
    """the function this declares in a stub is a `types.BuiltinFunctionType` at runtime.

    python makes a method of a function written in python when an instance reads
    it off its class, and hands back one written in C as it is. a stub declares
    both with a `def`, and this says it is the second kind.
    """

# -------------
# Special forms
# -------------

Overlapping: _SpecialForm
"""
`Overlapping[T]` is a "safe variance" escape hatch for input positions: it lets a covariant
(`out T`) class declare a method parameter that *consumes* `T` without giving up covariance.

At the call site, an argument is accepted when the body can take it and it is *not disjoint from*
`T` (its type overlaps `T`). At the upper bound `object`, that means only a provably-unrelated
argument is rejected. For a `Mapping[int, V]`, both `1 in m` and `object() in m` are accepted,
while `"a" in m` is rejected because `str` and `int` can never overlap.

Inside the method body the parameter is seen as the upper bound of `T` (so `Overlapping[T]` reveals
as `object` for an unbounded `T`), which prevents the consumed value from being written back into
`T`-typed covariant storage. Where one type stands in for another, `Overlapping[T]` relates as that
upper bound, so a `list[int]` satisfies a protocol whose `__contains__` takes `object`, though an
override may still narrow the parameter to `T`. `Overlapping[T]` is only meaningful as a parameter
annotation.
"""

UnsafeUnion: _SpecialForm
"""
`UnsafeUnion[T1, T2, ..., Tn]` fuses a union with an intersection: it is a *gradual* type whose
possible materializations are exactly `T1`, `T2`, ..., `Tn`.

Like a union, any `T1` or any `T2` can be assigned *to* it. Like an intersection, a value *of* it
can be used where a `T1` or where a `T2` is wanted, and offers the members of both:

```python
def f(a: UnsafeUnion[int, str]):
    a.imag    # ok: `int` has it
    a.upper() # ok: `str` has it

f(1)   # ok
f("s") # ok
```

Unlike `Any` the menu of materializations is finite, so the type still rejects things: an
`UnsafeUnion[int, str]` is not assignable to `bytes`, and a member that neither `int` nor `str`
has is still an error.

ty infers this type when a call to an overloaded function is ambiguous because an argument is
gradual, since the surviving overloads' return types are exactly the possible results:

```python
@overload
def g(a: int) -> int: ...
@overload
def g(a: str) -> str: ...

def h(a: Any):
    reveal_type(g(a))  # revealed: UnsafeUnion[int, str]
```
"""

Repeating: _SpecialForm
"""
`Repeating[T]` is any number of `T`, including none. It is an element of a `tuple`, or a type
argument of a type parameter pack:

```python
def f(a: tuple[int, Repeating[str]]):
    ...

f((1,))            # ok
f((1, "a", "b"))   # ok
f((1, 2))          # error: `int` is not a `str`
```

It says what `*tuple[T, ...]` does, and stands in for it where `explicit-gradual` is on, which
takes `...` to be nothing but an unknown parameter list.
"""

LiteralRange: _SpecialForm
"""
`LiteralRange[start, stop]` is the set of exact `int` values `v` with `start <= v < stop`. The
bounds read as `range()`'s own arguments, so the elements of `range(3, 10)` are
`LiteralRange[3, 10]`:

```python
def f(x: LiteralRange[0, 10]):
    y: int = x                   # ok: a range is a subtype of `int`
    z: LiteralRange[0, 100] = x  # ok: every value of `x` is one of `z`'s
    w: LiteralRange[0, 5] = x    # error: `x` may be 7

f(3)   # ok
f(10)  # error: 10 is not in the range
```

Each argument is an int literal or `None`, which leaves that end open: `LiteralRange[10, None]` is
every `int` from 10 up. A range holds exact `int`s, as `Literal[1]` does, so `True` and instances
of subclasses of `int` are not in any range. A range of one value is that int literal, and an
empty range is an error.
"""

# -----
# Types
# -----

class Character(str):
    r"""a single extended grapheme cluster — one user-perceived character

    `Character` is the element type of `str`: it is one user-perceived character
    (an extended grapheme cluster, per unicode UAX #29), which may span several
    unicode code points. for example the US flag `"\\U0001F1FA\\U0001F1F8"` is a
    single `Character` even though `len()` (a code-point count) is 2.

    a `Character` therefore always has a `character_count` (grapheme count) of
    exactly 1 and is never empty, but its `len()` may be greater than 1. like
    every `str`, raw indexing and iteration operate on its code points; use the
    grapheme accessors (`first` / `last` / `characters` / `character_at`) for
    graphemes.

    `Character` is a concrete `str` subclass: the `basedpython-extensions`
    distribution defines it, a transpiled program's runtime defines it where
    nothing imports the distribution, and the two share one class, so
    `isinstance(x, Character)` works whichever made `x`.
    """

    @property
    def character_count(self) -> Literal[1]: ...
    @property
    def first(self) -> Character: ...
    @property
    def last(self) -> Character: ...

@final
class CallSite:
    r"""the identity of a call expression

    a `context` parameter of type `CallSite` is filled at every call the checker
    resolves with the site of that call, rather than from a declaration in scope:

    ```by
    def state(initial: int, context site: CallSite) -> int: ...

    let count = state(0)  # `site` is the site of `state(0)`
    ```

    inside a function that declares a `context` parameter of this type itself,
    the site a call passes on is the child, for the call, of the site of the
    lexically nearest such function, `site.at(<the call's own site>)`

    two calls are two sites, and the same call is the same object every time it
    runs: identity is the object, and a site hashes and compares by identity, is
    its own copy, and can't be pickled
    """

    __slots__ = (
        "_children",
        "end_column",
        "end_line",
        "file",
        "key",
        "name",
        "parent",
        "start_column",
        "start_line",
    )

    file: Final[str]
    """the `.by` file the call is written in, relative to its packaging root and `/`-separated"""
    start_line: Final[int]
    """the line the call starts on, numbered from 1"""
    start_column: Final[int]
    """the column the call starts at, numbered from 1, as a diagnostic numbers it"""
    end_line: Final[int]
    """the line the call ends on, numbered from 1"""
    end_column: Final[int]
    """the column just after the call ends, numbered from 1"""
    name: Final[str | None]
    """the target the call's value is bound to, when the call is the whole value bound"""
    key: Final[int]
    """a hash of the path of the definition the call is written in and the call's place
    inside it, which stays the same across runs and across edits outside that definition, and
    which no other call of the module shares. a child's is a hash of its parent's key and the
    key of the call it was made for"""
    parent: Final[CallSite | None]
    """the site this one is the child of, `None` for a call's own site"""

    def __init__(
        self,
        file: str,
        start_line: int,
        start_column: int,
        end_line: int,
        end_column: int,
        name: str | None,
        key: int,
        /,
    ) -> None: ...
    def at(self, child: CallSite, /) -> CallSite:
        """this site's child for `child`: a site with `child`'s place and name whose parent is
        this one, keyed by both keys, the same object every time it is asked for with the same
        `child`"""

    @property
    def location(self) -> CallSite:
        """the outermost written call this site descends from, itself when it has no parent"""

    @classmethod
    def here(cls) -> CallSite:
        """a site for the position of the frame this is called from, in the python file that
        runs, with no name. the same position gives back the same object"""

# `Yield`'s parameters, written as legacy type variables because these stubs are
# linted for python 3.12, which has no syntax for a parameter's default. a keyword
# subscript reads a parameter by the name it is bound to, so these are the names
# `Yield[Suppresses=TypeError]` writes. `Suppresses` is a promise, so a generator
# that suppresses more keeps it, and `MaySuppress` is a limit, so one that may
# swallow less stays within it. the names are the keywords, so they carry no
# private prefix and no variance suffix
Suppresses = TypeVar(  # ruff: ignore[public-type-var-in-stub, type-name-incorrect-variance]
    "Suppresses", bound=BaseException, default=Never, contravariant=True
)
MaySuppress = TypeVar(  # ruff: ignore[public-type-var-in-stub, type-name-incorrect-variance]
    "MaySuppress", bound=BaseException, default=Suppresses, covariant=True
)

class Yield(Generic[Suppresses, MaySuppress]):
    """the fate of an exception thrown in at a `yield`, as a member of a `raises` clause

    a generator can be handed an exception where it is suspended — `generator.throw`
    does it, and so does `contextlib.contextmanager` for whatever the body of a `with`
    statement raises. what the generator does with it decides whether that `with`
    statement swallows it:

    - one in `Suppresses` never escapes: the generator always handles it
    - one in `MaySuppress` may be handled, and may escape unless `Suppresses` has it
    - anything else passes straight through

    `MaySuppress` defaults to `Suppresses`, so `raises Yield` passes everything through,
    `raises Yield[Suppresses=BaseException]` swallows everything, and
    `raises Yield[Suppresses=TypeError, MaySuppress=TypeError | ValueError]` always
    swallows `TypeError` and sometimes `ValueError`. the generator's own exceptions sit
    beside it in the clause: `raises OSError | Yield[Suppresses=TypeError]`

    it is a type-only marker: nothing is ever an instance of it
    """

# legacy type variables for the default, as those of `Yield` are. a hover and an inlay hint show
# the names, so they carry no private prefix and no variance suffix either
T = TypeVar("T", covariant=True, default=Any)  # ruff: ignore[public-type-var-in-stub, type-name-incorrect-variance]
V = TypeVar("V", covariant=True, default=Any)  # ruff: ignore[public-type-var-in-stub, type-name-incorrect-variance]

class TypeInfo(Generic[T, V]):
    """a type, as the body of a `type def` sees it

    each type parameter of a `type def` is one in its body, and the checker answers what the
    body asks it:

    ```by
    type def Element[X]:
        if X <= list:
            return X.args[0]
        return X
    ```

    `<=` is subtyping and `==` is equivalence, while `|`, `&` and `~` make a union, an
    intersection and the type of everything else. a type is neither true nor false

    `T` is the type it stands for, and `V` is the type of its `literal`
    """

    __bool__: ClassVar[None]
    __iter__: ClassVar[None]

    @staticmethod
    def of(value: object) -> TypeInfo:
        """the type `value` names: `int` for the class `int`, and the literal type `1` for `1`"""

    @property
    def kind(
        self,
    ) -> Literal[
        "callable",
        "class",
        "class_of",
        "dynamic",
        "intersection",
        "literal",
        "never",
        "other",
        "protocol",
        "typed_dict",
        "union",
    ]:
        """what sort of type it is"""

    # a body knows which of its types are classes and which are unions, so `| Any` spares it a check
    # for `None`
    @property
    def name(self) -> str | Any:
        """the name of its class, `"list"` for `list[int]`, or `None` where it has none"""

    @property
    def module(self) -> str | Any:
        """the module its class is defined in, or `None` where it has none"""

    @property
    def qualname(self) -> str | Any:
        """the name of its class with those of the classes around it, `"Outer.Inner"`, or `None`
        where it has none"""

    @property
    def literal(self) -> V:
        """its value when it is a literal type, else `None`"""

    @property
    def args(self) -> tuple[Unknown, ...]:
        """its type arguments, as `typing.get_args` gives them"""

    @property
    def mro(self) -> tuple[TypeInfo, ...]:
        """the classes it inherits from, itself first"""

    @property
    def union_members(self) -> tuple[TypeInfo, ...] | Any:
        """its members when it is a union, else `None`"""

    @property
    def members(self) -> Mapping[str, TypeInfo]:
        """the types of the attributes an instance of it has, by name"""

    def is_subtype_of(self, other: object) -> bool:
        """whether every value of this type is one of `other`, which is what `<=` asks"""

    def is_assignable_to(self, other: object) -> bool:
        """whether this type is accepted where an `other` is expected"""

    def is_equivalent_to(self, other: object) -> bool:
        """whether the two are the same type, which is what `==` asks"""

    def is_disjoint_from(self, other: object) -> bool:
        """whether no value is of both types"""

    def __le__(self, other: object) -> bool: ...
    def __lt__(self, other: object) -> bool: ...
    def __ge__(self, other: object) -> bool: ...
    def __gt__(self, other: object) -> bool: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...
    def __or__(self, other: object) -> TypeInfo: ...
    def __ror__(self, other: object) -> TypeInfo: ...
    def __and__(self, other: object) -> TypeInfo: ...
    def __rand__(self, other: object) -> TypeInfo: ...
    def __invert__(self) -> TypeInfo: ...
    def __getitem__(self, arguments: object, /) -> TypeInfo: ...

class TypeFunction[Returned]:
    """a `type def`, as the body of another one sees it

    `Returned` is the type it is declared to return
    """

    __iter__: ClassVar[None]

    def __getitem__(self, arguments: object, /) -> TypeInfo[Returned]:
        """what it returns for these type arguments, where a tuple is one argument for each of
        its elements"""
