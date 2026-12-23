# keyword arguments in subscripts

a subscript can have keyword arguments:

```by
result = x[a, z=1]
```

transpiles to:

```python
result = x.__getitem__(a, z=1)
```

## type arguments

type arguments can be given by name. a type parameter that is left out gets its default:

```by
class A[T = int, R = str]: ...

a: A[T=bool]         # → A[bool, str]
b: A[R=int]          # → A[int, int]
c: A[R=int, T=bool]  # → A[bool, int]
```

this works for generic classes and type aliases

## runs of arguments

`*=T` gives a `*Ts` any number of `T`, and `**=T` gives a
[keyword-variadic pack](keyword-variadic.md) any field of type `T` it isn't given
by name:

```by
class A[*Ts, **Fields]: ...

a: A[int, *=str, bool, foo=int, **=str]
```

positional arguments and runs come first, in order, then the fields, and `**=`
last. python writes the run as `A[int, *tuple[str, ...], bool]`. `*=*dynamic` and
`**=**dynamic` leave how many there are
[unchecked](explicit-gradual.md#one-star-or-two)

## generic functions

a call of a generic function or method can give its type arguments by name too. positional type
arguments fill the type parameters that are not named:

```by
def pair[reified T, reified U = str]() -> object:
    return (T, U)

pair[U=int, T=bytes]()  # T is bytes, U is int
pair[T=bytes]()         # T is bytes, U is str
```

a type parameter that has no default has to be given (`invalid-type-arguments`)

when an override renames a type parameter, a call through the base class uses the name from the
base class. a [keyword-only](type-param-separators.md) type parameter is passed to the override by
name, and has to keep its name

in a list with a [keyword-variadic pack](keyword-variadic.md), every name is a field of the pack

## inlay hints

for a generic with more than one type parameter, an editor shows the names of positional type
arguments:

```by
class Cache[Key, Value]: ...

def f(c: Cache[⟨Key=⟩str, ⟨Value=⟩int]): ...
```

types in other hints have the names too:

```by
class Pair[Key, Value]:
    init(key: Key, value: Value)

a⟨: Pair[Key=int, Value=str]⟩ = Pair⟨[Key=1, Value="x"]⟩(⟨key=⟩1, ⟨value=⟩"x")
```

these are only shown in `.by` files

## editor support

inside the brackets of a generic class, type alias or function:

```by
class Cache[Key, /, Value = int]: ...

c: Cache[str, Val]  # completes to `Value=`
```

- completion offers the type parameters that can be given by name (`Value=`)
- signature help shows the list of type parameters, and highlights the current one
- go-to-definition and hover on a name go to the type parameter
- find-references and rename on a type parameter include the places that name it

signature help also works in `.py` files

## see also

- [type parameter separators](type-param-separators.md): `/` and `*` restrict which type
    parameters can be given by name
