# basedpython: fluid specializations

a binding like `a = [1]` or `a = A(1)` creates a generic instance whose specialization was inferred
rather than declared. while no other observer of the value exists, later uses of the binding may
refine ("widen") the inferred specialization instead of being checked against it. once the value
escapes to an observer that relies on the specialization, it is "locked": the escape's declared type
is adopted if there is one, and later incompatible uses are errors again

element types are promoted (`a = [1]` is `list[int]`, not `list[Literal[1]]`). retaining literals is
the intended behavior, but literal-parametrized generics are currently too expensive in the
cross-module constraint solver, so precision is traded for performance until that is addressed (see
the `TODO(perf)` notes in `fluid.rs` and the collection-literal inference)

this is a basedpython enhancement that also applies to plain python files

```toml
[environment]
python-version = "3.12"
```

## collection literals

the creation-time specialization uses the promoted element type. reads use the narrowed type,
widening uses are not errors — the promoted element type accumulates in the specialization at later
uses

```py
a = [1]
reveal_type(a)  # revealed: list[int]
reveal_type(a[0])  # revealed: int

a.append(2)
reveal_type(a)  # revealed: list[int]
reveal_type(a[0])  # revealed: int

a.append("a")
reveal_type(a)  # revealed: list[int | str]
```

## empty collections

an empty collection literal has no elements, so its creation-time specialization is `Never` — the
precise element type of an empty collection — rather than the gradual `Unknown`. later uses widen it
from there

```py
a = []
reveal_type(a)  # revealed: list[Never]

a.append(1)
reveal_type(a)  # revealed: list[int]

d = {}
reveal_type(d)  # revealed: dict[Never, Never]
```

the `Never` element type is flow-sensitive: the public type observed by uses that are not tracked
(e.g. a binding assigned in multiple branches) stays gradual, so widening through those uses is not
an error

```py
def _(flag: bool):
    if flag:
        a = []
    else:
        a = []

    # `a` has two bindings, so this use is not flow-sensitively tracked; the public type is gradual
    a.append(1)
    reveal_type(a)  # revealed: list[Unknown]
```

## constructor calls

```py
class A[T]:
    def __init__(self, t: T):
        self.t = t

    def x(self) -> T:
        return self.t

    def y(self, t: T): ...

def foo(a: A[object]): ...

a = A(1)
reveal_type(a)  # revealed: A[int]
reveal_type(a.x())  # revealed: int

# an invariant observer locks the specialization to its declared type
foo(a)
reveal_type(a)  # revealed: A[object]
reveal_type(a.x())  # revealed: object
```

## constructor calls in basedpython files

in a basedpython file a constructor call is inferred `final A`: the value it builds has *exactly*
the class named, never a subclass. that says nothing about the class's type arguments, so the
binding is as fluid as it is in a python file, and every widened view of it is just as exact

```by
class A[in out T]:
    def add(self, t: T): ...

a = A()
reveal_type(a)  # revealed: final A[Never]

a.add(1)
reveal_type(a)  # revealed: final A[int]

# the declared type of a later assignment is adopted, exactly as it is for a collection literal
b: A[int | str] = a
reveal_type(a)  # revealed: final A[int | str]
```

a container built by calling its class widens the same way a display of it does

```by
s = set()
s2: set[int | str] = s
reveal_type(s)  # revealed: final set[int | str]

d = dict()
d2: dict[str, int] = d
reveal_type(d)  # revealed: final dict[str, int]

e = []
e2: list[int | str] = e
reveal_type(e)  # revealed: list[int | str]
```

## contravariant method use widens

```py
class A[T]:
    def __init__(self, t: T):
        self.t = t

    def x(self) -> T:
        return self.t

    def y(self, t: T): ...

a = A(1)
reveal_type(a.x())  # revealed: int

a.y(object())
reveal_type(a.x())  # revealed: object
```

## a contravariant type parameter widens

a type parameter that the class only consumes is contravariant, and a use widens it the same way:
each argument is something put into the parameter, so the specialization accumulates them

```py
class Bag[T]:
    def __init__(self, t: T):
        self._items = [t]

    def add(self, t: T):
        self._items.append(t)

b = Bag(1)
reveal_type(b)  # revealed: Bag[int]

b.add(1)
reveal_type(b)  # revealed: Bag[int]

b.add("a")
reveal_type(b)  # revealed: Bag[int | str]
```

a declared type locks it as it locks any other

```py
def _():
    b = Bag(1)
    declared: Bag[int] = b
    b.add("a")  # error: [invalid-argument-type]
```

## widening stays within what the creation allows

a widened view is one the value could have been created as, so the call that created it has to
accept its arguments under that view. `Bag(1)` only says that `T` holds an `int`, but a handler made
from `takes_int` says that `T` is at most `int`: widening it to `Handler[int | str]` would hand
`takes_int` a `str`

```py
from collections.abc import Callable

class Handler[T]:
    def __init__(self, f: Callable[[T], None]):
        self.f = f

    def handle(self, t: T):
        self.f(t)

def takes_int(x: int) -> None: ...

h = Handler(takes_int)
# error: [invalid-argument-type] "Argument to bound method `Handler.handle` is incorrect: Expected `int`, found `Literal["x"]`"
h.handle("x")
reveal_type(h)  # revealed: Handler[int]
```

a declared type is adopted under the same condition

```py
h2 = Handler(takes_int)
# error: [invalid-assignment] "Object of type `Handler[int]` is not assignable to `Handler[int | str]`"
wider: Handler[int | str] = h2
```

a gradual declared type can't widen the parameter past what the creation allows either. handing the
handler to a `Handler[Any]` adopts nothing, so it still rejects a `str`

```py
from typing import Any

def wants_any(h: Handler[Any]) -> None: ...

h3 = Handler(takes_int)
wants_any(h3)
reveal_type(h3)  # revealed: Handler[int]
# error: [invalid-argument-type] "Argument to bound method `Handler.handle` is incorrect: Expected `int`, found `Literal["x"]`"
h3.handle("x")
```

nor can a use in a nested scope, which is checked against the binding's public type

```py
h4 = Handler(takes_int)

def later():
    # error: [invalid-argument-type] "Argument to bound method `Handler.handle` is incorrect: Expected `int`, found `Literal["q"]`"
    h4.handle("q")

reveal_type(h4)  # revealed: Handler[int]
```

nor a use of a narrowed binding

```py
class Tagged: ...

h5 = Handler(takes_int)
if isinstance(h5, Tagged):
    # error: [invalid-argument-type] "Argument to bound method `Handler.handle` is incorrect: Expected `int`, found `Literal["x"]`"
    h5.handle("x")
reveal_type(h5)  # revealed: Handler[int]
```

a literal that a use puts in is promoted only where the creation allows the promoted type. a pair
made from a callback that takes `Literal[1, 2]` is never one of `int`, so it keeps the literals it
is given, and its public type keeps them too

```py
from typing import Literal

class Pair[T]:
    def __init__(self, f: Callable[[T], None], t: T):
        self.f = f

    def put(self, t: T):
        self.f(t)

def takes_one_or_two(x: Literal[1, 2]) -> None: ...

p = Pair(takes_one_or_two, 1)
p.put(2)  # ok
reveal_type(p)  # revealed: Pair[Literal[1, 2]]
# error: [invalid-argument-type] "Argument to bound method `Pair.put` is incorrect: Expected `Literal[1, 2]`, found `Literal[3]`"
p.put(3)

q = Pair(takes_one_or_two, 1)

def later_put():
    # error: [invalid-argument-type] "Argument to bound method `Pair.put` is incorrect: Expected `Literal[1]`, found `Literal[3]`"
    q.put(3)
```

the creation's arguments are read under the view, as an annotated assignment would read them, so an
empty collection passed to the constructor takes whatever a use puts in

```py
class Box[T]:
    def __init__(self, items: list[T]):
        self.items = items

    def add(self, t: T): ...

b = Box([])
b.add(1)  # ok
reveal_type(b)  # revealed: Box[int]
```

## reads don't lock

covariant operations (subscript loads, truthiness tests, iteration, bare reads, read-only method
calls) neither widen nor lock the specialization

```py
a = [1]
a[0]
print(a)
len(a)

if a:
    pass

for x in a:
    reveal_type(x)  # revealed: int

a
a.pop()
reveal_type(a)  # revealed: list[int]

a.append("a")
reveal_type(a)  # revealed: list[int | str]
```

## a typed read bounds what nothing is put into

a subscript read declared to give a type, as an annotated assignment's value or a `return`'s, bounds
the element it gives from above. an empty collection nothing is put into is inferred to hold what
its reads expect

```py
def first_name() -> str:
    names = []
    name: str = names[0]
    reveal_type(names)  # revealed: list[str]
    return name
```

what is put in decides the element, and a read that expects something else is reported against it

```py
def counts() -> None:
    values = []
    values.append(1)
    label: str = values[0]  # error: [invalid-assignment]
    reveal_type(values)  # revealed: list[int]
```

a read expected to give `object`, as an argument to `print` is, holds of every element and bounds
nothing

```py
def show() -> None:
    values = []
    values.append(1)
    print(values[0])
    reveal_type(values)  # revealed: list[int]
```

a union bounds the element by the whole union

```py
def either() -> None:
    values = []
    value: int | str = values[0]
    reveal_type(values)  # revealed: list[int | str]
```

a read that expects another type of an element than an earlier read is reported, as no element is
both

```py
def conflicting() -> None:
    values = []
    text: str = values[0]
    number: int = values[0]  # error: [invalid-assignment]
    reveal_type(values)  # revealed: list[str]
```

a read that gives something other than an element can give a view of the collection that a later put
changes under it, so it bounds nothing

```py
def view() -> list[str]:
    values = []
    rest: list[str] = values[1:]
    reveal_type(values)  # revealed: list[Never]
    return rest
```

nor does a call argument, whose expected type is the one the call's inference tried, which for an
overloaded or generic callee is not one the argument must have

```py
def same[T](x: T, y: T) -> T:
    return x

def argument() -> None:
    values = []
    same(1, values[0])
    reveal_type(values)  # revealed: list[Never]
```

## aliasing locks

binding the value to another name creates an observer the checker no longer tracks: the
specialization is promoted and locked, and later widening uses are errors again

```py
a = [1]
a.append(2)
reveal_type(a)  # revealed: list[int]

b = a
reveal_type(b)  # revealed: list[int]
reveal_type(a)  # revealed: list[int]
reveal_type(a[0])  # revealed: int
reveal_type(b[0])  # revealed: int

a.append("x")  # error: [invalid-argument-type]
reveal_type(a)  # revealed: list[int]
```

## adopting a declared specialization locks

passing the value to a context whose declared type constrains the class typevars adopts that
specialization and locks the binding

```py
def wants_ints(v: list[int]): ...

a = [1]
wants_ints(a)
a.append("x")  # error: [invalid-argument-type]
reveal_type(a)  # revealed: list[int]
```

the same applies to annotated assignments:

```py
a = [1]
b: list[int] = a
a.append("x")  # error: [invalid-argument-type]
reveal_type(a)  # revealed: list[int]
```

and to returns:

```py
def f() -> list[int]:
    a = [1]
    return a
```

a value the declared type rejects even after adopting it is not shared with that observer, so a
failed assignment adopts and locks nothing:

```py
class Box[T]:
    def __init__(self, value: T) -> None: ...

def g[S](s: S):
    b = Box(1)
    y: Box[S] = b  # error: [invalid-assignment] "Object of type `Box[Literal[1]]` is not assignable to `Box[S@g]`"
    reveal_type(b)  # revealed: Box[Literal[1]]
    z: Box[int] = b  # ok
    reveal_type(b)  # revealed: Box[int]
```

## widening before a lock is kept

```py
def wants_objects(v: list[object]): ...

a = [1]
a.append("x")
reveal_type(a)  # revealed: list[int | str]

wants_objects(a)
reveal_type(a)  # revealed: list[object]
```

## subscript stores widen

```py
a = [1]
a[0] = "x"
reveal_type(a)  # revealed: list[int | str]
```

## a subscript store widens by the value it stores

each target of an unpacking assignment stores its own element of the value, and widens by that
element alone

```py
a = [1, 2]
a[0], a[1] = 3, 4
reveal_type(a)  # revealed: list[int]

b = {"a": 1}
b["a"], b["b"] = 2, 3
reveal_type(b)  # revealed: dict[str, int]

c = [1]
c[0], c[1] = "a", 2.5
reveal_type(c)  # revealed: list[int | str | float]
```

## augmented subscript stores lock

an augmented subscript store reads the element and writes it back, so it doesn't widen: it locks the
specialization

```py
a = [1]
a[-1] += 1
reveal_type(a)  # revealed: list[int]

a.append("x")  # error: [invalid-argument-type]
```

that holds for a `__setitem__` that doesn't mention the class's type parameters too

```py
class A[T]:
    def __init__(self, t: T):
        self.t = t

    def __getitem__(self, k: int) -> int:
        return 0

    def __setitem__(self, k: int, v: int): ...

b = A(1)
b[-1] += 1  # no diagnostic
reveal_type(b)  # revealed: A[int]
```

## widening in branches

a widening that may have executed is visible at later uses

```py
def coin() -> bool:
    return True

a = [1]

if coin():
    a.append("x")

reveal_type(a)  # revealed: list[int | str]
```

## widening in loops

inside a loop, a widening event is visible at every use in the loop, including uses that appear
earlier in the source. a loop event may execute any number of times with different values, so its
literal types are promoted

```py
def coin() -> bool:
    return True

a = [1]

while coin():
    reveal_type(a)  # revealed: list[int | str]
    a.append("x")

reveal_type(a)  # revealed: list[int | str]
```

this keeps self-feeding loops convergent:

```py
def coin() -> bool:
    return True

nums = [1]

while coin():
    nums.append(nums[0] + 1)
```

## other bindings of the name

a use that another binding of the name can reach as well is not fluid. it is read as any other name
is, as the union of what its bindings are

```py
def _(verbose: bool):
    rows = None
    if verbose:
        rows = ["title"]
        rows.append(1)  # ok
        reveal_type(rows)  # revealed: list[str | int]
    reveal_type(rows)  # revealed: None | list[str | int]

    rows[0]  # error: [not-subscriptable]
```

a test of the name narrows each binding

```py
def _(names: list[str]) -> str:
    best = None
    for name in names:
        if name.startswith("a"):
            best = [name]
    reveal_type(best)  # revealed: None | list[str]
    if best is None:
        return "none"
    reveal_type(best)  # revealed: list[str]
    return best[0]
```

the other binding can be of any type

```py
def _(flag: bool, text: str) -> list[int]:
    if flag:
        rows = [0]
    else:
        rows = text
    return rows  # error: [invalid-explicit-return]
```

the specialization is what the uses only it reaches made it, so a later one does not widen it

```py
def _(flag: bool):
    rows = None
    if flag:
        rows = [1]
    if rows is not None:
        rows.append(2)  # ok
        rows.append("a")  # error: [invalid-argument-type]
```

nor does a context such a use is in fix it, even where the declared type has room for both

```py
def _(flag: bool) -> dict[str, object] | None:
    result = None
    if flag:
        result = {"id": 1}
    return result  # error: [invalid-explicit-return]

def _(flag: bool) -> dict[str, object] | None:
    result: dict[str, object] | None = None
    if flag:
        result = {"id": 1}
    return result  # ok
```

an empty collection that is only used beside another binding is a `list[Unknown]`, so it takes
anything

```py
def strings() -> list[str]:
    return ["a"]

def _(flag: bool):
    args = []
    if flag:
        args = strings()
    args.append("s")  # ok
    reveal_type(args)  # revealed: list[Unknown] | list[str]
```

one that replaces a parameter has the parameter's declared type instead

```py
def _(cache: list[int] | None = None):
    if cache is None:
        cache = []
    cache.append(1)  # ok
    reveal_type(cache)  # revealed: list[int]
```

an empty collection that a loop fills and starts again is a `list[Unknown]` as well

```py
def takes(xs: list[str]): ...
def _(items: list[str]):
    chunks: list[list[str]] = []
    chunk = []
    for item in items:
        chunk.append(item)  # ok
        takes(chunk)  # ok
        if len(chunk) == 2:
            chunks.append(chunk)  # ok
            chunk = []
    chunks.append(chunk)  # ok

def _(items: list[str]):
    chunk = []
    for item in items:
        chunk.append(item)  # ok
        takes(chunk)  # ok
        count, chunk = 0, list[str]()
```

an augmented assignment in a loop is another binding too, though it keeps the same list

```py
def _(files: list[str]):
    command = []
    for name in files:
        command.append(name)  # ok
        command += ["-v"]
    reveal_type(command)  # revealed: list[Unknown]
```

the value of another scope counts as well: a `global` or `nonlocal` name, or a name in a class body,
has it where the scope has not assigned one

```py
cache = None
size = None

def load(force: bool) -> dict[str, int]:
    global cache
    if force:
        cache = {"a": 1}
    reveal_type(cache)  # revealed: dict[str, int] | None
    return cache  # error: [invalid-explicit-return]

def outer(flag: bool):
    rows = None

    def inner():
        nonlocal rows
        if flag:
            rows = [1]
        reveal_type(rows)  # revealed: list[int] | None

def _(flag: bool):
    class C:
        if flag:
            size = [1]
        reveal_type(size)  # revealed: list[int] | None

names = None

def always():
    global names
    names = [1]
    names.append("a")  # ok
    reveal_type(names)  # revealed: list[int | str]
```

## a use in its own statement's argument position

a widening event constrains the receiver of its own statement, but not the arguments: python
evaluates the arguments first. so the argument position of `x.append(x)` sees the specialization
from before the statement, which is what stops the constraint from feeding itself

```py
x = [1]
x.append(x)
reveal_type(x)  # revealed: list[int | list[int]]
```

the same holds when the self-reference follows earlier widenings — the argument sees them, but not
its own statement's event

```py
y = [1]
y.append("s")
y.append(y)
reveal_type(y)  # revealed: list[int | str | list[int | str]]
```

a subscript store is a receiver position, so it does observe its own statement

```py
z = {0: 1}
z[1] = z[0]
reveal_type(z)  # revealed: dict[int, int]
```

## two uses in one statement that each fix the type

the uses of a statement are typed against the binding as it is before the statement, so two of them
can each fix its type. the one python evaluates first fixes it, and a later one is checked against
that, as it would be in a statement of its own

```py
def widen(a: list[int | str]) -> None:
    a.append("s")

def takes(a: list[int], b: object) -> None: ...

xs = [1]
takes(xs, widen(xs))  # error: [invalid-argument-type] "Expected `list[int | str]`, found `list[int]`"
reveal_type(xs)  # revealed: list[int]
```

a call whose result keeps the binding fixes its type once its arguments are typed, so a use nested
in them is checked against it too

```py
def keep[T](a: list[T], b: object) -> list[T]:
    return a

ys = [1]
# error: [invalid-argument-type] "Argument is incorrect: Expected `list[int | str]`, found `list[int]`"
kept = keep(ys, widen(ys))
reveal_type(kept)  # revealed: list[int]

nested = [1]
# error: [invalid-argument-type] "Argument is incorrect: Expected `list[int | str]`, found `list[int]`"
kept_twice = keep(nested, keep(nested, widen(nested)))

received = [1]
# error: [invalid-argument-type] "Expected `list[int | str]`, found `list[int]`"
kept_inside = keep(keep(received, None), widen(received))
```

python evaluates the condition of a conditional expression before either branch, and a subscript
assignment's value before its target

```py
def fits(a: list[int]) -> bool:
    return True

us = [1]
picked = widen(us) if fits(us) else None  # error: [invalid-argument-type] "Expected `list[int | str]`, found `list[int]`"

def key_of(a: list[int]) -> int:
    return 0

stored: dict[int, None] = {}
vs = [1]
# error: [invalid-argument-type] "Argument is incorrect: Expected `list[int]`, found `list[int | str]`"
stored[key_of(vs)] = widen(vs)
```

a use evaluated after another fixed the type reads that type, so a constructor given the list after
`widen` stores the wider list

```py
class Box[T]:
    def __init__(self, other: object, items: list[T]):
        self.items = items

zs = [1]
box = Box(widen(zs), zs)
reveal_type(box)  # revealed: Box[int | str]

def wide(a: list[int | str]) -> None: ...

ts = [1]
pair = (wide(ts), keep(ts, None))
reveal_type(pair)  # revealed: tuple[None, list[int | str]]
```

a use that fixes nothing leaves the binding to the use that does

```py
ws = [1]
print(ws, widen(ws))
reveal_type(ws)  # revealed: list[int | str]
```

## only inferred specializations are fluid

an explicit specialization is a declaration, not an inference — it is checked as usual

```py
a = list[int]([1])
a.append("x")  # error: [invalid-argument-type]
reveal_type(a)  # revealed: list[int]
```

so is an annotated binding:

```py
a: list[int] = [1]
a.append("x")  # error: [invalid-argument-type]
reveal_type(a)  # revealed: list[int]
```

and so is a class attribute that a base class declares, which takes the inherited declaration:

```py
class Base:
    items: list[int] = []

class Child(Base):
    items = []
    reveal_type(items)  # revealed: list[int]
    items.append("x")  # error: [invalid-argument-type]
```

## values from other functions are not fluid

a value returned by a function call already has another observer (the callee), so its specialization
is never fluid

```py
def make() -> list[int]:
    return [1]

a = make()
a.append("x")  # error: [invalid-argument-type]
reveal_type(a)  # revealed: list[int]
```

## dict and set literals

```py
s = {1}
reveal_type(s)  # revealed: set[int]
s.add("x")
reveal_type(s)  # revealed: set[int | str]

d = {1: "a"}
reveal_type(d)  # revealed: dict[int, str]
d[2.0] = b"y"
reveal_type(d)  # revealed: dict[int | float, str | bytes]
```

## generic parameters don't lock

a method (or a generic function parameter) can never share a perspective on the specialization — it
adapts to whatever the caller provides. only a concrete declared type can lock one in

```py
def f1[T](a: list[T]): ...
def f2(a: list[int | str]): ...

a = [1]
f1(a)  # a parametric observer — doesn't lock
reveal_type(a[0])  # revealed: int

a.append(2)
a.append(3)
reveal_type(a)  # revealed: list[int]

f2(a)  # a concrete observer — locks the specialization in
reveal_type(a[0])  # revealed: int | str
reveal_type(a)  # revealed: list[int | str]
```

a call whose return type mentions the typevars solved from the argument hands the caller a new
observer of the specialization (the result aliases the value), so it locks — to exactly the view the
observer received:

```py
def f[T](t: list[T]) -> list[T]:
    return t

a = [1]
xi = f(a)
reveal_type(xi)  # revealed: list[int]
reveal_type(a)  # revealed: list[int]

a.append("x")  # error: [invalid-argument-type]
```

a covariant observer never consumes from the value, so its perspective stays valid under any future
widening: the binding stays fluid, and the observer's type is solved against the binding's eventual
specialization

```py
from typing import Sequence

def f[T](t: list[T]) -> Sequence[T]:
    return t

a = [1]
b = f(a)
reveal_type(b)  # revealed: Sequence[int]

a.append(2)
a.append(3)
reveal_type(a)  # revealed: list[int]

c = a
reveal_type(c)  # revealed: list[int]
reveal_type(a)  # revealed: list[int]
```

the covariant observer's view accounts for widenings that happen after the call:

```py
from typing import Sequence

def f[T](t: list[T]) -> Sequence[T]:
    return t

x = [1]
y = f(x)
reveal_type(y)  # revealed: Sequence[int | str]

x.append("s")
reveal_type(x)  # revealed: list[int | str]
```

the eventual specialization solves only the typevars the observing parameter mentions, so the rest
of the call's solution stays as it is:

```py
from typing import Sequence

def tag[L: str, T](label: L, rows: Sequence[T] | None) -> tuple[L, Sequence[T]]:
    return (label, rows or [])

def zipped[A, B](first: Sequence[A], second: Sequence[B]) -> tuple[Sequence[A], Sequence[B]]:
    return (first, second)

rows = [1]
names = ["n"]
tagged = tag("a", rows)
both = zipped(names, rows)
reveal_type(tagged)  # revealed: tuple[Literal["a"], Sequence[int | str]]
reveal_type(both)  # revealed: tuple[Sequence[str], Sequence[int | str]]

rows.append("s")
```

a typevar a parameter another fluid argument is passed to mentions is solved by that argument's type
where the call is, its creation type, which is not the type it ends up. so it stays unsolved, unless
a covariant use of that argument solves it from the type it ends up

```py
def pick[L, T](lookup: L, rows: Sequence[T]) -> tuple[L, Sequence[T]]:
    return (lookup, rows)

items = []
same = pick(items, items)
reveal_type(same)  # revealed: tuple[Unknown, Sequence[int]]

items.append(1)
same[0].append(2)
```

but only when the result is actually captured — a discarded result is an observer that does not
survive the call:

```py
def f[T](t: list[T]) -> list[T]:
    return t

a = [1]
f(a)
reveal_type(a)  # revealed: list[int]

a.append(2)
reveal_type(a)  # revealed: list[int]
```

the same holds for a bare-typevar identity, which observes the narrow view:

```py
def ident[T](x: T) -> T:
    return x

d = [1]
yi = ident(d)
reveal_type(yi)  # revealed: list[int]
reveal_type(d)  # revealed: list[int]
```

but a generic function whose return type does not mention the solved typevars creates no surviving
observer, and the binding stays fluid:

```py
def g[T](t: list[T]) -> int:
    return len(t)

b = [1]
g(b)
reveal_type(b)  # revealed: list[int]

b.append(2)
reveal_type(b)  # revealed: list[int]
```

a constructor's result is the instance it constructs, though its `__init__` returns `None`, so a box
that stores the list it is given is an observer of the list: the list locks, and neither can be
widened apart from the other

```py
class Box[T]:
    def __init__(self, items: list[T]):
        self.items = items

    def add(self, t: T):
        self.items.append(t)

xs = [1]
box = Box(xs)
reveal_type(xs)  # revealed: list[int]

# error: [invalid-argument-type] "Argument to bound method `list.append` is incorrect: Expected `int`, found `Literal["s"]`"
xs.append("s")

# error: [invalid-argument-type] "Argument to bound method `Box.add` is incorrect: Expected `int`, found `Literal["s"]`"
box.add("s")
reveal_type(box)  # revealed: Box[int]
```

a constructor whose parameter doesn't decide the list's type argument, as `list`'s `Iterable[T]`
doesn't, leaves the list fluid

```py
ys = [1]
copied = list(ys)
ys.append("s")
reveal_type(ys)  # revealed: list[int | str]
```

another argument the constructor is given doesn't let the box widen past the list it shares: the box
is read again as the wider type it would widen to, and there the shared list is a `list[int]` the
call rejects

```py
class Pair[T]:
    def __init__(self, fresh: list[T], items: list[T]):
        self.items = items

    def add(self, t: T):
        self.items.append(t)

zs = [1]
pair = Pair([], zs)

# error: [invalid-argument-type] "Argument to bound method `Pair.add` is incorrect: Expected `int`, found `Literal["s"]`"
pair.add("s")
reveal_type(zs)  # revealed: list[int]
```

a call that fails as it is written fails under every view it is read under, so its failure doesn't
keep it from widening

```py
class Tagged[T]:
    def __init__(self, items: list[T], tag: object):
        self.items = items

    def add(self, t: T):
        self.items.append(t)

tagged = Tagged([], len(1))  # error: [invalid-argument-type]
tagged.add(1)
reveal_type(tagged)  # revealed: Tagged[int]
```

a list given to a parameter the call specializes nothing of is read as the creation reads it, so a
wider parameter of its own doesn't make the call fail as written

```py
class Tray[T]:
    def __init__(self, fresh: list[T], items: list[T], extra: list[int | str]):
        self.items = items

    def add(self, t: T):
        self.items.append(t)

ws = [1]
spare = [1]
tray = Tray([], ws, spare)

# error: [invalid-argument-type] "Argument to bound method `Tray.add` is incorrect: Expected `int`, found `Literal["s"]`"
tray.add("s")
reveal_type(spare)  # revealed: list[int | str]
```

a list the call types from another of its arguments is read under every view as the call types it as
it is written, so it neither fails the call as written nor lets the call give a view it can't

```py
class Sorter[T]:
    def __init__[K](self, fresh: list[T], items: list[T], keys: list[K], first: K):
        self.items = items

    def add(self, t: T):
        self.items.append(t)

us = [1]
keys = []
sorter = Sorter([], us, keys, 1)

# error: [invalid-argument-type] "Argument to bound method `Sorter.add` is incorrect: Expected `int`, found `Literal["s"]`"
sorter.add("s")

more_keys = []
fresh_sorter = Sorter([], [1], more_keys, 1)
fresh_sorter.add("s")  # ok
reveal_type(fresh_sorter)  # revealed: Sorter[int | str]
```

a type argument a cycle through the call never settles is one the stored value relies on nothing
for, so the list stays fluid

```py
from collections.abc import Callable

class Lazy[T]:
    def __init__(self, items: list[T], make: Callable[[], T]):
        self.items = items

    def get(self) -> T:
        return self.items[-1]

def lazy() -> None:
    vs = [1]
    lz = Lazy(vs, lambda: lz.get())
    reveal_type(vs)  # revealed: list[int]
```

## a value whose type names a type parameter in scope

a collection that is empty where it is made can be filled with values of a type parameter of the
function or class around it, however deep they go:

```toml
[environment]
python-version = "3.12"
```

```py
from collections.abc import Callable, Iterable

def group[K, V](values: Iterable[V], key: Callable[[V], K]) -> dict[K, list[V]]:
    groups = {}
    for value in values:
        k = key(value)
        if k not in groups:
            groups[k] = []
        groups[k].append(value)
    return groups  # ok

class Tree:
    def by_name(self) -> dict[str, dict[str, "Tree"]]:
        out = {}
        out["a"] = {}
        out["a"]["b"] = self
        return out  # ok
```

one such value does not say what an attribute holds for everything else that is put in it:

```py
class Started:
    active = []

    def start(self):
        self.active.append(self)

class Other:
    def start(self):
        Started.active.append(self)  # ok

class Stack[T]:
    def __init__(self):
        self.items = []

    def push(self, item: T):
        self.items.append(item)

Stack().items.append(1)  # ok
```

## typevar-blind observers don't lock

a context whose declared type places no requirements on the class typevars (e.g. `object`, `Sized`)
cannot observe the specialization, so the binding stays fluid

```py
def blind(v: object): ...

a = [1]
print(a)
blind(a)
reveal_type(a)  # revealed: list[int]

a.append("x")
reveal_type(a)  # revealed: list[int | str]
```

## a `ParamSpec` is one parameter list

a type variable widens to the union of what reaches it, but a parameter list has no union, so a
`ParamSpec` is not widened where a use would need the union of two parameter lists

```py
from collections.abc import Callable
from typing import Final

class Job[**P]:
    target: Final[Callable[P, None]]

    def __init__(self, target: Callable[P, None]) -> None:
        self.target = target

def named(x: int) -> None: ...

job = Job(named)
gradual: Job[...] = job
reveal_type(job)  # revealed: Job[(x: int)]

other = Job(named)
# error: [invalid-assignment] "Object of type `Job[(x: int)]` is not assignable to `Job[(str, /)]`"
positional: Job[[str]] = other
reveal_type(other)  # revealed: Job[(x: int)]
```

## a widening use is valid under the view it adopts

a method call or subscript store widens the binding to the view its arguments need, and only when
the use is valid under that view. a use that no widening makes valid adopts nothing: it is reported
against the view the binding already has, and that view is unchanged

`Sink`'s `T` is bounded by `int`, so no view of it accepts a `str`:

```py
class Sink[T: int]:
    def __init__(self, value: T) -> None: ...
    def put(self, value: T) -> None: ...

s = Sink(1)
# error: [invalid-argument-type] "Argument to bound method `Sink.put` is incorrect: Expected `int`, found `Literal["x"]`"
s.put("x")
reveal_type(s)  # revealed: Sink[int]
s.put(2)  # ok
```

the same holds for a subscript store:

```py
class Store[T: int]:
    def __init__(self, value: T) -> None: ...
    def __setitem__(self, key: int, value: T) -> None: ...

t = Store(1)
t[0] = "x"  # error: [invalid-assignment]
reveal_type(t)  # revealed: Store[int]
```

whether a store widens is decided from the view before the store, not from the view the store
observes once it has widened. inside a loop, where the store and the binding that feeds it depend on
each other, the empty dict still widens:

```py
def collect(names: list[str], rest: list[int]):
    arguments = {}
    for name in names:
        values = [1]
        values.extend(rest)
        arguments[name] = tuple(values)  # ok
    reveal_type(arguments)  # revealed: dict[str, tuple[int, ...]]
```

`Slot` only consumes callbacks too, so a widened slot accepts fewer of them. the slot that takes
both `f_int`'s calls and `f_str`'s accepts only a callback that takes both, which `f_str` is not:

```py
from collections.abc import Callable

class Slot[**P]:
    def __init__(self, target: Callable[P, None]) -> None: ...
    def put(self, target: Callable[P, None]) -> None: ...

def f_int(x: int) -> None: ...
def f_str(s: str, /) -> None: ...

slot = Slot(f_int)
# error: [invalid-argument-type] "Argument to bound method `Slot.put` is incorrect: Expected `(x: int) -> None`, found `def f_str(s: str, /)`"
slot.put(f_str)
reveal_type(slot)  # revealed: Slot[(x: int)]
```

and the same for a slot of callbacks that take one argument of type `T`:

```py
class Callbacks[T]:
    def __init__(self, target: Callable[[T], None]) -> None: ...
    def put(self, target: Callable[[T], None]) -> None: ...

def g_int(x: int, /) -> None: ...
def g_str(s: str, /) -> None: ...

callbacks = Callbacks(g_int)
# error: [invalid-argument-type] "Argument to bound method `Callbacks.put` is incorrect: Expected `(int, /) -> None`, found `def g_str(s: str, /)`"
callbacks.put(g_str)
reveal_type(callbacks)  # revealed: Callbacks[int]
```

a use that a widened parameter list makes valid widens it. a slot made from a callback taking a
positional `int` widens to one that accepts only callbacks that also take `x` by name, which `f_int`
does:

```py
def f_positional(x: int, /) -> None: ...

positional = Slot(f_positional)
positional.put(f_int)  # ok
reveal_type(positional)  # revealed: Slot[(x: int)]
```

a group that merges in a group of an incomparable parameter list widens to the parameter lists of
both: a callback for the merged group has to take the calls of either list:

```py
class Group[**P]:
    def __init__(self, target: Callable[P, None]) -> None: ...
    def merge(self, other: "Group[P]") -> None: ...

other = Group(f_str)
merged = Group(f_int)
merged.merge(other)  # ok
reveal_type(merged)  # revealed: Group[((x: int)) & ((s: str, /))]
```

## uses in nested scopes

the checker can't tell when a function or lambda defined in the binding's scope is called, so its
uses take effect where it is defined: every use from there on sees what they widen

```py
from typing import Callable

class Cell[T]:
    def set(self, t: T) -> None: ...
    def get(self) -> T:
        raise NotImplementedError

def run(*callbacks: Callable[[], object]) -> None: ...
def _():
    cell = Cell()
    run(lambda: cell.set(1))
    reveal_type(cell)  # revealed: Cell[int]

    # `get` returns `int` rather than `Never`, so what follows it is reachable
    cell.get()
    1 + ""  # error: [unsupported-operator]
```

a use before the nested function is defined doesn't see what the function widens. the nested scope
itself sees the binding's public type, which every use widens

```py
def _():
    cell = Cell()
    reveal_type(cell)  # revealed: Cell[Never]

    def setter() -> None:
        cell.set("a")
    reveal_type(cell)  # revealed: Cell[str]

    def reader() -> None:
        reveal_type(cell)  # revealed: Cell[str | int]
    cell.set(1)
```

nothing tells when, or in what order, two nested scopes run, so each sees what the other widens,
even when they are created in the same statement

```py
def take_int(cell: Cell[int]) -> None: ...
def _():
    cell = Cell()
    # error: [invalid-argument-type] "Expected `Cell[int]`, found `Cell[str]`"
    run(lambda: cell.set("a"), lambda: take_int(cell))
```

a nested scope that hands the value to an observer the checker doesn't track locks it, like an
escape in the binding's own scope does. returning it is such an escape: the caller gets the value,
and the binding lives on

```py
def _():
    cell = Cell()
    run(lambda: (cell,))
    reveal_type(cell)  # revealed: Cell[Unknown]

def _():
    cell = Cell()

    def get_cell():
        return cell
    get_cell().set(1)  # ok
    reveal_type(cell)  # revealed: Cell[Unknown]
```

a nested scope that can't tell which of several bindings it sees is an escape of each of them

```py
def _(flag: bool):
    cell = Cell()
    if flag:
        cell = Cell()
    run(lambda: cell.set(1))
    reveal_type(cell)  # revealed: Cell[Unknown]
```

the public type of an empty creation that nothing widens stays gradual, so a nested scope doesn't
read it as holding nothing. a module-level binding is also seen by other modules, which the checker
doesn't follow

```py
pending = Cell()

def wait() -> None:
    reveal_type(pending)  # revealed: Cell[Unknown]
    pending.get()
    1 + ""  # error: [unsupported-operator]
```

## instance attributes

an instance attribute that one method assigns is fluid across the class: a use in any method takes
effect where the attribute is assigned

```py
class Cell[T]:
    def set(self, t: T) -> None: ...
    def get(self) -> T:
        raise NotImplementedError

class Worker:
    def __init__(self) -> None:
        self.done = Cell()

    def finish(self, value: int) -> None:
        self.done.set(value)

    def wait(self) -> None:
        reveal_type(self.done)  # revealed: Cell[int]
        self.done.get()
        1 + ""  # error: [unsupported-operator]
```

passing the attribute to a parameter of a concrete type locks it there, as passing a name does

```py
def takes(xs: list[int]) -> None: ...

class Tally:
    def __init__(self) -> None:
        self.xs = []

    def record(self) -> None:
        takes(self.xs)

    def first(self) -> None:
        reveal_type(self.xs)  # revealed: list[int]
        # error: [invalid-argument-type] "Argument to bound method `list.append` is incorrect: Expected `int`, found `Literal["s"]`"
        self.xs.append("s")
```

an attribute assigned in more than one place isn't fluid, so it is gradual

```py
class Restartable:
    def __init__(self) -> None:
        self.done = Cell()

    def restart(self) -> None:
        self.done = Cell()

    def finish(self, value: int) -> None:
        self.done.set(value)

    def wait(self) -> None:
        reveal_type(self.done)  # revealed: Cell[Unknown]
```

an attribute is read as its public type, which the uses of it in every method of the class decide,
so a box created from it is the type the attribute ends up, and the box can't widen past it

```py
class Box[T]:
    def __init__(self, items: list[T]):
        self.items = items

    def add(self, t: T):
        self.items.append(t)

class Holder:
    def __init__(self) -> None:
        self.xs = [1]
        self.box = Box(self.xs)

    def fill(self) -> None:
        # error: [invalid-argument-type] "Argument to bound method `Box.add` is incorrect: Expected `int`, found `Literal["s"]`"
        self.box.add("s")

reveal_type(Holder().xs)  # revealed: list[int]
reveal_type(Holder().box)  # revealed: Box[int]
```

a method that widens the attribute widens the box created from it with it

```py
class Widening:
    def __init__(self) -> None:
        self.xs = [1]
        self.box = Box(self.xs)

    def fill(self) -> None:
        self.xs.append("s")

reveal_type(Widening().xs)  # revealed: list[int | str]
reveal_type(Widening().box)  # revealed: Box[int | str]
```

a method that widens the attribute before creating the box creates it from the wider type

```py
class Filled:
    def __init__(self) -> None:
        self.xs = [1]
        self.xs.append("s")  # ok
        self.box = Box(self.xs)

    def fill(self) -> None:
        self.box.add("t")

reveal_type(Filled().xs)  # revealed: list[int | str]
reveal_type(Filled().box)  # revealed: Box[int | str]
```

an attribute the class declares, or one an assignment outside the class rebinds, has the type the
class gives it, and a collection assigned to it is that type

```py
class Declared:
    xs: list[int]

    def __init__(self) -> None:
        self.xs = []
        # error: [invalid-argument-type] "Argument to bound method `list.append` is incorrect: Expected `int`, found `Literal["s"]`"
        self.xs.append("s")

class Totals:
    def __init__(self) -> None:
        self.xs = [1]

totals = Totals()
totals.xs = []
# error: [invalid-argument-type] "Argument to bound method `list.append` is incorrect: Expected `int`, found `Literal["s"]`"
totals.xs.append("s")
```

## class attributes

a collection a class body binds once is fluid across the class's methods, which read and change it
through `self` and `cls`: what they put in widens it, and what they read it as bounds it

```py
class Pipeline:
    middleware = []

    def first(self) -> str:
        return self.middleware[0]

reveal_type(Pipeline.middleware)  # revealed: list[str]

class Registry:
    items = []

    @classmethod
    def register(cls, item: int) -> None:
        cls.items.append(item)

    def latest(self) -> int:
        return self.items[-1]

reveal_type(Registry.items)  # revealed: list[int]
```

a use outside the class is checked against what the class makes of it

```py
Registry.items.append("x")  # error: [invalid-argument-type]
```

a subclass rebinds the attribute the base's methods use through `self`, so its binding is declared
the type those methods made, as an annotation in the base would declare it

```py
class Base:
    items = []

    def add(self, item: int) -> None:
        self.items.append(item)

class Empty(Base):
    items = []

    def put(self, item: str) -> None:
        self.items.append(item)  # error: [invalid-argument-type]

reveal_type(Empty.items)  # revealed: list[int]

class Filled(Base):
    items = ["a"]  # error: [invalid-assignment]
```

an annotated override is checked against that type as against an annotation in the base

```py
class Annotated(Base):
    items: list[str] = []  # error: [incompatible-attribute-override]

class Same(Base):
    items: list[int] = []  # ok
```

so is a decided attribute overriding a method, and two bases that decided different types conflict

```py
class Sized:
    def items(self) -> int:
        return 0

class Listed(Sized):
    items = []  # error: [incompatible-attribute-override]

    def add(self, item: int) -> None:
        self.items.append(item)

class Named:
    items = []

    def name(self, item: str) -> None:
        self.items.append(item)

class Both(Base, Named):  # error: [incompatible-attribute-override]
    pass
```

a base attribute whose type no method decides declares nothing, and a subclass's binding is fluid on
its own. `len` decides nothing of an element

```py
class Counted:
    items = []

    def count(self) -> int:
        return len(self.items)

class Own(Counted):
    items = []

    def put(self, item: str) -> None:
        self.items.append(item)

reveal_type(Own.items)  # revealed: list[str]

class Free(Counted):
    items: list[bytes] = []  # ok
```

nor does an attribute that isn't generic, whose type no use can change, so an override of it is
exempt as any other inferred attribute's is

```py
class Handler:
    def handle(self) -> None: ...

class OtherHandler:
    def handle(self) -> None: ...

class Service:
    handler = Handler()

    def run(self) -> None:
        self.handler.handle()

class Custom(Service):
    handler = OtherHandler()

reveal_type(Custom.handler)  # revealed: OtherHandler
```

a read declared to give a type variable bounds nothing: a method's own means nothing where the class
binds the collection, and the class's own, or `Self`, would type one collection every specialization
of the class shares by each of them

```py
class Shared[T]:
    items = []

    def first(self) -> T:
        return self.items[0]

reveal_type(Shared.items)  # revealed: list[Unknown]
```

a method that assigns the attribute through `self` shadows the class body's binding on the instance,
so the class body's collection is left gradual

```py
class Shadowed:
    items = []

    def reset(self) -> None:
        self.items = []

    def add(self, item: int) -> None:
        self.items.append(item)

reveal_type(Shadowed.items)  # revealed: list[Unknown]
```

## a gradual declared type locks

a declared type with a gradual type argument still says what its observer relies on, so it is
adopted and locks the specialization

```py
from typing import Any
from _basedpython_extensions import Unknown

class Cell[T]:
    def set(self, t: T) -> None: ...
    def get(self) -> T:
        raise NotImplementedError

def take_any(cell: Cell[Any]) -> None: ...
def take_unknown(cell: Cell[Unknown]) -> None: ...
def _():
    a = Cell()
    take_any(a)
    reveal_type(a)  # revealed: Cell[Any]

    b = Cell()
    take_unknown(b)
    reveal_type(b)  # revealed: Cell[Unknown]
```

## disabling fluid specializations

the feature can be turned off with `analysis.disable-fluid-specializations`. each binding then keeps
its creation-time specialization and is never widened or locked by later uses, so an incompatible
later use is an error again

```toml
[environment]
python-version = "3.12"

[analysis]
disable-fluid-specializations = true
```

```py
class A[T]:
    def __init__(self, t: T):
        self.t = t

    def x(self) -> T:
        return self.t

# collection-literal widening is off: the specialization is fixed at creation
a = [1]
a.append("x")  # error: [invalid-argument-type]
reveal_type(a)  # revealed: list[int]

# subscript stores no longer widen
b = [1]
b[0] = "x"  # error: [invalid-assignment]
reveal_type(b)  # revealed: list[int]

# constructor calls keep their creation-time specialization
c = A(1)
reveal_type(c)  # revealed: A[int]
reveal_type(c.x())  # revealed: int
```
