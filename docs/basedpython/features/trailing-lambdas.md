# trailing lambda blocks

a call followed by `:` and an indented block passes the block to the function as its last argument. the
block is a function with one parameter, `it`:

```by
def f(x: int = 1, a: (int) -> None):
    a(x)

f:
    print(it)  # prints 1

f(2):
    print(it)  # prints 2
```

transpiles to:

```python
def _trailing_lambda_0(it=None):
    print(it)
f(a=_trailing_lambda_0)
def _trailing_lambda_1(it=None):
    print(it)
f(2, a=_trailing_lambda_1)
```

## the callback

the parameter that receives the block has to be a callable that accepts at most one argument, and that can
return `None`:

- a callback with more than one argument is an error (`trailing-lambda-parameters`), because the block
    only has `it`
- a callback with another return type, such as `(int) -> str`, is an error
    (`trailing-lambda-return-type`)
- reading `it` when the callback has no argument is an error (`trailing-lambda-parameters`). a block that
    assigns to `it` first can use it as a normal variable

```by
def two(a: (int, str) -> None): ...
def none(a: () -> None): ...

two:  # error: this callback takes 2 arguments
    print("hi")

none:
    print(it)  # error: `it` is never given a value

none:
    print("hi")  # ok
```

the type of `it` comes from the callback. for `dynamic` or `(...) -> None` it is not known

for an overloaded function or method, the other arguments of the call decide which overload `it` comes from:

```by
from typing import overload

@overload
def on(event: "close", f: (int) -> None): ...
@overload
def on(event: "error", f: (str) -> None): ...
def on(event: str, f: (...) -> None): ...

on("error"):
    reveal_type(it)  # str
```

if an argument has type `Any`, more than one overload can match. `it` then has a type only if all of them
give it the same one

## implicit receivers

when the callback has an [implicit receiver](implicit-receivers.md), as in `str.(int) -> None`, the
members of the receiver can be used directly in the block. the receiver is `self`, and `it` is the
argument after it:

```by
def against(fn: str.(int) -> None):
    fn("asdf", 1)

against:
    print(upper(), it, self)  # ASDF 1 asdf
```

these members take [priority](implicit-receivers.md#priority) over names outside the block

## using the result

a block can be used in an assignment or a `return`. the value is the result of the call:

```by
def f(x: int, a: (int) -> None) -> str:
    a(x)
    return "done"

result = f(2):
    print(it)

reveal_type(result)  # str

def page() -> str:
    return f(2):
        print(it)
```

the assignment has to be to a single name. it can have an annotation (`result: str = f(2):`) or be
declared with `let` or `var`

a block cannot be used inside an argument list or any other brackets

## binding

the block is passed to the last parameter of the function that is not a
[`context`](context-parameters.md) parameter. it is passed by name, so the parameters before it can use
their defaults. for a `*args` parameter, or a function whose signature is not known, it is passed as the
last positional argument

the call is checked with the block as an argument:

```by
def g(x: int, a: (int) -> None):
    a(x)

g:  # error: no argument provided for `x`
    print(it)

def br(extra: dict[str, str]? = None): ...

br:  # error: expected `dict[str, str] | None`
    print("hi")
```

to pass a function to a `context` parameter, pass it by name in the usual way

### a required parameter after a default

in basedpython a required parameter can come after one with a default, as in `f` above, so that a callback
can be the last parameter. python does not allow this, so the function checks for the argument itself:

```python
def f(x: int = 1, a: Callable[[int], None] = _MISSING):
    if a is _MISSING:
        raise TypeError("f() missing required argument: 'a'")
    a(x)
```

see [mutable defaults](mutable-defaults.md#what-inspectsignature-shows) for what `inspect.signature` shows.
a `lambda` cannot do this

## enclosing scope

assigning to a variable of the enclosing scope changes that variable. no `nonlocal` or `global` is needed:

```by
n: int = 1
f:
    n = 2
print(n)  # 2
```

transpiles to:

```python
n: int = 1
def _trailing_lambda_0(it=None):
    global n
    n = 2
f(a=_trailing_lambda_0)
print(n)
```

- a name that is not defined outside the block is local to the block. so is one that is only bound by an
    `import`, a `def`, an `except` clause or a `match` case. use `let` to declare a local variable with the
    name of an outer one
- in a block with a receiver, assigning to the name of a member of the receiver sets the member
- a block that assigns to an outer variable cannot read it before the assignment. `n += 1` is an error
    (`unresolved-reference`)

the callback may not be called, so after the block a variable has either its old type or its new one:

```by
def g(a: () -> None):
    a()

def main():
    a: int = 1
    g:
        a = 2
    reveal_type(a)  # 1 | 2
```

## once blocks

when the callback is a [`once`](local-lifetimes.md#once-callbacks) parameter, the block runs exactly once,
like the body of a `with` statement:

```by
def f(once fn: () -> None):
    fn()

def main() -> int:
    a: int = 1
    f:
        a = 2
        b = 3
    reveal_type(a)  # 2
    print(b)        # 3
    f:
        return a    # returns from `main`
```

- an assignment replaces the type of an outer variable
- a new variable can be used after the block
- `return` returns from the enclosing function. in a block that is not `once` it is an error
    (`trailing-lambda-control-flow`)
- a `let` or `final` variable can be assigned. in a block that is not `once` it is an error
    (`invalid-assignment`)

the rest of the called function runs before the `return` takes effect. if the function never calls the
block, the `return` does not happen

`break` and `continue` cannot leave a block

a function imported from another file is treated as if its callback was not `once`, except that `return` is
allowed

## async blocks

a block that contains `await` is an `async` function, so the callback has to return an awaitable:

```by
async def scope(name: str, once block: () -> Awaitable[None]):
    try:
        await block()
    finally:
        await close(name)

async def main():
    await scope("db"):
        await query("select 1")
```

transpiles to:

```python
async def main():
    async def _trailing_lambda_0(it=None):
        await query("select 1")
    await scope("db", block=_trailing_lambda_0)
```

## borrowed `it`

when the parameter of the callback is
[`local` or `once`](local-lifetimes.md#borrowed-callback-arguments), `it` cannot be stored outside the
block:

```by
def f(fn: (local Resource) -> None):
    with acquire() as resource:
        fn(resource)

var kept: Resource | None = None
f:
    borrow(it)  # ok, when the parameter of `borrow` is `local`
    kept = it   # error: [escaping-local]
```

## inlay hints

an editor shows the parameters of the block after the `:`

```by
apply:⟨it: int⟩
    print(it)

against:⟨self: str, it: int⟩
    print(upper(), it)
```
