# parametric type tests

`x is C[args]` tests whether `x` is an instance of a specialized generic class:

```by
class Box[out T]:
    def __init__(self): ...

b: Box[int] = Box[int]()
b is Box[object]  # True, because `Box` is covariant and `int` is a subtype of `object`
```

`isinstance(b, Box[object])` raises `TypeError` in python. see [`is`](identity-swap.md) for tests
against a type without type arguments. `===` and `!==` still compare identity

## what can be tested

the test reads the type arguments that were recorded at runtime:

| target                             | how it is tested                                                                 |
| ---------------------------------- | -------------------------------------------------------------------------------- |
| a generic class of the project     | by the [type arguments recorded](type-reification.md) when the value was created |
| a [protocol](#protocols)           | by the annotations of the value's class                                          |
| `tuple[int, str]`                  | by testing each element                                                          |
| `list`, `dict`, `set`, `frozenset` | an error, except for the two cases below                                         |

```by
class A[T]: ...

def f(a: object):
    a is A[int]  # ok
    a is list[int]  # error: erased-type-check
```

a list does not record the type of its elements, so a test against `list[int]` is an error. it
is allowed when the function knows the type argument from its call:

- the value is typed by a [type parameter](#type-parameters)
- the value is a [union of specializations](#unions-of-one-builtin-collection), such as
    `list[int] | list[str]`

a value with no recorded type arguments does not pass a test against a generic class

the test runs even when its result is known from the types. it is then reported, as
`redundant-type-test` when it is always true, and as `non-overlapping-type-test` when it is always
false

### aliases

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
a [type parameter](#type-parameters)

## type parameters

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

this makes `T` a [reified type parameter](reified-generics.md), which needs python 3.12

## variance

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

## narrowing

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

## protocols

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

a [checked cast](checked-cast.md) runs no test when the type checker already accepts the value, so
`InitLevel() cast? HasA[int]` succeeds

## unions of one builtin collection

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

when the type of the called function is not known, the type argument is not passed, and the test
raises:

```text
TypeError: f() cannot tell which specialization it was given: the argument's type arguments
are erased at runtime, and the call site did not record them
```

## the `erased-type-check` error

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
