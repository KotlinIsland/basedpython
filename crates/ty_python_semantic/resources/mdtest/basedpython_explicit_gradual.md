# basedpython: explicit gradual types

in a `.by` file only what is written as gradual is gradual. `...` is the parameter list nothing is
known about, `*: T` is any number of `T`, and `dynamic` is what opts out of checking

```toml
[environment]
python-version = "3.13"
```

## `(...) -> R` is every callable returning `R`

any parameter list is accepted, and as nothing is known about it there is no call to make:

```by
def takes(f: (...) -> object):
    reveal_type(f)  # revealed: (...) -> object
    f()  # error: [call-to-function-with-unknown-signature]
    f(1)  # error: [call-to-function-with-unknown-signature]

def one(a: int) -> str:
    return ""

def named(*, key: str) -> None: ...

takes(one)
takes(named)
takes(print)
```

the return type is checked as it is in any other callable type:

```by
def returns_int(f: (...) -> int): ...

def text(a: int) -> str:
    return ""

returns_int(text)  # error: [invalid-argument-type]
```

it is not assignable to a callable with parameters of its own:

```by
def narrowed(f: (...) -> int):
    g: (int) -> int = f  # error: [invalid-assignment]
```

it says nothing of the parameters a lambda takes, so they are as unknown as where nothing is
expected of the lambda.

```by
from functools import cache

def same[Fn: (...) -> object](fn: Fn) -> Fn:
    return fn

upper: (...) -> str = lambda s: s.upper()
increment = same(lambda x: x + 1)
cached = cache(lambda x: x + 1)
cached(1)
```

## `...` is only ever the whole of a parameter list

```by
def f(
    # error: [invalid-type-form] "`...` is a whole parameter list, not a type"
    a: (int, ...),
    # error: [invalid-type-form] "`...` is a whole parameter list, not a type"
    b: (int, ...) -> None,
    # error: [invalid-type-form] "`...` is a whole parameter list, not an element of a tuple"
    c: tuple[int, ...],
): ...
```

## `(*: *, **: *) -> R` writes it out

```by
from ty_extensions import static_assert
from ty_extensions._internal import is_equivalent_to

static_assert(is_equivalent_to((...) -> int, (*: *, **: *) -> int))
```

## an unknown tail after known parameters

every callable of this type takes an `int` first. what else it takes is not known, so it cannot be
called

```by
def none() -> int:
    return 1

def one(a: str) -> int:
    return 1

def two(a: int, b: str) -> int:
    return 1

a: (int, *: *, **: *) -> int = two
b: (int, *: *, **: *) -> int = none  # error: [invalid-assignment]
c: (int, *: *, **: *) -> int = one  # error: [invalid-assignment]

def f(g: (int, *: *, **: *) -> int):
    reveal_type(g)  # revealed: (int, *: *, **: *) -> int
    g(1)  # error: [call-to-function-with-unknown-signature]
    top: (...) -> int = g
    more: (int, str, *: *, **: *) -> int = g  # error: [invalid-assignment]
    known: (int) -> int = g  # error: [invalid-assignment]
```

## `*` in one half of a parameter list

`*: *` takes any number of arguments of any type, so a function that takes only `int`s is not one

```by
class A[**Kwargs]: ...

def ints(*args: int) -> int:
    return 1

a: (*: *) -> int = ints  # error: [invalid-assignment]

def f(b: (*: *) -> int, c: (**: *) -> int, d: A[**=*], e: (*: *)):
    reveal_type(b)  # revealed: (*args: object) -> int
    reveal_type(c)  # revealed: (**kwargs: object) -> int
    reveal_type(d)  # revealed: A[**=object]
    reveal_type(e)  # revealed: (*: object)
```

## `Callable[dynamic, R]` takes any arguments

```by
def takes(f: Callable[dynamic, int]):
    reveal_type(f)  # revealed: Callable[Any, int]
    reveal_type(f())  # revealed: int
    reveal_type(f(1, key="a"))  # revealed: int
    g: (int) -> int = f  # ok

def one(a: int) -> int:
    return a

def any_arguments(*args: object, **kwargs: object) -> int:
    return 1

unchecked: Callable[dynamic, int] = one  # ok
takes(any_arguments)
```

## any number of unchecked arguments

`*: dynamic` is any number of arguments, each of which is unchecked. a callable has to accept every
number of them, so one that takes a single argument does not:

```by
def takes(f: (*: dynamic, **: dynamic) -> None):
    f()
    f(1, "a", key=b"")

def any_arguments(*args: object, **kwargs: object) -> None: ...

def one(a: int) -> None: ...

def texts(*args: str, **kwargs: str) -> None: ...

takes(any_arguments)
takes(texts)
takes(one)  # error: [invalid-argument-type]
```

## `*dynamic` leaves the number of arguments unchecked too

```by
def takes(f: (*: *dynamic, **: **dynamic) -> None):
    reveal_type(f)  # revealed: Callable[Any, None]
    f()
    f(1, key="a")

def one(a: int) -> None: ...

def any_arguments(*args: object, **kwargs: object) -> None: ...

unchecked: (*: *dynamic, **: **dynamic) -> None = one  # ok
takes(any_arguments)
```

after a parameter that is known, the rest is unchecked:

```by
def prefixed(f: (int, *: *dynamic, **: **dynamic) -> None):
    f(1)
    f(1, "a", key=b"")
    f("a")  # error: [invalid-argument-type]
    f()  # error: [missing-argument]

def int_and_text(a: int, b: str) -> None: ...

def text(a: str) -> None: ...

prefixed(int_and_text)
prefixed(text)  # error: [invalid-argument-type]
```

## one gradual half

`*: *dynamic` by itself leaves the positional parameters unknown, and says that there are no others

```by
def positional(a: int, b: str) -> int:
    return 1

def keyword(*, k: int) -> int:
    return 1

a: (*: *dynamic) -> int = positional
b: (int, *: *dynamic) -> int = positional
c: (str, *: *dynamic) -> int = positional  # error: [invalid-assignment]
d: (**: **dynamic) -> int = keyword
e: (*: *dynamic) -> int = keyword  # error: [invalid-assignment]
```

## an alias of `dynamic`

```by
type Unchecked = dynamic

class A[P: (...)]: ...

def f(a: A[Unchecked], b: Callable[Unchecked, int]):
    reveal_type(a)  # revealed: A[(*: *Any, **: **Any)]
    reveal_type(b)  # revealed: Callable[Any, int]
```

## a function whose parameters are gradual

```by
def anything(*args: *dynamic, **kwargs: **dynamic) -> int:
    return 1

def any_number(*args: dynamic, **kwargs: dynamic) -> int:
    return 1

a: (int) -> int = anything
b: (int, key: str) -> int = any_number
```

## a tuple of `dynamic` elements has a real length

```by
def f(elements: (*: dynamic), unknown: (*dynamic)):
    reveal_type(elements)  # revealed: (*: Any)
    reveal_type(unknown)  # revealed: (*Any)
    a: (int, str) = elements  # error: [invalid-assignment]
    b: (int, str) = unknown  # ok
    c: (*: int) = elements  # ok

def prefixed(rest: (int, *dynamic)):
    a: (int, str, bytes) = rest  # ok
    b: (str, str) = rest  # error: [invalid-assignment]
    c: () = rest  # error: [invalid-assignment]
```

## a parameter pack is given `dynamic` or `(...)`

```by
class Handler[P: (...)]:
    def call(self, *args: *P, **kwargs: **P) -> None: ...

def gradual(handler: Handler[dynamic]):
    handler.call(1, key="a")

def unknown(handler: Handler[(...)]):
    handler.call(1)  # error: [call-to-function-with-unknown-signature]
```

## `(...)` bounds a parameter pack

```by
def deco[P: (...), R](fn: (**P) -> R) -> (**P) -> R:
    return fn

@deco
def one(a: int) -> str:
    return ""

reveal_type(one(1))  # revealed: str
one("a")  # error: [invalid-argument-type]
```

## python files read `...` as the typing spec does

```py
from typing import Any, Callable

def f(callback: Callable[..., int], elements: tuple[Any, ...]):
    callback(1, key="a")
    a: Callable[[int], int] = callback
    b: tuple[int, str] = elements

def anything(*args: Any, **kwargs: Any) -> int:
    return 1

c: Callable[[int], int] = anything
```

## `explicit-gradual` reads a python file as a `.by` file is read

```toml
[environment]
python-version = "3.13"

[analysis]
explicit-gradual = true
```

```py
from typing import Any, Callable
from _basedpython_extensions import Repeating

def f(top: Callable[..., int], gradual: Callable[Any, int]):
    top()  # error: [call-to-function-with-unknown-signature]
    gradual(1, key="a")

def takes(callback: Callable[..., object]): ...
def one(a: int) -> str:
    return ""

takes(one)

def g(elements: tuple[Repeating[Any]], unknown: tuple[*Any]):
    a: tuple[int, str] = elements  # error: [invalid-assignment]
    b: tuple[int, str] = unknown
```

## `...` on its own

`(...)` is a parameter list. a `...` without its parentheses is how python writes unchecked
parameters, which is `dynamic` here

```by
class G[P: (...)]: ...

def ok[P: (...) = (...)](a: G[P], b: G[(...)], c: G[dynamic], d: (...) -> int): ...

# error: [invalid-type-form] "`...` on its own is not a parameter list"
def bound[P: ...](a: G[P]): ...

# error: [invalid-type-form] "`...` on its own is not a parameter list"
def default[P: (...) = ...](a: G[P]): ...

def f(
    a: G[...],  # error: [invalid-type-form] "`...` on its own is not a parameter list"
    b: (...,) -> int,  # error: [invalid-type-form] "`...` on its own is not a parameter list"
    c: Callable[..., int],  # error: [invalid-type-form] "`...` on its own is not a parameter list"
): ...
```

## a name in front of a `*`

```by
def f(a: (*args: *) -> int, b: (**kwargs: *) -> int):
    reveal_type(a)  # revealed: (*args: object) -> int
    reveal_type(b)  # revealed: (**kwargs: object) -> int
```

## a parameter list for one of several type parameters

```by
class PR[P: (...), R]: ...

def f(a: PR[(*: *, **: *), int], b: PR[(...), int]):
    reveal_type(a)  # revealed: PR[(...), int]
    reveal_type(b)  # revealed: PR[(...), int]
```

## a local that is a run

```by
var t: (*dynamic) = (1, "a")
reveal_type(t)  # revealed: (*Any)
```
