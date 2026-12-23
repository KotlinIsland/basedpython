# basedpython: generics without type arguments

a generic annotated without its type arguments is its top, the type of every specialization of it:
`list` is `list[*]`. what comes out of it is an `object`, and nothing can be put in

```toml
[environment]
python-version = "3.13"
```

## a bare class

```by
def f(a: list, b: dict):
    reveal_type(a)  # revealed: list[*]
    reveal_type(a[0])  # revealed: object
    reveal_type(b)  # revealed: dict[*, *]
    a.append(1)  # error: [invalid-argument-type]

f([1], {"a": 1})
f(["a"], {1: b""})
```

## putting something in

the error says how to give the class its type arguments

```by
def f(a: list):
    a.append(1)  # snapshot: invalid-argument-type
```

```snapshot
error[invalid-argument-type]: Argument to bound method `list.append` is incorrect
 --> src/mdtest_snippet.by:2:14
  |
2 |     a.append(1)  # snapshot: invalid-argument-type
  |              ^ Expected `Never`, found `1`
help: The type arguments of `list[*]` are not known here. Write them, or write `dynamic` for one to leave it unchecked
info: Method defined here
    --> stdlib/builtins.byi:2697:18
     |
2697 |     override def append(self, object: Element, /):
     |                  ^^^^^^       --------------- Parameter declared here
```

## a covariant class is one of `object`

```by
from collections.abc import Sequence

def f(a: Sequence, b: tuple):
    reveal_type(a)  # revealed: Sequence[object]
    reveal_type(b)  # revealed: (*: object)
```

## a bare callable

```by
def f(callback: Callable):
    reveal_type(callback)  # revealed: (...) -> object
    callback()  # error: [call-to-function-with-unknown-signature]
```

## inside another type

```by
def f(a: list[list], b: list | None):
    reveal_type(a)  # revealed: list[list[*]]
    reveal_type(b)  # revealed: list[*] | None
```

## a default is taken

a type parameter with a default takes it, so a class whose type parameters all have one is complete:

```by
class A[T = int]:
    def get(self) -> T:
        raise NotImplementedError

def f(a: A):
    reveal_type(a)  # revealed: A[int]
    reveal_type(a.get())  # revealed: int
```

## some of the arguments

leaving out some type arguments is an error, as it is in python:

```by
def f(a: dict[str]): ...  # error: [invalid-type-arguments]
```

## python

a python file leaves the type arguments unknown, and `missing-type-argument` reports it:

```toml
[rules]
missing-type-argument = "error"
```

```py
def f(a: list):  # error: [missing-type-argument]
    reveal_type(a)  # revealed: list[Unknown]
```

## python with `explicit-gradual`

```toml
[analysis]
explicit-gradual = true

[rules]
missing-type-argument = "error"
```

```py
def f(a: list):
    reveal_type(a)  # revealed: list[*]
```

## a default that is gradual stays gradual

only the type argument that is left out is any type

```by
class A[S, T = dynamic]:
    s: S
    t: T

def f(a: A):
    reveal_type(a)  # revealed: A[out object, Any]
    reveal_type(a.s)  # revealed: object
    reveal_type(a.t)  # revealed: Any
```

## a type parameter whose default is the generic itself

```by
type A[T = A] = list[T]

def f(a: A): ...  # ok
```

## the target of a type test

```by
def f(o: object):
    if o is list:
        reveal_type(o)  # revealed: list[*]
```
