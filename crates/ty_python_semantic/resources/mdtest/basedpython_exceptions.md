# basedpython: exception tracking

Every function has an exception set: the exceptions that can escape a call to it. It is inferred
from the body — `raise`, `assert`, and calls to functions whose bodies are visible — and narrowed by
`try` / `except`. A `raises` clause declares the set instead, and the body is checked against it.

The clause holds an ordinary type expression, so `Never` cannot raise, `A | B` is a union,
`not TypeError` is everything but that, and `...` opts out.

```toml
[environment]
python-version = "3.12"
```

## exceptions propagate through calls

An undeclared function simply propagates what it can raise to its callers, so neither `f` nor `g` is
an error. `main` is the entry point and has no caller to propagate to.

```by
def f():
    raise TypeError

def g():
    f()

def h():
    try:
        g()
    except TypeError:
        pass

def main():
    # error: [unhandled-exception] "`TypeError` can escape `main`, the entry point"
    g()
```

## a handled exception does not escape

```by
def raises_type_error():
    raise TypeError

def main():
    try:
        raises_type_error()
    except TypeError:
        pass
```

## only the handled part of a union stops escaping

```by
def both():
    if True:
        raise TypeError
    raise ValueError

def main():
    try:
        # error: [unhandled-exception] "`ValueError` can escape `main`, the entry point"
        both()
    except TypeError:
        pass
```

## a broader handler catches a subclass

```by
def f():
    raise TypeError

def main():
    try:
        f()
    except Exception:
        pass
```

## a bare except catches everything

```by
def f():
    raise SystemExit

def main():
    try:
        f()
    except:
        pass
```

## a handler body raises on its own

```by
def f():
    raise TypeError

def main():
    try:
        f()
    except TypeError:
        # error: [unhandled-exception] "`ValueError` can escape `main`, the entry point"
        raise ValueError
```

## else and finally are not protected by the handlers

The `try` body has to be able to raise, or its handler is never entered and nothing after it is
analysed either.

```by
def risky() -> int:
    raise ValueError

def f():
    raise TypeError

def main():
    try:
        # error: [unhandled-exception] "`ValueError` can escape `main`, the entry point"
        risky()
    except TypeError:
        pass
    else:
        # error: [unhandled-exception] "`TypeError` can escape `main`, the entry point"
        f()
    finally:
        # error: [unhandled-exception] "`TypeError` can escape `main`, the entry point"
        f()
```

## a declared clause is checked against the body

```by
def f() raises TypeError:
    raise TypeError

def g() raises TypeError:
    # error: [undeclared-raise] "`g` can raise `ValueError`, which its `raises` clause does not include"
    raise ValueError

def h() -> int raises TypeError | ValueError:
    if True:
        raise TypeError
    raise ValueError
```

## a declaration is what callers see

`declared` can only raise `TypeError` as far as its callers are concerned, whatever its body does.

```by
def declared() raises TypeError:
    raise TypeError

def main():
    try:
        declared()
    except TypeError:
        pass
```

## a stored function still raises what it declares

a type inferred from a stored value is widened, but a `.by` module keeps a function's own type
rather than widening it to a callable type, which has no `raises` clause. so a call through a
function read back out of a list, a dict, a tuple or an attribute still raises what the function
declares

```by
def p() -> int raises ValueError:
    raise ValueError

class Holder:
    def __init__(self):
        self.p = p

listed = [p]
keyed = {"a": p}
paired = (p, 1)
held = Holder()
appended = []
appended.append(p)

def from_list() -> int raises KeyError:
    # error: [undeclared-raise] "`from_list` can raise `ValueError`, which its `raises` clause does not include"
    return listed[0]()

def from_dict() -> int raises KeyError:
    # error: [undeclared-raise] "`from_dict` can raise `ValueError`, which its `raises` clause does not include"
    return keyed["a"]()

def from_tuple() -> int raises KeyError:
    # error: [undeclared-raise] "`from_tuple` can raise `ValueError`, which its `raises` clause does not include"
    return paired[0]()

def from_attribute() -> int raises KeyError:
    # error: [undeclared-raise] "`from_attribute` can raise `ValueError`, which its `raises` clause does not include"
    return held.p()

def from_append() -> int raises KeyError:
    # error: [undeclared-raise] "`from_append` can raise `ValueError`, which its `raises` clause does not include"
    return appended[0]()
```

## `raises Never` cannot raise

```by
def pure() raises Never:
    return

def impure() raises Never:
    # error: [undeclared-raise] "`impure` can raise `TypeError`, which its `raises` clause does not include"
    raise TypeError
```

## `raises ...` opts out of tracking

```by
def anything(fail: bool) raises ...:
    if fail:
        raise TypeError

def main():
    anything(False)
```

## a generic function's clause is inferred once

A generic function's signature is inferred in its type-parameter scope, while a non-generic one's is
deferred to the enclosing scope. Both reach the same inference, so the clause must not also be
inferred on the way there. `raises ...` is the case that shows it: the ellipsis is the gradual
exception set rather than a type expression, so it is inferred as the plain value it is, and
inferring one expression twice in a single region is a hard error.

```by
def gradual[T](value: T) -> T raises ...:
    raise TypeError
```

The clause still reaches the check on the body, which is what says it was inferred at all.

```by
def declared[T](value: T) -> T raises TypeError:
    # error: [undeclared-raise] "`declared` can raise `ValueError`, which its `raises` clause does not include"
    raise ValueError
```

## a negated clause is checked, but strictly

`not TypeError` is the ordinary negation type, and the body is checked against it with ordinary
assignability. That is strict here: any two exception classes can be combined by a third that
inherits both, so `ValueError` is not *provably* outside `TypeError` and is reported too. Declaring
what a function does raise, or `raises Never`, is the practical way to rule an exception out.

```by
def quiet() raises not TypeError:
    return

def f() raises not TypeError:
    # error: [undeclared-raise] "`f` can raise `TypeError`, which its `raises` clause does not include"
    raise TypeError

def g() raises not TypeError:
    # error: [undeclared-raise] "`g` can raise `ValueError`, which its `raises` clause does not include"
    raise ValueError
```

## a clause with no exception in it is rejected

```by
# error: [invalid-raises-clause] "`int` contains no exception, so nothing can satisfy this `raises` clause"
def f() raises int:
    return
```

## a type parameter in a clause must be bounded by an exception

A type parameter stands for one type the caller chooses, so `raises T` says something about
exceptions only when every type `T` can be is an exception. That is what its declaration says: a
parameter with no bound at all can be `int` as easily as `OSError`.

```by
# error: [invalid-raises-clause] "`T` is not always an exception, so it cannot appear in a `raises` clause"
def f[T](value: T) raises T:
    return
```

A set of constraints has to be all exceptions, since the caller can pick any one of them.

```by
# error: [invalid-raises-clause] "`T` is not always an exception, so it cannot appear in a `raises` clause"
def g[T in (int, KeyError)](value: T) raises T:
    return
```

An upper bound of `BaseException`, or of any exception below it, is enough, and so is a set of
constraints that are all exceptions.

```by
def bounded[T: OSError](value: T) raises T:
    return

def constrained[T in (KeyError, IndexError)](value: T) raises T:
    return
```

Only a member of the set itself has to be an exception. A type parameter inside one is a type
argument of an exception class, and `E[int]` is as much an exception as `E[OSError]`.

```by
class E[X](Exception): ...

def wrapped[X](value: X) raises E[X]:
    return
```

## a call reads a clause's type parameter as what it solved

The callee writes its exception set in terms of its own type parameters, so what escapes a
particular call is that set with what the call solved them to. `raise_it(TypeError())` raises a
`TypeError`, and nothing else.

```by
def raise_it[T: BaseException](error: T) raises T:
    raise error

def caller() raises TypeError:
    raise_it(TypeError())

def wrong() raises ValueError:
    # error: [undeclared-raise] "`wrong` can raise `TypeError`, which its `raises` clause does not include"
    raise_it(TypeError())
```

A body with no clause of its own is read the same way, since the set recovered from it is in the
same type parameters.

```by
def undeclared[T: BaseException](error: T):
    raise error

def calls_undeclared() raises KeyError:
    undeclared(KeyError())
```

The caller's own type parameters survive: a call that solves the callee's `T` to the caller's `U`
raises `U`, which is exactly what the caller declared.

```by
def forwards[U: BaseException](error: U) raises U:
    raise_it(error)
```

## a recursive call raises what it solves the parameter to

A call back into the same function is read the same way. When it solves the type parameter to
something else, it raises that something else: `f(KeyError(), False)` raises a `KeyError` whatever
the outer call was made with.

```by
def f[T: BaseException](error: T, again: bool) raises T:
    if again:
        # error: [undeclared-raise] "`f` can raise `KeyError`, which its `raises` clause does not include"
        f(KeyError(), False)
    raise error
```

A body with no clause gets the same answer, and passes it on to its callers.

```by
def g[T: BaseException](error: T, again: bool):
    if again:
        g(KeyError(), False)
    raise error

def caller() raises ValueError:
    # error: [undeclared-raise] "`caller` can raise `KeyError`, which its `raises` clause does not include"
    g(ValueError(), True)
```

## a call that may run one of several functions raises what each of them does

Each function's type parameter is solved by itself:

```by
def fail[E: Exception](error: type[E]) -> int raises E:
    raise error()

def fail_twice[E: Exception](error: type[E]) -> int raises E | OSError:
    raise error()

def either(first: bool) raises ValueError:
    # error: [undeclared-raise] "`either` can raise `OSError`, which its `raises` clause does not include"
    (fail if first else fail_twice)(ValueError)
```

## a closure names its enclosing function's type parameter

A function nested in a generic one can raise a value of the enclosing function's type parameter.
Where the closure is called, that parameter is still in scope and still means what the enclosing
function was called with, so it stays as it is.

```by
def outer[T: BaseException](error: T) raises T:
    def inner():
        raise error
    inner()
```

## a class's type parameter in a clause is read through the receiver

A method may name its class's type parameter, and the receiver is what says which exception that is.
It is found wherever in the receiver's ancestry the method was declared, and a call through the
class itself reads it the same way.

```by
class Reader[T: BaseException]:
    def read(self) raises T:
        return

class FileReader(Reader[OSError]):
    pass

def read_one(reader: Reader[KeyError]) raises KeyError:
    reader.read()

def read_file(reader: FileReader) raises OSError:
    reader.read()

def read_unbound(reader: Reader[KeyError]) raises KeyError:
    Reader[KeyError].read(reader)
```

A classmethod has no instance at all, and the class it is called through says which exception it is.

```by
class Source[T: BaseException]:
    @classmethod
    def open(cls) raises T:
        return

def open_one() raises KeyError:
    Source[KeyError].open()
```

## an explicit specialization is read like a solved call

Specializing a function explicitly names its type parameter where a call would otherwise solve it,
and the call raises what was named.

```by
def raise_os[T: OSError](error: T) raises T:
    raise error

def explicit() raises FileNotFoundError:
    raise_os[FileNotFoundError](FileNotFoundError())

def wrong() raises PermissionError:
    # error: [undeclared-raise] "`wrong` can raise `FileNotFoundError`, which its `raises` clause does not include"
    raise_os[FileNotFoundError](FileNotFoundError())
```

The specialization belongs to the function's type, so it is still there when that is held in a
variable, and a caller can specialize with its own type parameter.

```by
def aliased() raises FileNotFoundError:
    raise_found = raise_os[FileNotFoundError]
    raise_found(FileNotFoundError())

def forwards[U: OSError](error: U) raises U:
    raise_os[U](error)
```

## a call that does not bind raises nothing known

A call that does not type-check solves nothing, so its callee's type parameter says nothing about
what it raises. The call is already reported, and the exception analysis adds nothing to it.

```by
def raise_it[T: BaseException](error: T) raises T:
    raise error

def caller() raises Never:
    raise_it(1)  # error: [invalid-argument-type]
```

## `assert` raises `AssertionError`

```by
def check(value: int):
    assert value > 0

def main():
    # error: [unhandled-exception] "`AssertionError` can escape `main`, the entry point"
    check(1)
```

## a handler that re-raises does not catch

A bare `raise` re-raises what its handler caught, so the handler stops nothing. What escapes is
reported where it was first raised:

```by
def f():
    raise TypeError

def main():
    try:
        # error: [unhandled-exception] "`TypeError` can escape `main`, the entry point"
        f()
    except TypeError:
        raise
```

That keeps the exception as precise as it was raised, rather than widening it to everything the
handler names:

```by
def g() raises TypeError:
    try:
        raise TypeError
    except Exception:
        raise  # no diagnostic
```

A later handler in the same `try` only sees what a re-raising one cannot take. `raise ValueError`
raises exactly a `ValueError`, which `except TypeError` never takes, so the handler after it catches
it:

```by
def h() raises Never:
    try:
        raise ValueError  # no diagnostic
    except TypeError:
        raise
    except ValueError:
        pass
```

An `Exception` that is not known exactly may be a `TypeError`, and that part is re-raised before
`except Exception` sees it:

```by
def i(error: Exception) raises Never:
    try:
        # error: [undeclared-raise] "`i` can raise `TypeError`, which its `raises` clause does not include"
        raise error
    except TypeError:
        raise
    except Exception:
        pass
```

## a handler naming a `type[...]` may catch less than it names

A value typed `type[KeyError]` may hold any subclass of `KeyError`, so a handler naming it is not
known to catch every `KeyError`:

```by
def f(cls: type[KeyError]) raises Never:
    try:
        # error: [undeclared-raise] "`f` can raise `KeyError`, which its `raises` clause does not include"
        raise KeyError
    except cls:
        pass
```

## a bare `raise` outside a handler re-raises what its caller is handling

A bare `raise` re-raises the exception being handled, and only raises `RuntimeError` when nothing
is. Outside a handler of its own, that is up to the code calling the function, so it may be any
exception:

```by
def main():
    # error: [unhandled-exception] "`BaseException` can escape `main`, the entry point"
    raise
```

A helper that re-raises is how a handler hands the exception it caught back out:

```by
def reraise():
    raise

def f() raises Never:
    try:
        raise KeyError
    except KeyError:
        # error: [undeclared-raise] "`f` can raise `BaseException`, which its `raises` clause does not include"
        reraise()
```

## a nested function does not raise where it is defined

```by
def main():
    def inner():
        raise TypeError
```

## recursion terminates

a function that calls itself is followed once. each of these gets its own `main`, because a body
that always raises returns `Never` and so anything after the call would be unreachable

```by
def down(n: int):
    if n > 0:
        down(n - 1)
    raise ValueError

def main():
    # error: [unhandled-exception] "`ValueError` can escape `main`, the entry point"
    down(3)
```

## mutual recursion terminates

```by
def ping(n: int):
    pong(n)

def pong(n: int):
    if n > 0:
        ping(n - 1)
    raise TypeError

def main():
    # error: [unhandled-exception] "`TypeError` can escape `main`, the entry point"
    ping(3)
```

## a stub may declare what it raises

The default is what makes the feature usable, not a limit: a stub that declares a clause propagates
it to callers across modules, which is how a dependency opts its api in.

`reader.byi`:

```byi
def read() raises OSError: ...
def quiet() raises Never: ...
```

```by
from reader import read, quiet

def main():
    quiet()
    # error: [unhandled-exception] "`OSError` can escape `main`, the entry point"
    read()
```

## a tuple handler catches each of its members

```by
def both():
    if True:
        raise TypeError
    raise ValueError

def main():
    try:
        both()
    except (TypeError, ValueError):
        pass
```

## a tuple handler covering part of the union leaves the rest

```by
def both():
    if True:
        raise TypeError
    raise ValueError

def partial() raises Never:
    try:
        # error: [undeclared-raise] "`partial` can raise `ValueError`, which its `raises` clause does not include"
        both()
    except (TypeError,):
        pass
```

## a `with` statement raises what its context manager raises

Entering and exiting a context manager are calls, and what they raise escapes at the `with` item.
The body is walked like any other:

```by
class CM:
    def __enter__(self) -> int:
        raise OSError

    def __exit__(self, *args: object) -> None: ...

def main():
    # error: [unhandled-exception] "`OSError` can escape `main`, the entry point"
    with CM() as value:
        # error: [unhandled-exception] "`TypeError` can escape `main`, the entry point"
        raise TypeError
```

## a generator handles what is thrown in at its `yield`

A generator can be handed an exception where it is suspended, and `contextlib.contextmanager` hands
it whatever the body of a `with` statement raises. A `Yield` member of the `raises` clause says what
happens to it: one in `Suppresses` never escapes, one in `MaySuppress` may be swallowed, and
anything else passes through. A bare `Yield`, or no `Yield` at all, passes everything through:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def passes() -> Generator[None] raises Yield:
    yield

def swallows_everything() -> Generator[None] raises Yield[Suppresses=BaseException]:
    try:
        yield
    except:
        pass

def swallows_type_errors() -> Generator[None] raises Yield[Suppresses=TypeError]:
    try:
        yield
    except TypeError:
        pass
```

A handler that can re-raise may let the exception through, and one that can also finish may swallow
it, which only `MaySuppress` describes:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def ignore_missing(path: str) -> Generator[None] raises Yield[MaySuppress=FileNotFoundError]:
    try:
        yield
    except FileNotFoundError as error:
        if error.filename != path:
            raise
```

What may be swallowed includes what always is, so `MaySuppress` defaults to `Suppresses`, and a
generator that does both names the first in the second as well:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def both(path: str) -> Generator[None] raises Yield[Suppresses=TypeError, MaySuppress=TypeError | FileNotFoundError]:
    try:
        yield
    except TypeError:
        pass
    except FileNotFoundError as error:
        if error.filename != path:
            raise

# error: [invalid-raises-clause] "`MaySuppress` leaves out `TypeError`, which `Suppresses` always swallows"
def unordered() -> Generator[None] raises Yield[Suppresses=TypeError, MaySuppress=ValueError]:
    try:
        yield
    except TypeError:
        pass
```

## what a generator does with a thrown-in exception, statement by statement

`yield from` hands the exception to the generator it delegates to, which may swallow anything:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def inner() -> Generator[None]:
    yield

def delegates() -> Generator[None] raises Yield[MaySuppress=BaseException]:
    yield from inner()
```

An `except*` clause handles a thrown-in exception as an `except` clause does, and may handle every
part of an exception group thrown in:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def star() -> Generator[None] raises Yield[Suppresses=TypeError, MaySuppress=TypeError | BaseExceptionGroup]:
    try:
        yield
    except* TypeError:
        pass
```

A `finally` that can `return` discards the exception in flight, whether the `yield` is in the `try`
body, a handler or the `else` block:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def work() -> None: ...

def discards(flag: bool) -> Generator[None] raises Yield[MaySuppress=BaseException]:
    try:
        work()
    except KeyError:
        yield
    else:
        yield
    finally:
        if flag:
            return

def keeps(flag: bool) -> Generator[None] raises Yield:
    try:
        work()
    except KeyError:
        # error: [undeclared-raise] "`keeps` can swallow `BaseException` thrown in at a `yield`, which its `raises` clause does not allow"
        yield
    finally:
        if flag:
            return
```

Each `yield` is checked on its own, so a mismatch is reported where it is:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def second() -> Generator[None] raises Yield[Suppresses=TypeError]:
    try:
        yield
    except TypeError:
        pass
    # error: [undeclared-raise] "`second` can let `TypeError` thrown in at a `yield` escape, which its `raises` clause says it suppresses"
    yield
```

## a `Yield` clause is checked against the body

The body may swallow no more than the clause allows, and may let through nothing the clause says it
suppresses:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def swallows(path: str) -> Generator[None] raises Yield:
    try:
        # error: [undeclared-raise] "`swallows` can swallow `FileNotFoundError` thrown in at a `yield`, which its `raises` clause does not allow"
        yield
    except FileNotFoundError as error:
        if error.filename != path:
            raise

def lets_through(path: str) -> Generator[None] raises Yield[Suppresses=FileNotFoundError]:
    try:
        # error: [undeclared-raise] "`lets_through` can let `FileNotFoundError` thrown in at a `yield` escape, which its `raises` clause says it suppresses"
        yield
    except FileNotFoundError as error:
        if error.filename != path:
            raise
```

## `Yield` needs a generator

Nothing is thrown in at a `yield` of a function that is not a generator, a context manager's exit
method included:

```by
from _basedpython_extensions import Yield

# error: [invalid-raises-clause] "`f` is not a generator, so nothing is thrown in for `Yield` to describe"
def f() raises Yield:
    pass

class Manager:
    def __enter__(self): ...
    # error: [invalid-raises-clause] "`__exit__` is not a generator, so nothing is thrown in for `Yield` to describe"
    def __exit__(self, *args: object) -> bool raises Yield[Suppresses=TypeError]:
        return True
```

The same holds for a callable type, which is a generator only if what it returns may be one:

```by
from collections.abc import Iterator
from _basedpython_extensions import Yield

def takes(callback: () -> Iterator[None] raises Yield[Suppresses=TypeError]): ...  # no diagnostic

# error: [invalid-raises-clause] "a callable returning `None` is not a generator, so nothing is thrown in for `Yield` to describe"
def takes_none(callback: () -> None raises Yield[Suppresses=TypeError]): ...

# error: [invalid-raises-clause] "`int` contains no exception, so nothing can satisfy this `raises` clause"
def takes_int(callback: () -> None raises int): ...
```

## a `with` statement swallows what its context manager's exit method guards

An exit method swallows the exception in flight by returning true, so a guard on that exception says
what it swallows. `-> value is TypeError` swallows a `TypeError` and lets everything else through:

```by
from types import TracebackType

class IgnoreTypeErrors:
    def __enter__(self): ...
    def __exit__(self, type: type[BaseException]?, value: BaseException?, traceback: TracebackType?) -> value is TypeError:
        return isinstance(value, TypeError)


def f() raises Never:
    with IgnoreTypeErrors():
        raise TypeError  # no diagnostic

def g() raises Never:
    with IgnoreTypeErrors():
        # error: [undeclared-raise] "`g` can raise `ValueError`, which its `raises` clause does not include"
        raise ValueError
```

`contextlib.suppress` says the same about the exceptions it is given:

`uses_suppress.by`:

```by
from contextlib import suppress

def h() raises Never:
    with suppress(KeyError):
        raise KeyError  # no diagnostic
```

## `suppress` always swallows only the classes written at the call

`suppress(KeyError)` is given `KeyError` itself, so it always swallows one. A class given as a
`type[...]` value may be any subclass of its class, and a collection unpacked into the call may be
empty, so `suppress` only may swallow those:

```by
from contextlib import suppress

def written() raises Never:
    with suppress(KeyError, ValueError):
        raise ValueError  # no diagnostic

def given(cls: type[LookupError]) raises Never:
    with suppress(cls):
        # error: [undeclared-raise] "`given` can raise `IndexError`, which its `raises` clause does not include"
        raise IndexError

def unpacked(classes: list[type[ValueError]]) raises Never:
    with suppress(*classes):
        # error: [undeclared-raise] "`unpacked` can raise `ValueError`, which its `raises` clause does not include"
        raise ValueError

def may(cls: type[LookupError]):
    x = 1
    with suppress(cls):
        raise LookupError
    reveal_type(x)  # revealed: 1

def classes(cls: type[LookupError]):
    reveal_type(suppress(KeyError, ValueError))  # revealed: final suppress[KeyError | ValueError, KeyError | ValueError]
    reveal_type(suppress(cls))  # revealed: final suppress[LookupError, Never]
```

## an exit method may swallow what its guard is true for

`else` says what a false result means on its own, so an exit method can always swallow one exception
and only sometimes another. This one always swallows a `FileNotFoundError` and may swallow any other
`OSError`:

```by
from types import TracebackType

class IgnoreMissing:
    def __init__(self, path: str):
        self.path = path

    def __enter__(self): ...
    def __exit__(self, type: type[BaseException]?, value: BaseException?, traceback: TracebackType?) -> value is OSError else value is not FileNotFoundError:
        return isinstance(value, FileNotFoundError) or (isinstance(value, OSError) and value.filename == self.path)

def f() raises Never:
    with IgnoreMissing("a"):
        raise FileNotFoundError  # no diagnostic

def g() raises Never:
    with IgnoreMissing("a"):
        # error: [undeclared-raise] "`g` can raise `PermissionError`, which its `raises` clause does not include"
        raise PermissionError

def h():
    x = 1
    with IgnoreMissing("a"):
        raise PermissionError
    reveal_type(x)  # revealed: 1

def i():
    x = 1
    with IgnoreMissing("a"):
        raise ValueError
    reveal_type(x)  # revealed: Never
```

## an exit method without a guard follows the typing specification

With no guard on the exception, the exit method's return type decides: one that can return `True`
may swallow anything, and one that cannot swallows nothing:

```by
class MaySwallow:
    def __enter__(self): ...
    def __exit__(self, *args: object) -> bool:
        return True

def f():
    x = 1
    with MaySwallow():
        raise ValueError
    reveal_type(x)  # revealed: 1
```

## an exit method's guard can be read off its body

An exit method that writes no return type and returns `isinstance(value, TypeError)` states the
guard `value is TypeError` in its body, and is read as such:

```toml
[environment]
python-version = "3.12"

[analysis]
return-type-inference = "always"
```

```by
from types import TracebackType

class Inferred:
    def __enter__(self): ...
    def __exit__(self, type: type[BaseException]?, value: BaseException?, traceback: TracebackType?):
        return isinstance(value, TypeError)

def f():
    x = 1
    with Inferred():
        raise ValueError
    reveal_type(x)  # revealed: Never
```

## `contextmanager` carries what the generator does

`contextlib.contextmanager` takes the generator's set, so the context manager it builds suppresses
what the generator suppresses:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def passes() -> Generator[None]:
    yield

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

def f() raises Never:
    with swallows_type_errors():
        raise TypeError  # no diagnostic

def g() raises Never:
    with swallows_type_errors():
        # error: [undeclared-raise] "`g` can raise `ValueError`, which its `raises` clause does not include"
        raise ValueError

def h() raises Never:
    with passes():
        # error: [undeclared-raise] "`h` can raise `TypeError`, which its `raises` clause does not include"
        raise TypeError
```

## `asynccontextmanager` carries what the async generator does

`asynccontextmanager` does the same as `contextmanager`, for an async generator:

```by
from collections.abc import AsyncGenerator
from contextlib import asynccontextmanager

@asynccontextmanager
async def swallows_type_errors() -> AsyncGenerator[None]:
    try:
        yield
    except TypeError:
        pass

async def f() raises Never:
    async with swallows_type_errors():
        raise TypeError  # no diagnostic

async def g() raises Never:
    async with swallows_type_errors():
        # error: [undeclared-raise] "`g` can raise `ValueError`, which its `raises` clause does not include"
        raise ValueError
```

## several context managers each stop what they suppress

Each context manager of a `with` statement, written as one item or nested, stops what it suppresses,
and a manager that is one of several only suppresses what all of them do:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

@contextmanager
def swallows_key_errors() -> Generator[None]:
    try:
        yield
    except KeyError:
        pass

def items(flag: bool) raises Never:
    with swallows_type_errors(), swallows_key_errors():
        if flag:
            raise TypeError  # no diagnostic
        raise KeyError  # no diagnostic

def nested(flag: bool) raises Never:
    with swallows_type_errors():
        with swallows_key_errors():
            if flag:
                raise TypeError  # no diagnostic
            raise KeyError  # no diagnostic

def either(flag: bool) raises Never:
    manager = swallows_type_errors() if flag else swallows_key_errors()
    with manager:
        # error: [undeclared-raise] "`either` can raise `TypeError`, which its `raises` clause does not include"
        raise TypeError
```

## a context manager whose generator is not known may swallow anything

A context manager whose generator is not known may raise and swallow anything, and accepts every
context manager built from a generator:

```by
from collections.abc import Generator
from contextlib import contextmanager, _GeneratorContextManager, suppress

@contextmanager
def opens() -> Generator[None]:
    raise OSError
    yield

def annotated() -> _GeneratorContextManager[None]:
    return opens()  # no diagnostic

def unknown(manager: _GeneratorContextManager[None]):
    x = 1
    with manager:
        raise TypeError
    reveal_type(x)  # revealed: 1

def unknown_suppress(manager: suppress):
    x = 1
    with manager:
        raise TypeError
    reveal_type(x)  # revealed: 1
```

## a context manager of type `Any` swallows nothing

Few context managers swallow exceptions, so one of type `Any` is taken not to, and a function that
returns from inside it has no other way out. The value `urlopen` returns is one:

```by
from typing import Any
from urllib.request import urlopen

def fetch(url: str) -> bytes:
    with urlopen(url) as response:
        return response.read()

def raises(manager: Any):
    x = 1
    with manager:
        raise TypeError
    reveal_type(x)  # revealed: Never

async def asynchronous(manager: Any) -> int:
    async with manager:
        return int("1")
```

A context manager whose exit method returns `Any`, or whose class has a base of type `Any`, swallows
nothing either:

```by
class ExitsWithAny:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> Any: ...

def make_base() -> Any:
    return object

Base = make_base()

class Derived(Base): ...

def exits_with_any(manager: ExitsWithAny) -> int:
    with manager:
        return int("1")

def derived(manager: Derived) -> int:
    with manager:
        return int("1")
```

A union still swallows what its other members do:

```by
class Swallows:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> bool:
        return True

# error: [invalid-implicit-return]
def either(manager: Any | Swallows) -> int:
    with manager:
        return int("1")
```

A context manager built from a generator that uses one of type `Any` swallows nothing either:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def wraps(manager: Any) -> Generator[None]:
    with manager:
        yield

reveal_type(wraps)  # revealed: (manager: Any) -> _GeneratorContextManager[None, None, None, Never, Never, Never]
```

## a function that hands back a generator does not say what that generator does

A function that returns a generator without being a generator function is where the generator comes
from, not what it runs: what the generator raises, and what it does with an exception thrown in, are
the generator's own. So a context manager built from such a function may raise and swallow anything:

```by
from collections.abc import Generator
from contextlib import contextmanager

def swallows_key_errors() -> Generator[None]:
    try:
        yield
    except KeyError:
        pass

def factory() -> Generator[None]:
    return swallows_key_errors()

reveal_type(contextmanager(factory))  # revealed: () -> _GeneratorContextManager[None, None, None, Unknown, Unknown, Unknown]

def f():
    x = 1
    with contextmanager(factory)():
        raise KeyError
    reveal_type(x)  # revealed: 1
```

Its body cannot show what the generator it returns does, so it cannot declare that either:

```by
from collections.abc import Generator
from _basedpython_extensions import Yield

def swallows_key_errors() -> Generator[None]:
    try:
        yield
    except KeyError:
        pass

# error: [invalid-raises-clause] "`factory` is not a generator function, so its body does not show what the generator it returns does with an exception thrown in"
def factory() -> Generator[None] raises Yield[Suppresses=KeyError]:
    return swallows_key_errors()
```

## what the generator raises on its own escapes the `with` statement

What a generator wrapped by `contextmanager` raises on its own escapes the `with` statement:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def opens() -> Generator[None]:
    raise OSError
    yield

def i() raises Never:
    # error: [undeclared-raise] "`i` can raise `OSError`, which its `raises` clause does not include"
    with opens():
        pass
```

## the code after a `with` statement runs when the manager may swallow what was raised

A body that always raises leaves the code after its `with` statement unreachable, unless the context
manager may swallow the exception. What it may swallow is what its exit method's clause says:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def passes() -> Generator[None]:
    yield

@contextmanager
def swallows_everything() -> Generator[None]:
    try:
        yield
    except:
        pass

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

def f():
    x = 1
    with passes():
        raise TypeError
    reveal_type(x)  # revealed: Never

def g():
    x = 1
    with swallows_everything():
        raise TypeError
    reveal_type(x)  # revealed: 1

def h():
    x = 1
    with swallows_type_errors():
        raise TypeError
    reveal_type(x)  # revealed: 1
```

Raising a class raises exactly that class, so a manager that swallows only `TypeError` cannot
swallow it, and the code after the statement stays unreachable:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

def f():
    x = 1
    with swallows_type_errors():
        raise ValueError
    reveal_type(x)  # revealed: Never
```

Calling the class can raise something else first — a `TypeError` for the wrong arguments — so the
code after a `raise ValueError(...)` may still run:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

def f():
    x = 1
    with swallows_type_errors():
        raise ValueError("message")
    reveal_type(x)  # revealed: 1
```

The same goes for raising a class whose constructor can raise, here because it is missing an
argument:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

class NeedsCode(Exception):
    def __init__(self, code: int):
        self.code = code

def f():
    x = 1
    with swallows_type_errors():
        raise NeedsCode
    reveal_type(x)  # revealed: 1
```

A constructor whose body raises nothing does not change what is raised:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

class Quiet(Exception):
    def __init__(self):
        self.code = 0

def f():
    x = 1
    with swallows_type_errors():
        raise Quiet
    reveal_type(x)  # revealed: Never
```

A metaclass's own `__call__` runs before any constructor, and decides what raising the class does:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

class Refuses(type):
    override def __call__(cls, *args: object, **kwargs: object) raises ...:
        raise TypeError

class Odd(ValueError, metaclass=Refuses): ...

def f():
    x = 1
    with swallows_type_errors():
        raise Odd
    reveal_type(x)  # revealed: 1
```

Looking up a name that may be unbound raises exactly a `NameError` or an `UnboundLocalError`:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_name_errors() -> Generator[None]:
    try:
        yield
    except NameError:
        pass

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

def f(flag: bool):
    if flag:
        y = 1
    x = 1
    with swallows_name_errors():
        y  # error: [possibly-unresolved-reference]
        raise TypeError
    reveal_type(x)  # revealed: 1

def g(flag: bool):
    if flag:
        y = 1
    x = 1
    with swallows_type_errors():
        y  # error: [possibly-unresolved-reference]
        raise ValueError
    reveal_type(x)  # revealed: Never
```

## a python context manager seen from basedpython may swallow anything

Where python files are not tracked, nothing is known about what a generator defined in one does with
an exception thrown in, so basedpython code using it takes it to swallow anything:

`py_managers.py`:

```py
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def passes() -> Generator[None]:
    yield
```

```by
from py_managers import passes

def f():
    x = 1
    with passes():
        raise TypeError
    reveal_type(x)  # revealed: 1
```

## python files are tracked when asked

`python-exception-tracking` tracks the exceptions raised in python files too, so a `with` statement
there knows what its context manager swallows:

```toml
[analysis]
python-exception-tracking = true
```

```py
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

def f():
    x = 1
    with swallows_type_errors():
        raise TypeError
    reveal_type(x)  # revealed: Literal[1]
```

## python files follow the typing specification otherwise

Without it, a context manager suppresses only when its exit method can return `True`, as the typing
specification has it. Nothing is known of what an untracked generator swallows, so the guard on
`_GeneratorContextManager.__exit__` is read as swallowing nothing, the way the specification reads
an exit method that returns `bool | None`:

```py
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def swallows_type_errors() -> Generator[None]:
    try:
        yield
    except TypeError:
        pass

def f():
    x = 1
    with swallows_type_errors():
        raise TypeError
    reveal_type(x)  # revealed: Never
```

## a method of a specialized class raises what the class was specialized to

```by
class Reader[E: BaseException]:
    def read(self) raises E: ...

def takes(callback: () -> None raises KeyError): ...

def f(keys: Reader[KeyError], values: Reader[ValueError]):
    takes(keys.read)  # no diagnostic
    takes(Reader[KeyError]().read)  # no diagnostic
    takes(values.read)  # error: [invalid-argument-type]
```

## a callable type declares what it raises

A callable type's `raises` clause bounds what a function passed for it may raise:

```by
def takes(callback: (int) -> str raises ValueError): ...

def parse(x: int) -> str raises ValueError:
    return ""

def fails(x: int) -> str raises TypeError:
    return ""

takes(parse)  # no diagnostic
# snapshot
takes(fails)
```

```snapshot
error[invalid-argument-type]: Argument to function `takes` is incorrect
  --> src/mdtest_snippet.by:11:7
   |
11 | takes(fails)
   |       ^^^^^ Expected `(int) -> str raises ValueError`, found `def fails(x: int) -> str`
info: its exception set is `TypeError`, where `ValueError` is allowed
info: Function defined here
 --> src/mdtest_snippet.by:1:5
  |
1 | def takes(callback: (int) -> str raises ValueError): ...
  |     ^^^^^ ---------------------------------------- Parameter declared here
```

A lambda raises what its body raises:

```by
def takes(callback: () -> None raises Never): ...

def boom() -> None raises KeyError:
    raise KeyError

def quiet() -> None: ...

takes(lambda: quiet())  # no diagnostic
takes(lambda: boom())  # error: [invalid-argument-type]
```

A clause naming a type parameter is solved from the function passed, as a return type is:

```by
def call[Raised: BaseException](callback: () -> None raises Raised) -> None raises Raised:
    callback()  # no diagnostic

def raises_key_error() raises KeyError:
    raise KeyError

def main():
    # error: [unhandled-exception] "`KeyError` can escape `main`, the entry point"
    call(raises_key_error)
```

Calling a value of a callable type raises what its clause says:

```by
def calls(callback: () -> None raises KeyError) raises Never:
    # error: [undeclared-raise] "`calls` can raise `KeyError`, which its `raises` clause does not include"
    callback()

def calls_either(first: () -> None raises KeyError, second: () -> None raises IndexError, flag: bool) raises KeyError:
    callback = first if flag else second
    # error: [undeclared-raise] "`calls_either` can raise `IndexError`, which its `raises` clause does not include"
    callback()
```

## an overloaded function contributes every overload

Which overload a call matched is not known to this analysis, so the set is the union over all of
them — an upper bound, since naming an exception that cannot happen is safer than missing one that
can.

```by
def f(x: int) -> int raises TypeError
def f(x: str) -> str raises ValueError
def f(x: dynamic) -> dynamic raises TypeError | ValueError:
    raise TypeError

def main():
    # error: [unhandled-exception] "`TypeError | ValueError` can escape `main`, the entry point"
    f("s")
```

## mutual recursion between undeclared functions still reports

The set is a least fixed point, so an exception raised anywhere in a recursive group reaches every
caller of it.

```by
def a(n: int):
    if n > 0:
        b(n - 1)

def b(n: int):
    if n > 0:
        a(n - 1)
    raise ValueError

def caller() raises TypeError:
    # error: [undeclared-raise] "`caller` can raise `ValueError`, which its `raises` clause does not include"
    a(1)
```

## calls into stubs raise nothing

A function with no visible body — anything from a stub — contributes nothing, so the standard
library does not make every set `BaseException`.

```by
def main():
    print("hello")
    len([1, 2, 3])
```

## a method's raises are tracked

```by
class C:
    def m(self):
        raise TypeError

def main():
    c = C()
    # error: [unhandled-exception] "`TypeError` can escape `main`, the entry point"
    c.m()
```

## `main` may declare what it raises

Declaring the clause is opting in: `main` then reports against its own declaration rather than
against the entry-point rule.

```by
def fails(flag: bool):
    if flag:
        raise TypeError

def main() raises TypeError:
    fails(False)
```

## a `raises` clause is a .py syntax error

```py
# error: [invalid-syntax] "`raises` clauses are not valid in .py files"
def f() raises TypeError:
    raise TypeError
```
