# decorated function parameters

the unannotated parameters of a decorated function take their types from the callable type that the
decorator accepts:

```by
decorator def route(fn: (int) -> None): ...

@route
def home(request):
    reveal_type(request)  # int
```

the parameters of a lambda passed to `route` are typed the same way: `route(lambda (request): None)`

## which decorators

any function used as a decorator does this, as well as a [`decorator def`](decorator-keyword.md):

```by
def route(fn: (int) -> None): ...

@route
def home(request):
    reveal_type(request)  # int
```

parameters are matched by position. a function with more parameters than the callable type is an
error (`invalid-argument-type`), and the extra ones are not given a type

a parameter with an annotation keeps it, and has to be compatible with the callable type:

```by
@route
def home(request: str): ...   # error: invalid-argument-type
```

a protocol with `__call__` works the same way. keyword-only parameters are matched by name:

```by
protocol Handler:
    def __call__(self, request: int, *, verbose: str): ...

def route(fn: Handler): ...

@route
def home(request, *, verbose):
    reveal_type(request)  # int
    reveal_type(verbose)  # str
```

## when nothing is declared

when the decorator accepts any function, the parameters have the type they would have without the
decorator. under [sound types](sound-types.md) that is an anonymous type parameter:

```by
def log[**P, R](fn: (**P) -> R) -> (**P) -> R:
    return fn

@log
def home(request):
    reveal_type(request)  # request
```

the same applies when the decorator accepts `(...) -> T`, or a callable whose parameter types use the
decorator's own type parameters

for an overloaded decorator, only the overloads that accept a single positional argument count. when
more than one of them accepts the function, the parameters are not given a type

## more than one decorator

the parameters are typed by the decorator closest to the `def`:

```by
def inner(fn: (int) -> None) -> (str) -> None:
    return lambda (s): None

def outer(fn: (str) -> None): ...

@outer
@inner
def home(request):
    reveal_type(request)  # int
```

`@overload` and the [`final`, `override` and `static` modifiers](modifiers.md) are skipped
