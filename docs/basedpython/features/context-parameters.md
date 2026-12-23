# context parameters

a `context` parameter is filled at each call from the `context` declarations in
scope, so a value such as a config, a logger or a connection does not have to be
passed at every call:

```by
def f(a: int, context b: str): ...

f(1)                # error: no context value found for parameter `b`
context s1 = "asdf"
f(2)                # ok, `s1` is passed
context s2 = "fdsa"
f(3)                # error: `s1` and `s2` both match
```

## surface syntax

`context` before a parameter's name makes it a `context` parameter:

```by
def render(template: str, context theme: Theme, context log: Logger): ...
```

`context` before an assignment declares a value that can fill one. the annotation
is optional:

```by
context theme = Theme("dark")
context log: Logger = make_logger()
```

it can be combined with the other [declaration modifiers](modifiers.md), in either
order:

```by
context let theme: Theme = Theme("dark")
private context var attempts = 0
```

it cannot be used on a `def` or a `class`

## resolution

a declaration fills a parameter when its type is assignable to the parameter's type.
names are not compared. the rules are:

- the innermost scope with a matching declaration is used, so a declaration in the
    calling function takes precedence over a module-level one
- two matching declarations in that scope are an error, and the argument has to be
    passed explicitly
- in the scope containing the call, only declarations before the call count. in an
    enclosing scope, declarations anywhere count
- a declaration whose name is shadowed by a scope nearer the call is not used
- an explicit argument is always used when there is one

a parameter of type [`CallSite`](call-sites.md) is filled with the position of the
call, and never from a declaration

a function's own `context` parameters count as declarations in its body:

```by
def f(context b: str) -> str:
    return b

def g(x: int, context b: str) -> str:
    return f()  # ok, `g`'s own `b` is passed
```

## trailing lambda blocks

in the body of a [trailing lambda](trailing-lambdas.md) block, the implicit `it`, and
the `self` of an [implicit receiver](implicit-receivers.md), also fill `context`
parameters:

```by
def log(message: str, context level: int): ...
def at(level: int, fn: (int) -> None): ...

at(2):
    log("started")  # ok, the block's `it` is passed as `level`
```

only the `it` and `self` of the innermost block count. when both match, the call is
ambiguous

an `it` whose type is unknown, as when the callee's parameter has no annotation, does
not fill anything

## parameter placement

these are syntax errors:

- a positional parameter, or `*args`, after a `context` parameter. a keyword-only
    parameter after `*` may follow one
- a positional-only `context` parameter
- a `context` `*args` or `**kwargs`
- a parameter pack after a `context` parameter in a callable type
- `context` in an anonymous named tuple, such as `(context a: int, b: str)`

a [trailing block](trailing-lambdas.md#binding) binds the last parameter that
isn't `context`, so `context` parameters can come after the callback

## callable types

a [callable type](callable.md) can declare a `context` parameter, and a call through
the type fills it:

```by
def serve(handler: (int, context level: str) -> None):
    context level = "info"
    handler(1)          # ok, `level` is passed
```

a function with a required `context` parameter is only assignable to a callable type
that declares the parameter:

```by
def log(message: str, context level: str): ...

kept: (str, context level: str) -> None = log  # ok
lost: (str) -> None = log  # error: nothing could pass `level`
```

a [parameter specification](generics.md#parameter-specifications) keeps a function's
`context` parameters, so calls of a function decorated with a `(**P) -> R` decorator
are still filled. a `context` parameter written after the pack is added to the
parameters in the pack:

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
data = fetch("https://example.com")  # `trace` is passed
```

## lowering

the transpiled python has no `context` keyword, and each call passes the argument by
keyword:

```by
def f(a: int, context b: str): ...

context s1 = "asdf"
f(2)
```

transpiles to:

```python
def f(a: int, b: str): ...

s1 = "asdf"
f(2, b=s1)
```

python code that calls the function passes the argument itself. reverse transpiling keeps
the explicit arguments, and does not restore `context`

## diagnostics

- `missing-context-argument`: nothing in scope matches a `context` parameter, or the call
    is a decoration, which cannot fill one
- `ambiguous-context-argument`: several declarations in the same scope match
- `invalid-context-declaration`: a [`CallSite`](call-sites.md) was declared as a `context`
    value

## limitations

- these calls do not fill `context` parameters, so pass the argument explicitly:
    constructor calls, calls of an object with `__call__`, calls of a union of functions,
    operators, and calls that unpack arguments with `*` or `**`

- a call of an overloaded function is filled only when every overload has the parameter,
    keyword-only and with the same name, and the same declaration matches it in each

- a decoration, `@deco`, does not fill a `context` parameter, and is an error even when the
    parameter has a default. call the decorator instead:

    ```by
    def deco(fn: (...) -> object, context b: str = "default") -> object: ...

    context t: str = "hello"

    @deco               # error: `b` cannot be filled at a decoration
    def g(): ...

    def h(): ...

    decorated = deco(h)  # ok, `t` is passed
    ```

- the type of a declaration is the one it has where it is declared, even if the variable is
    assigned a value of another type before the call

- a declaration inside an `if` counts, whether or not the branch runs

- parameters named `_`, in a function with more than one of them, are neither filled nor
    used to fill others. give the parameter its own name

- a `context` parameter added to a pack, `(**P, context trace: Trace) -> R`, transpiles to
    python that runs, but that PEP 612 does not allow, so a python type checker reports it

## inlay hints

an editor shows the arguments that a call fills. each one links to the declaration it comes
from:

```by
def f(context a: int) -> None: ...
def g(x: str, context a: int) -> None: ...

context b = 1

f(⟨a=b⟩)
g("y"⟨, a=b⟩)
```

a [`CallSite`](call-sites.md) argument is shown as the position of the call,
`site=app.by:4:13`. inside a function with its own site it is shown as that site's child,
`site=pair's site.at(app.by:8:12)`
