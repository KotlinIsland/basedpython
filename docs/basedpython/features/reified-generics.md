# reified type parameters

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
[reified class type parameters](reified-class-generics.md)

reified type parameters need python 3.12, or 3.13 when one has a default. they are an error with an
older target

## what the value is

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

## the `reified` keyword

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

## inferred type arguments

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

a default is used when nothing else determines the type argument:

```by
def d[T = int]():
    print(T)

d()  # <class 'int'>
d[str]()  # <class 'str'>
```

## type arguments by name

type arguments can be [given by name](kw-subscript.md#generic-functions):

```by
def pair[T, U = str]() -> object:
    return (T, U)

pair[U=int, T=bytes]()  # (bytes, int)
pair[T=bytes]()  # (bytes, str)
```

when the call reaches an override with other names for its type parameters, they are matched by
position. [keyword-only](type-param-separators.md) type parameters are matched by name

## type tests

`x is T` gives the same result as a test with the type argument written in its place, including for
[generic classes](parametric-type-tests.md):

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

## a type parameter the body forwards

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
[type reification](type-reification.md)

when the parameter is passed to a reified function or class, the call has to determine it, as if it
were declared `reified`

a `classmethod`, and a method that forwards a type parameter of its class, pass nothing on

## variadics and keyword packs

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

## assignability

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

## transpilation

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

## limitations

- a `classmethod` cannot have reified type parameters (`reified-classmethod`). neither can
    `__init_subclass__` and `__class_getitem__`. a `staticmethod` can
- after a decorator that returns another callable, the function cannot be subscripted
- a `.py` file can only subscript a function that is defined in a `.by` file. subscripting any other
    is a `not-subscriptable` error
- every call has a cost, because the function is rebuilt with its type arguments
- [`by compile`](compilation.md) does not compile the function, which stays interpreted
