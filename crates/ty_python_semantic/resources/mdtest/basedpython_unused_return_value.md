# unused return value

a call written as a statement of its own keeps whatever the call did on the way to its answer and
throws the answer away. `unused-return-value` reports that, unless the declaration behind the call
says its result is optional.

the mdtest corpus turns this rule off — a test that checks how a call binds writes the call as a
statement of its own — so the tests below turn it back on.

```toml
[environment]
python-version = "3.12"

[rules]
unused-return-value = "warn"
```

## a discarded result is reported

```py
def parse(text: str) -> int:
    return 1

parse("1")  # error: [unused-return-value]
```

## a result that is used is not

anything the value flows into counts: a binding, an argument, an operand, a return.

```py
def parse(text: str) -> int:
    return 1

def use() -> int:
    n = parse("1")
    print(parse("2"))
    if parse("3"):
        pass
    return parse("4") + n
```

## a function returning `None` has no result to discard

```py
def log(message: str) -> None:
    return None

log("started")
```

## a call that never returns

`Never` is what a call that does not come back answers with, so there is no result anything could
have used.

```py
from typing import Never

def fail() -> Never:
    raise ValueError

fail()
```

## a gradual result is not known to be one

an unannotated function, or one declared to return `Any`, has not said it produces anything.

```py
from typing import Any

def untyped(): ...
def gradual() -> Any: ...

untyped()
gradual()
```

## a gradual result with a `None` in it is still gradual

a call reached through an untyped receiver answers with the gradual type unioned against whatever
the checker does know, which for a method declared to return `None` is `Any | None`. nothing is
known to have been discarded there either, so it is no more reported than a bare `Any` — while a
union whose arms are all known still is.

```py
from typing import Any

def gradual_or_none() -> Any | None: ...
def known_or_none() -> int | None: ...

gradual_or_none()
known_or_none()  # error: [unused-return-value]
```

## a method is reported like any other call

```py
class Parser:
    def parse(self, text: str) -> int:
        return 1

p = Parser()
p.parse("1")  # error: [unused-return-value]
Parser.parse(p, "1")  # error: [unused-return-value]
```

## constructing a class is a call

```py
class Widget:
    def __init__(self, size: int) -> None:
        self.size = size

Widget(1)  # error: [unused-return-value]
```

## a callable with no declaration behind it

a `Callable` parameter carries no declaration that could mark its result optional, so it keeps the
default.

```py
from typing import Callable

def run(action: Callable[[], int]) -> None:
    action()  # error: [unused-return-value]
```

## `@ignorable_return_value` on a function

the marker is available without importing it, and lowering leaves no trace of it in the emitted
python.

```by
@ignorable_return_value
def prime_cache(key: str) -> bytes:
    return b""

prime_cache("k")
```

## `@ignorable_return_value` on a class covers what the class body defines

each step of a fluent builder answers with the receiver it was given, and constructing one answers
with the builder.

```by
@ignorable_return_value
class Query:
    def where(self, clause: str) -> Query:
        return self

Query()
Query().where("id = 1")
```

## `@must_use_return_value` puts one member back

a builder's terminal operation is the result the whole chain was for.

```by
@ignorable_return_value
class Query:
    def where(self, clause: str) -> Query:
        return self

    @must_use_return_value
    def rows(self) -> list[str]:
        return []

q = Query()
q.where("id = 1")
q.rows()  # error: [unused-return-value]
```

## a declaration carrying both markers must use its result

`must_use_return_value` is the more specific of the two, so it decides.

```by
@ignorable_return_value
@must_use_return_value
def parse(text: str) -> int:
    return 1

parse("1")  # error: [unused-return-value]
```

## a subclass inherits what it did not override

```by
@ignorable_return_value
class Base:
    def step(self) -> int:
        return 1

class Derived(Base):
    def restep(self) -> int:
        return 1

d = Derived()
d.step()
d.restep()  # error: [unused-return-value]
```

## an override answers as the member it overrides did

a caller holding the base was allowed to drop what the base declared, and an override cannot take
that back. this is what makes `os.environ.setdefault(...)` — an `os._Environ` override of
`MutableMapping.setdefault` — read as the mapping method a caller wrote against.

```by
@ignorable_return_value
class Base:
    def step(self) -> int:
        return 1

    def settle(self) -> int:
        return 2

class Derived(Base):
    override def step(self) -> int:
        return 3

    @must_use_return_value
    override def settle(self) -> int:
        return 4

Derived().step()
Derived().settle()  # error: [unused-return-value]
```

## the stdlib override a `manage.py` is made of

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "project.settings")
```

## a marked class calling its own members

deciding whether a method's result may be dropped reads the class the method is defined in, and the
statement doing the dropping can be inside that very class.

```by
@ignorable_return_value
class Chain:
    def step(self) -> int:
        return 1

    def run(self) -> None:
        self.step()
        Chain().step()
```

## the marker travels with the declaration across modules

`a.by`:

```by
@ignorable_return_value
def prime_cache(key: str) -> bytes:
    return b""

@ignorable_return_value
class Query:
    def where(self, clause: str) -> Query:
        return self

def parse(text: str) -> int:
    return 1
```

`b.by`:

```by
from a import Query, parse, prime_cache

prime_cache("k")
Query().where("id = 1")
parse("1")  # error: [unused-return-value]
```

## a call handing back its argument is judged by the argument

a callee whose result is a type variable solved from one of its parameters hands back what it was
given, so throwing its result away loses only what the argument was. the discard is judged by the
argument instead: a value read from a name or an attribute is still held there, a call is judged by
that call's own declaration, and a value made for this one argument is lost with the call.

```by
abstract class Base:
    abstract def fixed(self)

class Thing(Base):
    override def fixed(self):
        pass

def fixed[T: Base](arg: T) -> T:
    arg.fixed()
    return arg

def f() -> Thing:
    return Thing()

@ignorable_return_value
def g() -> Thing:
    return Thing()

def use(x: Thing):
    fixed(x)  # ok
    fixed(g())  # ok
    y = fixed(f())
    fixed(f())  # error: [unused-return-value]
    fixed(Thing())  # error: [unused-return-value]
```

a lambda passed as the value is itself what the callee hands back, made for this one call:

```by
def keep[T](value: T) -> T:
    return value

def use_lambda(x: int):
    keep(lambda: x)  # error: [unused-return-value]
```

the diagnostic names the call whose result was lost:

```by
def parse(text: str) -> int:
    return 1

def same[T](value: T) -> T:
    return value

same(parse("1"))  # snapshot: unused-return-value
```

```snapshot
warning[unused-return-value]: The result of this call is unused
  --> src/mdtest_snippet.by:36:1
   |
36 | same(parse("1"))  # snapshot: unused-return-value
   | ^^^^^^^^^^^^^^^^
info: `same` returns `int`
info: `same` returns what it is passed, here the result of `parse`
help: Decorate `parse` with `@ignorable_return_value` if discarding its result is expected
```

## an argument a walrus binds is held by its target

```by
def parse(text: str) -> int:
    return 1

def same[T](value: T) -> T:
    return value

same(n := parse("1"))  # ok
print(n)
```

## a fluent method is judged by its receiver

a method returning `Self` hands back the receiver it was called on, so a chain of them on a builder
held by a name loses nothing. a chain on a builder made for the statement loses the builder.

```by
class Query:
    def where(self, clause: str) -> Self:
        return self

def query() -> Query:
    return Query()

def use(q: Query):
    q.where("a")  # ok
    q.where("a").where("b")  # ok
    Query().where("a")  # error: [unused-return-value]
    query().where("a")  # error: [unused-return-value]
```

a class method returning `Self` makes the instance it returns, so it is judged as itself:

```by
class Record:
    @classmethod
    def blank(cls) -> Self:
        return cls()

Record.blank()  # error: [unused-return-value]
```

## a call handing back what a callable returns is judged by the callable

a lambda is judged by its result expression, and any other callable by its own declaration.

```by
def parse(text: str) -> int:
    return 1

@ignorable_return_value
def prime() -> int:
    return 1

def run[R](f: () -> R) -> R:
    return f()

def use(x: int):
    run(lambda: x)  # ok
    run(prime)  # ok
    run(lambda: parse("1"))  # error: [unused-return-value]
    run(lambda: 1)  # error: [unused-return-value]
```

## a trailing block hands back nothing

a trailing block returns `None`, so the call it is passed to has no result to discard. a call in the
block is a statement of the block, reported as its own discard.

```by
def parse(text: str) -> int:
    return 1

def run[R](f: () -> R) -> R:
    return f()

run():
    parse("1")  # error: [unused-return-value]
```

## a callee that picks one of several values is judged as itself

a callee with more than one parameter its result can come from hands back whichever one it picks,
and the pick is the result: throwing it away is throwing away `max(a, b)`. so the call is judged as
itself, however each value it was given would be.

```by
import random

def pick[T](a: T, b: T) -> T:
    return random.choice((a, b))

def use(x: int, y: int):
    pick(x, y)  # error: [unused-return-value]
```

a variadic parameter is one parameter, but it takes many values, and the callee picks among them:

```by
def first[T](*values: T) -> T:
    return values[0]

def first_named[T](**values: T) -> T:
    return next(iter(values.values()))

def use_variadic(x: int):
    first(x)  # error: [unused-return-value]
    first_named(a=x)  # error: [unused-return-value]
```

the count is read from the signature rather than the call, so `first(x)` is reported though it
passes one value.

a method returning `Self` with a parameter typed `Self` can hand back either its receiver or that
argument:

```by
class Version:
    def newer(self, other: Self) -> Self:
        return other

    def newest(self, *others: Self) -> Self:
        return self

def use_receiver(v: Version, w: Version):
    v.newer(w)  # error: [unused-return-value]
    v.newest()  # error: [unused-return-value]
```

a callable returning the type variable is a source of its own, beside a parameter of that type or
another such callable:

```by
def get[T](default: T, fetch: () -> T) -> T:
    return default

def either_of[T](f: () -> T, g: () -> T) -> T:
    return f()

def use_callable(x: int):
    get(x, lambda: x)  # error: [unused-return-value]
    either_of(lambda: x, lambda: x)  # error: [unused-return-value]
```

the diagnostic names the callee that picked, since its pick is what was lost:

```by
def parse(text: str) -> int:
    return 1

def use_parsed(x: int):
    pick(parse("1"), x)  # snapshot: unused-return-value
```

```snapshot
warning[unused-return-value]: The result of this call is unused
  --> src/mdtest_snippet.by:40:5
   |
40 |     pick(parse("1"), x)  # snapshot: unused-return-value
   |     ^^^^^^^^^^^^^^^^^^^
info: `pick` returns `int`
help: Decorate `pick` with `@ignorable_return_value` if discarding its result is expected
```

an ignorable callee stays silent whatever it picks among:

```by
@ignorable_return_value
def pick_ignorable[T](a: T, b: T) -> T:
    return a

def use_ignorable(x: int, y: int):
    pick_ignorable(x, y)  # ok
```

## matched overloads are judged one by one

each overload a call matches is counted on its own. when an argument of a gradual type matches more
than one overload, the call forwards only if every one of them hands back the same argument.

`overloaded.pyi`:

```pyi
from typing import overload

@overload
def same[T](value: T, flag: int) -> T: ...
@overload
def same[T](value: T, flag: str) -> T: ...
@overload
def choose[T](a: T, b: object, flag: int) -> T: ...
@overload
def choose[T](a: object, b: T, flag: str) -> T: ...
```

```py
from typing import Any

from overloaded import choose, same

def use(x: int, y: int, flag: Any):
    same(x, flag)  # ok
    choose(x, y, flag)  # error: [unused-return-value]
```

## a parameter that can supply a value of its own is not forwarded

a callee with a parameter that can give it a value of the type variable other than as an argument
itself, such as an element of a list, may return that value, so it is judged as itself. a parameter
that only takes such values, as a key function does, changes nothing.

```by
def first[T](items: list[T], default: T) -> T:
    return items[0] if items else default

def checked[T](value: T, key: (T) -> int) -> T:
    assert key(value) >= 0
    return value

def use(items: list[int], x: int):
    first(items, x)  # error: [unused-return-value]
    checked(x, lambda v: v)  # ok
```

a value of a type variable bounded by the one returned is a value of that one too, so a parameter of
that type is somewhere the result may come from:

```by
def other[T, R: T](a: T, b: R) -> T:
    return b

def use_bounded(x: int, y: int):
    other(x, y)  # error: [unused-return-value]
```

## a parameter left to its default is not forwarded

a parameter left to its default hands back what the callee chose, so a call that leaves one out is
judged as itself.

`defaults.pyi`:

```pyi
from typing import Callable

def either[T](value: T = ..., *, key: Callable[[T], int] = ...) -> T: ...
```

```by
from defaults import either

def length(text: str) -> int:
    return len(text)

def use(x: str):
    either(x)  # ok
    either(key=length)  # error: [unused-return-value]
```

## a marker on the callee decides before its arguments do

`@must_use_return_value` says the result of every call must be used, whatever it was given, and
`@ignorable_return_value` that it may be thrown away.

```by
def parse(text: str) -> int:
    return 1

@must_use_return_value
def checked[T](value: T) -> T:
    return value

@ignorable_return_value
def logged[T](value: T) -> T:
    print(value)
    return value

def use(x: int):
    checked(x)  # error: [unused-return-value]
    logged(parse("1"))  # ok
```

## a callee with no declaration behind it is not forwarded

a callable a decorator returns has no declaration a marker could be read from, so whether it hands
back what it was given is unknown, and it is judged as itself.

```py
from typing import Callable

from ty_extensions import must_use_return_value

def traced[**P, R](fn: Callable[P, R]) -> Callable[P, R]:
    return fn

@traced
@must_use_return_value
def checked[T](value: T) -> T:
    return value

def use(x: int):
    checked(x)  # error: [unused-return-value]
```

## a legacy type variable is forwarded as a PEP 695 one is

```py
from typing import TypeVar

T = TypeVar("T")

def parse(text: str) -> int:
    return 1

def same(value: T) -> T:
    return value

def use(x: int):
    same(x)  # ok
    same(parse("1"))  # error: [unused-return-value]
```

## a python module imports the markers from `basedpython.markers`

a python module has no markers in scope, so it imports them from the `basedpython` distribution,
whose decorators hand back what they decorate.

```toml
[environment]
python-version = "3.12"
python = "/.venv"

[rules]
unused-return-value = "warn"
```

`/.venv/<path-to-site-packages>/basedpython/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/basedpython/markers.py`:

```py
from typing import TypeVar

_Declaration = TypeVar("_Declaration")

def ignorable_return_value(declaration: _Declaration, /) -> _Declaration:
    return declaration

def must_use_return_value(declaration: _Declaration, /) -> _Declaration:
    return declaration
```

```py
from basedpython.markers import ignorable_return_value, must_use_return_value

@ignorable_return_value
def prime_cache(key: str) -> bytes:
    return b""

@ignorable_return_value
class Builder:
    def step(self) -> "Builder":
        return self

    @must_use_return_value
    def build(self) -> int:
        return 1

prime_cache("k")
Builder().step()
Builder().build()  # error: [unused-return-value]
```

## a coroutine is `unused-coroutine`'s to report

what went missing is the `await`, not the use of what it would have produced. once awaited, the
result is an ordinary one.

```py
async def fetch() -> bytes:
    return b""

async def main() -> None:
    fetch()  # error: [unused-coroutine]
    await fetch()  # error: [unused-return-value]
```

## a statement expression's value is used

the last expression of a branch is what the statement expression produces, so it is read by whatever
the statement expression stands in. a call earlier in the same branch is discarded like any other.

```by
def parse(text: str) -> int:
    return 1

def f(c: bool) -> int:
    a = if c:
        parse("1")  # error: [unused-return-value]
        parse("2")
    else:
        try:
            parse("3")
        except ValueError:
            0
    return a
```

## a coroutine in a value position is awaited by whoever reads it

```by
async def fetch() -> bytes:
    return b""

async def load(c: bool) -> bytes:
    a = if c:
        fetch()
    else:
        fetch()
    return await a
```

## a value that no call produced

a bare expression statement discards a value too, but nothing was called to produce it, so there is
no declaration this could be about.

```py
def f(a: int) -> None:
    a
    a + 1
    "a docstring-shaped string"
```

## a marker is a decorator and nothing else

both markers are available without importing them, so a file that writes one where a *type* goes has
written an ordinary name that nothing defines.

```by
a: ignorable_return_value  # error: [unresolved-reference]
```

## the standard library carries the markers

the members whose result is idiomatically thrown away are marked in basedpython's own stubs.

```py
import subprocess

entries = [1, 2]
entries.pop()
{"a": 1}.setdefault("b", 2)
subprocess.run(["ls"])

"done".strip()  # error: [unused-return-value]
```

## the standard library marks the copies it makes

a stdlib function or method that hands back a new value of what it was given, a copy or a variant of
its receiver, is marked as one whose result must be used, so it is reported whatever it was given.

```toml
[environment]
python-version = "3.13"

[rules]
unused-return-value = "warn"
```

```py
import copy
import dataclasses
import os.path
from pathlib import Path

@dataclasses.dataclass
class Point:
    x: int

def use(p: Point, items: list[int], path: Path, name: str):
    copy.copy(items)  # error: [unused-return-value]
    copy.deepcopy(items)  # error: [unused-return-value]
    copy.replace(p, x=1)  # error: [unused-return-value]
    dataclasses.replace(p, x=1)  # error: [unused-return-value]
    path.with_suffix(".txt")  # error: [unused-return-value]
    os.path.normpath(name)  # error: [unused-return-value]
    max(items[0], items[1])  # error: [unused-return-value]
```

## the settings mark what nobody can decorate

a declaration in a package or the standard library can't be decorated by the project that uses it,
so `ignorable-return-value` and `must-use-return-value` name it instead, as a dotted name the
project could import it by.

```toml
[environment]
python-version = "3.12"
python = "/.venv"

[rules]
unused-return-value = "warn"

[analysis]
ignorable-return-value = ["store.save", "store.Session"]
```

`/.venv/<path-to-site-packages>/store/__init__.pyi`:

```pyi
def save(record: object) -> int: ...
def load(key: str) -> object: ...

class Session:
    def __init__(self) -> None: ...
    def commit(self) -> int: ...
```

a function entry marks the function, and a class entry its constructor and every method its body
defines. a declaration that is not the project's own is one the diagnostic asks to be listed:

```py
from store import Session, load, save

def use(session: Session):
    save(1)  # ok
    Session()  # ok
    session.commit()  # ok

load("k")  # snapshot: unused-return-value
```

```snapshot
warning[unused-return-value]: The result of this call is unused
 --> src/mdtest_snippet.py:8:1
  |
8 | load("k")  # snapshot: unused-return-value
  | ^^^^^^^^^
info: `load` returns `object`
help: List `store.load` in the `ignorable-return-value` setting if discarding its result is expected
```

## a module entry marks everything declared in it

the entry for a package covers its submodules too.

```toml
[environment]
python-version = "3.12"
python = "/.venv"

[rules]
unused-return-value = "warn"

[analysis]
ignorable-return-value = ["store"]
```

`/.venv/<path-to-site-packages>/store/__init__.pyi`:

```pyi
def save(record: object) -> int: ...
```

`/.venv/<path-to-site-packages>/store/cache.pyi`:

```pyi
def prime(key: str) -> bytes: ...
```

`/.venv/<path-to-site-packages>/other.pyi`:

```pyi
def load(key: str) -> object: ...
```

```py
from other import load
from store import save
from store.cache import prime

save(1)  # ok
prime("k")  # ok
load("k")  # error: [unused-return-value]
```

## an entry is resolved as an import is

a name a package re-exports names what it re-exports, so the entry is the name a caller imports.

```toml
[environment]
python-version = "3.12"
python = "/.venv"

[rules]
unused-return-value = "warn"

[analysis]
ignorable-return-value = ["webclient.post"]
```

`/.venv/<path-to-site-packages>/webclient/__init__.pyi`:

```pyi
from .api import post as post, get as get
```

`/.venv/<path-to-site-packages>/webclient/api.pyi`:

```pyi
def post(url: str) -> object: ...
def get(url: str) -> object: ...
```

```py
from webclient.api import get, post

post("u")  # ok
get("u")  # error: [unused-return-value]
```

## the more specific entry wins

an entry for a member decides over one for its class or module, so `must-use-return-value` takes
back one member of an ignorable package. naming one declaration in both lists makes it must-use.

```toml
[environment]
python-version = "3.12"
python = "/.venv"

[rules]
unused-return-value = "warn"

[analysis]
ignorable-return-value = ["fluent", "fluent.Builder.reset"]
must-use-return-value = ["fluent.Builder.build", "fluent.Builder.reset"]
```

`/.venv/<path-to-site-packages>/fluent.pyi`:

```pyi
from typing import Self

class Builder:
    def step(self) -> Self: ...
    def build(self) -> int: ...
    def reset(self) -> int: ...
```

```py
from fluent import Builder

def use(b: Builder):
    Builder().step()  # ok
    b.build()  # error: [unused-return-value]
    b.reset()  # error: [unused-return-value]
```

## a decorator and an entry for one declaration

a decorator is read at the level of what it decorates, together with an entry naming the same
declaration, so a decorated function is decided by its decorator over an entry for its module, and
an entry naming it must-use wins over its decorator as a second decorator would.

```toml
[environment]
python-version = "3.12"

[rules]
unused-return-value = "warn"

[analysis]
ignorable-return-value = ["jobs"]
must-use-return-value = ["jobs.cleanup"]
```

`jobs.by`:

```by
@must_use_return_value
def run() -> int:
    return 1

@ignorable_return_value
def cleanup() -> int:
    return 1

def queue() -> int:
    return 1
```

```by
from jobs import cleanup, queue, run

queue()  # ok
run()  # error: [unused-return-value]
cleanup()  # error: [unused-return-value]
```

## an entry that names nothing marks nothing

```toml
[environment]
python-version = "3.12"

[rules]
unused-return-value = "warn"

[analysis]
ignorable-return-value = ["missing.thing"]
```

```py
def parse(text: str) -> int:
    return 1

parse("1")  # error: [unused-return-value]
```
