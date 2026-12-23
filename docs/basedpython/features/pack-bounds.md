# bounds on a variadic pack

a variadic type parameter can have an upper bound. a bound without a star applies to every
member of the pack, and a starred bound applies to the pack as a whole:

```by
class EveryElement[*Ts: int]: ...

class WholeTuple[*Ts: *(int, str)]: ...

class EveryField[**Kwargs: int]: ...

class WholeShape[**Kwargs: **{"a": int}]: ...
```

a starred bound has the same number of stars as the pack. the forms match those of function
parameters, where `*args: int` types each argument and `*args: *Ts` types all of them together

python has no bound on either kind of pack, so all four forms are only allowed in `.by` files

## a bound on every member

`*Ts: int` requires every element of the pack to be a subtype of `int`:

```by
class A[*Ts: int]: ...

def ok(a: A[int, bool]): ...
def bad(a: A[int, str]): ...  # error: invalid-type-arguments
```

`**Kwargs: int` does the same for the type of every field of a
[keyword-variadic pack](keyword-variadic.md). the field names are not restricted:

```by
class A[**Kwargs: int]: ...

def ok(a: A[x=int, y=bool]): ...
def bad(a: A[x=int, y=str]): ...  # error: invalid-type-arguments
```

## a bound on the whole pack

with `*Ts: *X`, the pack as a tuple has to be assignable to `X`. this checks the length of the
pack as well as its elements:

```by
class A[*Ts: *(int, str)]: ...

def ok(a: A[int, str]): ...
def narrower(a: A[bool, str]): ...  # ok, `bool` is a subtype of `int`
def too_short(a: A[int]): ...  # error: invalid-type-arguments
def wrong_element(a: A[int, bytes]): ...  # error: invalid-type-arguments
```

a bound of variable length allows any length:

```by
class A[*Ts: *tuple[int, ...]]: ...

def one(a: A[int]): ...
def many(a: A[int, bool, int]): ...
```

with `**Kwargs: **X`, `X` is a [dict literal type](typed-dict-literal.md) or a `TypedDict`. the
pack has to have every field of `X`, with an assignable type, and can have others:

```by
class A[**Kwargs: **{"a": int}]: ...

def ok(a: A[a=int]): ...
def extra(a: A[a=int, b=str]): ...
def wrong_type(a: A[a=str]): ...  # error: invalid-type-arguments
def missing(a: A[b=str]): ...  # error: invalid-type-arguments
```

## inferred packs

the bound is also checked when the pack is inferred from a call:

```by
class A[**Kwargs: int]:
    init(**kwargs: **Kwargs)


a = A(x=1, y=True)  # A[x=int, y=bool]
b = A(x=1, y="s")  # error: invalid-argument-type
```

## inside the generic

the bound has no effect inside the class or function that declares it. for an ordinary type
parameter `T: int`, a value of type `T` can be used as an `int`. for `*Ts: int`, an element of
the pack is an `object`, as it is without a bound

## transpilation

the bound is removed:

```by
class A[*Shape: *(int, str), **Kwargs: **{"a": int}]: ...
```

transpiles to:

```python
class A[*Shape, **Kwargs]: ...
```

## see also

- [generics](generics.md)
- [keyword-variadic packs](keyword-variadic.md)
- [type parameter bound ranges](bound-ranges.md): `T: Lower..Upper` on an ordinary type parameter
- [type parameter constraints](type-constraints.md): `T in (int, str)`
