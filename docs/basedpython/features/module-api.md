# module api enforcement

!!! warning "experimental"

    this feature is off by default. to turn it on:

    ```toml
    # basedpython.toml
    [experimental]
    module-api = true
    ```

    without it, `implements` is an error. see
    [experimental features](../configuration.md#experimental-features)

`implements` declares that a module implements a protocol:

```by
# postgres.by
from .api import Backend

implements Backend

name: str = "postgres"

def connect(url: str) -> str:
    return url
```

if the module does not match `Backend`, the error is reported in the module
(`unmet-module-api`). it does not have to be used as a `Backend` anywhere

## the protocol

the functions of a module have no `self`, so they are `static` in the protocol:

```by
# api.by
protocol Backend:
    name: str
    static def connect(url: str) -> str
```

an attribute such as `name` needs a declared type in the module. `name = "postgres"` has the
type `"postgres"`, which does not match

a class object can also implement the protocol, for example in a test:

```by
class FakeBackend:
    name: str = "fake"
    static def connect(url: str) -> str:
        return url

def run(backend: Backend) -> None: ...

run(FakeBackend)
```

## all modules in a package

a `for` clause applies the protocol to other modules. it can only be used in the `__init__` of
a package:

```by
# backends/__init__.by
from .api import Backend

implements Backend for ".*", "!.api"
```

every module in `backends`, except `api`, now has to implement `Backend`. this includes modules
that are not imported anywhere

the error is reported in the module that does not match, and shows the declaration that requires
it:

```text
error[unmet-module-api]: `backends.broken` does not answer `Backend`
 --> backends/broken.by:1:1
  |
1 | name: str = "broken"
  | ^
  |
 ::: backends/__init__.by:4:1
  |
4 | implements Backend for ".*", "!.api"
  | ---------- required by this declaration
info: `connect` is `def connect(url: int) -> str`, but `Backend` declares it as `def connect(url: str) -> str`
```

### patterns

| pattern         | matches                          |
| --------------- | -------------------------------- |
| `".*"`          | every direct submodule           |
| `".**"`         | every submodule at any depth     |
| `".pages.*"`    | the submodules of `pages`        |
| `".**.pages.*"` | a `pages` package at any depth   |
| `".handler_*"`  | submodules by a part of the name |
| `"!.base"`      | excludes a module                |

- a pattern starts with a `.` and is relative to the package. it cannot start with `..`
- a pattern with a wildcard does not match a module or package that starts with an underscore.
    a pattern without one does, such as `"._named"`

## what is checked

- only the members of the protocol are checked. the module can have others
- if a module has a `.byi` stub, the stub is checked. `implements` has to be in the stub too, and
    is an error in the implementation (`invalid-module-api`)
- a module with a `__getattr__` cannot be checked, which is an error (`invalid-module-api`)
- nothing is checked when the program runs
