# basedpython: `T?` optional type

`T?` in a type position is the optional type `T | None`, surface syntax for `Optional[T]`.

```toml
[environment]
python-version = "3.12"
```

## bare optional annotation

```by
def f(x: int?) -> None:
    reveal_type(x)  # revealed: int | None
```

## optional in a return annotation

```by
def f() -> int?:
    return None

reveal_type(f())  # revealed: int | None
```

## optional parameter narrows like a union

```by
def f(x: int?) -> None:
    if x is not None:
        reveal_type(x)  # revealed: int
    else:
        reveal_type(x)  # revealed: None
```

## optional inside a generic

```by
def f(xs: list[int?]) -> None:
    reveal_type(xs[0])  # revealed: int | None
```

## optional of a union flattens

```by
def f(x: int | str?) -> None:
    reveal_type(x)  # revealed: int | str | None
```

## the marker after an arrow wraps the whole callable

an arrow's return type is read only as far as the first `|`, so a `?` written after one is over the
callable, not over what it returns. an optional return needs its own parentheses

```by
def f(g: (int) -> str?, h: (int) -> (str?)) -> None:
    reveal_type(g)  # revealed: ((int, /) -> str) | None
    reveal_type(h)  # revealed: (int, /) -> str | None
```

## the marker after a use-site type modifier is over the modified type

`literal str` is a single operand, so the `?` stands outside it

```by
def f(x: literal str?) -> None:
    reveal_type(x)  # revealed: LiteralString | None
```

## a `None` written mid-union stays where it was written

`?` takes the union to its left and the union then carries on, so the arms keep the order they were
written in

```by
def f(x: str? | int) -> None:
    reveal_type(x)  # revealed: str | None | int
```

## an optional read as a value is the union

where a program evaluates `T?` — a type alias, the classes `isinstance` is given — it is the union
object `T | None` is, so an alias of it is that union and `isinstance` narrows by it

```by
Alias = int?
reveal_type(Alias)  # revealed: <types.UnionType special-form 'int | None'>

def f(x: Alias, y: object) -> None:
    reveal_type(x)  # revealed: int | None
    if isinstance(y, int?):
        reveal_type(y)  # revealed: int | None
```

inside a union or a tuple of classes it is the same union

```by
def g(y: object) -> None:
    if isinstance(y, int? | str):
        reveal_type(y)  # revealed: int | None | str
    if isinstance(y, (bytes?, str)):
        reveal_type(y)  # revealed: bytes | None | str
```

## an optional read as a value of something other than a type

the value is still the union with `None` the program evaluates, so a value without a `| None` is
rejected. `?` binds looser than a comparison, which makes a comparison a common way to write one:
`x == y?` marks the whole comparison, and a `bool` has no `| None`

```by
def f(x: object, y: int):
    # error: [unsupported-operator] "Unary operator `?` is not supported for object of type `bool`"
    (x is int)?
    # error: [unsupported-operator] "Unary operator `?` is not supported for object of type `bool`"
    x == y?
    # error: [unsupported-operator] "Unary operator `?` is not supported for object of type `int`"
    y?
```

a value that does support `| None` gives what its `__or__` returns

```by
class Pattern:
    def __or__(self, other: None) -> str:
        return "pattern"

def g(p: Pattern):
    reveal_type(p?)  # revealed: str
```

## double optional is a distinct wrapped type

a single `T?` is the lossless union `T | None`, but a nested optional cannot collapse that way (the
outer- and inner-`None` states would merge). so `int??` is a distinct wrapped type, rendered in `?`
notation, and `int?? != int | None`

```by
def g() -> int??:
    return None

reveal_type(g())  # revealed: int??
```

each extra layer adds another `?`:

```by
def h() -> int???:
    return None

reveal_type(h())  # revealed: int???
```

a wrapped optional is its absent case `None` or its present case, the wrapper `Some(…)` makes, which
holds a value of the layer below: `int??` holds an `int?`. the present case alone has no `?`
spelling, and is displayed `Some[…]`

```by
reveal_type(Some(1))  # revealed: Some[1]
reveal_type(Some(None))  # revealed: Some[None]
```

## a wrapped optional narrows like any optional

the wrapper is never `None`, so `x is None` tells the two cases apart, as it does for an `int?`, and
`!` reads what the present case holds, which for an `int??` may be a present `None`

```by
def f(x: int??) -> None:
    if x is None:
        reveal_type(x)  # revealed: None
    else:
        reveal_type(x)  # revealed: Some[int | None]
        reveal_type(x!)  # revealed: int | None
```

the wrapper is always true, so a truthiness test tells them apart too

```by
def g(x: int??) -> None:
    if x:
        reveal_type(x)  # revealed: Some[int | None]
    else:
        reveal_type(x)  # revealed: None
```

narrowed to their present cases, wrapped optionals of different types unwrap together

```by
def u(x: (int??) | (str??)) -> None:
    if x is not None:
        reveal_type(x!)  # revealed: int | None | str
```

`??` falls back where the wrapped optional is absent, and otherwise gives what its present case
holds

```by
def h(x: int??) -> int?:
    reveal_type(x ?? 0)  # revealed: int | None
    return x ?? None
```

a `?.` looks the attribute up on what the present case holds, which may be the present `None`

```by
def k(x: int??) -> None:
    # error: [missing-union-attribute] "Attribute `bit_length` is not defined on `None` in union `int | None`"
    x?.bit_length
```

the wrapper's text is what it holds, which the type does not spell, so `repr` is a `str` rather than
the type's display

```by
def r(x: int??) -> None:
    if x is not None:
        reveal_type(repr(x))  # revealed: str
    reveal_type(repr(Some(1)))  # revealed: str
```

## `?` over a bare type variable is the wrapped form

specializing a plain `T | None` with an optional `T` would flatten the layer, so `T?` denotes the
wrapped optional `Some[T] | None`: calling with `T = int | None` yields `int??` — the outer absence
and the present-inner-`None` stay distinguishable. the function's result is `Some(…)` / `None` (the
wrapped runtime convention):

```by
def f[T](t: T) -> T?:
    return Some(t)

def g(x: int?) -> None:
    reveal_type(f(x))  # revealed: int??

x: int?? = f(1)
```

a bare `return t` is the present case, and is wrapped in `Some(…)` where it is returned (see
[conversions](basedpython_conversions.md)):

```by
def promoted[T](t: T) -> T?:
    return t
```

## a wrapped optional is displayed as `?` would write it

a wrapped optional is displayed with the `?`s that read back as it, parenthesized where `?` would
take more than it: `?` takes the whole union to its left, and over a type variable it wraps

```by
def f[U](a: (U | None)??, b: U??, c: str | (int??)) -> None:
    reveal_type(a)  # revealed: (U | None)??
    reveal_type(b)  # revealed: U??
    reveal_type(c)  # revealed: str | (int??)
```

## a `T?` holds a `T`

the present case of a `T?` holds a `T`, so specialized with `int` it is a wrapped optional of `int`,
which no `?` spells (`int?` is the plain `int | None`), and specialized with `int?` it is `int??`.
only the latter has a present `None`

```by
class Box[E]:
    value: E? = None

def f(ints: Box[int], optionals: Box[int?]) -> None:
    reveal_type(ints.value)  # revealed: Some[int] | None
    reveal_type(optionals.value)  # revealed: int??
    optionals.value = Some(None)
    ints.value = Some(None)  # error: [invalid-assignment]
```

## a `T?` parameter is solved from what its argument wraps

a wrapped optional is covariant in what it wraps, so a `Some(1)` passed for a `T?` parameter solves
`T` from `1`:

```by
def take[T](t: T?) -> T?:
    return t

a: int?? = take(Some(1))
b: str?? = take(Some(1))  # error: [invalid-assignment]
```

## a wrapped optional read as a value is the wrapper class

where a program evaluates a wrapped optional — an alias of `int??`, a `T?` in a function body — it
gets the runtime class the wrapped values are instances of, the same class whatever it wraps. in a
type expression, an alias of it is the wrapped optional it was written as

```by
Alias = int??
reveal_type(Alias)  # revealed: <special-form 'int??'>

def f(x: Alias, y: Alias | str) -> None:
    reveal_type(x)  # revealed: int??
    reveal_type(y)  # revealed: int?? | str
```

a type parameter read as a value is a `TypeForm[T]`, which is not a type expression, so its wrapped
optional is still the wrapper class but denotes nothing more precise than a present case holding
`Unknown`

```by
def g[T](t: T) -> None:
    reveal_type(T?)  # revealed: <special-form 'Some[Unknown] | None'>
```

## `Self?` is a plain union

`Self` stands for the enclosing class, which can never itself be an optional, so there is no inner
layer for the wrapper to keep apart: a fallible constructor returns its instance as it built it.

```by
class Record:
    def __init__(self, name: str) -> None:
        self.name = name

    class def parse(cls, line: str) -> Self?:
        if not line:
            return None
        return cls(line)

def f() -> None:
    record = Record.parse("a")
    reveal_type(record)  # revealed: Record | None
```

## wrapped optionals are covariant in their inner type

a narrower wrapped optional is assignable to a wider one (`Literal[1]` wrapped, to `int??` — see `x`
above), and a bare `int?` is *not* assignable to a wrapped type: its `None` could be either layer's

```by
def f(v: int?) -> None:
    # error: [invalid-assignment]
    y: int?? = v
```

## a `T?` varies with `T`

A class's type parameter varies through a wrapped optional as it would through the type it wraps: a
mutable `T?` field makes `T` invariant, and a `T?` only read back leaves it covariant.

```by
class Box[T]:
    value: T? = None

def narrow(b: Box[object]) -> Box[int]:
    return b  # error: [invalid-explicit-return]

def widen(b: Box[int]) -> Box[object]:
    return b  # error: [invalid-explicit-return]

class Out[T]:
    def get(self) -> T?:
        return None

def up(o: Out[int]) -> Out[object]:
    return o
```

## `?.` on a wrapped optional reaches the present value

the chain short-circuits on the wrapper's absent `None` and reads the attribute through the present
value (the runtime unwraps with `.value`). a wrapper says nothing of what it holds, so the present
value of an `A??` is an `A?`, and its own `None` is still reported. `?!` force-unwraps it instead:

```by
class A:
    v: int = 7

def g(w: A??):
    # error: [missing-union-attribute]
    w?.v
    reveal_type(w?!.v)  # revealed: int | None
```

## a chain over a wrapped optional runs to the end of its trailers

peeling the wrapper opens a chain like any other `?.`, so the trailers that follow are resolved
against the present value and only the end result is unioned with `None`. here `?!` opens it, and
force-unwraps the `A?` it reaches.

```by
class Inner:
    code: str

class A:
    inner: Inner = Inner()

    def get(self) -> Inner:
        return self.inner

def g(w: A??):
    reveal_type(w?!.inner.code)  # revealed: str | None
    reveal_type(w?!.get())       # revealed: Inner | None
    reveal_type(w?!.get().code)  # revealed: str | None
```

## force-unwrap `!` peels one optional layer

`expr!` removes one layer of optionality: a wrapped optional yields the next layer in, and a plain
`T | None` yields the present value `T`

```by
def g() -> int??:
    return Some(5)

result = g()
reveal_type(result)  # revealed: int??
reveal_type(result!)  # revealed: int | None
reveal_type(result!!)  # revealed: int
```

## propagate `^` peels one optional layer

`expr^` unwraps the present value (early-returning the absent value from the enclosing function), so
its type is the unwrapped value — the same peel as `!`

```by
def f() -> int?:
    return None

def g() -> int?:
    x = f()^
    reveal_type(x)  # revealed: int
    return x
```

## `?!` force-unwraps the present value

`expr?!` is `None` where `expr` is `None`, and otherwise force-unwraps the value that is present. on
an `int??` that is the inner `int?`: the outer absence passes through, and the inner one raises

```by
def g() -> int??:
    return Some(5)

result = g()
reveal_type(result?!)  # revealed: int | None
reveal_type(result?!!)  # revealed: int
```

like a `?.`, it opens a chain that runs on through the trailers after it, and a `?.` before it is
part of the same chain

```by
class Box:
    count: int??

def f(result: int??, box: Box?):
    reveal_type(result?!.bit_length())  # revealed: int | None
    reveal_type(box?.count?!)  # revealed: int | None
```

## a force-unwrap of a value that is never absent is redundant

`!` has nothing to unwrap on a value with no absent arm, and neither does the `!` of `?!` on the
value an optional `int?` has once its `None` has been short-circuited. the value is taken as it is.
that holds where narrowing removed the `None` too

```by
def f(a: int?):
    if a is not None:
        # error: [redundant-force-unwrap] "Cannot force unwrap value of non-optional type `int`"
        reveal_type(a!)  # revealed: int
```

```by
def f(a: int?, b: int):
    # error: [redundant-force-unwrap] "Cannot force unwrap value of non-optional type `int`"
    reveal_type(a?!)  # revealed: int | None
    # error: [redundant-force-unwrap] "Cannot force unwrap value of non-optional type `int`"
    reveal_type(b!)  # revealed: int
```

an `Any` may be absent, so it is unwrapped without a diagnostic

```by
from typing import Any

def f(a: Any):
    reveal_type(a!)  # revealed: Any
```

## a force-unwrap of a value that may be absent

a value that may be `None` without being only `None` has something to unwrap: what it is where it is
not `None`. that is a type variable whose bound or constraints may be `None`, and what narrowing
leaves of one

```by
class A:
    v: int = 7

def f[T: A?, U in (int, None)](t: T, u: U):
    reveal_type(t!)  # revealed: T & not None
    reveal_type(u!)  # revealed: U & int
```

an exception is absent too, so a type variable that may be one is unwrapped where it is not

```by
def f[T in (int, ValueError), U: int | ValueError](t: T, u: U):
    reveal_type(t!)  # revealed: T & int
    reveal_type(u!)  # revealed: U & not BaseException
```

and so is one the `?` of `?!` has taken the `None` of

```by
def f[T: int | ValueError | None](t: T):
    reveal_type(t?!)  # revealed: (T & not BaseException) | None
```

## a value is read through the wrapper only where its type says it is one

`!`, `?!`, `??` and `?.` read a wrapped optional's present value off the wrapper, and only where
each arm of the value's type besides `None` is the wrapper. a type alias is read as the type it
aliases

```by
class A:
    v: int = 7

type W = A??

def f(w: W, a: int???, u: W | None):
    reveal_type(w?!)  # revealed: A | None
    reveal_type(a?!)  # revealed: int | None
    reveal_type(u ?? A())  # revealed: A | None
```

any other value is read as it is. a type variable or an `object` that holds a wrapper hands it on,
and so does a union with another arm, which is not known to be the wrapper

```by
class B: ...

def f[T, Z: B??](t: T, z: Z, o: object, e: (int??) | str):
    reveal_type(t!)  # revealed: T & not None
    reveal_type(t ?? 1)  # revealed: (T & not None) | 1
    reveal_type(t?.__class__)  # revealed: type[T] | None
    reveal_type(z!)  # revealed: Z & not None
    reveal_type(o!)  # revealed: not None
    reveal_type(e!)  # revealed: Some[int | None] | str
    reveal_type(e ?? 0)  # revealed: Some[int | None] | str | 0
```

the `?` of `?!` takes the `None` of such a value, which leaves its `!` nothing to unwrap

```by
def f[T: A?](t: T, e: (int??) | str):
    # error: [redundant-force-unwrap] "Cannot force unwrap value of non-optional type `T & not None`"
    t?!
    # error: [redundant-force-unwrap] "Cannot force unwrap value of non-optional type `Some[int | None] | str`"
    e?!
```

## an extension member read through a chain

```by
extension int:
    def double(self) -> int:
        return self * 2

def f(n: int?, w: int??):
    reveal_type(n?.double())  # revealed: int | None
    reveal_type(w?!.double())  # revealed: int | None
```

## `^` / `!` on a result-like union peels the error arm

a result-like union (`T | E`, the error arm a `BaseException` subtype) is the unwrapped shape of a
`T ? E` result. `^` and `!` strip the exception arm, leaving the value type — the transpiler lowers
the guard to `isinstance(_, BaseException)` rather than `is None`

```by
def f() -> int | TypeError:
    return 1

def m() -> int | TypeError:
    x = f()^
    reveal_type(x)  # revealed: int
    return x

def n(r: str | ValueError) -> str | ValueError:
    reveal_type(r!)  # revealed: str
    return r
```

a union mixing both an error arm and `None` peels both:

```by
def p(r: int | None | TypeError) -> int | None | TypeError:
    reveal_type(r!)  # revealed: int
    return r
```

## a wrapped optional has no unwrapping methods

the operators are the whole surface: there is no `get`, `unwrap` or `value` accessor to reach the
present value with. an attribute lookup on a wrapped optional resolves against the wrapper's own
members and nothing else, so an invented accessor is an error rather than a silently gradual type

```by
def f() -> int??:
    return Some(1)

# error: [missing-attribute]
reveal_type(f().get())  # revealed: Unknown
# error: [missing-attribute]
reveal_type(f().value)  # revealed: Unknown
# error: [missing-attribute]
reveal_type(f().unwrap())  # revealed: Unknown
```

the members the wrapper does have still resolve:

```by
def f() -> int??:
    return Some(1)

reveal_type(Some(1).__class__)  # revealed: <class 'object'>
reveal_type(f().__hash__())  # revealed: int
```

## `Some` is magically available

`Some` is the present-case optional constructor. It has no runtime definition in real Python — the
transpiler lowers `Some(x)` to the injected `Optional(x)` wrapper — so ty resolves it magically in
basedpython files (no import, not in any stub) rather than reporting an unresolved reference

```by
a = Some(None)
b = Some(1)
```

it takes exactly one value, so a missing or extra argument is an error:

```by
# error: [missing-argument]
a = Some()
# error: [too-many-positional-arguments]
b = Some(1, 2)
```

a local binding still shadows it:

```by
Some = 3
reveal_type(Some)  # revealed: 3
```

## passing an optional where `object` is expected is flagged

`object` absorbs the `None` arm silently, so passing an optional to an `object` parameter loses the
information that the value could be absent. the use is flagged where the optional is consumed as
`object`, and the user is nudged toward `!` (unwrap) or `cast object` (make it explicit).

```by
def sink(o: object): ...

def f(x: int?):
    # error: [optional-object-conversion] "Optional `int | None` is implicitly widened to `object`"
    sink(x)
```

## unwrapping or an explicit cast silences the warning

```by
def sink(o: object): ...

def f(x: int?):
    sink(x!)
    sink(x cast object)
```

## a non-optional value passed to `object` is never flagged

a plain value, or a bare `None`, has no optional layer to lose:

```by
def sink(o: object): ...

def f():
    sink(3)
    sink(None)
```

## assigning to a variable is not the trigger — the use is

the target of `a: object = x` narrows back to the optional type, so nothing is lost at the
assignment. the error instead surfaces at each use of the narrowed value as `object`.

```by
def sink(o: object): ...

def f(x: int?):
    a: object = x
    # error: [optional-object-conversion] "Optional `int | None` is implicitly widened to `object`"
    sink(a)
```

## a lesser depth of optional is flagged too

widening drops a *layer* of optionality: passing `object??` to an `object` parameter still discards
the outer layer.

```by
def sink(o: object): ...

def f(x: object??):
    # error: [optional-object-conversion] "Optional `object??` is implicitly widened to `object`"
    sink(x)
```

## a type test of an optional is not flagged

a call that tests the type of an argument reads the optional rather than discarding it: its result
says whether the value was `None`, and narrows the value when the call is a condition. the argument
`isinstance` and `hasattr` test, and the one a `TypeIs` or `TypeGuard` return narrows, takes
`object` for exactly that reason

```by
from typing import TypeGuard, TypeIs

def is_int(v: object) -> TypeIs[int]:
    return isinstance(v, int)

def guard(v: object) -> TypeGuard[int]:
    return isinstance(v, int)

def f(x: int?, y: str?) -> None:
    isinstance(x, int)
    hasattr(x, "real")
    callable(y)
    is_int(x)
    guard(x)
```

## the other arguments of a type test are flagged

only the argument the test is about is read by it. an optional passed to another `object` parameter
of the same call is still widened

```by
def is_str(tag: object, v: object) -> v is str:
    return isinstance(v, str)

def f(x: int?, y: str?):
    # error: [optional-object-conversion] "Optional `str | None` is implicitly widened to `object`"
    is_str(y, x)
```

## passing an optional to a parameter of equal depth stays silent

the receiving parameter preserves the `None` arm, so nothing is lost:

```by
def sink(o: int?): ...
def wide(o: int | str | None): ...

def f(x: int?):
    sink(x)
    wide(x)
```
