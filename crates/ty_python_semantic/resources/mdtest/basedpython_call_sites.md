# basedpython: call sites

A `context` parameter of type `CallSite` is filled at every call with the site of that call, rather
than from a `context` declaration in scope.

## a call is given its own site

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

reveal_type(state(0))  # revealed: CallSite
```

## no declaration in scope takes part

A `CallSite` parameter is filled whatever the scope declares, so nothing in scope can leave it
missing or make it ambiguous.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

context a: object = 1
context b: object = 2

state(0)  # ok
```

## an explicit argument wins

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

saved = state(0)
state(1, site=saved)  # ok
state(2, saved)  # ok
```

## a call inside a function with a `CallSite` parameter of its own

Inside such a function the site a call passes on is the child of the function's own site for that
call. That is so in a function or lambda nested inside it too.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def pair(context site: CallSite) -> tuple[CallSite, CallSite]:
    return (state(0), state(1))

def deferred(context site: CallSite) -> () -> CallSite:
    return lambda: state(0)

reveal_type(pair())  # revealed: (CallSite, CallSite)
reveal_type(deferred()())  # revealed: CallSite
```

## the parent is decided by how the functions nest

The site a call passes on is the child of the site of the lexically nearest function that declares a
`CallSite` parameter, whatever the parameter's name means where the call is written. A scope between
that binds the name, or names it `global` or `nonlocal`, leaves the parent as it is. A call of a
function that returns the site its inner call was given lets us check which site that is: its parent
is named after the binding of the outer call.

### a nested scope that binds the name

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

var site = state(0)

def rebinds(context site: CallSite) -> CallSite:
    def inner() -> CallSite:
        let site = 1
        return state(1)
    return inner()

def names_the_global(context site: CallSite) -> CallSite:
    def inner() -> CallSite:
        global site
        return state(2)
    return inner()

def rebinds_the_parameter(context site: CallSite) -> CallSite:
    def inner() -> CallSite:
        nonlocal site
        site = state(3)
        return state(4)
    return inner()

let a = rebinds()
let b = names_the_global()
let c = rebinds_the_parameter()
assert a.parent!.name == "a"
assert b.parent!.name == "b"
assert c.parent!.name == "c"
```

### the function binds the name again

A function that binds the parameter's name again, in a block, in a loop or by deleting it, passes on
the child of the site it was called with all the same.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

let other = state(0)

def in_a_block(context site: CallSite) -> CallSite:
    if True:
        let site = 3
        assert site == 3
    return state(1)

def after_a_loop(context site: CallSite) -> CallSite:
    for site in [other]:
        pass
    return state(2)

def after_del(context site: CallSite) -> CallSite:
    del site
    return state(3)

let a = in_a_block()
let b = after_a_loop()
let c = after_del()
assert a.parent!.name == "a"
assert b.parent!.name == "b"
assert c.parent!.name == "c"
```

### a comprehension

A comprehension is no function, so a call in one is given the child of the function's site as a call
in a loop is, whatever the comprehension binds.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def collect(sites: list[CallSite], context site: CallSite) -> list[CallSite]:
    let out = [state(0) for site in sites]
    for site in sites:
        out.append(state(1))
    return out

let base = state(9)
let collected = collect([base])
assert [found.parent!.name for found in collected] == ["collected", "collected"]
```

### a default of a nested function

A default is written outside the function it belongs to, so a call in one is given the child of the
site of the function around that one, whatever the function names its own parameters.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def outer(context site: CallSite) -> CallSite:
    def inner(made: CallSite = state(0), site: int = 5) -> CallSite:
        return made
    return inner()

def outer_with_site(context site: CallSite) -> CallSite:
    def inner(made: CallSite = state(0), context site: CallSite) -> CallSite:
        return made
    return inner()

let a = outer()
let b = outer_with_site()
assert a.parent!.name == "a"
assert b.parent!.name == "b"
```

### a receiver with a member of the name

A trailing block whose receiver has a member of the parameter's name reads the member by that name,
and its calls are still given children of the function's site.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

class Builder:
    site: int = 0

    def add(self, made: CallSite) -> CallSite:
        return made

def make(fn: Builder.() -> None):
    fn(Builder())

def outer(context site: CallSite) -> CallSite?:
    var made: CallSite? = None
    make:
        assert site == 0
        made = add(state(0))
    return made

let built = outer()
assert built!.parent!.name == "built"
```

## two `CallSite` parameters of one function

A call written in a function with two `CallSite` parameters has no one site to be the child of.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def both(context a: CallSite, context b: CallSite) -> CallSite:
    return state(0)  # error: [ambiguous-context-argument]
```

## methods

A method's `CallSite` parameter is filled through an instance, the class and a static method alike,
and a call in a method that declares one is given its child.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

class Form:
    def bound(self, context site: CallSite) -> CallSite:
        return state(0)

    @classmethod
    def made(cls, context site: CallSite) -> CallSite:
        return state(1)

    @staticmethod
    def helper(context site: CallSite) -> CallSite:
        return state(2)

let a = Form().bound()
let b = Form.made()
let c = Form.helper()
assert a.parent!.name == "a"
assert b.parent!.name == "b"
assert c.parent!.name == "c"
```

## a private parameter of a method

Python mangles a private parameter name in a method of a class, and the call passes the site by the
mangled name, from outside the class and from inside it.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

class Mangled:
    def tracked(self, context __site: CallSite) -> CallSite:
        return state(0)

    def again(self) -> CallSite:
        return self.tracked()

let d = Mangled().tracked()
let e = Mangled().again()
assert d.parent!.name == "d"
assert e.parent!.name === None
```

## a `_` parameter its function repeats

A function with two `_` parameters binds only one of them to the name, so a `CallSite` parameter
written `_` there gives the calls in the function no site to take a child of.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def both(context _: CallSite, context _: CallSite) -> CallSite:
    return state(0)  # error: [missing-context-argument]
```

## the parameter's type

A parameter is filled with a site when its type is `CallSite`, however it is spelled. A narrower
type is not: the call's site is a `CallSite` and nothing narrower, so a `NewType` of it is filled
from the declarations in scope like any other `context` parameter.

```by
from typing import NewType

def state(initial: int, context site: CallSite) -> CallSite:
    return site

type Site = CallSite

def aliased(context site: Site) -> CallSite:
    return state(0)  # ok, the parameter's child

Tagged = NewType("Tagged", CallSite)

def tagged(context site: Tagged) -> Tagged:
    return site

tagged()  # error: [missing-context-argument]
reveal_type(aliased())  # revealed: CallSite
```

## a wider parameter type

A parameter of a wider type is not filled with a site, and a function's own `CallSite` parameter is
not a value its calls pass on, so `extra` takes its default here:

```by
def log(message: str, context extra: object = None) -> None: ...

def maybe(context site: CallSite | None = None) -> CallSite | None:
    return site

def render(context site: CallSite) -> None:
    log("rendering")  # ok, `extra` takes its default
    reveal_type(maybe())  # revealed: CallSite | None
```

## a call through a callable type that declares the parameter

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def run(f: (int, context site: CallSite) -> CallSite) -> CallSite:
    return f(0)  # ok, the site of `f(0)`

run(state)
```

A `.py` caller of a value of such a type passes the site itself, as it does to a function.

`sites.by`:

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

let through: (int, context site: CallSite) -> CallSite = state
```

`main.py`:

```py
from sites import through

through(0)  # error: [missing-argument]
```

## a callable type without the parameter loses the site

A function whose call needs a site is not assignable to a callable type whose calls cannot supply
one.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

kept: (int, context site: CallSite) -> CallSite = state  # ok
lost: (int) -> CallSite = state  # error: [invalid-assignment]
```

## a decorator that adds the parameter

A parameter written after a parameter pack is added to the decorated function's parameters, and
filled at every call of it.

```by
def tracked[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P, context site: CallSite) -> R:
    def inner(*args: *P, context site: CallSite, **kwargs: **P) -> R:
        return fn(*args, **kwargs)
    return inner

@tracked
def render(x: int) -> int:
    return x

reveal_type(render(1))  # revealed: int
```

A decorator typed with a parameter pack keeps the parameter.

```by
def keep[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P) -> R:
    return fn

@keep
def tracked(x: int, context site: CallSite) -> CallSite:
    return site

let made = tracked(1)
assert made.name == "made"
```

## a trailing block never fills a `CallSite` parameter

A block binds the last parameter that isn't `context`.

```by
def each(fn: () -> None, context site: CallSite) -> None:
    fn()

each:
    pass

each():
    pass
```

## a `CallSite` is not declarable as a `context` value

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def replay(saved: CallSite) -> None:
    context let s: CallSite = saved  # error: [invalid-context-declaration]
    context t = saved  # error: [invalid-context-declaration]
```

A `context` declaration of a wider type is a candidate for other parameters as before, and still
fills no `CallSite` parameter. The declared type decides, so a declaration of an alias of `CallSite`
is reported too.

```by
def show(context value: object) -> object:
    return value

def keep(saved: CallSite) -> object:
    context let kept: object = saved
    return show()

type Site = CallSite

def aliased(saved: CallSite) -> None:
    context let s: Site = saved  # error: [invalid-context-declaration]
```

## a site a block is given is no ambient value

A site is never the value of another `context` parameter, and that is so of the `it` a trailing
block is given too.

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site

def show(context value: object) -> object:
    return value

def with_site(fn: (CallSite) -> None):
    fn(state(0))

def outer(context site: CallSite):
    with_site():
        show()  # error: [missing-context-argument]
```

## overloads

The overloads of a callee agree on a `CallSite` parameter when each fills it with the call's site.

```by
from typing import overload

@overload
def tag(x: int, *, context site: CallSite) -> int: ...
@overload
def tag(x: str, *, context site: CallSite) -> str: ...
def tag(x: int | str, *, context site: CallSite) -> int | str:
    return x

reveal_type(tag(1))  # revealed: int
```

They don't agree when one fills the parameter with the call's site and another from a declaration in
scope, and the call is reported with what each overload would have done.

```by
from typing import overload

@overload
def mark(x: int, *, context site: CallSite) -> int: ...
@overload
def mark(x: str, *, context site: str) -> str: ...
def mark(x: int | str, *, context site: CallSite | str) -> int | str:
    return x

context label = "x"
mark(1)  # snapshot
```

```snapshot
error[no-matching-overload]: No overload of function `mark` matches arguments
  --> src/mdtest_snippet.by:21:1
   |
21 | mark(1)  # snapshot
   | ^^^^^^^
info: `site` is a `context` parameter, and an overload set is given one implicitly only where every overload would be given the same argument
info: overload 1 would take the call's site for `site`; overload 2 would take `label`
info: Pass `site` explicitly
info: First overload defined here
  --> src/mdtest_snippet.by:13:1
   |
13 | / @overload
14 | | def mark(x: int, *, context site: CallSite) -> int: ...
   | |_______________________________________________________^ First overload defined here
info: Possible overloads for function `mark`:
info:   (x: int, *, context site: CallSite) -> int
info:   (x: str, *, context site: str) -> str
info: Overload implementation defined here
  --> src/mdtest_snippet.by:17:5
   |
17 | def mark(x: int | str, *, context site: CallSite | str) -> int | str:
   |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
```

## a call written in a python file passes the site itself

Nothing transpiles a python file, so nothing writes a site into its calls.

`sites.by`:

```by
def state(initial: int, context site: CallSite) -> CallSite:
    return site
```

`main.py`:

```py
from sites import state

state(0)  # error: [missing-argument]
```

## a constructor call does not fill one

```by
class Box:
    def __init__(self, context site: CallSite) -> None: ...

Box()  # error: [missing-argument]
```

## a decoration cannot fill one

```by
def deco(fn: () -> None, context site: CallSite) -> () -> None:
    return fn

# error: [missing-argument]
# error: [missing-context-argument]
@deco
def g() -> None: ...
```

## `CallSite` in a value position

`CallSite.here()` builds the site of the python call it is called from, for python code that has no
site handed to it.

```by
reveal_type(CallSite.here())  # revealed: CallSite
```
