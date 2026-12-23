# reified class type parameters

a method can use a type parameter of its class as a value. each instance keeps the type argument
that it was created with:

```by
class Box[T]:
    def kind(self) -> object:
        return T

Box[int]().kind()  # int
Box[str]().kind()  # str
```

this makes `T` a reified type parameter of the class. [functions](reified-generics.md) can have them
too. it needs python 3.12, or 3.13 when a type parameter has a default, and is an error with an
older target

`T` is available in `__init__` as well:

```by
class Default[T]:
    value: T | None

    def __init__(self):
        self.value = T() if isinstance(T, type) else None

Default[int]().value  # 0
Default[str]().value  # ""
Default[None]().value  # None
```

a type argument does not have to be a class, so `T` is a `TypeForm[T]`, and has to be narrowed before
it can be called. see [what the value is](reified-generics.md#what-the-value-is)

## where it can be used

- in a method, and in a function or class nested in one

- in a `classmethod`, when the class has a type argument:

    ```by
    class Box[T]:
        @classmethod
        def kind(cls) -> object:
            return T

    class Ints(Box[int]): pass

    class Defaulted[T = int]:
        @classmethod
        def kind(cls) -> object:
            return T

    Box[int].kind()  # int
    Ints.kind()  # int
    Defaulted.kind()  # int
    Box.kind()  # error: unspecialized-reified-generic
    ```

- in a type test:

    ```by
    class Box[T]:
        def holds(self, x: object) -> bool:
            return x is T

    Box[int]().holds(1)  # True
    Box[int]().holds("a")  # False
    ```

it cannot be used where there is no instance or class to read it from. this applies to the class
body, a `staticmethod`, a decorator, and a parameter default:

```by
class Box[T]:
    kind = T  # error: reified-without-receiver

    @staticmethod
    def make():
        return T  # error: reified-without-receiver
```

## creating an instance

the type argument can be left out when it can be inferred, from the declared type, the arguments of
the constructor, or a default. it is then added to the output:

```by
class Box[T]:
    def kind(self) -> object:
        return T

b: Box[int] = Box()  # → Box[int]()

class Holder:
    box: Box[int]

    def __init__(self):
        self.box = Box()  # → Box[int]()
```

it is an error (`unspecialized-reified-generic`) when the type argument cannot be inferred, or names
a class that may not exist at that point:

- one that is only imported under `if TYPE_CHECKING:`, or on some paths
- one that is declared later in the module than the constructor call. for a call inside a function,
    later than the function

a function that is called after the class exists can write the type argument: `Box[Later]()`

## the `reified` keyword

`reified` makes a type parameter reified even when no method uses it:

```by
class Tagged[reified T]:
    pass
```

it can also be used for a variadic, `reified *Ts`. these are errors:

| code                                        | error                          |
| ------------------------------------------- | ------------------------------ |
| `class C[reified out T]`                    | `invalid-variance-declaration` |
| `class C[reified **Kwargs]`                 | `invalid-reified-type-param`   |
| `__class_getitem__` in a class that reifies | `reified-without-receiver`     |

## variance

a reified type parameter is invariant:

```by
class Box[T]:
    def kind(self) -> object:
        return T

def take(box: Box[object]): ...

take(Box[int]())  # error: invalid-argument-type
```

so using a type parameter as a value in a method can make existing code an error, when the parameter
was [covariant or contravariant](variance.md) before

## inheritance

a subclass gives the type argument to its base, and can pass its own type parameter on:

```by
class Box[T]:
    def kind(self) -> object:
        return T

class IntBox(Box[int]):
    pass

class Wrapper[U](Box[U]):
    pass

class Listed[V](Box[list[V]]):
    pass

IntBox().kind()  # int
Wrapper[str]().kind()  # str
Listed[int]().kind()  # list[int]

w: Wrapper[int] = Wrapper()
w.kind()  # int
```

a type parameter that is passed to a reified base is reified too

## transpilation

```by
class A[T]:
    def f(self):
        print(T)

a: A[int] = A()
```

transpiles to:

```python
@generic_class  # basedpython: reified
class A[T]:
    def f(self):
        T = _type_argument(self, "T")
        print(T)

a: A[int] = A[int]()
```

`generic_class` and `_type_argument` are helpers that are added to the output. reading the type
argument of an instance that has none raises `TypeError`

`by transpile --reverse` turns the class back into `class A[T]`. it uses the comment to recognize it,
so a class that was decorated by hand is not changed

## differences from an ordinary generic class

at runtime `A[int]` is a subclass of `A`, and not a `typing` alias. `isinstance(a, A)`,
`class B(A[int])` and `__slots__` work as usual, and `__init_subclass__` is not called for it. but:

- `typing.get_origin(A[int])` is `None`, and `typing.get_args(A[int])` is empty
- instances can be pickled, but the class `A[int]` cannot
- `type(x)` is different for an `A[int]` and an `A[str]`. two instances of a `@dataclass` are
    therefore not equal when their type arguments differ
- [`by compile`](compilation.md) does not compile a reified class, which stays interpreted
