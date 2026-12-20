# fluid specializations

a binding like `a = [1]` or `a = A(1)` creates a generic instance whose specialization was
inferred rather than declared. while the type checker can see every observer of the value,
later uses of the binding may refine ("widen") the inferred specialization instead of being
checked against it

```python
a = [1]        # list[int]
a[0]           # int — a covariant operation, doesn't lock anything
a.append("x")  # no error — the specialization widens
a[0]           # int | str — the promoted element type accumulates while the binding is fluid
b = a          # the value escapes: lock
a[0]           # int | str
b[0]           # int | str
```

the same applies to constructor calls of user-defined generic classes:

```python
class A[T]:
    def __init__(self, t: T): ...
    def x(self) -> T: ...
    def y(self, t: T): ...

def foo(a: A[object]): ...

a = A(1)       # A[int]
a.x()          # int
foo(a)         # an invariant observer — locks the specialization to A[object]
a.x()          # object
```

a literal type is only widened where the parameter it fills is written through — an invariant or
contravariant one. a covariant parameter (a bivariant one counts as covariant) keeps the literal
it was inferred from, since nothing can read a different type back out of it:

```python
class Covariant[T]:
    def __init__(self, v: T): ...
    def get(self) -> T: ...

c = Covariant(1)  # Covariant[Literal[1]]
i = [1]           # list[int] — list is invariant in its element
```

> **note (performance):** an invariant element type is promoted (`a = [1]` is `list[int]`, not
> `list[Literal[1]]`). retaining literals there is the intended behavior, but literal-parametrized
> generics are currently too expensive in the cross-module constraint solver (~40x, ecosystem
> timeouts), so precision is traded for performance until that cost is addressed.

## motivation

variance fundamentally works on a system of observers. an invariant specialization must be
fixed because any number of observers may rely on it to insert or extract values. but while a
freshly created value has exactly one observer — the binding it was assigned to — the checker
can prove that every observer agrees on the specialization, and is free to refine it from
usage. we can say that `a` above was always an `A[object]` from the start; before the
specialization becomes rigid, the narrower intermediate types can be taken advantage of

this generalizes the inference that type checkers already perform for empty collection
literals (`x = []` followed by `x.append(1)`) to non-empty literals and constructor calls, and
makes it flow-sensitive

## semantics

a binding is a *fluid candidate* when it is a single unannotated name assignment whose value
is a collection literal or a direct constructor call (not an explicitly specialized one like
`A[int](...)`), and the inferred value is a generic instance. a class attribute a base class
declares is not unannotated: it takes the inherited declaration. each use of the binding is then
classified:

- *reads* — subscript loads, truthiness tests, iteration, read-only method calls — use the
    specialization solved from the events so far, and put nothing in
- *widening uses* — method calls and subscript stores whose arguments don't fit the current
    specialization — are not errors. the specialization at later uses becomes the union of the
    previous types and the promoted argument types
    (`a.append("x")` on `list[int]` gives `list[int | str]`). a use that is not valid even under
    the widened specialization is an error against the current one, and widens nothing
- *locking uses* — passing the value to a context whose declared type constrains the class
    typevars (a call argument, an annotated assignment, a return) — adopt the declared
    specialization, and the binding stops being fluid: later incompatible uses are errors again.
    a use whose value doesn't fit the declared type even then is an error, and adopts nothing
- *escapes* — any use the checker can't analyze (aliasing to another name, storing in a
    container, an un-called bound method, ...) — promote the current specialization and lock it

a type parameter widens whatever its variance: what a use puts into a contravariant one is
something it holds, as it is for an invariant one, so the values two uses put in accumulate

```python
class Bag[T]:
    def __init__(self, t: T): ...
    def add(self, t: T): ...

b = Bag(1)    # Bag[int]
b.add("a")    # Bag[int | str]
```

a widened or adopted specialization is always one the value could have been created as: the
constructor call has to give it where it is the call's declared type. `Bag(1)` only says that `T`
holds an `int`, but a handler made from a callback that takes an `int` says that `T` is at most
`int`, and widening it would hand the callback a `str`

```python
from collections.abc import Callable

class Handler[T]:
    def __init__(self, f: Callable[[T], None]): ...
    def handle(self, t: T): ...

def takes_int(x: int): ...

h = Handler(takes_int)  # Handler[int]
h.handle("x")           # error: the handler can't be widened to `Handler[int | str]`
```

the constructor's arguments are read under the specialization, so an empty list passed to a
parameter typed `list[T]` takes whatever a later use puts in

a subscript load declared to give a type, as an annotated assignment's value or a `return`'s,
bounds the element it gives from above, which decides an element nothing is put into. an element
something is put into is decided by what is put in, and a read expecting something else is an error
against it, as is a read expecting another type of the element than an earlier read. a load that
gives anything but an element (`names[1:]`), a call argument, and a read declared to give `object`,
a gradual type or a type variable bound nothing

```python
names = []
first: str = names[0]  # names: list[str]
```

a declared type with a gradual type argument counts as constraining the typevars: a parameter
typed `Future[Any]` relies on `Future[Any]` as much as one typed `Future[int]` relies on
`Future[int]`, so `fut = Future()` passed to it becomes `Future[Any]`. it can't widen past what
the creation allows, though: `h` above passed to a `Handler[Any]` adopts nothing, and still rejects
a `str`

contexts that are blind to the class typevars (e.g. `print(a)`, `len(a)`, a parameter typed
`object`) place no requirements on the specialization and don't lock the binding. neither do
parametric contexts: a generic function parameter like `list[T]` adapts to whatever the caller
provides, so it can never share a perspective on the specialization — only a concrete declared
type can lock one in

```python
def f1[T](a: list[T]): ...
def f2(a: list[int | str]): ...

a = [1]
f1(a)   # doesn't lock
a[0]    # int
f2(a)   # locks: the parameter is the concrete `list[int | str]`
a[0]    # int | str
```

however, a call whose return type mentions the typevars solved from the argument hands the
caller a new observer of the specialization — the result aliases the value — so it locks, to
exactly the view the observer received:

```python
def f[T](t: list[T]) -> list[T]:
    return t

def g[T](t: list[T]) -> int:
    return len(t)

a = [1]
xi = f(a)  # xi: list[int]; a locks to list[int] — xi is a surviving observer
g(a)       # T does not occur in the return type: no surviving observer, no lock
f(a)       # the result is discarded: the returned observer does not survive, no lock
```

a constructor call's result is the instance it constructs, though its `__init__` returns `None`, so
a constructor whose instance type shares a type variable with the parameter it's given the value
through is such an observer:

```python
class Box[T]:
    def __init__(self, items: list[T]):
        self.items = items

xs = [1]
b = Box(xs)  # xs locks to list[int]: b holds the same list
```

the uses in one statement see the binding as it is before the statement, so when two of them each
fix its type, the one python evaluates first fixes it and a later one is checked against that:

```python
def keep[T](t: list[T], other: object) -> list[T]:
    return t

def widen(a: list[int | str]) -> None:
    a.append("s")

ys = [1]
kept = keep(ys, widen(ys))  # error: widen is given ys as the list[int] keep locks it to
```

a covariant observer is the exception: it only ever reads from the value, so its perspective
stays valid under any future widening. the binding stays fluid, and the observer's type is
solved against the binding's eventual specialization

```python
from typing import Sequence

def s[T](t: list[T]) -> Sequence[T]:
    return t

a = [1]
b = s(a)      # b: Sequence[int] — whatever a's final type turns out to be
a.append(2)   # still fluid
a.append(3)
c = a         # the lock: a and c are list[int], agreeing with b's view
```

an invariant element type is promoted at creation time (`a = [1]` is `list[int]`) and accumulates
through widening events as promoted types — literal precision is currently traded for performance
there (see the note above); a covariant parameter keeps its literals

### uses in nested scopes

the checker can't tell when a function or lambda is called, so a use inside one takes effect
where it is defined: every use from that point on sees what it widens, and an escape inside it
locks the binding there. returning the value from it is such an escape, and so is a use that can't
tell which of several bindings it sees. its literal types are promoted, as a loop's are

```python
import threading
from concurrent.futures import Future

fut = Future()  # Future[Never]
threading.Thread(target=lambda: fut.set_result(1)).start()
fut             # Future[int]
fut.result()    # int — not `Never`, so the code after it is reachable
```

the nested scope itself sees the binding's public type, as does a method reading an instance
attribute

### instance attributes

an instance attribute that exactly one method assigns, and that the class body neither binds nor
declares, is fluid across the class. a use in any method takes effect where the attribute is
assigned:

```python
class Worker:
    def __init__(self) -> None:
        self.done = Future()   # Future[Never]

    def finish(self, value: int) -> None:
        self.done.set_result(value)

    def wait(self) -> int:
        return self.done.result()  # self.done is Future[int]
```

### class attributes

a collection a class body binds once is fluid across the class's methods, which use it through
`self` and `cls`, until a method assigns the attribute through `self`, shadowing it on the
instance. uses in the methods take effect where the class body binds it:

```python
class Pipeline:
    middleware = []           # list[str]

    def first(self) -> str:
        return self.middleware[0]

Pipeline.middleware.append(1)  # error: the class decided `list[str]`
```

a subclass that rebinds the attribute rebinds the one the base's methods use, so its binding is
declared the type they made, as an annotation in the base would declare it:

```python
class Strict(Pipeline):
    middleware = [1]  # error: `list[int]` is not a `list[str]`

class Annotated(Pipeline):
    middleware: list[int] = []  # error: incompatible override of `list[str]`
```

### the public type

the binding's public type — what nested scopes and post-lock uses see — is the solution at
the lock (or once every use is counted), so the flow-sensitive narrowing is always a refinement
of the public type. an empty creation that nothing widens, like `Future()` or `[]`, is gradual in
it (`Future[Unknown]`): other modules see the public type too, and the checker doesn't follow what
they do with it

## scope

this is a type-checking enhancement only: it changes no syntax and produces no transpiler
output, and it applies to plain python files as well as `.by` files

known limitations:

- uses in other modules are not tracked
- an instance attribute used through anything but a method's first parameter (`other.done`, or
    `self.done` inside a lambda) is not tracked, nor is a class attribute used through the class's
    name (`Pipeline.middleware`) or in a subclass's methods
- a use through a `global` declaration is not tracked
- a comprehension is treated like a nested function, though it runs where it is written
- a use whose binding is not unique (e.g. conditionally reassigned names) is not fluid
- a widening in a loop or a nested scope that feeds on its own result (`a.append([a[0]])`) doesn't
    settle on a type, and leaves the binding gradual
- inside a loop, a widening event is conservatively visible to every use in the loop,
    including uses that appear earlier in the source. a loop event may execute any number of
    times with different values, so its literal types are promoted wherever promotion applies at
    all (this also keeps self-feeding loops like `for n in nums: nums.add(n + 1)` convergent)
