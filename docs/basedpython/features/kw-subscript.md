# keyword arguments in subscripts

basedpython allows keyword arguments inside subscriptions:

```by
result = x[a, z=1]
```

transpiles to:

```python
result = x.__getitem__(a, z=1)
```

python's subscript grammar doesn't accept keyword args (PEP 637 was rejected),
so basedpython lowers the call to the explicit `__getitem__` method. positional
and keyword args are forwarded in source order

## type subscripts

when the value is a known generic class or type alias, kw subscripts lower to a
positional type subscript instead of a `__getitem__` call. unbound typevars fall
back to their declared defaults:

```by
class A[T = int, R = str]: ...

a: A[T=bool]    # → a: A[bool, str]
b: A[R=int]     # → b: A[int, int]
c: A[R=int, T=bool]    # → c: A[bool, int]
```

ty's type-checking sees the reordered positional form, so type errors point at
the declared typevar order

## single-arg form

`A[T=int]` (no surrounding tuple) is also accepted for single- and multi-typevar
classes. For multi-typevar classes the same defaults rule applies; for
single-typevar classes the keyword name is dropped:

```by
class B[T]: ...
b: B[T=int]     # → b: B[int]
```

## generic functions

a generic function or method takes its type arguments by name the same way,
binding each keyword to the type parameter it names. positional arguments fill
the parameters no keyword named, a parameter given nothing takes its default,
and one without a default has to be given:

```by
def pair[T, U = str]() -> object:
    return (T, U)

pair[U=int, T=bytes]()   # T is bytes, U is int
pair[T=bytes]()          # T is bytes, U is str
```

a name binds against the signature the call is checked against. an override
may rename its type parameters, so through the base class a type argument
reaches the override at the position it named in the base. a
[keyword-only](type-param-separators.md) one reaches it by name

with a [keyword-variadic pack](keyword-variadic.md) in the list, every keyword
is one of the pack's fields instead

## scope

the rewrite fires for any subscription containing at least one keyword binding.
all-positional subscripts are untouched

## see also

- [type parameter separators](type-param-separators.md) — `/` and `*` restrict which type
    parameters may be given by name
- [tuple member access (`expr.N`)](tuple-index.md) — dot-indexing companion form

## inlay hints

a positional type argument of a generic with more than one type parameter gets
that parameter's name as an inlay hint, in the keyword form the subscript would
take:

```by
class Cache[Key, Value]: ...

def f(c: Cache[⟨Key=⟩str, ⟨Value=⟩int]) -> None: ...
```

a subscript that already binds by keyword is left alone, as is a single-typevar
generic (whose keyword is dropped anyway) and a variadic one

a specialization a hint *renders* rather than annotates is named the same way,
so both sides of an assignment read alike:

```by
class Pair[Key, Value]:
    init(key: Key, value: Value)

a⟨: Pair[Key=int, Value=str]⟩ = Pair⟨[Key=1, Value="x"]⟩(⟨key=⟩1, ⟨value=⟩"x")
```

this is `.by` only — python's subscript grammar has no keyword form, so a hint
there would spell something the file cannot be written as

## editor support

inside the brackets of a generic class, type alias or function, the editor
treats its type parameters the way it treats a function's parameters in a call:

```by
class Cache[Key, /, Value = int]: ...

c: Cache[str, Val]  # completes to `Value=`, signature help shows `Cache[Key, /, Value = int]`
```

- completion offers each type parameter that may be given by name and isn't yet
    as a keyword field (`Value=`)
- signature help shows the type parameter list, with its bounds, defaults and
    separators, and highlights the parameter the type argument at the cursor
    binds to, whether it is given by position or by name
- go-to-definition and hover on the name of a keyword field (`Value` in
    `Cache[str, Value=int]`) reach the type parameter it names
- find-references and rename on a type parameter include the keyword fields
    that name it, in every file

the keyword fields are `.by` only, so a `.py` file gets signature help but no
keyword completions
