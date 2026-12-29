# exception tracking

the type checker tracks which exceptions can escape a function. they are inferred from the
body, including the functions it calls, and a `raises` clause declares them:

```by
def f():  # raises TypeError
    raise TypeError

def g():  # raises TypeError, from `f`
    f()

def h():  # raises nothing, the exception is handled
    try:
        g()
    except TypeError:
        pass

def main():
    g()  # error: `TypeError` can escape `main`, the entry point
```

the clause has no effect at runtime, unless [runtime guards](#runtime-guards) are turned on

## the `raises` clause

`raises` comes after the return type, and is followed by a type:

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
| `raises ...`    | may raise anything, and is not checked            |
| no clause       | inferred from the body, and propagated to callers |

the body is checked against the clause, and callers use the clause instead of the body:

```by
def f() raises TypeError:
    raise ValueError  # error: `f` can raise `ValueError`, which its `raises` clause does not include
```

### negation

`not T` allows only exceptions that cannot be a `T`. a class can inherit from both
`ValueError` and `TypeError`, so a `ValueError` is not allowed by `not TypeError`:

```by
def f() raises not TypeError:
    raise ValueError  # error: `ValueError` is not provably outside `TypeError`
```

to rule an exception out, declare the exceptions that the function does raise

### type parameters

a clause can use a type parameter, which is solved at each call:

```by
def rethrow[T: BaseException](error: T) raises T:
    raise error

def f() raises KeyError:
    rethrow(KeyError())  # raises KeyError, not BaseException
```

or given explicitly:

```by
def g() raises FileNotFoundError:
    rethrow[FileNotFoundError](FileNotFoundError())
```

a method can use the type parameters of its class, and a nested function those of the
enclosing function

the parameter's bound has to be an exception:

```by
def bad[T](error: T) raises T:  # error: `T` is not always an exception
    ...
```

when a call does not determine the type parameter, its bound or constraints are used

## what is inferred

these raise an exception:

- `raise X` and `raise X(...)`
- a bare `raise`. in a handler it raises what the handler caught, and elsewhere
    `BaseException`
- `assert`, which raises `AssertionError`
- a call of a function whose exceptions are known

a call of a function from a stub raises nothing, unless the stub has a `raises` clause. this
includes the standard library. so does a call into an installed python package

an exception caught by an `except` clause does not escape. exceptions raised in the handler,
and in `else` and `finally`, do:

```by
def f():  # raises ValueError
    try:
        raise TypeError
    except TypeError:
        raise ValueError
```

an overloaded function raises whatever any of its overloads or its implementation raises,
whichever overload is called

## what is reported

a function without a clause is never an error. its exceptions are passed on to its callers. an
exception is reported when it escapes one of these:

- a function with a `raises` clause that does not include it (`undeclared-raise`)
- `main`, the [entry point](main-function.md) (`unhandled-exception`)

both are reported at the `raise` or the call that the exception comes from. a clause with a
type that is not an exception is an error (`invalid-raises-clause`)

`main` can have a clause:

```by
def main() raises TypeError:  # ok
    raise TypeError
```

## overrides

an override can only raise what the method it overrides can (`override-raise`):

```by
def a() -> A:
    return B()

class A:
    def foo(self):
        pass

class B(A):
    override def foo(self):
        raise TypeError  # error: `A.foo` does not raise `TypeError`

def main():
    a().foo()
```

without this rule nothing would be reported for `main`, because `A.foo` raises nothing

to fix it, declare the base method as raising (`def foo(self) raises TypeError`), handle the
exception in the override, or declare the override with `raises ...`

adding a `raise` to a base method can therefore cause errors in its overrides. the rule is on
under the default [type checking preset](../configuration.md#the-preset). to turn it off:

```toml
[tool.basedpython.rules]
override-raise = "ignore"
```

an override of a [generator](#generators-and-context-managers) cannot suppress more exceptions
than the base method may, or fewer than it always does

an override is compared with the nearest superclass that defines the method. a constructor is
only checked when it is written with `override`

## generators and context managers

an exception raised in the body of a `with` statement is thrown into the context manager. a
manager made with `contextlib.contextmanager` receives it at the `yield`, and can suppress it.
this is also tracked:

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
        raise TypeError  # suppressed, so it does not escape `f`
    print("reached")
```

`Yield` says what happens to an exception thrown in at a `yield`:

| member                        | an exception thrown in                  |
| ----------------------------- | --------------------------------------- |
| `Yield[Suppresses=T]`         | of type `T` never escapes               |
| `Yield[MaySuppress=T]`        | of type `T` may escape or be suppressed |
| `Yield`, or no `Yield` at all | always escapes                          |

`Yield` is imported from [`basedpython_extensions`](basedpython-extensions.md), and is
combined with the exceptions that the generator raises itself: `raises OSError | Yield[Suppresses=TypeError]`

`MaySuppress` has to include everything in `Suppresses`, and defaults to it:
`Yield[Suppresses=KeyError, MaySuppress=KeyError | OSError]`

`MaySuppress` is for a handler that sometimes raises the exception again:

```by
from collections.abc import Generator
from basedpython_extensions import Yield

def ignore_missing(path: str) -> Generator[None] raises Yield[MaySuppress=FileNotFoundError]:
    try:
        yield
    except FileNotFoundError as error:
        if error.filename != path:
            raise
```

- a handler that raises the same exception again does not suppress it. one that raises another
    exception does
- `yield from`, and a `finally` that can `return`, may suppress anything
- a declared `Yield` is checked against the body (`undeclared-raise`)
- `Yield` is only allowed on a generator (`invalid-raises-clause`)
- a function that returns a generator, and is not one itself, may raise and suppress anything
    when it is used as a context manager

### `with` statements

a `with` statement raises what the enter and exit methods of its context manager raise. an
exit method suppresses the exception by returning `True`, and a [type guard](type-is.md) as
its return type says which exceptions it suppresses:

```by
from types import TracebackType

class IgnoreMissing:
    def __enter__(self): ...
    def __exit__(self, type: type[BaseException]?, value: BaseException?, traceback: TracebackType?) -> value is FileNotFoundError:
        return isinstance(value, FileNotFoundError)
```

this suppresses a `FileNotFoundError` and nothing else. with `else`, as in
`-> value is OSError else value is not FileNotFoundError`, it always suppresses a
`FileNotFoundError` and may suppress another `OSError`. the guard is inferred when the method
has no return type

without a guard, the return type says what an exit method suppresses:

| return type                     | what it suppresses |
| ------------------------------- | ------------------ |
| always true, such as `True`     | everything         |
| always false: `None` or `False` | nothing            |
| `Any`                           | nothing            |
| any other: `bool` or `bool?`    | it may, or may not |

a manager of type `Any` suppresses nothing either

```by
class Ignore:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> True:
        return True

def f() raises Never:
    with Ignore():
        raise ValueError
```

the typing specification has a different rule, because python code often writes `-> bool | None`
on an exit method that suppresses nothing: only `bool` and `True` can suppress. the standard
library is read by that rule, and so is a file of a dependency, unless it was built with
`truthy-exit-suppression` on for that file. so a parameter annotated `AbstractContextManager[None]` suppresses
nothing. write `AbstractContextManager[None, bool]` when it may

`truthy-exit-suppression` is on under the default
[type checking preset](../configuration.md#the-preset), and off under `ty-compatible`. to read your
own project by the typing specification's rule:

```toml
[tool.basedpython.analysis]
truthy-exit-suppression = false
```

`contextlib.suppress` always suppresses the classes written in the call:

```by
from contextlib import suppress

def f() raises Never:
    with suppress(KeyError):
        raise KeyError
```

a class passed in a variable, `suppress(cls)`, may or may not be suppressed, because the variable
could hold a subclass. the same goes for classes unpacked from a collection, which could be empty

a manager annotated `_GeneratorContextManager[None]` or `suppress`, or made from a python
generator that is not tracked, may raise and suppress anything

### reachability

the code after a `with` statement whose body always raises is unreachable when the manager
cannot suppress the exception:

```by
def f():
    with ignore_type_errors():
        raise ValueError
    print("never reached")
```

this needs the exception to be raised as a class. `raise ValueError("message")` calls the
constructor, which could raise something else, so the code after it counts as reachable

## callable types

a callable type can have a clause, and only accepts a function that raises nothing else:

```by
def takes(callback: (int) -> str raises ValueError): ...

def parse(x: int) -> str raises ValueError:
    return ""

takes(parse)  # ok
```

a union needs parentheses, `(int) -> str raises (ValueError | KeyError)`. so does a callable
return type, to show which of the two the clause belongs to. leaving them out is a syntax
error:

- in `def f() -> (() -> None raises E)` the returned callable raises `E`
- in `def f() -> (() -> None) raises E` the function `f` raises `E`

calling a value of a callable type raises what its clause says, and a lambda raises what its
body raises. a callable type without a clause accepts any function, and a value of one, or a
function from a stub without a clause, is accepted by any clause

a type parameter in a clause is solved from the function passed in:

```by
def call[Raised: BaseException](callback: () -> None raises Raised) raises Raised:
    callback()
```

## python files

the exceptions raised in the project's python files are tracked too, from the function bodies,
when the `python-exception-tracking` option is on. it is on under the default
[type checking preset](../configuration.md#the-preset), and off under `ty-compatible`

## inlay hints

an editor shows the inferred clause of a function that has none:

```by
def leaf()⟨ raises TypeError⟩:
    raise TypeError

def caller()⟨ raises TypeError⟩:
    leaf()
```

## runtime guards

the `--runtime-raises-checks` flag of `by run` and `by transpile` also checks each clause when
the function runs. a function that raises an exception outside its clause raises
`AssertionError` instead:

```by
def f() raises ValueError:
    raise ValueError
```

transpiles to:

```python
@_by_raises(ValueError, "f")
def f():
    raise ValueError
```

this covers coroutines and generators too. an exception that is thrown into a generator and
leaves it again is not checked

a `raises ...` clause is not checked, and neither is a function whose body is `...`

a type parameter is checked by its bound or constraints:

```by
def rethrow[T: OSError](error: T) raises T:
    raise error
```

transpiles to:

```python
@_by_raises(OSError, "rethrow")
def rethrow[T: OSError](error: T):
    raise error
```

a [reified](types-at-runtime.md#reified-type-parameters-of-a-function) type parameter is checked by its actual type:

```by
def rethrow[reified T: OSError](error: dynamic) raises T:
    raise error

rethrow[FileNotFoundError](PermissionError())  # AssertionError: not a FileNotFoundError
```

a function nested in a method uses the bound of the class's type parameters

## limitations

- constructor calls, operators and other implicit method calls raise nothing
- `finally: return` discards the exception in flight, but the exception is still reported as
    escaping the function
- `except*` is treated as catching nothing
- a type guard written on an exit method is not checked against its body
