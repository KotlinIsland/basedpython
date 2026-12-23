# type narrowing predicates

`-> x is T` declares a function that tests the type of a parameter. a call of it narrows the argument:

```by
def is_str(x) -> x is str:
    return isinstance(x, str)

def f(a: object):
    if is_str(a):
        reveal_type(a)  # str
```

transpiles to:

```python
from typing_extensions import TypeIs

def is_str(x) -> TypeIs[str]:
    return isinstance(x, str)
```

when the call returns `True` the argument is narrowed to `T`, and when it returns `False` to everything except
`T`. this is the same as [`TypeIs`][pep-742] in python

a predicate cannot be negated, so `-> x is not str` is an error (`invalid-type-form`)

## which parameter

the name before `is` can be any of the parameters:

```by
def is_str(first: object, second: object) -> second is str:
    return isinstance(second, str)

def f(a: object, b: object):
    if is_str(a, b):
        reveal_type(b)  # str
        reveal_type(a)  # object
```

## `else`

`else` gives a different meaning to `False`:

```by
def check(x: int | str | bytes) -> x is int | str else x is not int:
    return isinstance(x, int) or (isinstance(x, str) and len(x) > 0)

def maybe(x: int | str) -> x is int else False:
    return isinstance(x, int) and x > 0
```

- when `check` returns `False`, `x` is not an `int`
- when `maybe` returns `False`, nothing is known about `x`

the `else` has to use the same name, and can only exclude a type that the predicate includes. for example
`x is int else x is not str` is an error (`invalid-type-form`)

python has no equivalent, so the function returns `bool` in the output

## attributes

a predicate can narrow an attribute of a parameter:

```by
class Holder:
    data: str | None = None

    def ensure(self) -> asserts self.data is not None:
        if self.data is None:
            raise ValueError

    def loaded(self) -> self.data is str:
        return self.data is not None

def f(h: Holder):
    h.ensure()
    reveal_type(h.data)  # str
```

in the output the function returns `bool`, or `None` for [`asserts`](#assertions)

a call from another module does not narrow the attribute

## variables

a name that is not a parameter is a variable. it is narrowed where the function is called:

```by
a: int | None

def f() -> a is int: ...

def m():
    if f():
        reveal_type(a)  # int
```

in the output the function returns `bool`. a call from another module does not narrow the variable

a name that is neither a parameter nor a variable is an error (`unresolved-narrowing-guard`)

## assertions

`-> asserts x` declares a function that raises unless `x` is truthy. the argument is narrowed after the call:

```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None):
    check(a)
    reveal_type(a)  # int, without `0`
```

transpiles to:

```python
def check(x: int | None) -> None:
    assert x
```

| form                     | after the call                 |
| ------------------------ | ------------------------------ |
| `asserts x`              | `x` is truthy                  |
| `asserts not x`          | `x` is falsy                   |
| `asserts x is T`         | `x` is a `T`                   |
| `asserts x is not T`     | `x` is not a `T`               |
| `asserts a is int and b` | `a` is an `int`, `b` is truthy |

the body has to establish the assertion at every `return` and at its end (`unestablished-assertion-guard`):

```by
def check(x: int | None) -> asserts x:  # error: `x` is `int` where the body ends, and could be `0`
    if x is None:
        raise ValueError
```

- assigning a new value to the parameter does not establish anything about the argument. assigning to an attribute
    does, as in `self.data = 1` for `asserts self.data is not None`
- a body that is only `...` is not checked
- the type has to fit the parameter. `def check(x: int) -> asserts x is str` is an error
    (`disjoint-type-is-narrowing`)

the call has to be a statement. using its value, as in `if check(x):` or `ok = check(x)`, is an error
(`narrowing-guard-as-value`). a call with unpacked arguments, `check(*args)`, does not narrow

## inferred predicates

a function without a return type gets a predicate from its body:

```by
def is_str(x):
    return isinstance(x, str)

def both(a, b):
    return a is int and b is str

def f(x: object, y: object):
    if is_str(x):
        reveal_type(x)  # str
    else:
        reveal_type(x)  # not str

    if both(x, y):
        reveal_type(x)  # int
        reveal_type(y)  # str
```

the result can be stored in a variable first:

```by
def f(a: object):
    ok = is_str(a)
    if ok:
        reveal_type(a)  # str
```

assertions are inferred too, for a function that does not return a value:

```by
def check(x: int | None):
    assert x

def f(a: int | None):
    check(a)
    reveal_type(a)  # int, without `0`
```

every `return` has to agree. nothing is inferred for:

- a parameter that the body assigns to, or an attribute of it that the body assigns to
- an `async` function, a generator or a recursive predicate
- a function with a return annotation, including `-> bool`
- an assertion whose exception the body itself catches

this also applies in `.py` files, and is part of the inferred return type. see [sound types](sound-types.md) for how to
turn it off

## overrides and callable types

an override has to narrow the same parameter to the same type (`incompatible-method-override`), and has to establish the
assertions of the method that it overrides

a [callable type](callable.md) can return a predicate. it needs parentheses:

```by
def pick(check: (first: object, second: object) -> (second is int), a: object, b: object):
    if check(a, b):
        reveal_type(b)  # int

def is_int(first: object, second: object) -> first is int:
    return isinstance(first, int)

pick(is_int, 1, "b")  # error: narrows `first` instead of `second`
```

a decorator that returns a `Callable[P, R]` keeps a predicate on the first parameter. it loses assertions and other
predicates

## limitations

- narrowing assumes that the value does not change afterwards. a later call that changes it, or an assignment through
    another reference, is not noticed
- when a [conversion](conversions.md) changes an argument, the original value is narrowed

elsewhere in a function, `x is T` is a [type test](identity-swap.md)

[pep-742]: https://peps.python.org/pep-0742/
