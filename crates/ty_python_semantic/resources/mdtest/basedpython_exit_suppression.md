# exit methods read by truthiness

python swallows the exception in flight when a context manager's exit method returns something
truthy. `truthy-exit-suppression` reads the return type of an exit method that way

```toml
[analysis]
truthy-exit-suppression = true
```

## a return type that may be truthy may swallow

the code after the `with` statement is reachable, and `bool?` is no different from `bool`:

```by
class Manager[Result]:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> Result:
        raise NotImplementedError

def f(
    optional: Manager[bool?],
    boolean: Manager[bool],
    number: Manager[int],
    always: Manager[True],
    one: Manager[1],
):
    x = 1
    with optional:
        raise ValueError
    reveal_type(x)  # revealed: 1
    with boolean:
        raise ValueError
    reveal_type(x)  # revealed: 1
    with number:
        raise ValueError
    reveal_type(x)  # revealed: 1
    with always:
        raise ValueError
    reveal_type(x)  # revealed: 1
    with one:
        raise ValueError
    reveal_type(x)  # revealed: 1
```

## `Any` swallows nothing

few exit methods swallow anything, so one that returns `Any` is taken not to. a union that has `Any`
in it swallows what its other members do:

```by
from typing import Any

type Alias = Any

class Manager[Result]:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> Result:
        raise NotImplementedError

    async def __aenter__(self): ...
    async def __aexit__(self, *_: object) -> Result:
        raise NotImplementedError

class ExitsWithAlias:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> Alias: ...

def f(manager: Manager[Any]) -> int:
    with manager:
        return int("1")

async def asynchronous(manager: Manager[Any]) -> int:
    async with manager:
        return int("1")

def alias(manager: ExitsWithAlias) -> int:
    with manager:
        return int("1")

def optional(manager: Manager[Any?]) -> int:
    with manager:
        return int("1")

# error: [invalid-implicit-return]
def may_be_bool(manager: Manager[Any | bool]) -> int:
    with manager:
        return int("1")

# error: [invalid-implicit-return]
def may_be_true(manager: Manager[Any | True]) -> int:
    with manager:
        return int("1")
```

an exit method that hands the exception to another manager, one of type `Any`, returns `Any | None`:

```by
class Forwards:
    let inner: Any = None

    def __enter__(self): ...
    def __exit__(self, *args: object):
        if self.inner:
            return self.inner.__exit__(*args)

def forwards(manager: Forwards) -> int:
    with manager:
        return int("1")
```

## a return type that is always falsy swallows nothing

```by
class Manager[Result]:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> Result:
        raise NotImplementedError

def nothing(manager: Manager[None]):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: Never

def false(manager: Manager[False]):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: Never

def zero(manager: Manager[0 | None]):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: Never
```

## an exit method that never returns

it raises something of its own, so the code after the `with` statement isn't reached:

```by
class Manager[Result]:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> Result:
        raise NotImplementedError

def never(manager: Manager[Never]):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: Never
```

## an exit method that always swallows lets nothing out

```by
class Always:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> True:
        return True

class Sometimes:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> bool?:
        return True

class Inferred:
    def __enter__(self): ...
    def __exit__(self, *_: object):
        return True

def always() raises Never:
    with Always():
        raise ValueError  # no diagnostic

def inferred() raises Never:
    with Inferred():
        raise ValueError  # no diagnostic

def sometimes() raises Never:
    with Sometimes():
        raise ValueError  # error: [undeclared-raise]

def either(manager: Always | Sometimes) raises Never:
    with manager:
        raise ValueError  # error: [undeclared-raise]

def outside() raises Never:
    with Always():
        pass
    raise ValueError  # error: [undeclared-raise]
```

## asynchronous exit methods

the result is awaited first:

```by
class Always:
    async def __aenter__(self): ...
    async def __aexit__(self, *_: object) -> True:
        return True

class Sometimes:
    async def __aenter__(self): ...
    async def __aexit__(self, *_: object) -> bool?:
        return True

async def always() raises Never:
    async with Always():
        raise ValueError  # no diagnostic

async def sometimes():
    x = 1
    async with Sometimes():
        raise ValueError
    reveal_type(x)  # revealed: 1
```

## overloads

only the overloads an exception can reach count, and one swallows everything only if each of them
does:

```by
from typing import overload

class Always:
    def __enter__(self): ...
    @overload
    def __exit__(self, type: None, value: None, traceback: object) -> None: ...
    @overload
    def __exit__(self, type: type[BaseException], value: BaseException, traceback: object) -> True: ...
    def __exit__(self, type: object, value: object, traceback: object) -> True?:
        return True if value is not None else None

class Some:
    def __enter__(self): ...
    @overload
    def __exit__(self, type: type[KeyError], value: KeyError, traceback: object) -> True: ...
    @overload
    def __exit__(self, type: object, value: object, traceback: object) -> None: ...
    def __exit__(self, type: object, value: object, traceback: object) -> True?:
        return True if isinstance(value, KeyError) else None

def always() raises Never:
    with Always():
        raise ValueError  # no diagnostic

def some() raises Never:
    with Some():
        raise ValueError  # error: [undeclared-raise]
```

overloads that leave some exceptions out say nothing about those, so they don't always swallow:

```by
class Partial:
    def __enter__(self): ...
    @overload
    def __exit__(self, type: None, value: None, traceback: object) -> None: ...
    @overload
    def __exit__(self, type: type[Exception], value: Exception, traceback: object) -> True: ...
    def __exit__(self, type: object, value: object, traceback: object) -> True?:
        return True if isinstance(value, Exception) else None

def partial() raises Never:
    with Partial():
        raise KeyboardInterrupt  # error: [undeclared-raise]
```

## an exit method that isn't a `def`

```by
class Attribute:
    def __enter__(self): ...
    __exit__: (*: object) -> (bool?) = lambda *_: True

class Property:
    def __enter__(self): ...
    @property
    def __exit__(self) -> (*: object) -> (bool?):
        return lambda *_: True

class Assigned:
    def __enter__(self): ...
    __exit__ = lambda self, *_: 1

class Other: ...

def attribute():
    x = 1
    with Attribute():
        raise ValueError
    reveal_type(x)  # revealed: 1

def property_():
    x = 1
    with Property():
        raise ValueError
    reveal_type(x)  # revealed: 1

def assigned():
    x = 1
    with Assigned():
        raise ValueError
    reveal_type(x)  # revealed: 1

def not_exactly(manager: Attribute):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: 1

def narrowed(manager: Other):
    if isinstance(manager, Attribute):
        x = 1
        with manager:
            raise ValueError
        reveal_type(x)  # revealed: 1
```

## a python file is read the same way

```py
class Sometimes:
    def __enter__(self) -> None: ...
    def __exit__(self, *_: object) -> bool | None:
        return True

def f():
    x = 1
    with Sometimes():
        raise ValueError
    reveal_type(x)  # revealed: Literal[1]
```

## the standard library follows the typing specification

typeshed writes `bool | None` on managers that swallow nothing, so an exit method it declares keeps
the typing specification's rule. a class of the project's own that overrides one does not:

```by
from concurrent.futures import Executor

class Swallows(Executor):
    override def __exit__(self, exc_type: object, exc_val: object, exc_tb: object) -> bool?:
        return True

def library(executor: Executor):
    x = 1
    with executor:
        raise ValueError
    reveal_type(x)  # revealed: Never

def own(executor: Swallows):
    x = 1
    with executor:
        raise ValueError
    reveal_type(x)  # revealed: 1
```

the managers of `contextlib` that swallow nothing are known to, so a function that returns from
inside one has no other way out:

```by
from contextlib import chdir, closing, nullcontext, redirect_stderr, redirect_stdout
from io import StringIO

def closes(file: StringIO) -> int:
    with closing(file):
        return int(file.read())

def nothing(text: str) -> int:
    with nullcontext():
        return int(text)

def redirects(text: str) -> int:
    with redirect_stdout(StringIO()), redirect_stderr(StringIO()):
        return int(text)

def changes_directory(text: str) -> int:
    with chdir("/"):
        return int(text)
```

## a dependency is read as it was built

a dependency says in its `by.typed` that it was built with the setting. one that doesn't say follows
the typing specification, whether or not it is written in basedpython:

```toml
[analysis]
truthy-exit-suppression = true

[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/plain/__init__.py`:

```py
class Manager:
    def __enter__(self) -> None: ...
    def __exit__(self, *_: object) -> bool | None: ...
```

`/.venv/<path-to-site-packages>/silent/__init__.by`:

```by
class Manager:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> bool?: ...
```

`/.venv/<path-to-site-packages>/silent/by.typed`:

```text
```

`/.venv/<path-to-site-packages>/based/__init__.py`:

```py
class Manager:
    def __enter__(self) -> None: ...
    def __exit__(self, *_: object) -> bool | None: ...
```

`/.venv/<path-to-site-packages>/based/by.typed`:

```text
[analysis]
truthy-exit-suppression = true
```

`main.by`:

```by
import based
import plain
import silent

def undeclared(manager: plain.Manager):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: Never

def unsaid(manager: silent.Manager):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: Never

def declared(manager: based.Manager):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: 1
```

## a dependency can differ from file to file

a project can turn the setting on or off for some of its files. its `by.typed` names them, and each
is read as it was built:

```toml
[analysis]
truthy-exit-suppression = true

[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/based/__init__.py`:

```py
class Manager:
    def __enter__(self) -> None: ...
    def __exit__(self, *_: object) -> bool | None: ...
```

`/.venv/<path-to-site-packages>/based/compat/files.py`:

```py
class Manager:
    def __enter__(self) -> None: ...
    def __exit__(self, *_: object) -> bool | None: ...
```

`/.venv/<path-to-site-packages>/based/by.typed`:

```text
[analysis]
truthy-exit-suppression = true

[[overrides]]
files = ["compat/files.py"]

[overrides.analysis]
truthy-exit-suppression = false
```

`main.by`:

```by
import based
from based.compat import files

def project_wide(manager: based.Manager):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: 1

def overridden(manager: files.Manager):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: Never
```

## a dependency can turn the setting on for one file

the same holds for a dependency that leaves the setting off and turns it on for a file:

```toml
[analysis]
truthy-exit-suppression = false

[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/plain/__init__.py`:

```py
class Manager:
    def __enter__(self) -> None: ...
    def __exit__(self, *_: object) -> bool | None: ...
```

`/.venv/<path-to-site-packages>/plain/based.py`:

```py
class Manager:
    def __enter__(self) -> None: ...
    def __exit__(self, *_: object) -> bool | None: ...
```

`/.venv/<path-to-site-packages>/plain/by.typed`:

```text
[[overrides]]
files = ["based.py"]

[overrides.analysis]
truthy-exit-suppression = true
```

`main.by`:

```by
import plain
from plain import based

def project_wide(manager: plain.Manager):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: Never

def overridden(manager: based.Manager):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: 1
```

## without the setting

the project's own exit methods follow the typing specification, where `bool | None` swallows
nothing. one returning `True` always swallows either way, and a dependency built with the setting is
still read by it:

```toml
[analysis]
truthy-exit-suppression = false

[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/based/__init__.py`:

```py
class Manager:
    def __enter__(self) -> None: ...
    def __exit__(self, *_: object) -> bool | None: ...
```

`/.venv/<path-to-site-packages>/based/by.typed`:

```text
[analysis]
truthy-exit-suppression = true
```

`main.by`:

```by
import based

class Sometimes:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> bool?:
        return True

class Always:
    def __enter__(self): ...
    def __exit__(self, *_: object) -> True:
        return True

def sometimes():
    x = 1
    with Sometimes():
        raise ValueError
    reveal_type(x)  # revealed: Never

def always() raises Never:
    with Always():
        raise ValueError  # no diagnostic

def dependency(manager: based.Manager):
    x = 1
    with manager:
        raise ValueError
    reveal_type(x)  # revealed: 1
```
