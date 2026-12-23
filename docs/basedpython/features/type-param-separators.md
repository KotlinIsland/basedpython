# type parameter separators

`/` and `*` can be used in a type parameter list, with the same meaning as in a function's parameters:

```by
class C[A, /, B, *, D]: ...

C[int, str, D=bytes]
```

`A` can only be given by position, `D` only by name, and `B` either way

transpiles to:

```python
class C[A, B, D]: ...
```

## checks

using a type parameter in the wrong way is an error (`invalid-type-arguments`):

```by
class C[A, /, B]: ...

C[int, str]      # ok
C[A=int, B=str]  # error: `A` is positional-only
```

```by
class D[A, *, B]: ...

D[int, B=str]  # ok
D[int, str]    # error: `B` is keyword-only
```

the same goes for functions and methods:

```by
def f[A, *, B](): ...

f[int, B=str]()  # ok
f[int, str]()    # error: `B` is keyword-only
```

when a method with a [reified](types-at-runtime.md#reified-type-parameters-of-a-function) keyword-only type parameter is overridden, the type parameters
are matched by name

## after `*Ts`

a type parameter after a `*Ts` can still be given by position, which is different from `*args`:

```by
class C[A, *Ts, B]: ...

C[int, str, bytes, bool]  # A=int, Ts=(str, bytes), B=bool
```

## syntax

the rules are the same as for a function's parameters:

- there has to be a parameter before `/`, and one after `*`
- `/` comes before `*`
- each can only be used once

separators can only be used in `.by` files

see also [keyword arguments in subscripts](kw-subscript.md) and [generics](generics.md)
