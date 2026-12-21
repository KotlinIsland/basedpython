# context parameters

a `context` parameter is filled implicitly at call sites from the `context`
declarations in scope, threading ambient values (a config, a logger, a
connection) through call chains without explicit forwarding

```by
def f(a: int, context b: str): ...

f(1)                # error: no context value found for parameter `b`
context s1 = "asdf"
f(2)                # ok — `s1` is passed implicitly
context s2 = "fdsa"
f(3)                # error: ambiguous — `s1` and `s2` both match
```

## surface syntax

`context` marks a parameter, written ahead of its name:

```by
def render(template: str, context theme: Theme, context log: Logger): ...
```

and declares a value, written ahead of an assignment. the declaration may
carry an annotation; without one the variable is typed by its value:

```by
context theme = Theme("dark")
context log: Logger = make_logger()
```

`context` is a prefix on a declaration rather than a form of its own, so it
composes with the rest of the [declaration modifiers](modifiers.md) in either
order. the other keywords decide what the declaration is — `let` makes it
`Final`, `private` hides it — and `context` only adds the candidacy:

```by
context let theme: Theme = Theme("dark")
private context var attempts = 0
```

it is not a modifier on a `def` or a `class`, which declare no variable for a
call site to read

## resolution

resolution is by **assignability, not by name**: a declaration is a candidate
for a parameter when its type is assignable to the parameter's declared type.
the rules:

- the **innermost scope** with at least one candidate wins; a declaration in
    the calling function shadows a module-level one
- **two candidates in the winning scope** are an error — the call must pass
    the argument explicitly
- in the scope containing the call, only declarations **lexically before**
    the call count. enclosing-scope declarations count regardless of position,
    matching how closed-over names are read late
- a declaration a **nearer scope shadows** is not a candidate. the call site
    passes the resolved name, so a scope in between holding that name would
    have the call read its value instead
- an **explicit argument** (positional or keyword) always wins; no resolution
    happens for a parameter that is matched

a parameter of type [`CallSite`](call-sites.md) is the exception: it is never
filled from a declaration, but with the site of the call, and declaring a
`CallSite` as a `context` value is an `invalid-context-declaration` error

a function's own `context` parameters are declarations in its body scope, so a
requirement propagates through call chains:

```by
def f(context b: str) -> str:
    return b

def g(x: int, context b: str) -> str:
    return f()  # ok — g's own `b` fills it
```

## trailing lambda blocks

a [trailing lambda](trailing-lambdas.md) block binds the value its callback is
called with as `it`, and a block bound to an
[implicit receiver](implicit-receivers.md) spells that receiver `self`. nobody
writes either binding, so both are ambient in the block body the way a `context`
declaration is ambient in its scope — and both fill `context` parameters:

```by
def log(message: str, context level: int): ...
def at(level: int, fn: (int) -> None): ...

at(2):
    log("started")  # ok — the block's `it` fills `level`
```

only the innermost block's implicit names count. every block binds `it`, so a
nested block always shadows the one around it, and reaching past it would name a
value the call never receives. a callback both a receiver and an `it` fit is
ambiguous, like any two candidates in one scope

a block whose callback shape cannot be inspected — an unannotated callee
parameter, or one with no argument for the block to bind — leaves `it` untyped,
and an untyped `it` offers nothing rather than fitting every parameter

## parameter placement

a `context` parameter receives its implicit argument by keyword, so it must
not sit where explicit positional arguments could land on it. positional
parameters after a `context` parameter, positional-only `context` parameters,
`*args` after a `context` parameter, and a `*args` or `**kwargs` that is itself
`context` are parse errors, as is a parameter pack after one in a callable type.
keyword-only `context` parameters (after `*`) are unrestricted

`context` modifies a parameter, so it is a parse error anywhere else, as in an
anonymous named tuple `(context a: int, b: str)`

a [trailing block](trailing-lambdas.md#binding) binds the last parameter that
isn't `context`, so a callee may take its `context` parameters after the
callback. a block never fills a `context` callback, which is passed by keyword

## callable types

a [callable type](callable.md) declares a `context` parameter the way a `def`
does, under the same placement rules, and a call through a value of the type
fills it as a call of a function would:

```by
def serve(handler: (int, context level: str) -> None):
    context level = "info"
    handler(1)          # ok — `level` is passed implicitly
```

a function with a required `context` parameter is assignable to a callable type
that declares the parameter, and not to one that leaves it out, as for any
required keyword parameter the target lacks:

```by
def log(message: str, context level: str): ...

kept: (str, context level: str) -> None = log  # ok
lost: (str) -> None = log  # error: nothing could pass `level`
```

a [parameter specification](generics.md#parameter-specifications) captures a
function's `context` parameters along with the rest of its signature, so a
decorator typed `(**P) -> R` returns a callable whose calls are still filled.
written after the pack, a `context` parameter is added to whatever the pack
holds:

```by
class Trace: ...

def traced[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context trace: Trace) -> R:
    def inner(*args: *P, context trace: Trace, **kwargs: **P) -> R:
        return fn(*args, **kwargs)
    return inner

@traced
def fetch(url: str) -> bytes:
    return url.encode()

context trace = Trace()
data = fetch("https://example.com")  # `trace` is passed implicitly
```

a parameter specification carries a parameter's `context` modifier, and not its
[`local` / `once`](local-lifetimes.md) one

## lowering

the emitted python is ordinary code: prefixes are stripped and every call
site passes its resolved argument explicitly, by keyword

```by
def f(a: int, context b: str): ...

context s1 = "asdf"
f(2)
```

```python
def f(a: int, b: str): ...

s1 = "asdf"
f(2, b=s1)
```

the lowering is intentionally lossy — there is no marker in the output and no
reverse transform. a round-trip degrades context calls to the explicit form,
which is also valid basedpython. python callers of transpiled code simply
pass the argument themselves

## diagnostics

- `missing-context-argument` — a `context` parameter is unmatched and nothing
    in scope fits it, what fits it is a `_` parameter its function repeats, the
    parameter is itself a `_` its function repeats, or the call is a decoration,
    which has no argument list to write the value in
- `ambiguous-context-argument` — several declarations in the winning scope fit
    it
- `invalid-context-declaration` — a `context` declaration of a
    [`CallSite`](call-sites.md), which no call is filled from

## limitations

- resolution happens only at direct call expressions (`f(...)`) whose callee
    is a function, a bound method or a value of a callable type. constructors,
    `__call__` instances, union-typed callees, dunder dispatch, and calls with
    `*` / `**` unpacking all keep the plain missing-argument behaviour — pass
    the argument explicitly there

- an **overloaded** callee is filled only where its overloads agree. which
    overload a call selects is decided by the arguments it is given, so the
    parameter has to mean the same thing in every overload — the same name,
    resolving to the same value, and keyword-only in all of them, so that
    whether the call already supplies it cannot depend on which one is chosen.
    a `decorator def`'s options are keyword-only in both of its overloads, so
    they are filled; anything the overloads disagree on keeps the plain
    missing-argument behaviour

- a **decoration** cannot supply one. `@deco` is a call, but it is the one call
    the source writes no argument list for, so there is nowhere to put the
    implicit argument. a `context` parameter left unfilled there is reported
    rather than quietly taking its default:

    ```by
    def deco(fn: (...) -> object, context b: str = "default") -> object: ...

    context t: str = "hello"

    @deco               # error: `b` cannot be filled at a decoration
    def g(): ...

    g = deco(g)         # ok — `t` is passed implicitly
    ```

    the decorated definition is the decorator's first positional argument, so a
    `context` parameter standing in that slot is filled by it like any other

- candidates are typed at their declaration site: reassigning a context
    variable to a different (assignable) type between declaration and call is
    not tracked

- a declaration inside a conditional branch counts lexically; whether the
    branch executed is not tracked

- a function that repeats `_` as a parameter name cannot supply a `context`
    argument from any of those parameters: python binds only one of them to
    `_`, and which one is not decided yet. give the parameter a name of its own

- a `context` parameter named `_` whose function repeats `_` as a parameter
    name is not filled implicitly either: which of those parameters a keyword
    `_` names is not decided yet. pass the argument positionally, or give the
    parameter a name of its own

- python has no spelling for a `context` parameter added to a parameter
    specification, `(**P, context trace: Trace) -> R`: PEP 612 allows no
    parameter between `*args: P.args` and `**kwargs: P.kwargs`. the lowering
    writes it there all the same, which runs, and which a python type checker
    reports

## inlay hints

a call site shows the arguments it fills implicitly, written where the lowering
writes them — after the explicit arguments, by keyword. each variable navigates
to the declaration that resolved it:

```by
def f(context a: int) -> None: ...
def g(x: str, context a: int) -> None: ...

context b = 1

f(⟨a=b⟩)
g("y"⟨, a=b⟩)
```

a [`CallSite`](call-sites.md) argument is shown as where the call is written,
`site=app.by:4:13`, or inside a function with a site of its own as that site's
child, named by the function, `site=pair's site.at(app.by:8:12)`

a parameter given explicitly is not hinted, and neither is one that failed to
resolve — `missing-context-argument` and `ambiguous-context-argument` already
say so
