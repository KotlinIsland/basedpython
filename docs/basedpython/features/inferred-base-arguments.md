# inferred base type arguments

when a class inherits from a generic class without type arguments, they are inferred from the
members that it overrides:

```by
class Box[T]:
    item: T

    def get(self) -> T:
        return self.item

class IntBox(Box):
    item = 1

x = IntBox().get()  # int
```

transpiles to:

```python
class Box[T]:
    item: T

    def get(self) -> T:
        return self.item

class IntBox(Box[int]):
    item: int = 1

x = IntBox().get()
```

type arguments that are written in the class header are used as they are. an editor shows the
inferred ones as an inlay hint after the base class (`ty.inlayHints.inferredBaseTypeArguments`)

this applies to `.by` files

## what is used

an attribute counts by its annotation, or by the type of its value: `item = 1` counts as
`item: int`

a method counts by the annotations that it writes on its parameters and its return type:

```by
class Store[K, V]:
    def get(self, key: K) -> V:
        raise NotImplementedError

class Names(Store):  # Store[int, str]
    override def get(self, key: int) -> str:
        return ""
```

these do not count:

- a parameter or return type without an annotation
- a method with a decorator
- a constructor
- a private member, or a name that starts with `__`

the type parameters of the class itself can be used: `class H[U](Box)` with `item: U`
inherits `Box[U]`

a type parameter with a default gets the default when no override determines it

## when the arguments cannot be inferred

the type arguments have to be written in these cases, and leaving them out is an error
(`missing-type-argument`):

- no override mentions a type parameter that has no default

- the overrides disagree:

    ```by
    class Mixed(Box):  # error: [missing-type-argument]
        item = 1

        override def get(self) -> str:
            return ""
    ```

- an override uses a type that cannot be written in the class header: `Self`, a type parameter
    of the method, a [`some`](some-parameters.md) parameter, or the class itself

- the base class cannot be subscripted at runtime, such as `map`
