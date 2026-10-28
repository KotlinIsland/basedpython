# exception tracking

python tells you nothing about what a call can raise. the information exists —
it is right there in the body — but it stops at the function boundary, so every
caller either guesses, over-catches, or finds out in production. docstrings
carry the contract, and nothing checks them

basedpython tracks it instead. every function has an **exception set**: the
exceptions that can escape a call to it. the set is inferred from the body and
propagates through calls, and a `raises` clause declares it explicitly

```by
def f():  # raises TypeError
    raise TypeError

def g():  # raises TypeError — propagated from f
    f()

def h():  # raises nothing — the call is handled
    try:
        g()
    except TypeError:
        pass

def main():
    g()  # error: `TypeError` can escape `main`, the entry point
```

nothing here changes what the program does. like
[`abstract` and `override`](modifiers.md), the clause is erased in the lowered
python, and everything it promises is checked before a line runs — with an
opt-in [runtime guard](#runtime-guards) in the same spirit as
[soundness checks](soundness.md)

## the `raises` clause

`raises` follows the return annotation and holds an **ordinary type
expression**, so there is no second algebra to learn — the type system already
has one:

```by
def parse(text: str) -> int raises ValueError:
    ...

def read(path: str) -> bytes raises OSError | ValueError:
    ...

def pure(x: int) -> int raises Never:
    ...

def plugin() raises ...:
    ...
```

| clause          | means                                             |
| --------------- | ------------------------------------------------- |
| `raises T`      | at most `T`                                       |
| `raises A \| B` | at most `A` or `B`                                |
| `raises Never`  | cannot raise                                      |
| `raises ...`    | may raise anything — opt out of tracking          |
| no clause       | inferred from the body, and propagated to callers |

`Never` is the empty set of exceptions and `...` is the gradual one, which is
exactly what those types mean everywhere else

the body is checked against the clause, and callers see the clause rather than
the body:

```by
def f() raises TypeError:
    raise ValueError  # error: `f` can raise `ValueError`, which its `raises` clause does not include
```

### negation

`not T` is accepted, and means the negation type it always means. that is
strict here: any two exception classes can be combined by a third that inherits
both, so `ValueError` is not *provably* outside `TypeError` and is reported too

```by
def f() raises not TypeError:
    raise ValueError  # error: `ValueError` is not provably outside `TypeError`
```

the practical way to rule an exception out is to declare what the function does
raise, or `raises Never`

### type parameters

a clause may name a type parameter, and a call reads it as whatever it solved
that parameter to:

```by
def rethrow[T: BaseException](error: T) raises T:
    raise error

def f() raises KeyError:
    rethrow(KeyError())  # raises KeyError, not BaseException
```

an explicit specialization is read the same way, and so is a call back into the
same function that solves the parameter to something else:

```by
def g() raises FileNotFoundError:
    rethrow[FileNotFoundError](FileNotFoundError())
```

a method may name its class's type parameter, and the receiver says which
exception that is — `Reader[KeyError].read` as much as `reader.read()`. a
function nested in a generic one can name the enclosing function's parameter,
which keeps meaning what the enclosing call was made with

the parameter has to be declared an exception, since it stands for one type the
caller chooses:

```by
def bad[T](error: T) raises T:  # error: `T` is not always an exception
    ...
```

a parameter left unsolved that names nothing where the call is written stands for
everything it was declared to allow — its bound, or its set of constraints

## what is inferred

the analysis reports what it can see in the body:

- `raise X` and `raise X(...)`
- a bare `raise`: inside a handler it re-raises what that handler caught. outside
    one it re-raises whatever the code calling the function is handling, which may
    be any exception, so it raises `BaseException`
- `assert`, which raises `AssertionError`
- calls to functions whose body is visible, transitively

everything else contributes nothing. in particular **a call into a stub raises
nothing** — the standard library, any third-party dependency — until that stub
carries a `raises` clause of its own. a dependency's python is read the same way,
even where `python-exception-tracking` follows the project's own python. that is the only workable default:
assuming an unannotated callee raises anything would make every set
`BaseException` and the feature useless

`try` narrows the set. exceptions raised in the `try` body that an `except`
clause catches do not escape, while the handler, `else` and `finally` bodies
contribute their own raises:

```by
def f():  # raises ValueError — TypeError is handled, the handler's own raise is not
    try:
        raise TypeError
    except TypeError:
        raise ValueError
```

recursion is fine, including mutual recursion: the set is a least fixed point,
and a function's own raises are the identity of the union it contributes to

an **overloaded** function contributes the union of what all its overloads and
its implementation may raise. which overload a given call matched is not known
to this analysis, so the set is an upper bound — deliberately, since the safe
direction for an escape check is to name an exception that cannot happen rather
than to miss one that can

## where escapes are reported

an undeclared function simply **propagates** to its callers, so it is never an
error on its own — that is what makes the feature usable on existing code
without annotating anything. an escape is reported at exactly two boundaries:

- a function with a `raises` clause that can raise outside it —
    `undeclared-raise`
- `main`, the [entry point](main-function.md), which has no caller to propagate
    to — `unhandled-exception`

both point at the `raise` or the call that produces the exception, not at the
signature, so the fix is where the diagnostic is. a clause that contains no
exception at all is
`invalid-raises-clause`

`main` may declare a clause of its own, which opts it into the ordinary rule:

```by
def main() raises TypeError:  # fine — main says it may exit this way
    raise TypeError
```

## overrides

a call is checked against the type it can *see*. when a base method cannot
raise, nothing at a call on the base type says an exception can escape — yet a
subclass substituted for it can still raise from that call:

```by
def a() -> A:
    return B()

class A:
    def foo(self):
        pass

class B(A):
    override def foo(self):
        raise TypeError

def main():
    a().foo()  # statically raises nothing; at runtime raises TypeError
```

`override-raise` closes that hole by bounding
every override with the exception set of the method it overrides. it is on under
the default [type checking preset](../configuration.md#the-preset), and it comes
at a price: honouring it makes a base method's set part of its contract, so
adding a `raise` to a base method is a breaking change for every subclass. turn
it off per project if that is the wrong trade:

```toml
[tool.basedpython.rules]
override-raise = "ignore"
```

`B.foo` above is reported, and the fixes are the ordinary ones:
declare the base as raising (`def foo(self) raises TypeError`), handle the
exception inside the override, or opt that method out with `raises ...`

an override of a generator is also held to what the base's `Yield` says it does
with an exception thrown in: it may swallow no more, and suppress no less

only the nearest superclass defining the method is blamed, so a violation
introduced part-way up a hierarchy is reported once rather than at every
descendant. a constructor is exempt unless it is written with `override`, matching
ty's policy for override compatibility

## generators and context managers

a generator can be handed an exception where it is suspended, and
`contextlib.contextmanager` hands it whatever the body of a `with` statement
raises. what the generator does with it decides whether that `with` statement
swallows the exception, so it is part of the generator's set:

```by
from collections.abc import Generator
from contextlib import contextmanager

@contextmanager
def ignore_type_errors() -> Generator[None]:  # raises Yield[Suppresses=TypeError]
    try:
        yield
    except TypeError:
        pass

def f() raises Never:
    with ignore_type_errors():
        raise TypeError  # swallowed, so it does not escape `f`
    print("reached")
```

a `Yield` member of the set says what happens to an exception thrown in at a
`yield`:

| member                        | an exception thrown in                      |
| ----------------------------- | ------------------------------------------- |
| `Yield[Suppresses=T]`         | of type `T` never escapes                   |
| `Yield[MaySuppress=T]`        | of type `T` may escape, or may be swallowed |
| `Yield`, or no `Yield` at all | always escapes                              |

what may be swallowed includes what always is, so `MaySuppress` defaults to
`Suppresses`, and a generator that does both names the first in the second too:
`Yield[Suppresses=KeyError, MaySuppress=KeyError | OSError]`. a `MaySuppress`
that leaves out part of its `Suppresses` is `invalid-raises-clause`. the member
sits beside the generator's own exceptions: `raises OSError | Yield[Suppresses=TypeError]`.
`Yield` is imported from `ty_extensions`

`MaySuppress` is for a handler that can go either way, the usual shape of a
selective suppressor:

```by
from collections.abc import Generator
from ty_extensions import Yield

def ignore_missing(path: str) -> Generator[None] raises Yield[MaySuppress=FileNotFoundError]:
    try:
        yield
    except FileNotFoundError as error:
        if error.filename != path:
            raise
```

a handler that re-raises does not stop what it re-raises, and one that raises
something else in its place still keeps the original from escaping. `yield from`
hands the exception to the generator it delegates to, which may swallow
anything, and a `finally` that can `return` may discard whatever is in flight. a
declared `Yield` is checked against the body at every `yield`, as
`undeclared-raise`: the body may swallow nothing the clause does not allow, and
may let through nothing the clause says it suppresses. `Yield` on anything but
a generator is `invalid-raises-clause`: nothing else has a `yield` for an
exception to be thrown in at

a function that returns a generator without being a generator function is where
that generator comes from, not what it runs, so its body says nothing about what
the generator raises or swallows. a context manager built from one may raise and
swallow anything

### `with` statements

a `with` statement raises what its context manager's enter and exit methods
raise. an exit method swallows the exception in flight by returning `True`, so a
[guard](type-is.md) on that exception says what it swallows:

```by
from types import TracebackType

class IgnoreMissing:
    def __enter__(self): ...
    def __exit__(self, type: type[BaseException]?, value: BaseException?, traceback: TracebackType?) -> value is FileNotFoundError:
        return isinstance(value, FileNotFoundError)
```

`-> value is FileNotFoundError` swallows a `FileNotFoundError` and lets
everything else through. `else` says what a `False` result means on its own, so
`-> value is OSError else value is not FileNotFoundError` always swallows a
`FileNotFoundError` and may swallow any other `OSError`. a guard written in the
body, `return isinstance(value, FileNotFoundError)` with no return type, is read
the same way

an exit method without a guard follows the typing specification: one that can
return `True` may swallow anything, and one that cannot swallows nothing

`contextmanager` and `asynccontextmanager` turn the generator's `Yield` into the
guard of the manager they build, and `contextlib.suppress` always swallows the
classes written at the call:

```by
from contextlib import suppress

def f() raises Never:
    with suppress(KeyError):
        raise KeyError
```

a class handed to `suppress` as a `type[...]` value may be any subclass of its
class, and a collection unpacked into the call may be empty, so `suppress` only
may swallow those: `with suppress(cls): raise KeyError` lets the `KeyError` escape
`raises Never`, and still keeps the code after it reachable. the stub tells the
two apart with [`type[final T]`](type-modifiers.md#final-t), which a written
class satisfies and a value does not

a manager whose generator is not known — one annotated `_GeneratorContextManager[None]`
or `suppress`, or built from a python generator that is not tracked — may raise
and swallow anything

### reachability

the code after a `with` statement whose body always raises runs only when the
manager may swallow what was raised. raising a class raises exactly that class,
so a manager that swallows only `TypeError` cannot swallow a `raise ValueError`,
and what follows is unreachable:

```by
def f():
    with ignore_type_errors():
        raise ValueError
    print("never reached")
```

calling the class first — `raise ValueError("message")` — can itself raise, a
`TypeError` for the wrong arguments among other things, so what follows that may
still run. so may what follows raising a class whose constructor has a body that
can raise, or that needs arguments `raise` does not pass

## callable types

a callable type may carry a clause of its own, and a function is only
assignable to it when what the function raises stays within it:

```by
def takes(callback: (int) -> str raises ValueError): ...

def parse(x: int) -> str raises ValueError:
    return ""

takes(parse)  # fine
```

the clause stops before `|`, as a callable's return type does, so a union is
parenthesized: `(int) -> str raises (ValueError | KeyError)`. after a callable
return type a clause could belong to either callable, so the parentheses have to
say which: `def f() -> (() -> None raises E)` is the returned callable's, and
`def f() -> (() -> None) raises E` is `f`'s own. leaving them out is a syntax
error

calling a value of a callable type raises what its clause says, and a lambda
raises what its body raises. a callable type written without a clause, or a
function from a stub without one, raises something unknown, which satisfies any
clause

a clause naming a type parameter is solved from the function passed, which is
how `contextmanager` reads the generator's set:

```by
def call[Raised: BaseException](callback: () -> None raises Raised) raises Raised:
    callback()
```

## python files

with the `python-exception-tracking` option, which is on under the default
[type checking preset](../configuration.md#the-preset), the exceptions raised in
python files are tracked too. python has no `raises` clause, so a python
function's set is what its body raises: a basedpython caller sees it, and a
`with` statement in a python file knows what its context manager swallows. under
the `ty-compatible` preset python files follow the typing specification alone

## inlay hints

a function with no clause gets its inferred set as an inlay hint, written where
the clause would go, so accepting it reads as ordinary source:

```by
def leaf()⟨ raises TypeError⟩:
    raise TypeError

def caller()⟨ raises TypeError⟩:
    leaf()
```

## runtime guards

static checking is unconditional. the `runtime_raises_checks` option (`by run --runtime-raises-checks`, off by default) additionally wraps each declared
function in a guard that fails when it raises outside its clause, defending the
contract against callers the checker never saw — untyped or third-party code:

```by
def f() raises ValueError:
    ...
```

lowers to

```py
@_by_raises(ValueError, "f")
def f():
    ...
```

the guard is a decorator, not a `try` around the body, so it never disturbs the
lowering of anything inside the function. it reaches every declared function,
including one defined inside `if` / `try` / `with` / `for` and one under other
decorators, where it sits directly on the `def`. it picks its wrapper shape at
decoration time so a coroutine, a generator and an async generator are each
entered before the check rather than after. an exception thrown into a generator
at a `yield` and let out again is the caller's, so the guard leaves it alone and
checks only what the generator raises itself

only a clause with a faithful runtime test is guarded: a gradual `raises ...`
and any set with no runtime spelling are left alone, and `raises Never` becomes
the empty tuple, which nothing is an instance of

a type parameter has no runtime spelling of its own — which exception it is was
chosen by the caller, and the guard runs inside the callee — so the guard tests
the parameter's **ceiling**, the bound or set of constraints it was declared
with. that never rejects an exception the clause allows, and still catches one
it does not:

```by
def rethrow[T: OSError](error: T) raises T:
    raise error
```

lowers to

```py
@_by_raises(OSError, "rethrow")
def rethrow[T: OSError](error: T):
    raise error
```

a [reified](reified-generics.md) parameter does carry the type the caller chose,
and where the guard can read it, it tests exactly that:

```by
def rethrow[reified T: OSError](error: dynamic) raises T:
    raise error

rethrow[FileNotFoundError](PermissionError())  # AssertionError: not a FileNotFoundError
```

- a function's own parameter comes from the specialization it is called through
- a class's parameter comes from the instance a method is called on. a function
    nested in a method has no receiver, so there it stays on the ceiling
- an enclosing function's parameter is already bound where the nested
    function's guard is evaluated
- a subscripted argument, which `isinstance` refuses, is tested by its origin,
    the way `list[str]` is tested as `list`

the guard never asks for an argument a parameter does not already carry: making
one reified changes how the program is built, and turning a check on must not do
that. an unreified parameter stays on its ceiling, where a `PermissionError`
passes

a decorated function whose `def` another lowering rewrites — numbering a
repeated `_` parameter is one — cannot carry the guard: the `def` is printed from
its syntax tree, and the insertion has nowhere in it to go. that is a transpile
error rather than a silently missing check

## known gaps

deliberate, for now:

- constructor calls, and operators and other implicit dunder dispatch contribute
    nothing
- a `finally` block that swallows an in-flight exception by returning is not
    modelled for what escapes a function, though it does count as swallowing what
    is thrown into a generator
- `except*` is treated as catching nothing, since what escapes it is a regrouped
    `ExceptionGroup`
- a callable type written without a clause says nothing, so any function is
    assignable to it; one function compared with another — an override with its
    base — is `override-raise`'s concern rather than assignability's
- a handler that converts an exception (`except KeyError: raise ConfigError`)
    counts as suppressing it, since the `KeyError` never escapes as itself; the
    `ConfigError` is the generator's own
- an overloaded function's set is the union over its overloads rather than the
    one the call actually matched (see above)
- a written guard, `-> value is FileNotFoundError`, is taken at its word: no
    narrowing predicate is checked against its body yet, so an exit method's
    guard is not either. one the body states, with no return type written, is
    read off the body itself
