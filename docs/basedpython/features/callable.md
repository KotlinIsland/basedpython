# callable arrow syntax

basedpython adds an arrow form for callable types so function-typed
annotations read naturally:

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

## syntax

- `->` separates parameters from return type
- form nests: right side can itself be callable, producing curried
    `Callable[[A], Callable[[B], C]]`
- bare positional types (`(int, str)`) get implicit positional-only treatment
    when followed by named parameters

## parameter forms

### gradual `(...)`

a single bare ellipsis parameter list is the gradual "any arguments"
callable:

```by
f: (...) -> int
```

→ `Callable[..., int]` (not `Callable[[...], int]`). it accepts any
argument list, and the reverse transpile maps `Callable[..., R]` back to
`(...) -> R`

### bare positional

```by
f: (int, str) -> bool
```

→ `Callable[[int, str], bool]`

### named parameter

```by
f: (a: int, b: str) -> bool
```

named parameters are non-denotable in `Callable[...]`; basedpython emits an equivalent shape behind the scenes

### positional-only marker `/`

```by
f: (int, /, name: str) -> bool
```

explicit `/` marks preceding params positional-only. implicit `/` is
inserted after the last bare positional when followed by a named
parameter

### keyword-only marker `*`

```by
f: (int, *, name: str) -> bool
```

bare `*` marks following params keyword-only

### variadic `*args`

```by
f: (*: int) -> int             # anonymous
g: (*args: int) -> int         # named
```

a variadic's type may itself be an unpack, which types the positional
parameters as the tuple it names rather than typing each one:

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

a type before the parameter list is an [implicit receiver](implicit-receivers.md)
— `int.() -> str` is a callable that runs against an `int`, which it takes as its
leading positional parameter

### borrowed parameter

```by
f: (local int) -> None
g: (once cb: (int) -> None) -> None
```

a parameter may carry a [`local` / `once`](local-lifetimes.md) modifier, which
constrains whatever *implements* the callable: the value passed in does not
outlive the call, so the body filling it may not let it escape. the modifier is
erased in lowering — both of the above are ordinary `Callable`s at runtime — and
does not affect assignability

## generic callable types

a type-parameter list ahead of the parameters makes the callable generic over
it, as the same list makes a `def` generic. each call of a value of the type
solves the list afresh:

```by
def identity[T](t: T) -> T:
    return t

f: [T](t: T) -> T = identity
reveal_type(f(1))       # `Literal[1]`
reveal_type(f("a"))     # `Literal["a"]`
```

a function may return one, which leaves the list to be solved where the result
is called. a bound may name a type parameter of the function the callable is
written in, which a call of the function substitutes along with the rest of its
return type:

```by
def partial[A, Y, Fn: (A, Y) -> object](fn: Fn, a: A) -> [B: Y](b: B) -> Fn(A, B):
    return lambda b: fn(a, b)

def concat(a: int, b: str) -> bytes:
    return b""

p = partial(concat, 1)
reveal_type(p("x"))     # `bytes`
p(b"x")                 # error: `b"x"` does not satisfy the bound `str`
```

the return type `Fn(A, B)` is a [call type](symbolic-type-ops.md#call-types)

the type parameters are read only inside the callable. a generic callable type is
always written as a protocol whose `__call__` is generic over the list:

```python
class _Callable_3dab6516(Protocol):
    def __call__[T](self, t: "T") -> "T": ...

f: _Callable_3dab6516 = identity
```

below python 3.12 each type parameter is declared as a `TypeVar` instead, as a
generic function's are

## scope

arrow form recognized only in syntactic type positions: parameter
annotations, return-type annotations, `AnnAssign` targets, type aliases,
and subscript slices that are themselves type contexts
(`list[(int) -> int]`). value-context `(int) -> int` remains a parse
error

## nesting

callable nests inside callable, union, intersection, tuple, subscript:

```by
a: (int) -> int | None
b: list[(int) -> int]
c: (int) -> (str) -> bool
d: ((int) -> int) & Hashable
```

## polyfill

- `Callable` imported from `typing` once per module using denotable form
- `Protocol` imported from `typing` once per module using non-denotable
    form
