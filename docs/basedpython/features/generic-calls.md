# explicit generic calls

a call of a generic function can give the type arguments explicitly:

```by
def identity[T](x: T) -> T:
    return x

identity[int](1)
```

transpiles to:

```python
def identity[T](x: T) -> T:
    return x

identity(1)
```

the type arguments are used by the type checker, and removed from the output. this works for
functions, methods and imported functions

the arguments of the call are checked against them:

```by
identity[str](1)  # error: expected `str`, found `1`
```

a constructor call keeps its type arguments, because python supports them there:

```by
class Box[T]:
    init(value: T)

Box[int](42)  # → Box[int](42)
```

a [reified](types-at-runtime.md#reified-type-parameters-of-a-function) type parameter is also kept at runtime

## a union argument

when an argument is a union, the call is solved once for each member:

```by
class Pair[out A, out B]:
    init(x: tuple[A, B])

def f(x: tuple[int, int] | tuple[str, str]):
    reveal_type(Pair(x))  # final Pair[int, int] | final Pair[str, str]
```

the call is solved once for the whole union when:

- that gives an equal or better type. a new `list` of an `int | str` is a `list[int | str]`, because
    it accepts both
- the function narrows its argument
- the arguments combine in more than 64 ways

the call is still solved once for each member when another argument is
[converted](conversions.md)

### choosing between type arguments

`&` between specializations of one class or function calls the first one that accepts the
arguments:

```by
class Pair[out A, out B]:
    init(x: tuple[A, B])

def f(x: tuple[int, int] | tuple[str, str]):
    (Pair[int, int] & Pair[str, str])(x)
```

when the type arguments exist at runtime, the argument is tested to choose one. it is an error
(`unspecialized-reified-generic`) when no test can choose, as between a `list[int]` and a
`list[str]` that a function returned

`Pair[int, int] & Pair[str, str]` can only be called. it has no value of its own

## inlay hints

an editor shows the inferred type arguments of a call that has none:

```by
def identity[T](x: T) -> T: ...

class Box[T]:
    init(value: T)

identity⟨[int]⟩(1)
Box⟨[int]⟩(1)
```

when there is more than one type parameter, the hint includes their names, as in
[keyword subscripts](kw-subscript.md#inlay-hints):

```by
def pair[Key, Value](k: Key, v: Value): ...

pair⟨[Key=int, Value=str]⟩(1, "x")
```

a call that is solved for each member of a [union](#a-union-argument) shows all of the specializations:

```by
class Pair[out A, out B]:
    init(x: tuple[A, B])

def f(x: tuple[int, int] | tuple[str, str]):
    ⟨(⟩Pair⟨[A=int, B=int] & Pair[A=str, B=str])⟩(x)
```

a call of `reveal_type` has no such hint
