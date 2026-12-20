# The `()` subscript

A `.by` file writes the empty tuple type as `()`, so `X[()]` would be `X[tuple[()]]`. Python reads
`X[()]` as a subscript of no arguments, though, and a `.by` file runs as python does, so which of
the two `X[()]` is depends on the parameters of `X`.

## A parameter that takes one type is given the empty tuple

```by
class L[T]:
    pass

def f(x: L[()]) -> None:
    reveal_type(x)  # revealed: L[()]

f(L[tuple[()]]())
```

## A `*Ts` is given its empty run

Python gives a first `*Ts` no arguments for `V[()]`, which is its empty run:

```by
class V[*Ts]:
    def __init__(self, *items: *Ts):
        self.items = items

def f(x: V[()]) -> int:
    return len(x.items)

print(f(V()))  # 0
```

A later `*Ts` is given the empty tuple instead, as the one argument the subscript writes for it:

```by
class W[T, *Ts]:
    pass

def g(x: W[int, ()]) -> None:
    reveal_type(x)  # revealed: W[int, ()]
```

## A `*Ts` with a default is given the empty tuple

Python gives a `*Ts` with a default that default for `D[()]`, so `()` can't write its empty run, and
is the one argument `tuple[()]`:

```by
class D[*Ts = *tuple[int]]:
    def __init__(self, *items: *Ts):
        self.items = items

def f(x: D[()]) -> None: ...

f(D[tuple[()]](()))
# error: [missing-argument]
f(D[()]())
```

## A `ParamSpec` is given the empty parameter list

Python rejects a `ParamSpec` given no arguments, so `P[()]` is the one argument a parameter list
writes, the empty one, as `P[[]]` is:

```by
class P[Q: (*: *, **: *)]:
    pass

def f(a: P[()], b: P[[]]) -> None:
    reveal_type(a)  # revealed: P[()]
    reveal_type(b)  # revealed: P[()]
```

## A keyword pack is given no arguments

A generic with a keyword pack is given no arguments for `K[()]`, wherever the pack stands. A
parameter before it is then given nothing:

```by
class K[**Kwargs]:
    pass

class Q[T, **Kwargs]:
    pass

def f(k: K[()]) -> None: ...

# error: [invalid-type-arguments] "No type argument provided for required type variable `T` of class `Q`"
def g(q: Q[()]) -> None: ...
```
