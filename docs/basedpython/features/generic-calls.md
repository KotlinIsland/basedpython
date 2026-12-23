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

a call of `reveal_type` has no such hint
