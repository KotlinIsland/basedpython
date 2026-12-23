# result types design

the full design of wrapped optional and result types, including `T ? E`, `Result`, `Ok` and `Err`, which are
not implemented. the [feature page](../basedpython/features/wrapped-results.md) documents what is

basedpython provides first-class wrapped types for absence (`Optional`) and
fallibility (`Result`) with auto-wrap at return sites and a symmetric set of
postfix operators for propagation, assertion, coalescing, and chaining

```by
def f() -> int?:
    return None   # auto-wraps to Optional.None_
    return 1      # auto-wraps to Optional.Some(1)
```

> **status.** the `T?` / `T ? E` type forms and the postfix `^` / `!`
> operators are recognized by the parser. a single `T?` lowers to `T | None`
> and is understood by the type checker. a nested optional is a distinct
> wrapped type: `T??` lowers to the runtime `Optional[T | None]` wrapper and the
> type checker renders it in `?` notation (`int??`), keeping it distinct from
> `int | None`. the postfix `!` force-unwrap and `^` propagate each peel one
> optional layer — the type checker reduces `int?? ! → int | None → int` (and the
> same for `^`). both operators also peel a result-like union (`T | E`, the error
> arm a `BaseException` subtype): the type checker yields the value type, the
> transpiler's `^` guard tests `isinstance(x, BaseException)` (returning the error
> early) and `expr!` raises `RuntimeError` chaining the error as `__cause__`.
> `expr?!` short-circuits on the absent case like `?.` and force-unwraps the
> present value, so on an `int??` it is `int?`. a force-unwrap of a value with
> nothing absent to unwrap — `!` on an `int`, `?!` on an `int?` — is reported as
> redundant. the
> transpiler lowers `expr!` to a `_force_unwrap(...)` call that raises on the
> absent value, and `expr^` to a guard hoisted before the enclosing statement
> (`if x is None: return x` for an optional). the present-case constructor `Some(x)`
> lowers to the runtime `Optional(x)` wrapper; `Some` is magically resolved in
> the builtin scope (no import, no stub). the runtime `Optional` machine — the
> value wrapper and the subscriptable type — is injected as a polyfill class. a
> value reaching a wrapped optional is wrapped in `Some(…)` at every conversion
> site. the `Result` runtime shape, auto-wrap for results, a precise `Some` signature,
> and the type error for `^` in a non-optional-returning function are still being
> settled. `??` and `?.` against plain `T | None` work today — see
> [none-coalesce](../basedpython/features/none-coalesce.md) and [optional-chaining](../basedpython/features/optional-chaining.md)

## type syntax

`T?` declares an optional value (Swift-style `Optional<T>`), as in the opening
example

`T ? E` declares a result with value type `T` and error type `E` — a value that
is either an outcome or a failure, carried in the type rather than raised.
**not yet implemented** — the `?`-infix result
form parses, but is rejected wherever a type is expected; the example below is
the intended design:

```by
def g() -> int ? TypeError:
    return 1                # auto-wraps to Result.Ok(1)
    return TypeError()      # auto-wraps to Result.Err(TypeError())
```

both forms compose: `T?? E`, `T ? E?`, etc

### `?` outside a type expression

where a program evaluates `T?` — a type alias, the classes given to
`isinstance` — it is the union `T | None`. over a value that is not a type the
marker is an error, as the `| None` would be where it runs:

```by
Alias = int?                # int | None

def f(x: object, y: int):
    ok = isinstance(x, int?)
    flag = x == y?          # error: the marker is over the whole comparison
```

`?` binds looser than a comparison, so `x == y?` is `(x == y)?`, the optional
of a `bool`. write `x == (y?)` to compare with an optional type. a type test is
the exception: its type takes the marker, so `x is int?` tests for `int | None`
(see [identity swap](../basedpython/features/identity-swap.md))

a wrapped optional — `int??`, or `T?` over a type variable (below) — has no
union to evaluate to. read as a value it is the wrapper class, one class for
every wrapped optional, so an alias of one still means it in an annotation:

```by
Nested = int??

def f(x: Nested): ...       # x: int??
```

a wrapped optional is either `None` or the wrapper `Some(…)` makes, and the
wrapper is never `None`, so `x is None` tells the two apart as it does for any
optional. the type checker displays the wrapper alone as `Some[…]`:

```by
def f(x: int??) -> str:
    if x is None:
        return "absent"
    reveal_type(x)          # Some[int | None]
    return f"present {x!}"  # x! is an `int?`: the present case may hold `None`
```

### `?` over a type variable is the wrapped form

a plain union `T | None` would flatten when `T` binds to an optional — calling
`f[T](t: T) -> T?` with an `int?` argument must yield `int??`, keeping the
outer absence distinct from a present-inner-`None`. so `?` applied to a bare
type variable denotes the *wrapped* optional, whose present case holds a `T`,
and the function's result is `Some(…)` / `None` regardless of what `T` binds
to. bound to `int`, the present case holds an `int` and never a `None`:

```by
def f[T](t: T) -> T?:
    return t         # the present case, wrapped as `Some(t)`
    return None      # the absent case

def g(x: int?):
    reveal_type(f(x))   # int??
    print(f(x))         # Some(1) / Some(None)
    print(f(x) ?? -1)   # 1 / None — `??` unwraps the wrapper
```

a value of type `T` reaching a `T?` is its present case, and is wrapped in
`Some(…)` wherever it meets one — a `return`, an assignment, an argument (see
[conversions](../basedpython/features/conversions.md#the-present-case-of-a-wrapped-optional)). a value
whose type admits `None` is not, since its `None` could be either case: write
`Some(…)` or `None` for it. consumers unwrap as with any wrapped optional — `!`, `^`, `??`, and `?.` all
read the wrapper's present value. compound operands are unaffected (`list[T]?`
stays the plain union — substitution cannot introduce a top-level `None` there)

`Self` is the exception: it stands for the enclosing class, which can never
itself be an optional, so `Self?` is the plain union. that is what a fallible
constructor returns:

```by
class Record:
    class def parse(cls, line: str) -> Self?:
        if not line:
            return None
        return cls(line)
```

## auto-wrap

> **partly implemented** (see the status banner). a bare `return` of a plain `T?`
> is emitted unchanged, because `T?` *is* `T | None`. a wrapped optional's present
> case is wrapped in `Some(…)` at every
> [conversion site](../basedpython/features/conversions.md#conversion-sites), a `return` among them. the
> `T ? E` result form and `Ok`/`Err` auto-wrapping are still being settled.

`return` inside a function whose return annotation is `T?` or `T ? E`
auto-wraps the bare value into the corresponding constructor:

| return annotation | bare expression   | wrapped form           |
| ----------------- | ----------------- | ---------------------- |
| `T?`              | `None`            | `Optional.None_`       |
| `T?`              | value of type `T` | `Optional.Some(value)` |
| `T ? E`           | value of type `T` | `Result.Ok(value)`     |
| `T ? E`           | value of type `E` | `Result.Err(value)`    |

dispatch is type-directed. when a value satisfies both `T` and `E`
(e.g. `E` is a subclass of `T`), `Err` wins

## operators

the postfix/infix operators apply to both `Optional` and `Result`. the
"absent" case is `None_` for `Optional` and `Err(_)` for `Result`. `?!` is the
one that tells them apart: it short-circuits on `None_` alone, so on a `Result`
it is `!`

### `^` — propagate

`expr^` unwraps the inner value. on the absent case, the enclosing function
returns the absent value early. the enclosing function's return type must be
compatible (`T?` or `T ? E`):

```by
def caller() -> int?:
    x = foo()^     # returns None early if foo() is None_
    return x + 1
```

```by
def caller() -> int ? TypeError:
    x = bar()^     # returns the Err early if bar() is Err(_)
    return x + 1
```

cross-wrap propagation: `Result`-propagated inside an `Optional`-returning
function collapses `Err(_)` to `None_`. `Optional`-propagated inside a
`Result`-returning function requires an error coercion in scope (otherwise
a type error)

evaluation order: short-circuits at the propagation point. expressions to
the right of the propagated sub-expression are not evaluated when the
propagation fires

### `!` — force unwrap

`expr!` unwraps the inner value, panicking on the absent case:

```by
x = foo()!     # raises if foo() is None_ or Err(_)
```

panics raise `RuntimeError("force-unwrap of absent value")` and include the
wrapped error as `__cause__` when the value was an `Err`

a value that is never absent has nothing to unwrap, so its force-unwrap is a
`redundant-force-unwrap` warning, and the value is taken as it is. that includes
a value narrowing has already shown to be present:

```by
def f(n: int, o: int?):
    m = n!         # warning: Cannot force unwrap value of non-optional type `int`
    if o is not None:
        p = o!     # warning: the same
```

inside an f-string replacement field a `!` is python's conversion flag when
one can follow it, and the force-unwrap when none can:

```by
print(f"{foo()!}")      # force unwrap, then format
print(f"{foo()!:>4}")   # force unwrap, then the format spec
print(f"{foo()!!r}")    # force unwrap, then the `!r` conversion
print(f"{x!r}")         # the conversion alone, as in python
```

`!=` is the comparison operator there as everywhere else, so `f"{x!=y}"`
compares. a force-unwrap printed with `=` needs the parenthesised form,
`f"{(x!)=}"`

### `?!` — force unwrap through a chain

`expr?!` is `None` on the absent case, and force-unwraps the present value
otherwise. on a doubly wrapped value the outer absence passes through and the
inner one raises:

```by
def f(x: int??):
    y = x?!        # int? — None if x is None_, raises if x is Some(None_)
```

like `?.`, it opens a chain that runs on through the trailers after it, so
`x?!.bit_length()` is `None` when `x` is absent. the `!` is written directly
after the `?`; a `?` on its own is the optional type marker

on a single optional the `?` takes the only absent case, which leaves the `!`
nothing to unwrap:

```by
def f(n: int?):
    m = n?!        # warning: Cannot force unwrap value of non-optional type `int`
```

### `??` — coalesce

> against a result (`T ? E`) the wrapper-aware behaviour below is **not yet
> implemented** — `??` only lowers the plain `is not None` form there (see
> [none-coalesce](../basedpython/features/none-coalesce.md)). a wrapped optional (`int??`, a generic
> `T?`) is unwrapped: `x ?? 0` for an `int??` is the `int?` its present case
> holds, or `0`.

`expr ?? default` evaluates to the inner value on the present case, and to
`default` on the absent case:

```by
x = foo() ?? 0     # works for Optional[int] and Result[int, _]
```

for `Result`, the error payload is discarded. when the wrapped error needs
to be inspected, use pattern matching or `^` propagation instead

`??` keeps its existing `is not None` semantics for plain (unwrapped)
expressions — see [none-coalesce operator](../basedpython/features/none-coalesce.md). when the left
operand has a wrapped type, the absent case is determined by the wrapper,
not by `is None`

### `?.` — chain

`expr?.attr` short-circuits on the absent case and yields a wrapped value
of the same shape:

```by
city = user?.address?.city    # Optional[str] if user: User?
```

for `Result`-typed receivers, `?.` forwards the `Err` unchanged:

```by
name = lookup()?.name         # Result[str, E] if lookup() -> User ? E
```

see [optional chaining](../basedpython/features/optional-chaining.md) for the temp-variable
mechanism — wrapped receivers reuse the same caching strategy

## auto-unwrap

> **not yet implemented** (see the status banner). a lossy assignment is
> currently a hard `invalid-assignment` error, not the implicit-unwrap-with-
> warning described here. suppress it today with an explicit `x!` / `x ?? d` /
> `match x:`.

assigning a wrapped value to a target whose type does not name the wrapper
triggers an implicit unwrap. when the target type still encodes every state
of the source (lossless), no diagnostic is emitted. when at least one state
collapses (lossy), the transpiler emits a warning at the assignment site

lossless cases:

```by
def f(x: int?):
    y: int | None = x        # ok — Optional[int] ≡ int | None, no info lost

def g(x: int ? TypeError):
    y: int | TypeError = x   # ok — both states preserved in the union
```

lossy cases (warn: `automatic unwrap loses information`):

```by
def f(x: int?):
    a: object = x            # warn — None vs Some(_) state collapsed
    b: int = x               # warn — None state dropped

def g(x: int??):
    y: int | None = x        # warn — outer None_ vs inner None_ collapsed
```

the lossless check operates on the structural decomposition of the wrapped
type:

- `T?` ⇒ `T | None`
- `T ? E` ⇒ `T | E`
- `T??` ⇒ `T | None | <outer-none-sentinel>` (no plain target is lossless)
- `(T ? E)?` ⇒ `T | E | None`

a target is lossless iff every variant of the decomposition is assignable
to it without merging two source variants into one target variant

suppress the warning with an explicit operator: `x!` to assert presence,
`x ?? default` to coalesce, `match x:` to destructure

## composition

operators chain in the obvious way. each operator consumes one wrapper
layer:

```by
def f() -> int ? TypeError:
    return (load()^.value ?? 0) + 1
```

- `load()^` propagates `Err` early, yields the inner value
- `.value` is plain attribute access on the unwrapped value
- `?? 0` is unrelated here — would apply if `.value` itself were wrapped

doubly-wrapped types (`T??`, `(T ? E)?`) require two operator applications
to fully unwrap

## interop

`T?` is runtime-compatible with `T | None` and `Optional[T]` from `typing`.
`Optional.Some(x)` is `x`; `Optional.None_` is `None`. existing python code
that returns `None`/value continues to work without modification

`T ? E` lowers to a tagged-union polyfill. see
[polyfills](../basedpython/features/polyfills.md) for the `Result` runtime shape

## scope

- auto-wrap fires only on `return` statements whose enclosing function has
    a wrapped return annotation. bare `return` inside an unannotated function
    is unchanged
- `^` is recognized as a postfix operator only when the operand is a
    wrapped type. on plain values it remains bitwise XOR (infix)
- `!` is recognized as a postfix operator only when the operand is a
    wrapped type. on plain values it remains logical-not (prefix)
- `??` and `?.` retain their plain-value behavior when the receiver is not
    wrapped, and pick up the wrapped behavior when type inference says the
    receiver is `Optional` or `Result`
