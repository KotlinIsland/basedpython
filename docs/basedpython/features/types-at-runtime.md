# types at runtime

type arguments are available while the program runs. a function or class can read its type
parameters, an instance records its type arguments, and `is` tests against them:

```by
class Box[out T]:
    init(let value: T)

def name[T]() -> None:
    print(T)

name[int]()  # <class 'int'>

def f(x: object):
    if x is Box[int]:
        print("a box of ints")

f(Box(int("1")))  # a box of ints
```

## recorded type arguments

when a generic class is instantiated, the type arguments that the type checker infers are written into the
output:

```by
class A[T]:
    def __init__(self, t: T):
        self.t = t

a1 = A(1)
a2 = A("x")
```

transpiles to:

```python
class A[T]:
    def __init__(self, t: T):
        self.t = t

a1 = A[int](1)
a2 = A[str]("x")
```

python then records them on the instance, as `a1.__orig_class__`. they are used by
[parametric type tests](#type-tests) such as `x is A[int]`

type arguments that are written in the source, as in `A[int](1)`, are kept

### when no type arguments are added

the call is left as it is written:

- when a type argument is not known, as for `A()`, or `A(x)` where `x` has no annotation
- when a type argument is a type parameter of a class or a classmethod. a type parameter of a function
    [can be used](#a-type-parameter-the-body-forwards)
- when a type argument cannot be written where the call is, such as a class declared inside a function
- when the class cannot be subscripted in the target version of python
- when the class is in the standard library

for the default value of a function's parameter, see [mutable defaults](mutable-defaults.md)

this does not cause errors. to require the type arguments at runtime, use
a [reified type parameter](#reified-type-parameters-of-a-function)

### classes from the standard library

builtin classes cannot record their type arguments, so lists, dicts and calls of standard library classes are not
changed:

```by
xs = [1, 2]
pairs = zip([1, 2], [True, False])
letters = list("ab")
```

for the same reason, `x is list[int]` cannot be tested by looking at the list. see
[parametric type tests](#type-tests)

a class such as `map` cannot be subscripted in python, but it can be in basedpython. an annotation with one is written
as a string in the output, and in other places a helper is used:

```by
a = map[int]
def f(x: map[int]): ...
```

transpiles to:

```python
a = _by_subscript(map, int)
def f(x: "map[int]"): ...
```

## type tests

`x is C[args]` tests whether `x` is an instance of a specialized generic class:

```by
class Box[out T]:
    def __init__(self): ...

def holds_objects(value: object) -> bool:
    return value is Box[object]

held = holds_objects(Box[int]())  # True, because `Box` is covariant and `int` is a subtype of `object`
```

`isinstance(b, Box[object])` raises `TypeError` in python. see [`is`](identity-swap.md) for tests
against a type without type arguments. `===` and `!==` still compare identity

### what can be tested

the test reads the type arguments that were recorded at runtime:

| target                             | how it is tested                                                                      |
| ---------------------------------- | ------------------------------------------------------------------------------------- |
| a generic class of the project     | by the [type arguments recorded](#recorded-type-arguments) when the value was created |
| a [protocol](#protocols)           | by the annotations of the value's class                                               |
| `tuple[int, str]`                  | by testing each element                                                               |
| `list`, `dict`, `set`, `frozenset` | an error, except for the two cases below                                              |

```by
class A[T]: ...

def f(a: object):
    a is A[int]  # ok
    a is list[int]  # error: erased-type-check
```

a list does not record the type of its elements, so a test against `list[int]` is an error. it
is allowed when the function knows the type argument from its call:

- the value is typed by a [type parameter](#testing-a-value-typed-by-a-type-parameter)
- the value is a [union of specializations](#unions-of-one-builtin-collection), such as
    `list[int] | list[str]`

a value with no recorded type arguments does not pass a test against a generic class

the test runs even when its result is known from the types. it is then reported, as
`redundant-type-test` when it is always true, and as `non-overlapping-type-test` when it is always
false

#### aliases in a type test

the target can be an alias:

```by
class A[T]: ...

X = A[int]
type Y = A[int]

def f(a: object):
    a is X  # same as `a is A[int]`
    a is Y  # same as `a is A[int]`
```

an alias of a builtin collection, `X = list[int]`, cannot be tested against a value that is typed by
a [type parameter](#testing-a-value-typed-by-a-type-parameter)

### testing a value typed by a type parameter

when the type of the value contains a type parameter, the test compares the type argument of the
call:

```by
def f[T](x: T) -> bool:
    return x is list[int]

f([1])  # True
f(["a"])  # False
```

transpiles to:

```python
@generic  # basedpython: reified
def f[T](x: T) -> bool:
    return (T == list[int])
```

this makes `T` a [reified type parameter](#reified-type-parameters-of-a-function), which needs python 3.12

### variance in a type test

each type argument is compared by the [variance](variance.md) of its type parameter, and a
[use-site projection](variance.md#use-site-variance) in the target is applied too:

```by
class A[in out T]:
    def __init__(self): ...

def f(a: A[*]):
    print(a is A[out int])  # True for an `A[bool]`
    print(a is A[int])  # False for an `A[bool]`, because `T` is invariant
```

when `b: A[out int] = a` is accepted, `a is A[out int]` is `True`

### narrowing by a type test

a test that passes narrows the value. a test that fails does not, because the value may have no
recorded type arguments:

```by
class A[T]:
    def __init__(self, t: T):
        self.v: list[T] = [t]

def f(x: A[int] | A[str]):
    if x is A[int]:
        reveal_type(x)  # A[int]
    else:
        reveal_type(x)  # A[int] | A[str]
```

### protocols

a protocol is tested member by member, against the annotations of the value's class:

```by
from typing import Protocol

class HasA[T](Protocol):
    a: T

class IntAttr:
    a: int

def f(x: object):
    x is HasA[int]  # True for an `IntAttr`
```

the type of an attribute has to match by the variance of the member. a method is tested by its
annotations: its parameters are contravariant and its return type is covariant

the test raises `TypeError` when python does not record the type of a member:

- an attribute that is declared inside a method. declare it in the class body instead:

    ```by
    class InitLevel:
        def __init__(self):
            self.a: int = 1

    InitLevel() is HasA[int]  # TypeError
    ```

- a parameter without an annotation, whose default is
    [evaluated at each call](mutable-defaults.md#what-inspectsignature-shows). annotate it instead:

    ```by
    class Foo: ...

    class Feeds[T](Protocol):
        def m(self, x: T) -> int: ...

    class TakesFoo:
        def m(self, x = Foo()) -> int:
            return 1

    def g(v: object):
        v is Feeds[Foo]  # TypeError for a `TakesFoo`
    ```

a [checked cast](cast.md#cast-raise-on-a-mismatch) runs no test when the type checker already accepts the value, so
`InitLevel() cast? HasA[int]` succeeds

### unions of one builtin collection

a parameter that is a union of specializations of one builtin collection can be tested:

```by
def f(data: list[int] | list[str]):
    if data is list[int]:
        print("ints")

f([1])
```

the caller passes the type argument, which it knows from the type of its own argument:

```python
@generic  # basedpython: reified
def f[__by_erased_0: (int, str)](data: list[__by_erased_0]):
    if isinstance(data, list) and __by_erased_0 == int:
        print("ints")

f[int]([1])
```

a function that only passes the parameter on, `def g(data: list[int] | list[str]): f(data)`,
passes the type argument on too

the test is an `erased-type-check` error when:

- the target python version is below 3.12
- the specializations differ in more than one type argument, as in
    `dict[str, int] | dict[bool, str]`
- the union has another member, as in `list[int] | list[str] | None`
- the collections are different, as in `list[int] | set[int]`. test against `list` instead
- python calls the function itself, as it does an `__init__` or an `__add__`
- the function is a `classmethod`, a setter of a `property`, or the implementation of an overloaded
    function, or a decorator such as `cache` replaces it

when the type of the called function is not known, the type argument is not passed, and the test
raises:

```text
TypeError: f() cannot tell which specialization it was given: the argument's type arguments
are erased at runtime, and the call site did not record them
```

### the `erased-type-check` error

besides builtin collections, the rule reports two other kinds of target. one is a class that
cannot be subscripted on the target python version, such as `array.array` before 3.12 and
`memoryview` before 3.14:

```by
import array

# with a target python version below 3.12
def f(x):
    return x is array.array[int]  # error: cannot be subscripted

def g(x):
    return x is array.array  # ok
```

the other is a class that may not exist when the test runs, because it is imported only for type
checking or only on some paths. this applies to targets without type arguments too:

```by
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from decimal import Decimal

def f(x) -> bool:
    return x is Decimal  # error: `Decimal` is not bound when it runs
```

it is also an error when an `else:` of the `TYPE_CHECKING` block binds the name to something else

## reified type parameters of a function

a function can use its type parameter as a value:

```by
def f[T]():
    print(T)

f[int]()  # <class 'int'>
```

the type argument is passed to the function at runtime. it can be left out when it is
[inferred](#inferred-type-arguments)

this makes `T` a reified type parameter. the other type parameters are removed from the call, see
[explicit generic calls](generic-calls.md). a class can have them too, see
[reified type parameters of a class](#reified-type-parameters-of-a-class)

reified type parameters need python 3.12, or 3.13 when one has a default. they are an error with an
older target

### what the value is

the value is the type argument, which is not always a class: `f[1]`, `f[None]` and `f[int | str]`
are all valid. so `T` has the type `TypeForm[T]`. it can be printed, compared, tested against with
`is`, and passed on, as in `g[T]()` and `list[T]`. it cannot be used as a class:

```by
def f[T: int](x: object):
    print(x is T)  # ok
    T()  # error: not-callable
    T.__name__  # error: missing-attribute
    isinstance(x, T)  # error: invalid-argument-type
    c: type[T] = T  # error: invalid-assignment
```

to use it as a class, check that it is one with `isinstance(T, type)`:

```by
class Base:
    def __init__(self, x: int): ...

def make[T: Base]() -> object:
    if isinstance(T, type):
        T()  # error: no argument for `x`
        return T(1)  # ok
    return None
```

a call of `T` is checked against its bound. a subclass whose constructor needs other arguments raises
`TypeError` at runtime

`getattr(T, name)` is only allowed with a default, `getattr(T, name, None)`

### the `reified` keyword on a function

a type parameter is reified when the body uses it as a value. `reified` makes it reified in any
case, so that it is part of the signature:

```by
def f[reified T](t: T):
    print(t)
```

it can also be used for variadics, `reified *Ts`, and keyword packs, `reified **Kwargs`. it is an
error on a type alias or a `type def` (`invalid-reified-type-param`), and together with `out` or `in`
(`invalid-variance-declaration`)

an editor shows an inlay hint for a type parameter that is reified without the keyword

### inferred type arguments

a call without type arguments passes the ones that the type checker infers:

```by
def f[T](t: T):
    print(T)

f(int("1"))  # <class 'int'>
f("")  # typing.Literal['']
```

the type of a literal is a literal type, and not a class. to pass `int`, write `f[int](1)`. a `float`
or `complex` literal passes its class

when the type argument cannot be inferred or written at the call, it is an error
(`unspecialized-reified-generic`):

```by
def f[T](t: object):
    print(T)

f[int](1)  # ok
f(1)  # error: `T` is not in the parameters

def g[T](t: T):
    print(T)

def local():
    class Hidden: ...
    g(Hidden())  # error: `Hidden` is local to a function

args = (1,)
g(*args)  # error: unpacked arguments

class K: ...

def shadowed(v: K):
    K = 5
    g(v)  # error: `K` is another variable here
```

when the call may run one of several functions, each is passed the same type arguments. it is an
error when they are solved differently:

```by
class Left:
    def kind[T](self, data: list[T]) -> object:
        return T

class Right:
    def kind[T](self, data: list[T]) -> object:
        return T

class Whole:
    def kind[T](self, data: T) -> object:
        return T

def f(side: Left | Right):
    side.kind([1])  # ok

def g(side: Left | Whole):
    side.kind([1])  # error: `T` is `int` for one and `list[int]` for the other
```

a function that has reified type parameters, or an instance whose `__call__` does, is not a plain
callable, which is called without type arguments:

```by
def kind[T](data: list[T]) -> object:
    return T

a: (list[int]) -> object = kind  # error: invalid-assignment
b: (list[int]) -> object = kind[int]  # ok
```

when the argument is a union and the type parameter is part of the return type, the type argument is
the member that the argument is at runtime:

```by
def twice[T](t: T) -> tuple[T, T]:
    print(T)
    return t, t

def g(t: int | str):
    twice(t)

g(1)  # <class 'int'>
g("a")  # <class 'str'>
```

when it is not part of the return type, the type argument is the whole union, `int | str`

see [a union argument](generic-calls.md#a-union-argument)

a default is used when nothing else determines the type argument:

```by
def d[T = int]():
    print(T)

d()  # <class 'int'>
d[str]()  # <class 'str'>
```

### type arguments by name

type arguments can be [given by name](kw-subscript.md#generic-functions):

```by
def pair[T, U = str]() -> object:
    return (T, U)

pair[U=int, T=bytes]()  # (bytes, int)
pair[T=bytes]()  # (bytes, str)
```

when the call reaches an override with other names for its type parameters, they are matched by
position. [keyword-only](type-param-separators.md) type parameters are matched by name

### testing against a type parameter

`x is T` gives the same result as a test with the type argument written in its place, including for
[generic classes](#type-tests):

```by
from collections.abc import Sequence

class Out[out T]: pass

def check[T](x: object) -> bool:
    return x is T

check[int](1)  # True
check[Out[Sequence[str]]](Out[str]())  # True
check[(int, str)]((1, "a"))  # True
```

- classes of the standard library are related as their stubs declare. `str` is a `Sequence[str]`, but
    `int` is not a `numbers.Number`, which is only registered at runtime
- a value that records no type arguments gives `False`
- a test that fails does not narrow the value

a type argument that cannot be tested at runtime is an `erased-type-check` error. these are a
`NewType`, a `TypedDict`, `LiteralString`, `Any`, and a callable type with a signature:

```by
from typing import NewType

UserId = NewType("UserId", int)

def check[T](x: object) -> bool:
    return x is T

check[UserId](1)  # error: erased-type-check
```

### a type parameter the body forwards

a type parameter is also passed at runtime when the body only uses it in another call that needs it:

```by
class Box[T]:
    init(var t: T)

def wrap[T](t: T) -> object:
    return Box(t)  # → Box[T](t)

print(wrap(1) is Box[1])  # True
```

such a function can still be used as an ordinary callable, for example with `map`. a call that
cannot determine the type argument is allowed, and `Box` then records nothing, as with
[type reification](#recorded-type-arguments)

when the parameter is passed to a reified function or class, the call has to determine it, as if it
were declared `reified`

a `classmethod`, and a method that forwards a type parameter of its class, pass nothing on

### reified variadics and keyword packs

a `*Ts` is the tuple of its type arguments, and a [`**Kwargs`](keyword-variadic.md) a dict:

```by
def f[T, *Ts]():
    print(T, Ts)

f[int, str, bool]()  # T is int, Ts is (str, bool)
f[int]()  # T is int, Ts is ()

def g[T, **Kwargs]():
    print(T, Kwargs)

g[int, foo=str]()  # T is int, Kwargs is {"foo": str}
```

they are never required, and are empty when nothing is given. they are inferred from `*args: *Ts` and
`**kwargs: **Kwargs`:

```by
def f[*Ts](*args: *Ts):
    print(Ts)

f(int("1"), str())  # (int, str)

def g[**Kwargs](**kwargs: **Kwargs):
    print(Kwargs)

g(a=1, b="x")  # {"a": int, "b": str}
```

a variadic can have a default, `*Ts = *tuple[int, str]`

in a `.py` or `.byi` file `**P` is a `ParamSpec`, which cannot be reified

### assignability of reified functions

a function with a reified type parameter is not a plain callable, because a call has to pass the
type argument:

```by
def f[T]():
    print(T)

c: () -> None = f  # error: invalid-assignment
```

an override has to accept every type argument that the base method accepts:

```by
class A:
    def f[T](self):
        print(T)

class B(A):
    override def f[T, U](self):  # error: incompatible-method-override
        print(T, U)
```

it is also an error when the override:

- has a narrower bound
- is not reified, but the base method is
- is reified without defaults, but the base method is not

the names of the type parameters can be different

### output for a function

```by
def f[T](t: object):
    return isinstance(T, type) and isinstance(t, T)

f[int](1)
```

transpiles to:

```python
@generic  # basedpython: reified
def f[T](t: object):
    return isinstance(T, type) and isinstance(t, T)

f[int](1)
```

`generic` is a helper that is added to the output. the function keeps its `__name__` and other
attributes, and can be pickled. python code can call it as `f[int](1)` too

- giving too many type arguments, or leaving out a required one, raises `TypeError`
- a subscript with a keyword becomes a method call: `f[int, foo=str]()` is
    `f.__getitem__(int, foo=str)()`
- `by transpile --reverse` turns the function back into `def f[T]`. it uses the comment to recognize
    it, so a function that was decorated by hand is not changed

### limitations of reified functions

- a `classmethod` cannot have reified type parameters (`reified-classmethod`). neither can
    `__init_subclass__` and `__class_getitem__`. a `staticmethod` can
- after a decorator that returns another callable, the function cannot be subscripted
- a `.py` file can only subscript a function that is defined in a `.by` file. subscripting any other
    is a `not-subscriptable` error
- every call has a cost, because the function is rebuilt with its type arguments
- [`by compile`](compilation.md) does not compile the function, which stays interpreted

## reified type parameters of a class

a method can use a type parameter of its class as a value. each instance keeps the type argument
that it was created with:

```by
class Box[T]:
    def kind(self) -> object:
        return T

Box[int]().kind()  # int
Box[str]().kind()  # str
```

this makes `T` a reified type parameter of the class. it needs the same python versions as a
[reified function](#reified-type-parameters-of-a-function)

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
it can be called. see [what the value is](#what-the-value-is)

### where a class type parameter can be used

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

### creating an instance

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

### the `reified` keyword on a class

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

### variance of a reified class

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

for the same reason, a call with a [union argument](generic-calls.md#a-union-argument) is solved once for the whole
union. to choose by the argument, [name the specializations](generic-calls.md#choosing-between-type-arguments)

### inheriting from a reified class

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

### output for a class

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

### differences from an ordinary generic class

at runtime `A[int]` is a subclass of `A`, and not a `typing` alias. `isinstance(a, A)`,
`class B(A[int])` and `__slots__` work as usual, and `__init_subclass__` is not called for it. but:

- `typing.get_origin(A[int])` is `None`, and `typing.get_args(A[int])` is empty
- instances can be pickled, but the class `A[int]` cannot
- `type(x)` is different for an `A[int]` and an `A[str]`. two instances of a `@dataclass` are
    therefore not equal when their type arguments differ
- [`by compile`](compilation.md) does not compile a reified class, which stays interpreted
