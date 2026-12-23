# non-terminating functions

a function that has a return type, but never returns because of a `while` loop, is a warning
(`non-terminating-function`):

```by
def f() -> int:  # warning: [non-terminating-function]
    while True:
        pass
```

a function that is meant to run forever can be declared with `Never`. the type checker then
treats the code after a call as unreachable:

```by
def serve() -> Never:
    while True:
        handle()
```

## when it is reported

it is reported when the loop has no `break`, has no `return`, and has a condition that is always
true. the condition can also be a value whose type is always truthy:

```by
def first_line() -> str:  # ok
    while True:
        if line := input():
            return line

def f(always: tuple[int]) -> int:  # warning: a `tuple[int]` is never empty
    while always:
        pass
```

a loop that can raise an exception is still reported:

```by
def wait() -> int:  # warning
    while True:
        if ready():
            raise TimeoutError
```

`-> None` is reported in the same way

## when it is not reported

- a function that always raises, without a loop
- a generator
- a function without a return type, or with `Never`
