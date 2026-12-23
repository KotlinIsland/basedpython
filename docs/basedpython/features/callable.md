# callable arrow syntax

a callable type is written with an arrow, `(parameters) -> return type`:

```by
on_done: (int, str) -> bool
fetch: () -> bytes
curry: (int) -> (str) -> bool
```

transpiles to:

```python
on_done: Callable[[int, str], bool]
fetch: Callable[[], bytes]
curry: Callable[[int], Callable[[str], bool]]
```

the return type can itself be a callable type, as in `curry`

## parameter forms

### any parameters `(...)`

`(...)` is any parameter list:

```by
f: (...) -> int
```

transpiles to `Top[Callable[..., int]]`

every callable that returns an `int` can be passed for it. its parameters are not known, so calling `f` is
an error. `Callable[dynamic, int]` can be called with any arguments, and they are not checked. see
[explicit gradual types](explicit-gradual.md)

### bare positional

```by
f: (int, str) -> bool
```

transpiles to `Callable[[int, str], bool]`

### named parameter

```by
f: (a: int, b: str) -> bool
```

`Callable[...]` cannot express a named, keyword-only or variadic parameter, so a type with
one transpiles to a generated protocol:

```python
class _Callable_579c779d(_ByProtocol):
    def __call__(self, a: "int", b: "str") -> "bool": ...

f: _Callable_579c779d
```

`_ByProtocol` is the runtime's equivalent of `typing.Protocol`

### positional-only marker `/`

```by
f: (int, /, name: str) -> bool
```

parameters before `/` are positional-only. an unnamed parameter is always
positional-only, so the `/` can be left out: `(int, name: str) -> bool` is the same type

### keyword-only marker `*`

```by
f: (int, *, name: str) -> bool
```

parameters after a bare `*` are keyword-only

### variadic `*args`

```by
f: (*: int) -> int             # anonymous
g: (*args: int) -> int         # named
```

the type can unpack a tuple type, which gives each positional argument its own type:

```by
type Args = (int, str)

f: (*: *Args) -> None          # anonymous
g: (*args: *Args) -> None      # named
```

### kwargs `**kwargs`

```by
f: (**: str) -> int            # anonymous
g: (**kwargs: str) -> int      # named
```

### full form

```by
f: (int, /, name: str, *args: bool, **kwargs: int) -> None
```

### receiver

a type before the parameter list is an [implicit receiver](implicit-receivers.md).
`int.() -> str` takes an `int` as its first positional parameter

### borrowed parameter

```by
f: (local int) -> None
g: (once cb: (int) -> None) -> None
```

a [`local` or `once`](local-lifetimes.md) parameter is not allowed to outlive the
call. this is checked in a [trailing block](trailing-lambdas.md) passed where the
type is expected. the modifier has no effect at runtime

the modifier does not affect assignability: `(local int) -> None` and `(int) -> None`
are assignable to each other. so a call through a value of the type does not rely on
it, and a block passed to `g` above is not a
[`once` block](trailing-lambdas.md#once-blocks)

a [parameter specification](generics.md#parameter-specifications) does not keep the
modifier: when a decorator typed `(**P) -> R` is applied to a function with a `once`
parameter, the result has an ordinary parameter

### context parameter

```by
f: (int, context level: str) -> str
```

a named parameter may be a [`context` parameter](context-parameters.md). a call
through the type fills it from the `context` declarations in scope, as a call of a
function does. it follows the placement rules of a `def`, and is written before a
`local` or `once` modifier

a parameter of type [`CallSite`](call-sites.md) receives the site of the call

### parameters after a parameter pack

```by
def traced[P: (...), R](fn: (**P) -> R) -> (**P, context trace: Trace) -> R: ...
```

parameters written after a [parameter specification](generics.md#parameter-specifications)
are keyword-only, and are added to the ones in the pack. `traced` applied to
`def fetch(url: str) -> bytes` gives `(url: str, *, context trace: Trace) -> bytes`

each of them needs a name, and neither a `/` nor a variadic may follow the pack.
passing a function that already has a parameter of the same name is an error
(`invalid-argument-type`)

a `def` implements such a type by writing the parameters between
`*args: *P` and `**kwargs: **P`:

```by
def traced[P: (...), R](fn: (**P) -> R) -> (**P, context trace: Trace) -> R:
    def inner(*args: *P, context trace: Trace, **kwargs: **P) -> R:
        return fn(*args, **kwargs)
    return inner
```

the transpiled python has the parameters between `*args: P.args` and
`**kwargs: P.kwargs`. it runs, but PEP 612 does not allow it, so a python type
checker reports it

## generic callable types

a type parameter list before the parameters makes the callable generic. the type
parameters are solved separately for each call:

```by
def identity[T](t: T) -> T:
    return t

f: [T](t: T) -> T = identity
reveal_type(f(1))       # 1
reveal_type(f("a"))     # "a"
```

a function can return a generic callable, whose type parameters are solved when
the result is called. a bound can use the type parameters of that function:

```by
def partial[A, Y, Fn: (A, Y) -> object](fn: Fn, a: A) -> [B: Y](b: B) -> Fn(A, B):
    return lambda b: fn(a, b)

def concat(a: int, b: str) -> bytes:
    return b""

p = partial(concat, 1)
reveal_type(p("x"))     # bytes
p(b"x")                 # error: `b"x"` does not satisfy the bound `str`
```

the return type `Fn(A, B)` is a [call type](symbolic-type-ops.md#call-types)

a generic callable type transpiles to a protocol whose `__call__` is generic:

```python
class _Callable_e16c0fa8(_ByProtocol):
    def __call__[T](self, t: "T") -> "T": ...

f: _Callable_e16c0fa8 = identity
```

below python 3.12 the type parameters are `TypeVar`s, as a generic function's are

## scope

the arrow form is available wherever a type is, and as a value, where
`print((int) -> int)` transpiles to `print(Callable[[int], int])`

## nesting

a callable type can be used inside any other type. a `|` after the return type is outside
the callable, and a `&` is part of the return type:

```by
a: (int) -> int | None          # Callable[[int], int] | None
b: (int) -> (int | None)        # Callable[[int], int | None]
c: ((int) -> int) & Hashable    # a callable that is `Hashable`
d: list[(int) -> int]
```
