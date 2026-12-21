"""ty-extensions is a module that provides experimental typing features supported by ty.

ty bundles the typing stubs for this module, which means that you can use them without
installing anything. However, if you rely on runtime evaluation of type annotations,
you should add the [`ty-extensions` package](https://pypi.org/project/ty-extensions/)
as a dependency in your project:

```bash
uv add ty-extensions
```
"""

from typing import Final, Generic, Literal, _SpecialForm, final

from typing_extensions import LiteralString, Never, TypeVar

# basedpython: `Unknown` is part of the language a user reads and writes, not an
# internal of the checker, so it stays on the public module. upstream moved its
# declaration to `_internal`, so the re-export below is what keeps it public
# rather than a second declaration.
from ._internal import TypeOf as _TypeOf, Unknown as Unknown

# ------------------
# Special operations
# ------------------

def static_assert(condition: object, msg: LiteralString | None = None) -> None:
    """Make sure that a certain condition holds at type-check time.

    Example:

    ```python
    static_assert(sys.version_info[:2] >= (3, 13), "Python 3.13 or higher is required")
    ```

    At runtime, a false condition raises `AssertionError` (even with Python optimization enabled)."""

# ------------------------------
# Return value use (basedpython)
# ------------------------------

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

# -------------------------------
# Constructor promise (basedpython)
# -------------------------------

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

# -------------
# Special forms
# -------------

Not: _SpecialForm
"""
`Not[T]`, also spelled as `~T`, represents the set of all objects that do not inhabit the type `T`.

In type expressions, ty supports the experimental spelling `~T`, and also uses it when displaying
negation types. While the experimental syntax will raise an exception in runtime contexts or in
cases where an annotation expression could be evaluated, however, `Not[]` can be used in arbitrary
contexts if the `ty-extensions` package is installed.
"""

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

Intersection: _SpecialForm
"""
`Intersection[T1, T2, ..., Tn]`, also spelled as `T1 & T2 & ... & Tn`, represents an intersection
type: the set of all objects that inhabit all of the types `T1`, `T2`, ..., `Tn`.

For any two fully static types `T1` and `T2`, `Intersection[T1, T2]` is a subtype of both `T1` and
`T2`. For any type `T3` that is a subtype of both `T1` and `T2`, `Intersection[T1, T2]` is a
supertype of `T3`.

In the following example, although neither `P` nor `Q` is a subtype of the other, an instance of `S`
inhabits `Intersection[P, Q]` because `S` inherits from both `P` and `Q`:

```python
class P: ...
class Q: ...
class S(P, Q): ...

s: Intersection[P, Q] = S()
```

In type expressions, ty supports the experimental spelling `T1 & T2`, and also uses this syntax
when displaying intersection types. While the experimental syntax will raise an exception in
runtime contexts or in cases where an annotation expression could be evaluated, however,
`Intersection[]` can be used in arbitrary contexts if the `ty-extensions` package is installed.

Nested intersections are flattened at runtime, and duplicate operands are removed using
runtime equality, keeping the first occurrence of each. A named alias created using the
`type` statement is always kept as an operand. Intersections are unordered types, so
nongeneric intersections always compare equal at runtime when they have the same
operands:

```pycon
>>> from ty_extensions import Intersection
>>> Intersection[Intersection[str, int], str]
ty_extensions.Intersection[str, int]
>>> type Alias = Intersection[str, int]  # Python 3.12+
>>> Intersection[Alias, str]
ty_extensions.Intersection[Alias, str]
>>> Intersection[int, str] == Intersection[str, int]
True
>>> hash(Intersection[int, str]) == hash(Intersection[str, int])
True

```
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

Top: _SpecialForm
"""
`Top[T]` represents the "top materialization" of `T`.

For any type `T`, the top [materialization] of `T` is a type that is
a supertype of all materializations of `T`.

For a [fully static] type `T`, `Top[T]` is always exactly the same type
as `T` itself. For example, the top materialization of `Sequence[int]`
is simply `Sequence[int]`.

For a [gradual type] `T` that contains [`Any`][Any] or `Unknown` inside
it, however, `Top[T]` will not be equivalent to `T`. `Top[Sequence[Any]]`
evaluates to `Sequence[object]`: since `Sequence` is covariant, no
possible materialization of `Any` exists such that a fully static
materialization of `Sequence[Any]` would not be a subtype of
`Sequence[object]`.

`Top[T]` cannot be simplified further for invariant gradual types.
`Top[list[Any]]` cannot be simplified to any other type: because `list`
is invariant, `list[object]` is not a supertype of `list[int]`. The
top materialization of `list[Any]` is simply `Top[list[Any]]`: the
infinite union of `list[T]` for every possible fully static type `T`.

[materialization]: https://typing.python.org/en/latest/spec/concepts.html#materialization
[fully static]: https://typing.python.org/en/latest/spec/concepts.html#fully-static-types
[gradual type]: https://typing.python.org/en/latest/spec/concepts.html#gradual-types
[Any]: https://typing.python.org/en/latest/spec/special-types.html#any
"""

Bottom: _SpecialForm
"""
`Bottom[T]` represents the "bottom materialization" of `T`.

For any type `T`, the bottom [materialization] of `T` is a type that is
a subtype of all materializations of `T`.

For a [fully static] type `T`, `Bottom[T]` is always exactly the same type
as `T` itself. For example, the bottom materialization of `Sequence[int]`
is simply `Sequence[int]`.

For a [gradual type] `T` that contains [`Any`][Any] or `Unknown` inside it,
however, `Bottom[T]` will not be equivalent to `T`. `Bottom[Sequence[Any]]`
evaluates to `Sequence[Never]`: since `Sequence` is covariant, no
possible materialization of `Any` exists such that a fully static
materialization of `Sequence[Any]` would not be a supertype of
`Sequence[Never]`. (`Sequence[Never]` is not the same type as the
uninhabited type `Never`: for example, it is inhabited by the empty tuple,
`()`.)

For many invariant gradual types `T`, `Bottom[T]` is equivalent to
[`Never`][Never], although ty will not necessarily apply this simplification
eagerly.

[materialization]: https://typing.python.org/en/latest/spec/concepts.html#materialization
[fully static]: https://typing.python.org/en/latest/spec/concepts.html#fully-static-types
[gradual type]: https://typing.python.org/en/latest/spec/concepts.html#gradual-types
[Never]: https://typing.python.org/en/latest/spec/special-types.html#never
[Any]: https://typing.python.org/en/latest/spec/special-types.html#any
"""

# -----
# Types
# -----

AlwaysTruthy: _SpecialForm
"""
`AlwaysTruthy` represents the set of all objects that always evaluate to `True` in a boolean
context.

`AlwaysTruthy` is inhabited by singleton objects such as `True` and `...`, as well as truthy
literal strings, integers and bytestrings. It can also be inhabited by instances of classes
with `__bool__` methods returning `Literal[True]`.

In practice, most Python objects inhabit neither `AlwaysTruthy` nor `AlwaysFalsy`, since their
boolean evaluation may be uncertain or depend on runtime state. For example, although an
instance of *exactly* `object` is always truthy, a variable annotated as having type `object`
could also be an instance of an arbitrary subclass of `object` that is always falsy. This means
that the boolean evaluation of a variable inferred as `object` is uncertain, so `object` is
not a subtype of `AlwaysTruthy`.
"""

AlwaysFalsy: _SpecialForm
"""
`AlwaysFalsy` represents the set of all objects that always evaluate to `False` in a boolean
context.

`AlwaysFalsy` is inhabited by singleton objects such as `False` and `None`, as well as the
literals `""`, `b""` and `0`. It can also be inhabited by instances of classes with `__bool__`
methods returning `Literal[False]`.

In practice, however, most Python objects inhabit neither `AlwaysTruthy` nor `AlwaysFalsy`,
since their boolean evaluation may be uncertain or depend on runtime state.
"""

type JustFloat = _TypeOf[1.0]
"""
`JustFloat` represents an instance of the class `float`. This can be used to circumvent
the [type-system special case] that lets `float` annotations accept values of
type `int` as well.

At runtime, `JustFloat` is an alias for the built-in `float` class.

[type-system special case]: https://typing.python.org/en/latest/spec/special-types.html#special-cases-for-float-and-complex
"""

type JustComplex = _TypeOf[1.0j]
"""
`JustComplex` represents an instance of the class `complex`. This can be used to circumvent
the [type-system special case] that lets `complex` annotations accept values of
type `float` or `int` as well.

At runtime, `JustComplex` is an alias for the built-in `complex` class.

[type-system special case]: https://typing.python.org/en/latest/spec/special-types.html#special-cases-for-float-and-complex
"""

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

    `Character` is a concrete `str` subclass: the transpiler emits a real
    `class Character(str)` at runtime and the grapheme accessors construct
    genuine instances, so `isinstance(x, Character)` works.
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
