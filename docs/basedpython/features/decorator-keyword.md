# decorator keyword

`decorator def` declares a decorator that can be used without parentheses, with empty
parentheses, or with options:

```by
decorator def d(fn: (...) -> object, option: bool = False) -> int:
    return 1 if option else len(str(fn))

@d
def f1(): ...

@d()
def f2(): ...

@d(option=True)
def f3(): ...
```

## rules

- the first parameter is the decorated function. its type is checked against each function
    that is decorated, and gives the function's unannotated parameters their types, see
    [decorated function parameters](decorated-parameters.md)
- the other parameters are the options. they are keyword-only for callers, and each needs a
    default
- the decorated name has the type that the `decorator def` returns

a `decorator def` without a parameter for the function, or with an option that has no
default, is an error (`invalid-decorator-def`). so is one in a class body, where an
ordinary `def` that returns a callable works

## declaring one without a body

a `decorator def` without a body is allowed in a stub file or an `if TYPE_CHECKING`
block:

```byi
decorator def route(fn: (int) -> None)
```

anywhere else it is an error ([`missing-function-body`](empty-declarations.md))
