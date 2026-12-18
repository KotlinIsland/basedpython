# non-terminating functions

a function that declares a return type but can never return, because a `while` loop in its body has
no way out, is reported as `non-terminating-function`

```by
def f() -> int:  # warning: `f` never returns
    while True:
        pass
```

a call to `f` never finishes, though its signature promises an `int`. `Never` is the return type of
a function that is meant to run forever, and with it the code after a call is known to be
unreachable

```by
def serve() -> Never:  # ok
    while True:
        handle()
```

`-> None` is held to the same: it still says that the call finishes

## what counts as a way out

a loop can be left when its condition can be false or a `break` can be reached, and a function whose
loop can hand back a value through `return` returns. a condition need not be a literal for the loop
to have no way out — a value whose type is always truthy keeps it going as surely as `True` does

```by
def first_line() -> str:  # ok — the loop is left through `return`
    while True:
        if line := input():
            return line

def f(always: tuple[int]) -> int:  # warning: a `tuple[int]` is never empty
    while always:
        pass
```

a loop that may raise is still reported, since it goes round forever when nothing raises

```by
def wait() -> int:  # warning
    while True:
        if ready():
            raise TimeoutError
```

## what is not reported

- a function that never returns because it always raises: only a loop that goes round keeps a
    function from finishing
- a generator: its call returns before its body runs, so a generator that yields forever is fine
- a function with no return annotation, or one that declares `Never`
