# fluid specializations

the type arguments of a new object are not final. using the object can change them, for as
long as the type checker can see every use of it:

```python
a = [1]
reveal_type(a)  # list[int]

a.append("x")   # ok
reveal_type(a)  # list[int | str]
```

this applies to generic classes of your own too:

```python
class A[T]:
    def __init__(self, t: T): ...
    def x(self) -> T: ...

def foo(a: A[object]): ...

a = A(1)
reveal_type(a.x())  # Literal[1]

foo(a)              # `a` is an `A[object]` from here on
reveal_type(a.x())  # object
```

it applies to `.py` and `.by` files, and does not change the transpiled output

## which variables are fluid

a variable is fluid when all of these are true:

- it is assigned once, without an annotation
- the value is a collection literal, or a direct call of a constructor
- the call does not give the type arguments. `list[int]([1])` is not fluid

## what a use does

| use                                                                 | effect                                             |
| ------------------------------------------------------------------- | -------------------------------------------------- |
| reading: `a[0]`, iteration, a method that does not take the element | none                                               |
| a method call or `a[0] = x` with a value that does not fit          | adds the type of the value                         |
| passing `a` where a type such as `list[int \| str]` is declared     | `a` gets the declared type arguments, and is fixed |
| anything else, such as `b = a`, `[a]` or `f = a.append`             | `a` is fixed with the type arguments that it has   |

once the type is fixed, a value that does not fit is an error:

```python
a = [1]
a.append("x")
b = a          # `a` is fixed as list[int | str]
a.append(b"")  # error: expected `int | str`, found `Literal[b""]`
```

a call argument, an annotated assignment and a `return` all have a declared type. when `a`
cannot have the declared type, that is an error and the type of `a` does not change

### calls that do not fix the type

passing `a` to a parameter that does not mention its type arguments has no effect, as in
`print(a)` and `len(a)`. neither does a generic parameter such as `list[T]`:

```python
def f1[T](a: list[T]): ...
def f2(a: list[int | str]): ...

a = [1]
f1(a)
reveal_type(a[0])  # int
f2(a)
reveal_type(a[0])  # int | str
```

unless the result of the call uses the same type parameter. the result could be the same list,
so the type is fixed when the result is kept:

```python
def f[T](t: list[T]) -> list[T]:
    return t

a = [1]
x = f(a)       # `a` is fixed as list[int]
a.append("s")  # error

b = [1]
f(b)           # the result is not used
b.append("s")  # ok
```

a constructor counts as returning its instance:

```python
class Box[T]:
    def __init__(self, items: list[T]):
        self.items = items

xs = [1]
b = Box(xs)     # `xs` is fixed as list[int]
xs.append("s")  # error
```

when the result can only read the elements, as a `Sequence` does, the type is not fixed. the
type of the result follows that of the variable:

```python
from typing import Sequence

def s[T](t: list[T]) -> Sequence[T]:
    return t

a = [1]
b = s(a)
a.append("x")
reveal_type(b)  # Sequence[int | str]
```

`Any` as a type argument is a declared type like any other: `Future()` passed to a
`Future[Any]` parameter becomes `Future[Any]`

### several uses in one statement

the uses in a statement take effect in the order that python evaluates them:

```python
def keep[T](t: list[T], other: object) -> list[T]:
    return t

def widen(a: list[int | str]):
    a.append("s")

ys = [1]
kept = keep(ys, widen(ys))  # error: `ys` is already fixed as list[int]
```

### the constructor call limits the type

the type arguments can only become ones that the constructor call allows:

```python
from collections.abc import Callable

class Handler[T]:
    def __init__(self, f: Callable[[T], None]): ...
    def handle(self, t: T): ...

def takes_int(x: int): ...

h = Handler(takes_int)
h.handle("x")  # error: a `Handler[int | str]` cannot be made from `takes_int`
```

## empty collections

the type of an empty collection comes from what is put into it. if nothing has been put in, it
comes from a read with a declared type:

```python
names = []
first: str = names[0]
reveal_type(names)  # list[str]
```

a later read that expects another type is an error

## literal types

in an invariant type argument, a literal type is widened: `[1]` is a `list[int]`. in a
covariant one it is kept:

```python
class Covariant[T]:
    def __init__(self, v: T): ...
    def get(self) -> T: ...

c = Covariant(1)
reveal_type(c)  # Covariant[Literal[1]]
```

## uses in nested scopes

a use inside a function or lambda takes effect where the function is defined:

```python
import threading
from concurrent.futures import Future

fut = Future()
threading.Thread(target=lambda: fut.set_result(1)).start()
reveal_type(fut)  # Future[int]
```

if the function returns the variable, or uses it in another way that would fix its type, the
type is fixed where the function is defined

## instance attributes

an instance attribute is fluid when one method assigns it, and the class body does not
mention it. the uses in all of the methods count:

```python
from concurrent.futures import Future

class Worker:
    def __init__(self):
        self.done = Future()

    def finish(self, value: int):
        self.done.set_result(value)

    def wait(self) -> int:
        return self.done.result()  # `self.done` is a Future[int]
```

## class attributes

a collection that is assigned once in a class body is fluid in the methods of the class, which
use it through `self` or `cls`. outside the class, its type is fixed:

```python
class Pipeline:
    middleware = []  # list[str]

    def first(self) -> str:
        return self.middleware[0]

Pipeline.middleware.append(1)  # error: expected `str`
```

a method that assigns the attribute through `self` ends this, because the instance then has
its own

a subclass has to use the same type:

```python
class Strict(Pipeline):
    middleware = [1]  # error: `list[int]` is not assignable to `list[str]`

class Annotated(Pipeline):
    middleware: list[int] = []  # error: [incompatible-attribute-override]
```

## the type elsewhere

a nested function and other modules see the final type of the variable. for an empty collection
that nothing is put into, that is `list[Unknown]`

## limitations

- a use in another module, or through a `global` declaration, is not counted
- an instance attribute only counts uses through the first parameter of a method. `other.done`,
    and `self.done` in a lambda, are not counted. for a class attribute, neither are uses
    through the name of the class or in the methods of a subclass
- a use that more than one assignment can reach, such as one after an `if` that assigns the variable
    in both branches, does not change the type. the variable is a union of what the assignments
    give it, so a list on one path and `None` on the other is a `list[int] | None`, and
    `append("a")` is an error on it even after `if rows is not None`. annotate the variable to
    give it a wider type
- in a loop, a use affects the whole loop, including the lines above it
- a value added to its own collection is only counted once: after `a.append([a[0]])` in a loop,
    `a` is a `list[int | list[int]]`
