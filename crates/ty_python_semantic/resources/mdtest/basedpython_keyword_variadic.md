# basedpython: keyword-variadic packs

in a `.by` file the PEP-695 spelling `[**Kwargs]` declares a *keyword-variadic pack* — an ordered
mapping of parameter name to type — rather than a `ParamSpec`. a pack is specialized by keyword
(`A[foo=int, bar=str]`) and unpacked with `**` in a callable arrow, where its fields become
keyword-only parameters

```toml
[environment]
python-version = "3.12"
```

## specialization by keyword

```by
class A[**Kwargs]:
    def get(self) -> (**Kwargs) -> None:
        raise NotImplementedError

def f(a: A[foo=int, bar=str]):
    reveal_type(a)  # revealed: A[foo=int, bar=str]
    reveal_type(a.get())  # revealed: (*, foo: int, bar: str) -> None
```

## calls against the unpacked pack

```by
class A[**Kwargs]:
    def get(self) -> (**Kwargs) -> None:
        raise NotImplementedError

def f(a: A[foo=int, bar=str]):
    g = a.get()
    g(foo=1, bar="x")
    g(foo="wrong", bar="x")  # error: [invalid-argument-type]
    g(foo=1)  # error: [missing-argument]
    # error: [too-many-positional-arguments]
    # error: [missing-argument] "No arguments provided for required parameters `foo`, `bar`"
    g(1, "x")
```

## inference from keyword arguments

`**kwargs: **Kwargs` unpacks the pack into a parameter list, so a call's keyword arguments solve it.
each argument contributes one field, in source order, with its type promoted the way an ordinary
inferred type argument is

```by
class A[**Kwargs]:
    def __init__(self, **kwargs: **Kwargs) -> None: ...

a = A(x=1, y="s")
reveal_type(a)  # revealed: final A[x=int, y=str]

empty = A()
reveal_type(empty)  # revealed: final A[()]
```

the pack is solved as a whole, so a class that also has ordinary type variables still infers them
positionally:

```by
class Two[T, **Kwargs]:
    def __init__(self, first: T, **kwargs: **Kwargs) -> None: ...

# TODO: `T` should promote to `bytes`. a generic context containing a parameter pack skips
# literal promotion for its other type variables — pre-existing, and shared with `ParamSpec`
reveal_type(Two(b"x", p=1.5))  # revealed: final Two[b"x", p=float]
```

## the inferred pack flows into the rest of the class

```by
class A[**Kwargs]:
    def __init__(self, **kwargs: **Kwargs) -> None: ...
    def get(self) -> (**Kwargs) -> None:
        raise NotImplementedError

a = A(x=1, y="s")
reveal_type(a.get())  # revealed: (*, x: int, y: str) -> None
a.get()(x=1, y="v")
a.get()(x="wrong", y="v")  # error: [invalid-argument-type]
```

## an explicitly specialized pack checks the constructor

```by
class A[**Kwargs]:
    def __init__(self, **kwargs: **Kwargs) -> None: ...

A[x=int, y=str](x=1, y="s")
A[x=int, y=str](x="wrong", y="s")  # error: [invalid-argument-type]
A[x=int, y=str](x=1)  # error: [missing-argument]
```

## `**kwargs: **Pack` is rejected in a `.py` file

```py
# error: [invalid-syntax] "keyword-pack unpacking `**kwargs: **Pack` is not valid in .py files"
# error: [invalid-type-form] "Unpacked value for `**kwargs` must be a TypedDict, not `tuple[Unknown, ...]`"
# error: [invalid-type-form] "`*` can only unpack a tuple type or `TypeVarTuple`"
def f(**kwargs: **int): ...
```

## the star count follows the pack's declaration

`[**Kwargs]` is unpacked with `**`, the way `[*Ts]` is unpacked with `*`. a single star on a pack is
the `TypeVarTuple` spelling and does not parse here

```by
class A[**Kwargs]:
    # error: [invalid-syntax] "Starred expression cannot be used here"
    # error: [invalid-type-form] "Unpacked value for `**kwargs` must be a TypedDict, not `(*Unknown)`"
    # error: [invalid-type-form] "Bare keyword-variadic pack `Kwargs` is not valid in this context in a parameter annotation"
    def __init__(self, **kwargs: *Kwargs) -> None: ...
```

## unpacking a pack into a dict literal type

`{**Kwargs}` splices the pack's fields into a [dict literal type](typed_dict_literal.md). the pack
contributes nothing until it is specialized, so the fields appear once the class is

### the pack's fields become the shape

```by
class A[**Kwargs]:
    def __init__(self, **kwargs: **Kwargs) -> None: ...
    def get(self) -> {**Kwargs}:
        raise NotImplementedError

def f():
    a = A(a=1, b="s")
    reveal_type(a.get())  # revealed: {"a": int, "b": str}
    reveal_type(a.get()["a"])  # revealed: int
    reveal_type(a.get()["b"])  # revealed: str
```

### alongside declared fields

a pack splices in beside ordinary keys, and the whole shape is ordered by key

```by
class A[**Kwargs]:
    def __init__(self, **kwargs: **Kwargs) -> None: ...
    def get(self) -> {"tag": int, **Kwargs}:
        raise NotImplementedError

def f():
    reveal_type(A(zzz=1).get())  # revealed: {"tag": int, "zzz": int}
```

### unspecialized, the pack stays pending

```by
class A[**Kwargs]:
    def get(self) -> {"tag": int, **Kwargs}:
        reveal_type(self.get())  # revealed: {"tag": int, **Kwargs}
        raise NotImplementedError
```

### the empty pack contributes no fields

```by
class A[**Kwargs]:
    def __init__(self, **kwargs: **Kwargs) -> None: ...
    def get(self) -> {"tag": int, **Kwargs}:
        raise NotImplementedError

def f():
    reveal_type(A().get())  # revealed: {"tag": int}
```

### a pack field shadows a declared key

the pack is spliced last, so a field it carries wins over the key written inline

```by
class A[**Kwargs]:
    def __init__(self, **kwargs: **Kwargs) -> None: ...
    def get(self) -> {"tag": int, **Kwargs}:
        raise NotImplementedError

def f():
    reveal_type(A(tag="s").get())  # revealed: {"tag": str}
```

## the empty pack

```by
class A[**Kwargs]:
    def get(self) -> (**Kwargs) -> None:
        raise NotImplementedError

def f(a: A[()]):
    reveal_type(a)  # revealed: A[()]
    reveal_type(a.get())  # revealed: () -> None
    a.get()()
```

## alongside ordinary type variables

a pack takes every keyword argument, so the other type variables are given positionally

```by
class Two[T, **Kwargs]:
    def get(self) -> (T, **Kwargs) -> None:
        raise NotImplementedError

def f(t: Two[bytes, foo=int]):
    reveal_type(t)  # revealed: Two[bytes, foo=int]
    reveal_type(t.get())  # revealed: (bytes, *, foo: int) -> None
    t.get()(b"", foo=1)
    t.get()(b"", foo="wrong")  # error: [invalid-argument-type]
```

## alongside a variadic

a pack occupies no positional slot at all, so a `*Ts` beside one still absorbs every positional
argument the fixed type variables don't claim — those before it from the front, those after it from
the back:

```by
class A[T, *Ts, **Kwargs]: ...

def f(a: A[int, str, bool, foo=bytes]):
    reveal_type(a)  # revealed: A[int, str, bool, foo=bytes]

def g(a: A[int, foo=bytes]):  # the variadic absorbs nothing
    reveal_type(a)  # revealed: A[int, foo=bytes]

class B[T, *Ts, U, **Kwargs]: ...

def h(b: B[int, str, bool, bytes, foo=complex]):
    reveal_type(b)  # revealed: B[int, str, bool, bytes, foo=complex]

def i(b: B[int, bytes, foo=complex]):
    reveal_type(b)  # revealed: B[int, bytes, foo=complex]
```

## an unpacked run alongside a pack

a run spelled as an unpacked tuple is absorbed the same way:

```by
class A[T, *Ts, **Kwargs]: ...

def f(a: A[int, *tuple[str, bool], foo=bytes]):
    reveal_type(a)  # revealed: A[int, str, bool, foo=bytes]
```

## a prefix in the arrow

```by
class A[**Kwargs]:
    def prefixed(self) -> (int, **Kwargs) -> None:
        raise NotImplementedError

def f(a: A[foo=int]):
    reveal_type(a.prefixed())  # revealed: (int, *, foo: int) -> None
    a.prefixed()(3, foo=1)
```

unspecialized, the prefix is spelled before the pack:

```by
class B[**Kwargs]:
    def prefixed(self) -> (int, **Kwargs) -> None:
        reveal_type(self.prefixed())  # revealed: (int, **Kwargs) -> None
        raise NotImplementedError
```

## a pack in python

python has no spelling of its own for a pack, so a pack is displayed there as the arrow spells it:

`packs.by`:

```by
def prefixed[**J](f: (int, **J) -> None) -> None: ...
def unpacking[**J](x: int, **kwargs: **J) -> None: ...
```

`main.py`:

```py
from packs import prefixed, unpacking

reveal_type(prefixed)  # revealed: def prefixed[**J](f: (int, /, **J) -> None)
reveal_type(unpacking)  # revealed: def unpacking[**J](x: int, **kwargs: **J)
```

## a function unpacking the pack is the unpacked pack

`**kwargs: **Kwargs` and the arrow's `(**Kwargs)` spell the same parameter list, so a function
written one way is what the other expects, before anything specializes the pack

```by
class A[**Kwargs]:
    def get(self) -> (**Kwargs) -> int:
        def f(**kwargs: **Kwargs) -> int:
            return 1
        reveal_type(f)  # revealed: def f(**kwargs: **Kwargs) -> int
        return f

    def prefixed(self) -> (int, **Kwargs) -> int:
        def f(x: int, **kwargs: **Kwargs) -> int:
            return 1
        return f

    def take(self, callback: (**Kwargs) -> int) -> None: ...

    def call(self, **kwargs: **Kwargs) -> int:
        return 1

    def pass_method(self) -> None:
        self.take(self.call)
```

another pack is another parameter list:

```by
class B[**P, **Q]:
    def get(self) -> (**P) -> int:
        def f(**kwargs: **Q) -> int:
            return 1
        return f  # error: [invalid-explicit-return]
```

a `*args` before the pack takes the positional arguments past the function's own positional
parameters:

```by
class C[**Kwargs]:
    def prefixed(self) -> (int, str, **Kwargs) -> int:
        def f(x: int, *args: str, **kwargs: **Kwargs) -> int:
            return 1
        return f

    def no_prefix(self) -> (**Kwargs) -> int:
        def f(*args: str, **kwargs: **Kwargs) -> int:
            return 1
        return f

    def wrong_type(self) -> (int, str, **Kwargs) -> int:
        def f(x: int, *args: bytes, **kwargs: **Kwargs) -> int:
            return 1
        return f  # error: [invalid-explicit-return]
```

## a function taking every keyword takes any pack

every field of a pack is keyword-only, so a function that takes any keyword argument takes every
call the pack allows

```by
class A[**Kwargs]:
    def catch_all(self) -> (**Kwargs) -> int:
        def f(**kwargs: object) -> int:
            return 1
        return f

    def untyped(self) -> (**Kwargs) -> int:
        return lambda (**kwargs): 1
```

a function that narrows which keywords it takes does not, since the pack can carry any field:

```by
class B[**Kwargs]:
    def typed_values(self) -> (**Kwargs) -> int:
        def f(**kwargs: int) -> int:
            return 1
        return f  # error: [invalid-explicit-return]

    def required_keyword(self) -> (**Kwargs) -> int:
        def f(*, a: int, **kwargs: object) -> int:
            return 1
        return f  # error: [invalid-explicit-return]

    def required_positional(self) -> (**Kwargs) -> int:
        def f(a: int, **kwargs: object) -> int:
            return 1
        return f  # error: [invalid-explicit-return]
```

## a pack is solved from the keywords a function takes

a pack only ever passes keyword arguments, so passing a function where `(**K) -> R` is expected
solves `K` from the part of its parameters a keyword call reaches. a positional-or-keyword parameter
is reached by its name, and positional-only parameters and `*args` are not reached

```by
def take[**K](f: (**K) -> int) -> (**K) -> int:
    return f

def mixed(a: int = 0, /, b: str = "", *args: int) -> int:
    return 1

reveal_type(take(mixed))  # revealed: (*, b: str = "") -> int
```

a function that needs a positional argument takes none of the calls a pack makes:

```by
def positional(x: int, /) -> int:
    return 1

take(positional)  # error: [invalid-argument-type]
```

a function generic in a pack of its own solves `K` to that pack, which still takes no positional
arguments:

```by
def unpacking[**J](**kwargs: **J) -> int:
    return 1

take(unpacking)(1, 2)  # error: [too-many-positional-arguments]
```

a function's `*args` is not reached either, so a function unpacking a pack after `*args` solves `K`
to that pack:

```by
class A[**J]:
    def m(self) -> None:
        def star(*args: int, **kwargs: **J) -> int:
            return 1
        reveal_type(take(star))  # revealed: (**J) -> int
```

a gradual `*args: Any, **kwargs: Any` takes any keyword:

```by
from typing import Any

def gradual(a: int = 0, /, *args: Any, **kwargs: Any) -> int:
    return 1

reveal_type(take(gradual))  # revealed: (**kwargs: Any) -> int
take(gradual)(x=1)  # ok
take(gradual)(1)  # error: [too-many-positional-arguments]
```

nothing says which keywords a python `ParamSpec` takes, so a pack solved from one takes none:

```by
def forward[P: (*: *, **: *)](f: (**P) -> int) -> int:
    return take(f)(y=3)  # error: [unknown-argument]
```

## a pack is not a `ParamSpec`

a `ParamSpec` can stand for positional parameters, which a pack never holds. a python function
generic in a `ParamSpec` accepts a function unpacking a pack, solving the `ParamSpec` to the pack:

`packs.by`:

```by
def unpacking[**J](**kwargs: **J) -> int:
    return 1
```

`main.py`:

```py
from typing import Callable
from packs import unpacking

def take_paramspec[**P](f: Callable[P, int]) -> Callable[P, int]:
    return f

take_paramspec(unpacking)  # ok
```

while a function taking any keyword is not a value for a fixed `ParamSpec`, which can require
positional arguments:

`fixed.py`:

```py
from typing import Callable

class Box[**P]:
    def get(self) -> Callable[P, int]:
        def f(**kwargs: object) -> int:
            return 1
        return f  # error: [invalid-explicit-return]
```

## packs are invariant in their fields

```by
class A[**Kwargs]:
    def get(self) -> (**Kwargs) -> None:
        raise NotImplementedError

def f(one: A[foo=int], two: A[foo=int, bar=str]):
    a: A[foo=int] = one
    b: A[foo=int] = two  # error: [invalid-assignment]
```

## too many type arguments

```by
class A[**Kwargs]: ...

# error: [invalid-type-arguments] "Too many type arguments for class `A`: expected 1"
def f(a: A[int]): ...
```

## the parameter-list spelling is not the pack spelling

a pack has no positional fields, so the `ParamSpec` parameter-list form has nowhere to bind

```by
class A[**Kwargs]: ...

# error: [invalid-type-arguments] "Too many type arguments for class `A`: expected 1"
def f(a: A[(*, foo: int)]): ...
```

## an ordinary type variable alongside a pack still checks its bound

a pack is specialized by keyword, so it routes the whole subscript through the by-name pipeline. the
ordinary type variables beside it are filled positionally there, and their bounds hold.

```by
class A[T: int, **Kwargs]: ...

# error: [invalid-type-arguments] "Type `str` is not assignable to upper bound `int` of type variable `T`"
def f(a: A[str, foo=str]): ...

# error: [invalid-type-arguments] "Type `str` is not assignable to upper bound `int` of type variable `T`"
def g(a: A[str]): ...

def ok(a: A[bool, foo=str]): ...
```

## a keyword argument that names no type variable

```by
class B[T]: ...

# error: [invalid-type-arguments] "No type argument provided for required type variable `T` of class `B`"
# error: [invalid-type-arguments] "No type variable named `Nope` for class `B`"
def f(b: B[Nope=int]): ...
```

## a bare pack is not a type

```by
class A[**Kwargs]:
    def get(self) -> Kwargs: ...  # snapshot
```

```snapshot
error[invalid-type-form]: Bare keyword-variadic pack `Kwargs` is not valid in this context in a return type annotation
 --> src/mdtest_snippet.by:2:22
  |
2 |     def get(self) -> Kwargs: ...  # snapshot
  |                      ^^^^^^
info: A keyword-variadic pack is only valid:
info:  - unpacked with `**` in a callable parameter list
info:  - as the default for another keyword-variadic pack
info:  - as part of a type parameter list when defining a generic class
info:  - or as part of an argument list when specializing a generic class
```

## a pack defaults to another pack

a pack's default may name an earlier pack of its list, whose fields it takes when nothing
specializes it — as a `ParamSpec`'s default may name an earlier `ParamSpec`. python sees both packs
as `ParamSpec`s

```toml
[environment]
python-version = "3.13"
```

```by
class A[**P, **Q = P]:
    def second(self) -> (**Q) -> None:
        raise NotImplementedError

def f(a: A[foo=int]):
    reveal_type(a.second())  # revealed: (*, foo: int) -> None
```

## a pack's default cannot spell fields

a pack's fields are named, and none of the forms a `ParamSpec`'s default may spell — a list of
types, `...` — names them. nor does the empty tuple, so a pack's default can only name another pack

```toml
[environment]
python-version = "3.13"
```

```by
# error: [invalid-type-variable-default] "The default of a keyword-variadic pack must name another pack"
class A[**P = [int]]: ...

# error: [invalid-type-variable-default] "The default of a keyword-variadic pack must name another pack"
class B[**P = ...]: ...

# error: [invalid-type-variable-default] "The default of a keyword-variadic pack must name another pack"
class C[**P = ()]: ...
```

## an unresolved default is reported once

a default naming nothing is an unresolved reference, which says all there is to say about it: what
the name would have to be is never in question when there is no name

```toml
[environment]
python-version = "3.13"
```

```by
class A[**Q = Missing]: ...  # error: [unresolved-reference]
```

## a class with two packs

every keyword argument names a field of a class's first pack, so no specialization spells a second
one by keyword. each pack of such a class reads back as the parameter list it unpacks to, which
keeps the two apart

```toml
[environment]
python-version = "3.13"
```

```by
class A[**P, **Q = P]:
    def second(self) -> (**Q) -> None:
        raise NotImplementedError

def f(a: A[foo=int]):
    reveal_type(a)  # revealed: A[(*, foo: int), (*, foo: int)]
```

## `**kwargs: T` in an arrow is still a catch-all

an annotated `**name: T` is an ordinary keyword-variadic parameter, not a pack unpacking

```by
def h(cb: (**kwargs: str) -> int):
    reveal_type(cb)  # revealed: (**kwargs: str) -> int
```

## `(**TD)` unpacks a `TypedDict`

a bare name in the `**` position is an unpack — the same reading a parameter pack gets. the
`TypedDict`'s keys become keyword parameters, matching `def f(**kwargs: Unpack[TD])`. a dict literal
type is closed, so no other keyword is accepted

```by
type TD = {"a": int}

def f(fn: (**TD) -> None):
    reveal_type(fn)  # revealed: (*, a: int) -> None
    fn(a=1)
    fn()  # error: [missing-argument]
    fn(a="wrong")  # error: [invalid-argument-type]
```

## `(**TD)` agrees with the `def` spelling

```by
from typing import Unpack

type TD = {"a": int}

def base(**kwargs: Unpack[TD]) -> None: ...

def bare(fn: (**TD) -> None): ...

def labelled(fn: (**kwargs: Unpack[TD]) -> None): ...

def anonymous(fn: (**: Unpack[TD]) -> None): ...

reveal_type(base)  # revealed: def base(*, a: int)
reveal_type(bare)  # revealed: def bare(fn: (*, a: int) -> None)
reveal_type(labelled)  # revealed: def labelled(fn: (*, a: int) -> None)
reveal_type(anonymous)  # revealed: def anonymous(fn: (*, a: int) -> None)
```

## `(**P)` unpacks a protocol's data members

```by
protocol P:
    b: str

def f(fn: (**P) -> None):
    reveal_type(fn)  # revealed: (*, b: str) -> None
    fn(b="s")
    # error: [missing-argument]
    # error: [unknown-argument]
    fn(a=1)
```

a method describes how the value behaves rather than a keyword a caller can pass, so it contributes
no parameter

```by
protocol Q:
    b: str

    def run(self) -> None: ...

def g(fn: (**Q) -> None):
    reveal_type(fn)  # revealed: (*, b: str) -> None
```

## a labelled `**kwargs: X` is never an unpack

only the bare and anonymous spellings unpack, so a labelled parameter is how a `TypedDict` or
protocol is spelled as the *value* type of every keyword

```by
type TD = {"a": int}

protocol P:
    b: str

def f(fn: (**kwargs: TD) -> None):
    reveal_type(fn)  # revealed: (**kwargs: TD) -> None

def g(fn: (**kwargs: P) -> None):
    reveal_type(fn)  # revealed: (**kwargs: P) -> None
```

## passing a pack on

inside the function, `kwargs` is the whole pack, so a callable that takes the pack takes it:

```by
def call[**K](f: (**K) -> int, **kwargs: **K) -> int:
    return f(**kwargs)

def prefixed[**K](f: (int, **K) -> int, **kwargs: **K) -> int:
    return f(1, **kwargs)
```

another pack is not the one the callable takes:

```by
def other[**K, **J](f: (**K) -> int, **kwargs: **J) -> int:
    return f(**kwargs)  # error: [invalid-argument-type]
```

a function generic in a pack of its own takes the whole pack, along with any other keywords:

```by
def collect[**J](**kwargs: **J) -> (**J) -> int:
    raise NotImplementedError

def whole[**K](**kwargs: **K) -> (**K) -> int:
    return collect(**kwargs)

def added[**K](**kwargs: **K) -> (**K, extra: int) -> int:
    return collect(extra=1, **kwargs)
```

the keys of a mapping literal are keywords too, and a mapping whose keys are not known leaves the
pack unknown:

```by
def literal[**K](**kwargs: **K) -> (**K) -> int:
    return collect(**{"extra": 1}, **kwargs)  # error: [invalid-explicit-return]

def unknown(options: dict[str, int]):
    reveal_type(collect(**options))  # revealed: Callable[Unknown, int]
```

passing the pack twice would pass each of its keywords twice:

```by
def twice[**K](f: (**K) -> int, **kwargs: **K) -> int:
    return f(**kwargs, **kwargs)  # error: [parameter-already-assigned]
```

and a callable that takes the pack can't be called without it:

```by
def without[**K](f: (int, **K) -> int, **kwargs: **K) -> int:
    return f(1)  # error: [missing-argument]
```

## a callable and the keywords for it

when a callable decides the pack, the keywords are checked against its parameters:

```by
def call[**K](f: (**K) -> int, **kwargs: **K) -> int:
    return f(**kwargs)

def area(*, width: int, height: int = 1) -> int:
    return width * height

call(area, width=2)
call(area, width=2, height=3)
call(area)  # error: [missing-argument]
call(area, width="2")  # error: [invalid-argument-type]
call(area, width=2, depth=3)  # error: [unknown-argument]
```

inside another generic function too:

```by
def same[**K](f: (**K) -> int, **kwargs: **K) -> int:
    return call(f, **kwargs)

def different[**K, **J](f: (**K) -> int, **kwargs: **J) -> int:
    return call(f, **kwargs)  # error: [invalid-argument-type]

def missing[**K](f: (**K) -> int, **kwargs: **K) -> int:
    return call(f)  # error: [missing-argument]
```

## reading a pack

`kwargs` is a `dict` with the names of the pack as its keys:

```by
def names[**K](**kwargs: **K) -> list[str]:
    reveal_type(len(kwargs))  # revealed: int
    reveal_type(dict(kwargs))  # revealed: final dict[str, object]
    return sorted(kwargs)
```

the bound of the pack is the type of each value:

```by
def total[**K: int](**kwargs: **K) -> int:
    reveal_type(kwargs["a"])  # revealed: int
    return sum(kwargs.values())
```

once the pack is known, `kwargs` has its keywords as keys:

```by
class Options[**K]:
    init(**kwargs: **K):
        self.values = kwargs

options = Options(depth=1)
reveal_type(options.values["depth"])  # revealed: int
options.values["width"]  # error: [invalid-typed-dict-key]
```
