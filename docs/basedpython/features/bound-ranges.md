# type parameter bound ranges

a bound range gives a type parameter a lower bound as well as an upper bound:

```by
class C[T: str..object]: ...
```

`str` is the lower bound and `object` is the upper bound, so `T` can be `str` or any supertype of
it. both ends are required. to allow any supertype of `str`, write `object` as the upper end. the
dots cannot have a space between them

## returning a value of the lower bound

with only an upper bound, `T` could be any subtype of it, so no particular type is assignable to `T`:

```by
class C[T: object]:
    def f(self) -> T:
        return "a"   # error: expected `T`, found `"a"`
```

with a lower bound, anything assignable to the lower bound is assignable to `T`:

```by
class C[T: str..object]:
    def f(self) -> T:
        return "a"   # ok
```

## valid specializations

any type from the lower end to the upper end is a valid specialization:

```by
class C[T: str..object]: ...

C[str]         # ok
C[object]      # ok
C[str | int]   # ok
C[int]         # error: `int` does not satisfy lower bound `str`
```

```by
class C[T: str..str]: ...

C[object]   # error: `object` is not assignable to upper bound `str`
```

## the upper end

`T: Lower..Upper` has the members of `Upper` and narrows as `T: Upper` does. the lower end adds no
members:

```by
class C[T: str..object]:
    def f(self, x: T) -> int:
        return len(x)   # error: `T` is not `Sized`
```

## both ends must accept the default

the default has to be a valid specialization:

```by
class C[T: str..object = int]: ...   # error: default `int` is not assignable from lower bound `str`
class D[T: str..str = object]: ...   # error: default `object` is not assignable to upper bound `str`
```

## either end can name a type parameter already in scope

both ends follow the same scope rule as a plain upper bound. see
[a bound can name another type parameter](generics.md#a-bound-can-name-another-type-parameter):

```by
def g[T, U: T..object](t: T, u: U) -> U:
    return u
```

`Self` can also be the lower end:

```by
class C:
    def f[T: Self..object](self) -> T:
        return self
```

## a range needs a plain upper end

the upper end cannot be a parameter list:

```by
class C[T: int..(*: *, **: *)]: ...   # error: needs a plain upper bound
```

a [type parameter constraint](type-constraints.md), `T in (int, str)`, cannot contain a range

## empty ranges

if the lower end is not assignable to the upper end, no type can satisfy the range and the
declaration is an error:

```by
class C[T: object..str]: ...   # error: lower bound `object` is not assignable to upper bound `str`
```

## composing the ends

each end is an ordinary type expression, so it can be a union or an intersection:

```by
class C[T: str..(Sized and Hashable)]: ...
class D[T: (str or int)..object]: ...
```

## scope

bound ranges are only available in `.by` files. in a `.py` file, `..` in a type parameter list is a
syntax error

## lowering

python has no lower bounds, so only the upper end is in the transpiled python:

```by
class C[T: str..object]: ...
```

transpiles to:

```python
class C[T: object]: ...
```

or, when the [`Generic[...]` polyfill](generics.md) applies, to
`_T = TypeVar("_T", bound=object)`

## see also

- [generics](generics.md): the type parameter forms
- [bounds on a variadic pack](pack-bounds.md): what a bound means on a `*Ts` or `**Kwargs`
- [type parameter constraints](type-constraints.md): `T in (int, str)`
- [variance](variance.md)
