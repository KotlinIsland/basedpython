# basedpython: trailing lambda blocks

A statement-level expression followed by `:` and an indented suite calls that expression with the
suite as its last argument. The suite becomes a function taking the single implicit parameter `it`,
passed by keyword to the callee's last declared parameter (so earlier defaulted parameters keep
their defaults), or appended positionally when the callee's signature is not inspectable.

## the block is the call's last argument, `it` is context-typed

`it` takes the sole positional parameter type of the callable the callee's last parameter is
declared as.

```by
def f(x: int, a: (int) -> None):
    a(x)

f(2):
    reveal_type(it)  # revealed: int
```

## the callback must return `None`

A trailing-lambda block lowers to a function returning `None` (in a `once` block a `return` targets
the enclosing function, not the block), so a callback declared to return anything else cannot be
satisfied. Non-`None` return types are not yet supported.

```by
def f(a: (int) -> str):
    print(a(1))

f:  # error: [trailing-lambda-return-type] "a trailing-lambda callback must return `None`, not `str` (other return types are not yet supported)"
    print(it)
```

A return type that merely accepts `None` — `None` itself, `int | None`, `object` — is fine.

```by
def g(a: (int) -> None):
    a(1)

g:
    print(it)
```

## the callback may not take more than the block binds

A block binds one argument, as `it`. A callback that takes more would be called with arguments the
block has no parameter for, and that the body cannot name.

```by
def f(a: (int, str) -> None):
    a(1, "two")

f:  # error: [trailing-lambda-parameters] "a trailing-lambda block binds one argument, but this callback takes 2"
    print(it)
```

A keyword-only parameter counts too — the block declares no name for it either.

```by
def g(a: (int, *, flag: bool) -> None):
    a(1, flag=True)

g:  # error: [trailing-lambda-parameters] "a trailing-lambda block binds one argument, but this callback takes 2"
    print(it)
```

A variadic parameter stands for any number of arguments, so a block can never fill it.

```by
def h(a: (*: int) -> None):
    a(1)

h:  # error: [trailing-lambda-parameters] "a trailing-lambda block binds one argument, so it cannot fill a callback with a variadic parameter"
    print(it)
```

The gradual form is the deliberately unchecked one, and is left alone.

```by
def gradual(a: Callable[dynamic, None]):
    a(1)

gradual:
    print(it)
```

A callback nothing is known about takes any block:

```by
def unknown(a: (...) -> None): ...

unknown:
    print("a block")
```

The receiver of an [implicit receiver](basedpython_implicit_receiver.md) callback is bound by the
block itself, so it does not count against the one argument `it` binds.

```by
def against(a: str.(int) -> None):
    a("a", 1)

against:
    reveal_type(self)  # revealed: str
    reveal_type(it)  # revealed: int
```

## a callback that passes nothing never fills `it`

A callback taking no argument is invoked as `a()`. The block still has its `it` parameter — the
lambda the lowering writes always declares one — but nothing ever fills it, so reading it reads the
`None` default rather than a value the call sent.

```by
def f(a: () -> None):
    a()

f:
    # error: [trailing-lambda-parameters] "this block's callback passes no argument, so `it` is never given a value"
    print(it)
```

## an outer `it` is shadowed either way

The block's parameter is what `it` means inside the block, whatever the callback passes, exactly as
it is at runtime — so a name outside is never what the body reads.

```by
it = 5

def f(a: () -> None):
    a()

f:
    # error: [trailing-lambda-parameters] "this block's callback passes no argument, so `it` is never given a value"
    reveal_type(it)  # revealed: Unknown
```

## a block that never reads `it` is fine

```by
def f(a: () -> None):
    a()

f:
    print("hi")
```

## a block may bind `it` itself

A body that writes the name first is reading its own local, not the parameter the call never filled.

```by
def f(a: () -> None):
    a()

f:
    it = 1
    reveal_type(it)  # revealed: 1
```

## an imported callee is read the same way

The semantic index binds the block's `it` before anything resolves across modules, so it cannot
decide this itself — the callee's type does, and an import is no exception.

`callees.by`:

```by
def nothing(fn: () -> None) -> None:
    fn()

def one(fn: (int) -> None) -> None:
    fn(1)
```

```by
from callees import nothing, one

nothing:
    # error: [trailing-lambda-parameters] "this block's callback passes no argument, so `it` is never given a value"
    print(it)

one:
    reveal_type(it)  # revealed: int
```

## a receiver callback with no argument of its own

The receiver is bound implicitly, so `it` is the argument *after* it — which this callback does not
have.

```by
def against(fn: str.() -> None):
    "a".fn()

against:
    print(upper())

against:
    # error: [trailing-lambda-parameters] "this block's callback passes no argument, so `it` is never given a value"
    print(upper(), it)
```

## a callback whose shape cannot be read still declares `it`

The block is filled by whatever the callee passes, so a callback this cannot see through — one whose
parameters are unchecked, an imported callee, a `Callable[...]` spelling — keeps `it`, untyped.

```by
def f(a: Callable[dynamic, None]):
    a(1)

f:
    reveal_type(it)  # revealed: Unknown
```

## earlier defaulted parameters keep their defaults

A required parameter may follow a defaulted one in a `def` — the trailing block binds the last
parameter by keyword, so `x` keeps its default.

```by
def f(x: int = 1, a: (int) -> None):
    a(x)

f:
    print(it)

f(2):
    print(it)
```

## earlier required parameters still need arguments

```by
def g(x: int, a: (int) -> None):
    a(x)

g:  # error: [missing-argument]
    print(it)
```

## a non-callable target is an error

```by
x = 5

x:  # error: [not-callable]
    print(it)
```

## the trailing block counts toward the callee's arity

When the call already supplies every parameter, the appended block overfills the last parameter.

```by
def f(x: int, a: (int) -> None):
    a(x)

# error: [parameter-already-assigned]
f(1, lambda (n: int) -> None: print(n)):
    print(it)
```

## unknown callees degrade gracefully

The block is appended positionally and `it` is untyped.

```by
# error: [import-not-found]
from nowhere import f

f(2):
    reveal_type(it)  # revealed: Unknown
```

## method callees

```by
class Runner:
    def run(self, a: (int) -> None):
        a(1)

Runner().run:
    reveal_type(it)  # revealed: int
```

## an overloaded callee types `it` from the overload the call selects

The written arguments select the overload, and `it` is what that overload hands its callback.

```by
from typing import Literal, overload

class Page:
    @overload
    def on(self, event: Literal["dialog"], f: (int) -> None) -> None: ...
    @overload
    def on(self, event: Literal["close"], f: (str) -> None) -> None: ...
    def on(self, event: str, f: (...) -> None) -> None: ...

def _(page: Page):
    page.on("dialog"):
        reveal_type(it)  # revealed: int

    page.on("close"):
        reveal_type(it)  # revealed: str
```

## a generic overload is solved by the block's call

```by
from typing import overload

@overload
def each[T](items: list[T], f: (T) -> None) -> None: ...
@overload
def each(items: int, f: (bytes) -> None) -> None: ...
def each(items: object, f: (...) -> None) -> None: ...

def _(names: list[str]):
    each(names):
        reveal_type(it)  # revealed: str

    each(1):
        reveal_type(it)  # revealed: bytes
```

## a generic callee returns its own type variable

```by
def tapped[T](x: T, f: (T) -> None) -> T:
    f(x)
    return x

extension str:
    def tapped[T](self, x: T, f: (T) -> None) -> T:
        f(x)
        return x

seen: list[object] = []
number = tapped(2):
    seen.append(it)
text = "a".tapped("b"):
    seen.append(it)
reveal_type(number)  # revealed: 2
reveal_type(text)  # revealed: "b"
assert (number, text, seen) == (2, "b", [2, "b"])
```

## an extension method with a default ahead of the callback

```by
extension str:
    def each(self, times: int = 1, f: (str) -> None):
        f(self * times)

seen: list[str] = []
"ab".each:
    seen.append(it)
"ab".each(2):
    seen.append(it)
assert seen == ["ab", "abab"]
```

## a generator expression beside the block

```by
from collections.abc import Iterable

def total(xs: Iterable[int], f: (int) -> None):
    f(sum(xs))

seen: list[int] = []
total(x * 2 for x in [1, 2]):
    seen.append(it)
assert seen == [6]
```

## an argument is read against the parameter of each overload

A list or dict display takes the type its parameter asks for, as it does without a block, so the
block is typed from the overload the call runs.

```by
from typing import TypedDict, overload

class Movie(TypedDict):
    year: int

@overload
def f(xs: list[object], g: (int) -> None) -> int: ...
@overload
def f(xs: Movie, g: (bytes) -> None) -> bytes: ...
@overload
def f(xs: object, g: (str) -> None) -> str: ...
def f(xs: object, g: (...) -> None) -> object: ...

reveal_type(f([1, 2], print))  # revealed: int

f([1, 2]):
    reveal_type(it)  # revealed: int

reveal_type(f({"year": 1}, print))  # revealed: bytes

f({"year": 1}):
    reveal_type(it)  # revealed: bytes

f({"year": "a"}):
    reveal_type(it)  # revealed: str
```

## overloads the block's call doesn't tell apart

The block fits the callback of each overload, so it doesn't select one. As in any call, the first
overload that matches is the one called.

```by
from typing import overload

@overload
def run(f: (int) -> None) -> None: ...
@overload
def run(f: (str) -> None) -> None: ...
def run(f: (...) -> None) -> None: ...

run:
    reveal_type(it)  # revealed: int
```

## a gradual argument leaves the block's overload open

`it` has a type only when each overload the call may be agrees on it.

```by
from typing import Any, Literal, overload

@overload
def on(event: Literal["a"], f: (int) -> None) -> None: ...
@overload
def on(event: Literal["b"], f: (str) -> None) -> None: ...
def on(event: str, f: (...) -> None) -> None: ...

@overload
def same(event: Literal["a"], f: (int) -> None) -> None: ...
@overload
def same(event: Literal["b"], f: (int) -> None) -> None: ...
def same(event: str, f: (...) -> None) -> None: ...

def _(event: Any, either: Literal["a", "b"]):
    on(event):
        reveal_type(it)  # revealed: Unknown

    on(either):
        reveal_type(it)  # revealed: Unknown

    same(event):
        reveal_type(it)  # revealed: int

    same(either):
        reveal_type(it)  # revealed: int
```

An argument each overload takes as the same type tells them apart no better when it is gradual, so
the others still select the overload:

```by
from typing import Any, Literal, overload

@overload
def tagged(event: Literal["a"], tag: object, f: (int) -> None) -> None: ...
@overload
def tagged(event: str, tag: object, f: (str) -> None) -> None: ...
def tagged(event: str, tag: object, f: (...) -> None) -> None: ...

def _(tag: Any):
    tagged("a", tag):
        reveal_type(it)  # revealed: int
```

## an overload's callback may declare a receiver

```by
from typing import Literal, overload

class Tag:
    name: str = "div"

@overload
def build(kind: Literal["tag"], f: Tag.() -> None) -> None: ...
@overload
def build(kind: Literal["text"], f: (str) -> None) -> None: ...
def build(kind: str, f: (...) -> None) -> None: ...

build("tag"):
    reveal_type(name)  # revealed: str

build("text"):
    reveal_type(it)  # revealed: str
```

## callable-typed values

A value of callable type can take a trailing block too; its last parameter's callable type gives
`it` its type.

```by
def call_with(consumer: ((int) -> None) -> None):
    consumer:
        reveal_type(it)  # revealed: int
```

## nested blocks

Each block's `it` is the innermost one.

```by
def f(a: (int) -> None):
    a(1)

f:
    print(it)
    f:
        reveal_type(it)  # revealed: int
```

## a `once` block assignment writes through to the enclosing scope

A `once` block runs exactly once, inline at its call site, so assigning to a name bound in an
enclosing scope updates that binding definitely — `reveal_type` after the block reflects the block's
value (the lowering inserts the matching `nonlocal` / `global`).

```by
from typing_extensions import reveal_type

def run(once fn: () -> None):
    fn()

def main():
    a: int = 1
    run:
        a = 2
    reveal_type(a)  # revealed: 2
```

## a non-`once` block's write unions with the prior value

A non-`once` block may run any number of times, including zero, so even an unconditional write
cannot shadow the prior value — the two union.

```by
from typing_extensions import reveal_type

def run(fn: () -> None):
    fn()

def main():
    a: int = 1
    run:
        a = 2
    reveal_type(a)  # revealed: 1 | 2
```

## a keyword-only `once` callback is recognised

The block binds the callee's last declared parameter even when it is keyword-only, so the `once`
marker there is still honoured — the write narrows definitely rather than unioning.

```by
from typing_extensions import reveal_type

def run(items: list[int], *, once fn: (int) -> None):
    fn(items[0])

def main():
    a: int = 1
    run([1]):
        a = 2
    reveal_type(a)  # revealed: 2
```

## a `return` in a keyword-only `once` block is allowed

Because the keyword-only callback is `once`, its block runs exactly once, so a `return` targeting
the enclosing function is permitted — no `trailing-lambda-control-flow`.

```by
def run(items: list[int], *, once fn: (int) -> None):
    fn(items[0])

def find(items: list[int]) -> int:
    run(items):
        return it
    return -1
```

## an imported `once` callee narrows conservatively

The `once`-ness driving write-back narrowing is resolved syntactically while the semantic index is
built, before imports are followed, so an *imported* `once` callee reads as non-`once` here and the
write unions. This is sound (the union is wider); the runtime lowering, which runs after inference,
still honours the marker.

`callee.by`:

```by
def run(once fn: () -> None):
    fn()
```

`main.by`:

```by
from typing_extensions import reveal_type
from callee import run

def main():
    a: int = 1
    run:
        a = 2
    reveal_type(a)  # revealed: 1 | 2
```

## a module-level binding is captured the same way

```by
from typing_extensions import reveal_type

def run(once fn: () -> None):
    fn()

top: int = 1

run:
    top = 2

reveal_type(top)  # revealed: 2
```

## a block that deletes a name it writes may leave it unbound

the block writes the enclosing name, so a `del` of it, or an `except` clause that binds it, which
python deletes at the end of the clause, deletes the enclosing name.

```by
def run(fn: () -> None):
    fn()

cache = 1
run:
    cache = 2
    del cache

# error: [possibly-unresolved-reference]
reveal_type(cache)  # revealed: 1 | 2

after = 1
reveal_type(after)  # revealed: 1

def main():
    error = 1
    run:
        error = 2
        try:
            pass
        except ValueError as error:
            pass
    # error: [possibly-unresolved-reference]
    reveal_type(error)  # revealed: 1 | 2
```

The block's statements are followed in order, so a name it deletes and then binds again is bound
once the block has run, at module level and through a `nonlocal` alike. One it deletes on only some
paths may still be gone.

```by
def cond() -> bool:
    return True

x = 1
run:
    x = 2
    del x
    x = 3

reveal_type(x)  # revealed: 1 | 2 | 3

def each(xs: list[int], fn: (int) -> None):
    for x in xs:
        fn(x)

def total() -> int:
    acc = 0
    each([1, 2]):
        acc = it
        del acc
        acc = it * 2
    return acc  # ok

maybe = 1
run:
    maybe = 2
    if cond():
        del maybe

# error: [possibly-unresolved-reference]
reveal_type(maybe)  # revealed: 1 | 2
```

## a name the block binds only by `except ... as` or deletes only stays its own

The lowering writes back only the names the block assigns, so a name it binds only as the name of an
`except` clause is the block's own, as is one it only deletes, which python reports inside the
block.

```by
def run(fn: () -> None):
    fn()

err = "none"
run:
    try:
        int("x")
    except ValueError as err:
        print(err)

reveal_type(err)  # revealed: "none"

cache = 1
run:
    del cache  # error: [unresolved-reference]

reveal_type(cache)  # revealed: 1
```

## a `once` block's new binding survives the boundary

A `once` block runs exactly once, like a `with` body, so a name it unconditionally binds — one bound
in no enclosing scope — survives as a definite binding afterwards (the lowering makes it a
`nonlocal` / `global` local of the enclosing scope).

```by
from typing_extensions import reveal_type

def run(once fn: () -> None):
    fn()

def main():
    run:
        fresh = 9
    reveal_type(fresh)  # revealed: 9
```

## a non-`once` block's new binding stays a block local

A non-`once` block may not run, so a name it binds is only possibly bound afterwards. That
possibly-unbound survival is not yet modeled, so such a name stays a block local for now.

```by
def run(fn: () -> None):
    fn()

def main():
    run:
        fresh = 9
    print(fresh)  # error: [unresolved-reference]
```

## a conditional `once` block assignment unions with the prior value

The `once` block runs once, but the assignment is conditional — so on the branch that skips it, `a`
keeps its prior value, giving a union rather than a definite narrowing.

```by
from typing_extensions import reveal_type

def run(once fn: () -> None):
    fn()

def cond() -> bool:
    return True

def main():
    a: int = 1
    run:
        if cond():
            a = 2
    reveal_type(a)  # revealed: 1 | 2
```

## a definite assignment on every branch of a `once` block shadows the prior

When a `once` block rebinds the name on every branch (including a final `else`), the prior value
cannot survive, so it is dropped.

```by
from typing_extensions import reveal_type

def run(once fn: () -> None):
    fn()

def cond() -> bool:
    return True

def main():
    a: int = 1
    run:
        if cond():
            a = 2
        else:
            a = 3
    reveal_type(a)  # revealed: 2 | 3
```

## a binding after a `once` block wins

```by
from typing_extensions import reveal_type

def run(once fn: () -> None):
    fn()

def main():
    a: int = 1
    run:
        a = 2
    a = 3
    reveal_type(a)  # revealed: 3
```

## a block assignment completes an enclosing `let`

A `let` declares a name without binding it. A trailing-lambda block runs inline, so an assignment
there fills the declaration in — the value flows out after the block, with no spurious
`Final`-without-value or unresolved-reference.

```by
from typing_extensions import reveal_type

def run(once fn: () -> None):
    fn()

def main():
    let a: int
    run:
        a = 1
    reveal_type(a)  # revealed: 1
```

## a non-`once` block cannot assign an enclosing `let`

A non-`once` block runs an unknown number of times, so binding an enclosing `let` there could assign
it more than once — which its `Final` declaration forbids.

```by
def run(fn: () -> None):
    fn()

def main():
    let a: int
    run:
        # error: [invalid-assignment] "`a` is `Final`, so a non-`once` trailing-lambda block cannot assign it"
        a = 1
```

`final` is caught the same way.

```by
def run(fn: () -> None):
    fn()

def main():
    final b: int
    run:
        b = 2  # error: [invalid-assignment]
```

A nearer, non-`final` binding shadows a farther `let`, so it is the one written — no error.

```by
from typing_extensions import reveal_type

let top: int = 1

def run(fn: () -> None):
    fn()

def main():
    top = 5
    run:
        top = 2
    reveal_type(top)  # revealed: 5 | 2
```

## a non-`once` block bans `return`

A non-`once` block is an ordinary closure — the callee may run it any number of times — so `return`
may not leave it for the enclosing scope.

```by
def each(items: list[int], fn: (int) -> None):
    for i in items:
        fn(i)

def find(items: list[int]) -> int:
    each(items):
        return it  # error: [trailing-lambda-control-flow]
    return -1
```

## a `break` leaving a block is outside its loop

Because the block is its own function scope, a `break` / `continue` that would leave it is already a
`break`-outside-loop error — one inside a loop the block itself owns is fine.

```by
def each(items: list[int], fn: (int) -> None):
    for i in items:
        fn(i)

def outer(rows: list[list[int]]):
    for row in rows:
        each(row):
            break  # error: [invalid-syntax] "`break` outside loop"

def inner(items: list[int]):
    each(items):
        for x in range(3):
            break
```

## a `once` block permits non-local control flow

A `once` block runs exactly once, like a `with` body, so `return` is allowed.

```by
def each(items: list[int], once fn: (int) -> None):
    fn(items[0])

def find(items: list[int]) -> int:
    each(items):
        return it
    return -1
```

## a callable type's `once` callback doesn't make a `once` block

a value of a callable type is opaque to the block analysis: nothing checks that what fills the type
calls a `once` callback exactly once, as a `once` modifier doesn't take part in assignability, so a
block passed to the value is not a `once` block

```by
def find(items: list[int], each: (list[int], once fn: (int) -> None) -> None) -> int:
    each(items):
        # error: [trailing-lambda-control-flow] "`return` is not allowed in a non-`once` trailing-lambda block"
        return it
    return -1
```

## a decorator typed with a parameter pack drops `once`

`once` promises what the function's body does with its callback. a decorator typed `(**P) -> R`
returns a wrapper that takes the same arguments and promises nothing about them, so a block passed
to the function it returns is not a `once` block

```by
def swallow[P: (*: *, **: *), R](fn: (**P) -> R) -> (**P) -> R:
    raise NotImplementedError

@swallow
def first(items: list[int], once fn: (int) -> None):
    fn(items[0])

def search(items: list[int]) -> int:
    first(items):
        # error: [trailing-lambda-control-flow] "`return` is not allowed in a non-`once` trailing-lambda block"
        return it
    return -1
```

## the block binds the last parameter that isn't `context`

a `context` parameter is filled from the call's scope, so a block binds the callback before it, with
or without the parentheses of an argument list

```by
def each(fn: (int) -> None, context level: str):
    fn(len(level))

def run():
    context level = "info"
    each():
        reveal_type(it)  # revealed: int
    each:
        reveal_type(it)  # revealed: int

def run_value(go: (fn: (int) -> None, context level: str) -> None):
    context level = "warn"
    go():
        reveal_type(it)  # revealed: int
    go:
        reveal_type(it)  # revealed: int
```

## a block doesn't fill a `context` callback

the block binds the last parameter before a `context` parameter whatever its type, so a block passed
to a callee whose callback is `context` binds the parameter before it. a function is given to the
callback by passing it by keyword

```by
def mixed(x: int = 0, context body: () -> None):
    body()

def run():
    # error: [invalid-argument-type] "Argument to function `mixed` is incorrect: Expected `int`, found `Callable[Any, Unknown]`"
    # error: [missing-context-argument] "no context value found for parameter `body` of function `mixed`"
    mixed:
        pass

def given():
    def block():
        pass
    mixed(body=block)  # ok
```

## a `once` block that always returns satisfies the enclosing function

Because a `once` block definitely runs, one that always returns makes the enclosing function return
through it — no fallthrough is needed, and there is no false "implicitly returns `None`".

```by
def each(items: list[int], once fn: (int) -> None):
    fn(items[0])

def find(items: list[int]) -> int:
    each(items):
        return it
```

## a non-`once` block does not satisfy the return

A non-`once` block may not run, so it cannot make the enclosing function return — but its `return`
is banned anyway.

```by
def each(items: list[int], fn: (int) -> None):
    fn(items[0])

def find(items: list[int]) -> int:  # error: [invalid-implicit-return]
    each(items):
        return it  # error: [trailing-lambda-control-flow]
```

## the block's parameter has to be callable

A block fills the callee's last parameter, so that parameter has to be able to hold one. Binding it
to a parameter that is not callable drops the body into an ordinary argument, where nothing the
author wrote in the block ever runs.

```by
def br(src: str? = None, extra: dict[str, str]? = None) -> None: ...

# error: [invalid-argument-type] "Expected `dict[str, str] | None`, found `Callable[Any, Unknown]`"
br:
    print("this block has nowhere to go")
```

## a parameter that accepts a callable takes the block

The block's own shape stays gradual: its `it` parameter is typed from the callback, and its return
is checked separately, so neither is re-checked here.

```by
def each(fn: (int) -> None) -> None:
    fn(1)

def anything(fn: object) -> None: ...

each:
    print(it)

anything:
    print("a callable is an object")
```

## a block whose body awaits is a coroutine function

The block is a function of its own, so `await` in it is a statement about the block. The callback it
fills is declared to return an awaitable, and the call the block hangs off is awaited by the caller.

```by
async def query(sql: str) -> int:
    return 1

async def scope(name: str, once block: () -> Awaitable[None]):
    await block()

async def main() -> None:
    await scope("db"):
        await query("select 1")
```

## a callback declared to return `None` cannot hold an async block

```by
def hold(once block: () -> None):
    block()

async def read() -> int:
    return 1

async def main() -> None:
    # error: [trailing-lambda-return-type]
    hold():
        await read()
```

## not valid in `.py` files

The shape parses exactly as it does in upstream python — an annotated assignment missing its
annotation — so `.py` diagnostics are unchanged.

```py
def f(a): ...

f:  # error: [invalid-syntax]
# error: [invalid-syntax] "Unexpected indentation"
# error: [unresolved-reference] "Name `it` used when not defined"
    print(it)
```

## a block can be a statement's value

A block written as an assignment's value binds the call the block stands for, not the callee.

```by
def f(x: int, a: (int) -> None) -> str:
    a(x)
    return "done"

result = f(2):
    reveal_type(it)  # revealed: int

reveal_type(result)  # revealed: str
```

## a bare callee takes its value from the same call

```by
def g(a: (int) -> None) -> int:
    a(1)
    return 2

n = g:
    print(it)

reveal_type(n)  # revealed: int
```

## an annotated assignment takes one too

The declared type is checked against the call's, as for any other value.

```by
def f(a: (int) -> None) -> str:
    a(1)
    return "done"

s: str = f:
    print(it)

reveal_type(s)  # revealed: str

# error: [invalid-assignment] "Object of type `str` is not assignable to `int`"
bad: int = f:
    print(it)
```

## a declaration takes one too

A declaration binds the call's return like any other value. `let` still declares the name `Final`
around the block; `var` does not.

```by
def f(a: (int) -> None) -> str:
    a(1)
    return "done"

let declared = f:
    print(it)

var mutable = f:
    print(it)

reveal_type(declared)  # revealed: str
reveal_type(mutable)  # revealed: str

mutable = "other"

# error: [invalid-assignment] "read-only symbol `declared` cannot be reassigned"
declared = "other"
```

## a `return` takes one too

The returned value is an expression like any other, so a block supplies it. The `def` the block
lowers to is emitted before the `return`, so nothing depends on where in the suite it is written.

```by
def f(a: (int) -> None) -> str:
    a(1)
    return "done"

def build() -> str:
    return f:
        print(it)

reveal_type(build())  # revealed: str
```

The return type is checked against the block's call, not against the block.

```by
def f(a: (int) -> None) -> str:
    a(1)
    return "done"

def build() -> int:
    # error: [invalid-explicit-return]
    return f:
        print(it)
```

## a `return` in a function that writes no return type takes one too

A `def` that leaves its return type out has one recovered from the expressions its body hands back,
and each of those is read on its own. A block is a `def` written where a value goes, so the
expression read there defines a function, which belongs to the scope the `return` is written in.

```by
def f(a: (int) -> None) -> str:
    a(1)
    return "done"

def build():
    return f:
        print(it)

reveal_type(build())  # revealed: str
```

## the call is still checked as a call

```by
def f(x: int, a: (int) -> None) -> str:
    a(x)
    return "done"

# error: [missing-argument] "No argument provided for required parameter `x`"
result = f:
    print(it)
```

## a block's call is solved as any other

The block doesn't change what the written arguments solve. Each alternative of a union argument is
solved by itself, and a type parameter nothing solves has to be written:

```toml
[environment]
python-version = "3.12"
```

```by
def twice[T](t: T, block: () -> None) -> tuple[T, T]:
    print(T)
    block()
    return t, t

def f(x: int | str):
    y = twice(x):
        print("block")
    reveal_type(y)  # revealed: (int, int) | (str, str)

def kind[T](block: () -> None):
    print(T)
    block()

kind[int]():
    print("block")

# error: [unspecialized-reified-generic]
kind():
    print("block")
```

## a block's value cannot bind a chain of targets

The block's value is inferred with the definition its target makes, and only one definition can own
it — so the target is a single name.

```by
def f(a: (int) -> None) -> int:
    a(1)
    return 1

# error: [invalid-syntax] "a trailing lambda block's value binds a single name"
# error: [invalid-syntax] "Expected a statement"
x = y = f:
    # error: [invalid-syntax] "Unexpected indentation"
    # error: [unresolved-reference] "Name `it` used when not defined"
    print(it)
```

## a block's value cannot be unpacked

```by
def f(a: (int) -> None) -> tuple[int, int]:
    a(1)
    return (1, 2)

# error: [invalid-syntax] "a trailing lambda block's value binds a single name"
# error: [invalid-syntax] "Expected a statement"
# error: [not-iterable] "Object of type `def f(a: (int) -> None) -> (int, int)` is not iterable"
p, q = f:
    # error: [invalid-syntax] "Unexpected indentation"
    # error: [unresolved-reference] "Name `it` used when not defined"
    print(it)
```
