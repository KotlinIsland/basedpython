# type projections

`X[*]` is the type of any `X`, whatever its type arguments are:

```by
def f(data: list[*]):
    reveal_type(data[0])  # object
    data[0] = 1  # error
```

it accepts a `list[int]`, a `list[str]` or any other list. reading an element gives an `object`, and
no element can be written, because the element type is not known

a class with several type parameters takes one `*` for each: `dict[*, *]`

`list` alone in an annotation is the same type as `list[*]`. a type parameter with a default takes its
default there

## what `*` stands for

| variance of the type parameter | `X[*]` is                                                     |
| ------------------------------ | ------------------------------------------------------------- |
| invariant                      | any `X`. it is read as the upper bound, and cannot be written |
| covariant                      | `X` of the upper bound, `X[object]` when there is none        |
| contravariant                  | `X[Never]`                                                    |

a `list[*]` can be used as a [`list[out object]`](variance.md#use-site-variance), but a
`list[out object]` cannot be used as a `list[*]`

## narrowing

`isinstance` with a generic class narrows to its projection, when the narrowed value does not
determine the type arguments:

```by
class Box[T]:
    def __init__(self, item: T):
        self.item = item

def f(x: object):
    if isinstance(x, list):
        reveal_type(x)  # list[*]
    if isinstance(x, Box):
        reveal_type(x)  # Box[*]
```

under the `ty-compatible` [preset](../configuration.md#the-preset), or with
`strict-generic-narrowing = false`, it narrows to `list[Unknown]` instead

## in python files

`X[*]` can only be written in a `.by` file. in a `.py` file it is a syntax error, but `reveal_type`
and error messages still show it

## transpilation

`list[*]` transpiles to `Top[list[Any]]`, where `Top` is `ty_extensions.Top` for the type checker

`list` alone stays `list`, so a library that reads annotations at runtime finds what it expects
