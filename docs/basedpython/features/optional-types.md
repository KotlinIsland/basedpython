# optional types

`T?` is an optional type. the operators `!`, `^` and `?!` unwrap one:

```by
def find(key: str) -> int?: ...

def f() -> int?:
    a = find("a")!  # raises if it is `None`
    b = find("b")^  # returns `None` from `f` if it is `None`
    return a + b
```

`int?` is the same type as `int | None`:

```python
def find(key: str) -> int | None: ...
```

[`??`](none-coalesce.md) gives a default, and [`?.`](optional-chaining.md) accesses an attribute

## `!`: force unwrap

`expr!` is the value, or raises a `RuntimeError` when it is `None`

it is a warning (`redundant-force-unwrap`) when the value cannot be `None`:

```by
def f(n: int, o: int?):
    m = n!  # warning
    if o is not None:
        p = o!  # warning
```

in an f-string, `!r`, `!s` and `!a` are still conversions:

```by
print(f"{find('a')!}")     # force unwrap
print(f"{find('a')!:>4}")  # force unwrap, then the format spec
print(f"{find('a')!!r}")   # force unwrap, then `!r`
print(f"{x!r}")            # `!r`
```

to use it together with `=`, add parentheses: `f"{(x!)=}"`

## `^`: propagate

`expr^` is the value, or returns from the function when it is `None`:

```by
def caller() -> int?:
    x = find("a")^
    return x + 1
```

transpiles to:

```python
def caller() -> int | None:
    __by_prop_0__ = find("a")
    if __by_prop_0__ is None: return __by_prop_0__
    x = __by_prop_0__
    return x + 1
```

the return type of the function has to accept the value that is returned. this is not checked, so `^` in a function
that returns `int` is not reported

## exceptions as values

`!` and `^` work on a union with an exception type too. the exception is treated in the same way as `None`:

```by
def parse(text: str) -> int | ValueError:
    if text.isdigit():
        return int(text)
    return ValueError(text)

def f(text: str) -> int | ValueError:
    x = parse(text)^  # returns the `ValueError`
    return x + 1

def g(text: str) -> int:
    return parse(text)!  # raises a `RuntimeError`, with the `ValueError` as its cause
```

`??` and `?.` only test for `None`

## wrapped optionals

`T??` is an optional of an optional. a value of `int??` is one of:

- `None`
- `Some(None)`
- `Some(1)`

a value is [converted](conversions.md#conversion-sites) to `Some` where a `T??` is expected, unless it could be `None`. write
`Some(...)` for that:

```by
def f(a: bool) -> int??:
    if a:
        return 1       # `Some(1)`
    return None        # `None`

def g() -> int??:
    return Some(None)  # `Some(None)`
```

each operator unwraps one level:

```by
def f(x: int??):
    reveal_type(x!)      # int | None
    reveal_type(x!!)     # int
    reveal_type(x ?? 0)  # int | None

    if x is None:
        return
    reveal_type(x)       # Some[int | None]
```

`Some` can be used without an import. it cannot be used as a pattern in a `match`

a wrapped optional cannot be assigned to an `int | None`. in the output it is a class named `Optional`, which is added to
the module

### `?` over a type variable is the wrapped form

when `T` is a type parameter, `T?` is always a wrapped optional. this keeps the `None` of the function separate from a
`None` in the argument:

```by
def f[T](t: T) -> T?:
    return t

def g(x: int?):
    reveal_type(f(x))  # int??
```

`f(1)` is `Some(1)`, and `f(None)` is `Some(None)`

`list[T]?` is a normal union with `None`, and so is `Self?`:

```by
class Record:
    init(line: str)

    class def parse(cls, line: str) -> Self?:
        if not line:
            return None
        return cls(line)
```

### `?!`: unwrap the inner value

`expr?!` is `None` when the outer optional is `None`. otherwise the inner value is force unwrapped:

```by
def f(x: int??):
    reveal_type(x?!)               # int | None
    reveal_type(x?!.bit_length())  # int | None
```

it raises for `Some(None)`. on an optional with one level it is a warning (`redundant-force-unwrap`)

## `?` in an expression

`T?` can be used where a type is a value, as in an alias or `isinstance`:

```by
Alias = int?

def f(x: object):
    isinstance(x, int?)
    x is int?
```

after a value that is not a type, it is an error. `?` applies to a whole comparison, so `x == y?` is `(x == y)?`. in a
[type test](identity-swap.md), `x is int?` tests for `int | None`

## result types

there is no `T ? E` type. use a [union with an exception](#exceptions-as-values), or [`raises`](exceptions.md)
