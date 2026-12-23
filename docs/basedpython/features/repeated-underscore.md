# repeated `_` parameters

`_` can be the name of more than one parameter in a function or lambda. the arguments are passed by
position:

```by
def on_event(_: int, _: str):
    print("fired")

on_event(1, "a")
```

transpiles to:

```python
def on_event(_: int, _2: str, /):
    print("fired")

on_event(1, "a")
```

each `_` after the first gets a new name that the module does not use. the `/` makes the parameters
positional-only, so an argument passed as `_=1` is an error
(`positional-only-parameter-as-kwarg`)

only `_` can be repeated. any other duplicate name is a syntax error

## parameters after the last `_`

a parameter after the last `_` can still be passed by name:

```by
def ignore(_: int, _: int, label: str): ...

ignore(1, 2, label="a")
```

a `*_` or `**_` cannot be passed by name, so it does not make the other parameters positional-only

## parameters before the last `_`

a named parameter before a repeated `_` would become positional-only too. this is an error
(`invalid-repeated-underscore`), unless the signature has a `/`:

```by
def pair(a: int, _: int, b: int, _: int): ...  # error
def pair2(a: int, _: int, b: int, _: int, /): ...  # ok
```

the `self` of a method does not need the `/`: `def handle(self, _: int, _: int)` is valid

a repeated `_` cannot be keyword-only, so it is an error after `*`. it is also an error when the
target is older than python 3.8, which does not have `/`

## callable types and protocol methods

the parameters of a [callable type](callable.md) and of a method in an
[inline protocol](inline-protocol.md) follow the same rules:

```by
type Handler = (_: int, _: str) -> None
```

transpiles to:

```python
class _Callable_f9c80db4(_ByProtocol):
    def __call__(self, _: "int", _2: "str", /) -> "None": ...

type Handler = _Callable_f9c80db4
```

`_ByProtocol` is the runtime's equivalent of `typing.Protocol`

## overrides

in a method that overrides another, each `_` gets the name that the base method has at its position.
so a call with the names of the base method works on the override:

```by
class Handler:
    def handle(self, event: int, source: str): ...

class Quiet(Handler):
    override def handle(self, _: int, _: str): ...

Quiet().handle(event=1, source="a")
```

transpiles to:

```python
from typing import override

class Handler:
    def handle(self, event: int, source: str): ...

class Quiet(Handler):
    @override
    def handle(self, event: int, source: str): ...

Quiet().handle(event=1, source="a")
```

a parameter that is positional-only in the base method is positional-only in the override, and
[default values are inherited](inherited-defaults.md)

- when the base method repeats `_` too, the override has positional-only parameters like it
- when the base method has no parameter at the position of a `_`, none of them get a name from it. the
    override is then an `incompatible-method-override` error
- when the body of the override uses an outer variable with the same name as a base parameter, it is
    an `invalid-repeated-underscore` error, because the parameter would shadow it

## reading `_`

reading a repeated `_` is an error (`invalid-repeated-underscore`), because it is ambiguous. to read
a parameter, give it a name:

```by
def pick(_: int, _: str) -> str:
    return _  # error
```

this includes `_ += 1`, and a read from a nested function, lambda or comprehension. it also applies
to an override

these are allowed:

- a read of `_` after the body has assigned it on every path
- `del _`
- a read of `_` when only one parameter has that name

```by
def count(_: int, _: int) -> int:
    _ = 0
    return _
```

## writing `_`

an assignment to a repeated `_` creates a local variable. it is not checked against the types of the
parameters:

```by
def first(_: int, _: str) -> int:
    _ = 5  # not checked against `int` or `str`
    return _
```

the same applies to unpacking, `for _ in`, `:=`, `with ... as _`, and `nonlocal _` in a nested
function

an annotation declares the type of the variable. after `_: bytes = b""`, every value assigned to `_`
has to be `bytes`
