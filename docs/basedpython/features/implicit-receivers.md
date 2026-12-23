# implicit receivers

a callable type can have a *receiver*, written before its parameters. `int.() -> str` takes an
`int` as its receiver:

```by
def render(value: int) -> str:
    return str(value)

def apply(fn: int.() -> str) -> str:
    receiver = 1
    return receiver.fn()  # the same as `fn(receiver)`

apply(render)
```

the receiver is the first positional parameter. any function with a matching parameter is
accepted, and the callable can also be called with the receiver as its first argument

## calling through the receiver

a variable or parameter that is declared with a receiver type can be called as a method of a
matching receiver, as in `receiver.fn()` above. without the call, `receiver.fn` is a callable
with the receiver already supplied, and transpiles to `functools.partial(fn, receiver)`

- a member of the receiver's type takes priority, and so does an [extension](extensions.md)
    member
- the name has to be annotated with the receiver type. a function that happens to fit is not
    enough
- it cannot be used in an [optional chain](optional-chaining.md), as in `a?.fn()`

## trailing lambda blocks

in a [trailing lambda](trailing-lambdas.md) block, `self` is the receiver, and the members of
the receiver can be used without `self.`. `it` is the argument after the receiver:

```by
def apply(fn: int.(str) -> None):
    fn(1, "a")

apply:
    print(self)  # 1
    print(imag)  # 0, a member of `self`
    print(it)    # "a"
```

transpiles to:

```python
def apply(fn: Callable[[int, str], None]):
    fn(1, "a")

def _trailing_lambda_0(_by_self=None, it=None):
    print(_by_self)
    print(_by_self.imag)
    print(it)
apply(fn=_trailing_lambda_0)
```

inside a method, `self` in the block is the receiver of the block, and the `self` of the method
cannot be used

the callback has to return `None` (`trailing-lambda-return-type`), and can take one argument
after the receiver (`trailing-lambda-parameters`)

### priority

a member of the receiver takes priority over every name from outside the block, including
builtins:

```by
imag: str = "shadow"

apply:
    print(imag)  # the receiver's `imag`
```

a name declared in the block takes priority over the receiver. this is a warning
(`shadowed-receiver-member`), because an assignment without `let` means something else:

```by
apply:
    let imag = "block"
    print(imag)  # "block"
```

an assignment without a declaration sets the member of the receiver. for a receiver with an
attribute `href`:

```by
apply:
    href = "/x"  # sets the receiver's `href`
    print(href)
```

transpiles to:

```python
def _trailing_lambda_0(_by_self=None, it=None):
    _by_self.href = "/x"
    print(_by_self.href)
apply(fn=_trailing_lambda_0)
```

if the receiver has no such member, the assignment creates a local variable

### calls

a call uses the receiver's member only if the member accepts the number of arguments and the
keywords. otherwise the name is looked up outside the block:

```by
class Repeater:
    def emit(self, times: int): ...

def apply(fn: Repeater.() -> None): ...

def emit(label: str, times: int): ...

apply:
    emit(2)        # `self.emit`
    emit("a", 2)   # the module-level `emit`
```

the types of the arguments are not considered: `emit("x")` calls `self.emit`, and is an error

## syntax

the receiver is followed by a `.` and the list of parameters:

```by
a: int.() -> str                       # receiver only
b: str.(int) -> bytes                  # receiver and parameters
c: int.(str, *, flag: bool) -> None    # any kind of parameter
d: list[int.() -> str]                 # inside another type
e: int.() -> str.() -> bytes           # returns a callable with a receiver
```

a receiver is only allowed in a type, and is a syntax error in a `.py` file

## transpilation

the receiver becomes the first positional parameter:

| basedpython            | python                                       |
| ---------------------- | -------------------------------------------- |
| `int.() -> str`        | `Callable[[int], str]`                       |
| `int.(str) -> bytes`   | `Callable[[int, str], bytes]`                |
| `int.(**P) -> str`     | `Callable[Concatenate[int, P], str]`         |
| `int.(a: str) -> None` | a protocol with a matching `__call__` method |
| `int.(...) -> str`     | `Top[Callable[..., str]]`                    |

`by transpile --reverse` writes `Callable[[int], str]` as `(int) -> str`, without a receiver
