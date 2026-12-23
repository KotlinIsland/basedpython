# defaults that initialise type parameters

the default of a parameter can determine a type parameter. a call that leaves the argument out
solves the type parameter from the default, as if the default had been passed:

```by
def f[T](t: T = 1) -> T:
    return t

one = f()  # `1`
a = f("a")  # `"a"`
```

the default has to fit at least one specialization of the annotation. it does not have to fit
all of them

the feature only affects type checking. the program runs the same

## with other arguments

the default is combined with the arguments that were passed:

```by
def pair[T](first: T, second: T = 1) -> T:
    return first

either = pair("a")  # `"a" | 1`
```

when the other arguments determine a type that the default does not fit, the call is an
`invalid-argument-type` error:

```by
def first[T](items: list[T], fallback: T = 0) -> T:
    return items[0] if items else fallback

def _(names: list[str]):
    name = first(names, "")  # ok
    name = first(names)  # error: `T` is `str`, and `0` is not a `str`
```

`[1]` as a default for `list[T]` is a `list[int]`, so it only fits when `T` is `int`:

```by
def first_or[T](value: T, fallback: list[T] = [1]) -> list[T]:
    return fallback

first_or(2)  # `list[int]`
first_or("a")  # error: `[1]` is not a `list[str]`
```

## unpacked arguments

when an unpacked argument may be too short to reach the parameter, the default is combined with
the unpacked type:

```by
def f[T](t: T = 1) -> T:
    return t

def _(maybe: tuple[()] | tuple[str]):
    x = f(*maybe)  # `str | 1`, because `f(*())` is `f()`
```

## class type parameters

the defaults of a constructor determine the type parameters of the class:

```by
class Box[T]:
    def __init__(self, item: T = 1):
        self.item = item

    def replace(self, item: T = 1) -> T:
        return item

numbers = Box()  # `Box[int]`
words = Box("a")  # `Box[str]`
```

in a method call the type parameters of the class are already known, so the default is checked
against them:

```by
def _(box: Box[str]):
    word = box.replace()  # error: the default `1` is not a `str`

empty = Box[str]()  # error: the default `1` is not a `str`
```

## `some` parameters

the default of a [`some`](sound-types.md) parameter determines its type in the same way. so does
the default of another parameter that uses that type:

```by
def f(n: some int = 1, m: n = 2) -> n:
    return n

n = f(m=5)  # `5 | 1`
```

## inherited defaults

an override that [inherits a default](inherited-defaults.md) solves it with its own annotation:

```by
class A:
    def f(self, a: int = 1) -> int:
        return a

class B(A):
    override def f[T](self, a: T) -> T:
        return a

one = B().f()  # `1`
```

## overrides, protocols and overloads

a call of `a.m()` on an `A` solves `T` from the default that `A.m` declares, so an override needs
a default of the same type:

```by
class A:
    def m[T](self, t: T = 1) -> T:
        return t

class B(A):
    override def m[T](self, t: T = "a") -> T:  # error: incompatible-method-override
        return t
```

the same applies to an implementation of a protocol, and to a function passed where a callable
protocol is expected. an overload implementation whose default does not fit the default of the
overload is an `inconsistent-overload-implementation` error

## passing the function on

a function with such a default can be passed where a callable without the parameter is expected. a
`ParamSpec` that forwards the parameters keeps the default:

```by
from collections.abc import Callable

def g[T](t: T = 1) -> T:
    return t

def call[R](f: Callable[[], R]) -> R:
    return f()

one = call(g)  # `1`
```

a call of a `functools.partial` that leaves the parameter out combines the default with the
arguments that the `partial` binds

## invalid defaults

a default that fits no specialization is an `invalid-parameter-default` error. a type parameter
of an enclosing function cannot be determined by a default:

```by
def bounded[T: str](t: T = 1): ...  # error: `1` is never a `str`

def outer[T](value: T):
    def inner(t: T = 1): ...  # error: `T` belongs to `outer`
```

a default whose own type contains the type parameter is also an error. an
[inherited default](inherited-defaults.md) that does not fit is reported on the override

a `...` default in a stub, an `@overload`, an `@abstractmethod`, a protocol member or a
declaration under `if TYPE_CHECKING:` does not determine anything

## limitations

the default is not checked when a function is used as a callable type, in an assignment such as
`c: Callable[[], str] = g` or as an argument. a call that solves the type parameter to a type that
the default does not fit is accepted:

```by
from collections.abc import Callable

def wrap[T](value: T, values: list[T] = [1]) -> list[T]:
    return values

def call(f: Callable[[str], list[str]]) -> list[str]:
    return f("a")

call(wrap)  # accepted, but it returns `[1]`
```
