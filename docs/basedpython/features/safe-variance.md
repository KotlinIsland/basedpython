# safe variance

a [private](modifiers.md) member cannot be used from outside its class, so it does not limit the
[variance](variance.md) of the class. a covariant `out T` class can have a mutable private field
of type `T`:

```by
class A[out T]:
    private t: T

    def f(self, other: A[object]):
        other.t = 1  # error: nothing can be assigned to `other.t`
```

a public field of type `T` that can be written to is not allowed in an `out T` class (see
[variance](variance.md#the-declaration-has-to-match-the-usage)). `A[int]` can be used as an
`A[object]`, so a `str` could be written into a field that holds an `int`

a member is private when it is declared `private`, when its name starts with an underscore, or
when its name is mangled (`__t`). a dunder such as `__t__` is not private

## private members through another reference

inside the class, `self.t` has the declared type `T`. through any other reference, such as
`other: A[object]`, the type arguments are not used:

- reading the member gives the upper bound of `T`, which is `object` when it has none
- nothing can be assigned to it: its type for assignment is `Never`

```by
class A[out T]:
    private t: T

    # `t: T` is reported too, because `out T` cannot be a parameter type
    def f(self, other: A[object], t: T):
        reveal_type(self.t)   # T
        reveal_type(other.t)  # object

        other.t = 1       # error: `other.t` is `Never`
        other.t = t       # error: the `T` of `self` is not the `T` of `other`
        self.t = other.t  # error: `object` is not a `T`
```

`self` always has the type parameters of the class, whatever its annotation is:

```by
class A[out T]:
    private t: T

    def f(self: A[object], t: T):  # `t: T` is reported, as above
        reveal_type(self.t)  # T
        self.t = t           # ok
        self.t = "asdf"      # error: `str` is not a `T`
```

so does another parameter annotated `Self` or `A[T]`. a new instance does not:

```by
class A[T]:
    private t: T

    def f(self):
        A().t = 1  # error: `A()` is not an `A[T]`
```

### contravariant classes

under `in T` an `A[object]` can be used as an `A[int]`, so the read is the unsafe direction:

```by
class A[in T]:
    private t: T

    def f(self):
        a1 = A[object]()
        a2: A[int] = a1  # ok, `A` is contravariant
        print(a2.t + 1)  # error: `a2.t` is an `object`, which has no `+`
```

### methods

a private method follows the same rule. through another reference, a
`private def consume(self, t: T)` takes a `Never`, so it cannot be called, and a
`private def produce(self) -> T` returns the bound

### nested type parameters

a type parameter inside an invariant type is replaced by `*` (see
[type projections](star-projection.md)). reading an element gives `object`, and assigning any
list to the member is accepted:

```by
class A[T]:
    private items: list[T]

    def f(self, other: A[int]):
        reveal_type(other.items)  # list[*]
```

### invariant classes

when `T` is invariant, `A[int]` cannot be used as any other `A`, so the type arguments are used as
usual:

```by
class A[T]:
    private t: T

    # reading and writing `T` in public makes it invariant
    def swap(self, t: T) -> T:
        old = self.t
        self.t = t
        return old

    def f(self):
        a1 = A[int]()
        reveal_type(a1.t)  # int
        a1.t = 1           # ok
```

the same goes for a private member whose type has no type parameter, such as `private n: int`

## inferred variance

private attributes and methods are ignored when the variance of a type parameter is inferred. a
type parameter that only private members use is bivariant, so both assignments are allowed:

```by
class A[T]:
    _t: T

def f(x: A[int], y: A[object]):
    a: A[object] = x  # ok
    b: A[int] = y     # ok
```

a public member that uses `T` determines the variance as usual

to treat a private attribute as read-only instead, which makes `T` covariant, turn off
`bivariant-private-attributes`. it is on by default:

```toml
[tool.basedpython.analysis]
bivariant-private-attributes = false
```

the setting of the module that declares the class is used, wherever the class is used from
