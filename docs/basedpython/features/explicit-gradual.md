# explicit gradual types

only `dynamic` turns checking off. nothing else in a type does so without saying
it:

```by
def run(callback: (...) -> object):
    callback()  # error: its parameters are not known

def run_unchecked(callback: Callable[dynamic, object]):
    callback(1, 2, 3)  # ok
```

`(...) -> object` is any callable at all. every callable can be passed for it, and
as nothing says how to call one, calling it is an error
(`call-to-function-with-unknown-signature`). `Callable[dynamic, object]` can be
called with anything, and nothing checks the call

## what each form means

| basedpython                              | meaning                                                         |
| ---------------------------------------- | --------------------------------------------------------------- |
| `(...) -> R`                             | any callable that returns `R`. it can't be called               |
| `Callable[dynamic, R]`                   | a callable whose parameters are unchecked                       |
| `(*: dynamic, **: dynamic) -> R`         | takes any arguments, and checks none of them                    |
| `(int, *: *, **: *) -> R`                | takes an `int`, then something unknown                          |
| `(int, *: *dynamic, **: **dynamic) -> R` | takes an `int`, then anything, unchecked                        |
| `(*: dynamic)`                           | a tuple of any length, of unchecked elements                    |
| `(*dynamic)`                             | a tuple whose length is unchecked too                           |
| `list`                                   | a list of anything, the same as [`list[*]`](star-projection.md) |
| `list[dynamic]`                          | a list whose elements are unchecked                             |

`(...)` is a whole parameter list, and `...` means nothing anywhere else in a type.
`tuple[int, ...]`, `(int, ...) -> R` and `Callable[..., R]` are errors. the tuple
is `(*: int)`

## one star or two

`*: dynamic` says what each element is, and `*dynamic` says that the run itself is
unchecked:

```by
def f(elements: (*: dynamic), unknown: (*dynamic)):
    a: (int, str) = elements  # error: there may not be two of them
    b: (int, str) = unknown  # ok
```

a function that takes any arguments for its callers to get right by themselves is
written with both:

```by
def wrapper(*args: *dynamic, **kwargs: **dynamic): ...
```

`*args: dynamic, **kwargs: dynamic` takes any arguments too, but says so for real. a
`(x: int) -> None` can't be passed where a `(*: dynamic, **: dynamic) -> None` is
expected, as it takes only one

## generics with no arguments

a generic written alone in an annotation is its top:

```by
def first(xs: list) -> object:
    xs.append(1)  # error: what the list holds is not known
    return xs[0]
```

a type parameter with a default takes the default. the base of a class is
[worked out from its body](inferred-base-arguments.md) as before

## in python files

a python file keeps the meaning python's typing spec gives these forms:
`Callable[..., R]` is unchecked, and so are `*args: Any, **kwargs: Any` and a bare
`list`. a project opts in for its own files:

```toml
[tool.basedpython.analysis]
explicit-gradual = true
```

each form then has the meaning above, spelled in python:

| basedpython            | python under `explicit-gradual`                    |
| ---------------------- | -------------------------------------------------- |
| `(...) -> R`           | `Callable[..., R]`                                 |
| `Callable[dynamic, R]` | `Callable[Any, R]`                                 |
| `(int, *: str)`        | `tuple[int, Repeating[str]]`                       |
| `*args: *dynamic`      | `*args: *Any`, or `Unpack[Any]` before python 3.11 |
| `**kwargs: **dynamic`  | `**kwargs: Unpack[Any]`                            |

`Repeating` is imported from [`basedpython_extensions`](basedpython-extensions.md)

the module that writes a type decides how it reads, so a library that relies on
the typing spec's meaning keeps it wherever it is used

## translating to and from python

translating python to basedpython writes the `dynamic` that python leaves unsaid:

| python                      | basedpython                            |
| --------------------------- | -------------------------------------- |
| `Callable[..., R]`          | `Callable[dynamic, R]`                 |
| `*args: Any, **kwargs: Any` | `*args: *dynamic, **kwargs: **dynamic` |
| `tuple[Any, ...]`           | `(*dynamic)`                           |
| `tuple[int, ...]`           | `(*: int)`                             |
| `list`                      | `list[dynamic]`                        |

`(...) -> R` lowers to `Top[Callable[..., R]]`, and `Callable[dynamic, R]` to
`Callable[..., R]`
