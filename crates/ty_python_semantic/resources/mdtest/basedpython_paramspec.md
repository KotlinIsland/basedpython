# basedpython: `ParamSpec` / `Concatenate` arrow callables

basedpython spells a `ParamSpec` callable `Callable[P, R]` with the arrow form `(**P) -> R`, and a
`Concatenate` callable `Callable[Concatenate[T1, …, P], R]` with `(T1, …, **P) -> R`.

in a `.by` file the PEP-695 spelling `[**P]` declares a
[keyword-variadic pack](basedpython_keyword_variadic.md), not a `ParamSpec`. a `ParamSpec` is a type
variable bound by the *top parameters* form `(*: *, **: *)` — the parameter list every other
parameter list is a subtype of — or the legacy `P = ParamSpec("P")`. the arrow syntax unpacks any of
them

a function forwards a `ParamSpec` with `*args: *P` and `**kwargs: **P`; python's `P.args` /
`P.kwargs` is not valid in a basedpython file

```toml
[environment]
python-version = "3.12"
```

## `(**P) -> R` is `Callable[P, R]`

```by
from typing import ParamSpec, Callable

P = ParamSpec("P")

def f(arrow: (**P) -> int, callable: Callable[P, int]):
    reveal_type(arrow)  # revealed: (**P) -> int
    # the two forms are the same type — mutually assignable
    arrow = callable
    callable = arrow
```

## a top-parameters bound declares a `ParamSpec`

```by
class A[P: (*: *, **: *)]:
    def get(self) -> (**P) -> None:
        raise NotImplementedError

def f(a: A[(int, str)]):
    reveal_type(a)  # revealed: A[(int, str)]
    reveal_type(a.get())  # revealed: (int, str) -> None
    a.get()(1, "x")
    a.get()("wrong", "x")  # error: [invalid-argument-type]
```

this is what a python `ParamSpec` reverse-transpiles to, so `class A[**P]` in a `.py` file
round-trips to `class A[P: (*: *, **: *)]` and back

## a named field keeps its name

specializing with a parameters spec preserves each field's name and the `/` and `*` markers, so the
parameters are the ones written. a bare type has no name to be passed by, so it is positional-only
without a `/` after it

```by
class A[P: (*: *, **: *)]:
    def get(self) -> (**P) -> None:
        raise NotImplementedError

a = A[(int, foo: str)]()
reveal_type(a)  # revealed: final A[(int, foo: str)]

def use(a: A[(int, foo: str)]):
    reveal_type(a.get())  # revealed: (int, foo: str) -> None
    a.get()(1, "x")
    a.get()(1, foo="x")
    a.get()(1, foo=2)  # error: [invalid-argument-type]
    a.get()(foo="x")  # error: [missing-argument]
```

## the `*` marker makes the fields after it keyword-only

```by
class A[P: (*: *, **: *)]:
    def get(self) -> (**P) -> None:
        raise NotImplementedError

def use(b: A[(int, *, foo: str)]):
    reveal_type(b.get())  # revealed: (int, *, foo: str) -> None
    b.get()(1, foo="x")
    # error: [too-many-positional-arguments]
    # error: [missing-argument] "No argument provided for required parameter `foo`"
    b.get()(1, "x")
```

## the `/` marker makes the fields before it positional-only

```by
class A[P: (*: *, **: *)]:
    def get(self) -> (**P) -> None:
        raise NotImplementedError

def use(c: A[(int, /, b: str)]):
    reveal_type(c.get())  # revealed: (int, b: str) -> None
    c.get()(1, "x")
    c.get()(1, b="x")
```

## a marker may follow a named field

a `/` or `*` marker, or a variadic, may follow a named field, as it may follow a named parameter of
a `def`, and makes the list a parameter list rather than an
[anonymous named tuple](anonymous_named_tuple.md)

```by
class A[P: (*: *, **: *)]:
    def get(self) -> (**P) -> None:
        raise NotImplementedError

def use(c: A[(a: int, /, b: str)], f: (fn: int, *, name: str) -> None):
    reveal_type(c.get())  # revealed: (a: int, /, b: str) -> None
    reveal_type(f)  # revealed: (fn: int, *, name: str) -> None
```

## variadic fields

```by
class A[P: (*: *, **: *)]:
    def get(self) -> (**P) -> None:
        raise NotImplementedError

def use(d: A[(int, *rest: str, **opts: bytes)]):
    reveal_type(d.get())  # revealed: (int, *rest: str, **opts: bytes) -> None
```

## a parameter list is one type argument

python lets a generic whose only type parameter is a `ParamSpec` leave out the brackets around the
list, and reads `A[int, str]` as `A[[int, str]]`. basedpython doesn't: `A[int, str]` gives two type
arguments, as it does for every other generic, and a list is written in parentheses

```by
class A[P: (*: *, **: *)]: ...

def ok(two: A[(int, str)], one: A[(int,)], none: A[()], any_list: A[...]):
    reveal_type(two)  # revealed: A[(int, str)]
    reveal_type(one)  # revealed: A[(int,)]
    reveal_type(none)  # revealed: A[()]
    reveal_type(any_list)  # revealed: A[(...)]

# error: [invalid-type-arguments] "Too many type arguments to class `A`: expected 1, got 2"
def two(a: A[int, str]): ...

# error: [invalid-type-arguments] "Type argument for `ParamSpec` must be a parameter list, such as `(int, str)`, another `ParamSpec`, or `...`"
def one(a: A[int]): ...

# error: [invalid-type-arguments] "Type argument for `ParamSpec` must be a parameter list, such as `(int, str)`, another `ParamSpec`, or `...`"
def generic(a: A[list[int]]): ...
```

the same goes for a function given its type arguments

```by
def f[P: (*: *, **: *)](fn: (int, **P) -> None): ...

f[(int, str)](lambda x, y, z: None)
# error: [invalid-type-arguments] "expected 1, got 2"
f[int, str](lambda x, y, z: None)
```

and for an alias, a method and a base class

```by
type X[P: (*: *, **: *)] = (**P) -> int

def alias(x: X[int, str]): ...  # error: [invalid-type-arguments] "expected 1, got 2"

class HasMethod:
    def m[P: (*: *, **: *)](self, fn: (**P) -> None): ...

HasMethod().m[int, str](lambda x, y: None)  # error: [invalid-type-arguments] "expected 1, got 2"

class Base(A[int, str]): ...  # error: [invalid-type-arguments] "expected 1, got 2"
```

## the error for the shorthand shows the list to write

each argument is written as it stands, without the comments between them

```by
class A[P: (*: *, **: *)]: ...

def f(
    a: A[
        # snapshot: invalid-type-arguments
        int,  # first
        str,
    ],
): ...
```

```snapshot
error[invalid-type-arguments]: Too many type arguments to class `A`: expected 1, got 2
 --> src/mdtest_snippet.by:6:9
  |
6 | /         int,  # first
7 | |         str,
  | |____________^
help: Write a parameter list in parentheses: `(int, str)`
```

another `ParamSpec` is no element of a list, so no list is suggested

```by
# error: [invalid-type-form]
def g[Q: (*: *, **: *)](a: A[int, Q]): ...  # snapshot: invalid-type-arguments
```

```snapshot
error[invalid-type-arguments]: Too many type arguments to class `A`: expected 1, got 2
  --> src/mdtest_snippet.by:11:30
   |
11 | def g[Q: (*: *, **: *)](a: A[int, Q]): ...  # snapshot: invalid-type-arguments
   |                              ^^^^^^
```

## the shorthand is an error in a stub too

`stub.byi`:

```byi
class A[**P]: ...

def f(a: A[(int, str)]) -> None: ...
def g(a: A[int, str]) -> None: ...  # error: [invalid-type-arguments] "expected 1, got 2"
```

## `dynamic` is any parameter list

```by
class A[P: (*: *, **: *)]: ...
class C[P: (*: *, **: *), R]: ...

type Alias = dynamic

def f(alone: A[dynamic], beside: C[dynamic, int], alias: A[Alias]):
    reveal_type(alone)  # revealed: A[(...)]
    reveal_type(beside)  # revealed: C[(...), int]
    reveal_type(alias)  # revealed: A[(...)]
```

## the shorthand keeps its python meaning in a `.py` file

`main.py`:

```py
class A[**P]: ...

def f(two: A[int, str], one: A[int]):
    reveal_type(two)  # revealed: A[(int, str, /)]
    reveal_type(one)  # revealed: A[(int, /)]
```

## a `ParamSpec` beside other type parameters

a parenthesized list is the `ParamSpec`'s wherever it stands, and a tuple type everywhere else

```by
class C[P: (*: *, **: *), R]:
    def get(self) -> (**P) -> R:
        raise NotImplementedError

def f(plain: C[(int, str), str], named: C[(int, name: str), str], tuples: C[((int, str),), (int, str)]):
    reveal_type(plain.get())  # revealed: (int, str) -> str
    reveal_type(named.get())  # revealed: (int, name: str) -> str
    reveal_type(tuples.get())  # revealed: ((int, str)) -> (int, str)

# error: [invalid-type-arguments] "Type argument for `ParamSpec` must be a parameter list"
def g(c: C[int, str]): ...

class Last[T, P: (*: *, **: *)]:
    def get(self) -> (**P) -> T:
        raise NotImplementedError

def h(last: Last[(int, str), (int, str)]):
    reveal_type(last.get())  # revealed: (int, str) -> (int, str)

class AfterPack[*Ts, P: (*: *, **: *)]:
    def get(self) -> (**P) -> (*Ts,):
        raise NotImplementedError

def i(after: AfterPack[int, (int, str), (bool, str)]):
    reveal_type(after.get())  # revealed: (bool, str) -> (int, (int, str))
```

an unpacked tuple can shift which parameter takes the list

```by
class Between[*Ts, P: (*: *, **: *), R]:
    def get(self) -> (**P) -> R:
        raise NotImplementedError

type Nothing = tuple[()]

def j(empty: Between[(int, str), *Nothing, bool]):
    reveal_type(empty.get())  # revealed: (int, str) -> bool
```

## a `ParamSpec` given by keyword

```by
class C[P: (*: *, **: *), R]:
    def get(self) -> (**P) -> R:
        raise NotImplementedError

def f(c: C[R=str, P=(int, name: str)]):
    reveal_type(c.get())  # revealed: (int, name: str) -> str

# error: [invalid-type-arguments] "Type argument for `ParamSpec` must be a parameter list"
def g(c: C[P=int, R=str]): ...
```

## how a `ParamSpec` is displayed

the bound is part of the declaration, as `[**P]` declares a keyword-variadic pack

```by
def f[P: (*: *, **: *)](fn: (int, **P) -> None): ...

# revealed: def f[P: (*: *, **: *)](fn: (int, **P) -> None)
reveal_type(f)
```

## `(T1, …, **P) -> R` is `Callable[Concatenate[T1, …, P], R]`

```by
from typing import ParamSpec, Callable, Concatenate

P = ParamSpec("P")

def g(arrow: (str, int, **P) -> bool, callable: Callable[Concatenate[str, int, P], bool]):
    reveal_type(arrow)  # revealed: (str, int, **P) -> bool
    arrow = callable
    callable = arrow
```

## parameters after `**P` are added to it

parameters written after the pack are keyword-only, and are added to whatever the pack holds, which
`Concatenate` has no spelling for

```by
def traced[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context trace: str) -> R:
    def inner(*args: *P, context trace: str, **kwargs: **P) -> R:
        return fn(*args, **kwargs)
    return inner

def fetch(url: str, retries: int = 0) -> bytes:
    return b""

reveal_type(traced)  # revealed: def traced[P: (*: *, **: *), R](fn: (**P) -> R) -> ((**P, context trace: str) -> R)
reveal_type(traced(fetch))  # revealed: (url: str, retries: int = 0, *, context trace: str) -> bytes

def call():
    context trace = "request"
    reveal_type(traced(fetch)("https://example.com"))  # revealed: bytes
```

a keyword-variadic pack takes the keyword-only part of what it captures, and the suffix is added to
that

```by
def keyed[**K, R](fn: (**K) -> R) -> (**K, context trace: str) -> R:
    # TODO: forward the pack, `return fn(**kwargs)` in a `def inner(*, context trace: str,
    # **kwargs: **K) -> R`, which is reported: `**kwargs: **K` binds a `dict[str, K]` rather
    # than the pack's keyword half
    raise NotImplementedError

def lookup(url: str) -> bytes:
    return b""

reveal_type(keyed)  # revealed: def keyed[**K, R](fn: (**K) -> R) -> ((**K, context trace: str) -> R)

def use():
    reveal_type(keyed(lookup))  # revealed: (*, url: str, context trace: str) -> bytes
```

a positional parameter after the pack would take an argument the pack's own positional parameters
take, so a parameter after it needs a name, and neither a `/` marker nor a variadic may follow it

```by
# error: [invalid-type-form] "A parameter after a parameter pack is keyword-only, so it needs a name"
def unnamed[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, int) -> R:
    raise NotImplementedError

# error: [invalid-type-form] "A `/` marker cannot follow a parameter pack: the parameters after the pack are keyword-only"
def slashed[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, k: str, /) -> R:
    raise NotImplementedError

# error: [invalid-type-form] "A `*args` parameter cannot follow a parameter pack, which takes the positional arguments"
def starred[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, *args: int) -> R:
    raise NotImplementedError

# error: [invalid-type-form] "A `**kwargs` parameter cannot follow a parameter pack, which takes the keyword arguments its parameters don't"
def double_starred[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, **kwargs: int) -> R:
    raise NotImplementedError
```

a parameter after the pack that the captured function already takes would be passed twice, so the
call solving the pack reports it

```by
def adds_trace[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context trace: str) -> R:
    raise NotImplementedError

def fetch_traced(url: str, *, trace: int) -> bytes:
    return b""

# error: [invalid-argument-type] "`(url: str, *, trace: int)` already takes `trace`, which the signature adds to `P`"
adds_trace(fetch_traced)

@adds_trace
def twice(x: int) -> int:
    return x

# error: [invalid-argument-type] "already takes `trace`, which the signature adds to `P`"
adds_trace(twice)
```

a function passed where the pack and the parameters after it are expected solves the pack to the
rest of its parameters, once each parameter after the pack is matched by name and type

```by
def strip[P: (*: *, **: *), R](fn: (**P, context trace: str) -> R) -> (**P) -> R:
    raise NotImplementedError

def needs(x: int, *, context trace: str) -> int:
    return x

def wrong(x: int, *, context trace: int) -> int:
    return x

def lacks(x: int) -> int:
    return x

reveal_type(strip(needs))  # revealed: (x: int) -> int
strip(wrong)  # error: [invalid-argument-type]
strip(lacks)  # error: [invalid-argument-type]
```

## a captured parameter keeps its `context` modifier

a `ParamSpec` captures how each parameter is called, its `context` modifier included, so a function
passed through a decorator is filled where it is called. `local` and `once` promise what the
function's body does with the argument, which the wrapper the decorator returns doesn't promise, so
the pack leaves them out

```by
def deco[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P) -> R:
    def inner(*args: *P, **kwargs: **P) -> R:
        return fn(*args, **kwargs)
    return inner

@deco
def with_level(x: int, context level: str) -> str:
    return level

@deco
def run(local value: int, once body: () -> None) -> None:
    body()

reveal_type(with_level)  # revealed: (x: int, context level: str) -> str
reveal_type(run)  # revealed: (value: int, body: () -> None) -> None

def call():
    context level = "info"
    reveal_type(with_level(1))  # revealed: str
```

an explicit specialization keeps the modifiers its parameters are written with, so a call through
the specialized pack fills the `context` parameter

```by
class W[P: (*: *, **: *)]:
    def __init__(self, fn: (**P) -> None) -> None:
        self.fn = fn

    def call(self) -> (**P) -> None:
        return self.fn

def log(x: str, context level: str) -> None: ...

def use(w: W[(str, context level: str)]):
    reveal_type(w.call())  # revealed: (str, context level: str) -> None
    context level = "info"
    w.call()("x")
```

a type parameter's default is a parameter list as a type argument is, so it keeps the modifiers its
parameters are written with too

```by
class Deferred[P: (*: *, **: *) = (str, context level: str)]:
    def call(self) -> (**P) -> None:
        raise NotImplementedError

type Handler[P: (*: *, **: *) = (context level: str,)] = (**P) -> None

def use(d: Deferred, h: Handler):
    reveal_type(d.call())  # revealed: (str, context level: str) -> None
    reveal_type(h)  # revealed: (context level: str) -> None
    context level = "info"
    d.call()("x")
    h()
```

a prefix keeps the captured `context` modifier too

```by
def prefixed[P: (*: *, **: *), R](fn: (**P) -> R) -> (int, **P) -> R:
    def inner(prefix: int, /, *args: *P, **kwargs: **P) -> R:
        return fn(*args, **kwargs)
    return inner

def with_level(x: int, context level: str) -> str:
    return level

reveal_type(prefixed(with_level))  # revealed: (int, x: int, context level: str) -> str
```

## a bare `**kwargs: T` is still a kwargs catch-all, not a `ParamSpec`

```by
def h(cb: (**kwargs: str) -> int):
    reveal_type(cb)  # revealed: (**kwargs: str) -> int
```

## PEP-695 `[**P]` stays a `ParamSpec` in a stub

`.byi` is the interop surface with python's typing ecosystem, where `**P` means `ParamSpec`, so the
keyword-pack reading is confined to `.by`

`stub.byi`:

```byi
from typing import Callable

class C[**P]:
    def get(self) -> Callable[P, int]: ...
```

`main.by`:

```by
from stub import C

def f(c: C[[str, int]]):
    reveal_type(c.get())  # revealed: (str, int) -> int
```

## a top-parameters bound declares a `ParamSpec` in a stub too

this is the form the vendored typeshed uses

`stub.byi`:

```byi
class C[P: (*: *, **: *), out R]:
    def __call__(self, *args: *P, **kwargs: **P) -> R: ...
```

`main.by`:

```by
from stub import C

def f(c: C[[str, int], bool]):
    reveal_type(c("x", 1))  # revealed: bool
    # error: [invalid-argument-type] "Expected `str`, found `1`"
    # error: [invalid-argument-type] "Expected `int`, found `"x"`"
    c(1, "x")
```

## `*args: *P` and `**kwargs: **P` forward a `ParamSpec`

a parameter pack is unpacked with stars, and a `ParamSpec` is the pack whose two halves are the
positional and the keyword parameters. the star count follows the half being taken, the same way
`*args: *Ts` and `**kwargs: **Kwargs` do

```by
def deco[Parameters: (*: *, **: *), R](fn: (**Parameters) -> R) -> (**Parameters) -> R:
    def inner(*args: *Parameters, **kwargs: **Parameters) -> R:
        return fn(*args, **kwargs)

    return inner

@deco
def h(a: int, b: str) -> bool:
    return True

reveal_type(h)  # revealed: (a: int, b: str) -> bool
h(1, "x")
h(1, b="x")
# error: [invalid-argument-type] "Expected `int`, found `"x"`"
# error: [invalid-argument-type] "Expected `str`, found `1`"
h("x", 1)
```

## the prefix parameters make it a `Concatenate`

```by
def f[Parameters: (*: *, **: *)](first: int, *args: *Parameters, **kwargs: **Parameters) -> None:
    ...

reveal_type(f)  # revealed: def f[Parameters: (*: *, **: *)](first: int, **Parameters)
```

## `P.args` / `P.kwargs` is the python spelling

it names an attribute of the type variable, which is not something a type expression can mean. it
stays confined to `.py` files

```by
def f[Parameters: (*: *, **: *)](
    # error: [invalid-paramspec] "`Parameters.args` is the python spelling of a parameter pack's args and is not valid in a `.by` file"
    *args: Parameters.args,
    # error: [invalid-paramspec] "`Parameters.kwargs` is the python spelling of a parameter pack's kwargs and is not valid in a `.by` file"
    **kwargs: Parameters.kwargs,
) -> None: ...
```

## the two halves come as a pair

```by
# error: [invalid-paramspec] "`*args: *P` must be accompanied by `**kwargs: **P`"
def a[P: (*: *, **: *)](*args: *P) -> None: ...
```

## neither half stands on its own

```by
# error: [invalid-paramspec] "`**kwargs: **P` must be accompanied by `*args: *P`"
def b[P: (*: *, **: *)](**kwargs: **P) -> None: ...
```

## keyword-only parameters between the two halves

keyword-only parameters may sit between the two halves, which adds them to what the pack holds, as
the parameters written after the pack of a callable type are

```by
def c[P: (*: *, **: *)](*args: *P, x: int, **kwargs: **P) -> None: ...

reveal_type(c)  # revealed: def c[P: (*: *, **: *)](**P, x: int)
```

PEP 612 has no such parameter list, so a `.py` file reports one

`pep612.py`:

```py
def d[**P](
    *args: P.args,
    # error: [invalid-paramspec] "No parameters may appear between `*args: P.args` and `**kwargs: P.kwargs`"
    x: int,
    **kwargs: P.kwargs,
) -> None: ...
```

## a keyword-variadic pack has no positional half

```by
def f[**Kwargs](
    # error: [invalid-type-form] "Keyword-variadic pack `Kwargs` has no positional parameters to unpack"
    *args: *Kwargs,
    **kwargs: **Kwargs,
) -> None: ...
```

## an unpacked pack is only the whole annotation

```by
def f[Parameters: (*: *, **: *)](
    # error: [invalid-type-form] "Bare ParamSpec `Parameters` is not valid in this context in a parameter annotation"
    *args: list[*Parameters],
) -> None: ...
```
