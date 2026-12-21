# functions that never return

a function that declares a return type but can never return, because a `while` loop in its body has
no way out, is reported as `non-terminating-function`

```toml
[environment]
python-version = "3.12"
```

## a loop with no way out

```py
def f() -> int:  # snapshot: non-terminating-function
    while True:
        pass
```

```snapshot
warning[non-terminating-function]: Function `f` never returns
 --> src/mdtest_snippet.py:1:12
  |
1 | def f() -> int:  # snapshot: non-terminating-function
  |            ^^^ declared to return `int`
2 |     while True:
  |     ----- this loop never exits
help: Annotate the return type as `Never` if the function is meant to run forever
```

`Never` is the return type that says so

```py
from typing import Never, NoReturn

def serve() -> Never:  # ok
    while True:
        pass

def serve_too() -> NoReturn:  # ok
    while True:
        pass
```

and so does an alias of it

```py
from typing import Never
from typing_extensions import TypeAliasType

type Nope = Never
AlsoNope = TypeAliasType("AlsoNope", Never)
type Same[T] = T

def serve() -> Nope:  # ok
    while True:
        pass

def serve_too() -> AlsoNope:  # ok
    while True:
        pass

def serve_three() -> Same[Never]:  # ok
    while True:
        pass
```

`-> None` claims the call finishes as much as any other return type does

```py
def serve() -> None:  # error: [non-terminating-function]
    while True:
        print("handled")
```

so does the return type of an `async def`, which an `await` of the call waits for

```py
async def serve() -> None:  # error: [non-terminating-function]
    while True:
        pass
```

## a loop that can be left

a loop that can be left through a `return` lets the function return

```py
def first_line() -> str:
    while True:
        if line := input():
            return line
```

and one left through a `break` reaches the end of the body, which `invalid-implicit-return` checks
against the return type

```py
def f(stop: bool) -> int:  # error: [invalid-implicit-return]
    while True:
        if stop:
            break
```

a condition that can be false leaves the loop the same way

```py
def f(more: bool) -> int:  # error: [invalid-implicit-return]
    while more:
        pass
```

## what keeps the loop going

the condition need not be a literal. a value whose type is always truthy keeps the loop going as
surely as `True` does, though unlike `True` the condition is reported as redundant too

```py
def f(always: tuple[int]) -> int:  # error: [non-terminating-function]
    while always:  # error: [redundant-condition]
        pass
```

a `continue` goes round again

```py
def f() -> int:  # error: [non-terminating-function]
    while True:
        continue
```

and an `else` clause runs only once the condition is false, so it is never reached

```py
def f() -> int:  # error: [non-terminating-function]
    while True:
        pass
    else:
        return 1
```

## a way out through an exception handler

a `return` in an `except` clause or a `finally` suite around a loop that can raise is a way out of
the function

```py
def f() -> int:  # ok
    try:
        while True:
            print("waiting")
    except KeyboardInterrupt:
        return 1

def g() -> int:  # ok
    try:
        while True:
            print("waiting")
    finally:
        return 1
```

a loop that can't raise never reaches either, as an interruption such as a signal is not taken for
an exception that could leave the `try`

```py
def h() -> int:  # error: [non-terminating-function]
    try:
        while True:
            pass
    finally:
        return 1
```

## a store that converts

in a `.by` file a store to a declared name may convert the value first, which may raise, so a loop
that assigns one can leave the `try`

```by
from typing import Self

class Meters:
    @classmethod
    def __of__(cls, value: int) -> Self:
        raise ValueError("negative")

def measure() -> int:  # ok
    d: Meters
    try:
        while True:
            d = 5
    finally:
        return 1
```

## a loop that raises

a loop that may raise still goes round forever when nothing raises

```py
def wait(ready: bool) -> int:  # error: [non-terminating-function]
    while True:
        if ready:
            raise TimeoutError
```

but a loop whose body always raises never goes round, and a function that never returns because it
always raises is not reported

```py
def f() -> int:  # ok
    while True:
        raise ValueError

def g() -> int:  # ok
    raise NotImplementedError
```

a loop after a `raise` is never entered

```py
def f() -> int:  # ok
    raise ValueError
    while True:
        pass
```

## some paths raise, the rest loop

```py
def f(ready: bool) -> int:  # error: [non-terminating-function]
    if ready:
        raise ValueError
    while True:
        pass
```

## nested loops

the loop with no way out is the inner one: the outer one never goes round again

```py
def f() -> int:  # snapshot: non-terminating-function
    while True:
        while True:
            pass
```

```snapshot
warning[non-terminating-function]: Function `f` never returns
 --> src/mdtest_snippet.py:1:12
  |
1 | def f() -> int:  # snapshot: non-terminating-function
  |            ^^^ declared to return `int`
2 |     while True:
3 |         while True:
  |         ----- this loop never exits
help: Annotate the return type as `Never` if the function is meant to run forever
```

## loops of a nested scope

only the function's own loops count. a loop in a function or class defined inside it keeps nothing
from returning

```py
def outer() -> int:  # ok
    def inner():
        while True:
            pass

    class Inner:
        while True:
            pass

    return 1
```

## methods

```py
class Server:
    def serve(self) -> None:  # error: [non-terminating-function]
        while True:
            pass
```

## overloads

the implementation of an overload group is reported. its return type has to accept every overload's,
so the overloads need `Never` as well

```py
from typing import overload

@overload
def f(x: int) -> int: ...
@overload
def f(x: str) -> str: ...
def f(x: int | str) -> int | str:  # snapshot: non-terminating-function
    while True:
        pass
```

```snapshot
warning[non-terminating-function]: Function `f` never returns
 --> src/mdtest_snippet.py:7:24
  |
7 | def f(x: int | str) -> int | str:  # snapshot: non-terminating-function
  |                        ^^^^^^^^^ declared to return `int | str`
8 |     while True:
  |     ----- this loop never exits
help: Annotate the return type of each overload and of the implementation as `Never` if the function is meant to run forever
```

## generators

a call to a generator returns before its body runs, so a generator that yields forever is not
reported

```py
from collections.abc import Iterator

def count() -> Iterator[int]:  # ok
    n = 0
    while True:
        yield n
        n += 1
```

and neither is an async one

```py
from collections.abc import AsyncIterator

async def ticks() -> AsyncIterator[int]:  # ok
    while True:
        yield 1
```

## a function with no return type

a function that leaves out its return type is not reported: there is no return type to correct

```py
def f():  # ok
    while True:
        pass
```

## anonymous functions

an anonymous `def` has no name to report

```by
let f = def () -> int:  # snapshot: non-terminating-function
    while True:
        pass
```

```snapshot
warning[non-terminating-function]: Function never returns
 --> src/mdtest_snippet.by:1:19
  |
1 | let f = def () -> int:  # snapshot: non-terminating-function
  |                   ^^^ declared to return `int`
2 |     while True:
  |     ----- this loop never exits
help: Annotate the return type as `Never` if the function is meant to run forever
```
