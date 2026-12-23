# use-site type modifiers

`literal T` only accepts literals, and `final T` only accepts exactly a `T`, without subclasses:

```by
a: literal str = "asdf"  # ok
b: final int = 1         # ok
c: final int = True      # error: `bool` is a subclass of `int`
```

`final T` is different from `typing.Final`, which means that a name cannot be reassigned. that is
[`let`](modifiers.md)

## `literal T`

`literal T` accepts a value whose type is a literal type:

```by
a: literal str = "asdf"
b: literal int = 1 + 1
c: literal bool = True
d: literal bytes = b"x"

def s() -> str:
    return input()

e: literal str = s()  # error: not a literal
```

`T` can be `str`, `int`, `bool`, `bytes`, `float`, `complex` or an [enum](enums.md)

`literal str` is the same type as `LiteralString`, and is shown with that name

a generic type is literal when all of its type arguments are. the type of `[]` is `list[Never]`, which counts as
literal, so `literal list[*]` only accepts an empty list:

```by
a: literal list[*] = []   # ok
b: literal list[*] = [1]  # error
```

## `final T`

`final T` accepts a value whose class is `T`:

```by
class A: ...
class B(A): ...

a: final A = A()  # ok
b: final A = B()  # error
```

it has no effect on a class that is [`final`](modifiers.md) already

`type[final T]` accepts the class `T`, but not a variable of type `type[T]`, which could hold a subclass:

```by
def exactly(cls: type[final KeyError]): ...

def f(cls: type[KeyError]):
    exactly(KeyError)  # ok
    exactly(cls)       # error
```

### a constructor call is inferred `final`

a call of a class gives a `final` type, because the class of the value is known:

```by
class A: ...

reveal_type(A())  # final A

def f(make: type[A]):
    reveal_type(make())  # A, because `make` could be a subclass
```

an attribute or a new list does not keep the `final`, in the same way that it does not keep a literal type:

```by
class A: ...
class B(A): ...

class C:
    x = A()  # A

def g(c: C):
    c.x = B()  # ok

xs = [A()]  # list[A]
```

a test that can never be true is reported
([`non-overlapping-type-test`](identity-swap.md#a-test-that-can-never-hold)):

```by
class A: ...
class B(A): ...

def f():
    a = A()
    if a is str: ...  # warning
    if a is B: ...    # warning
```

## where they can be written

a modifier can be written before a type wherever a type can be used. it applies to the name after it, including its
type arguments:

- `literal str | None` is `(literal str) | None`
- `literal list[str]` applies to `list[str]`
- `T in (literal str, literal int)` has a modifier on each type

it has to be followed by a name. for a [callable type](callable.md) or another type that does not start with a name,
use an alias:

```by
type Fn = (int) -> None

def f(a: final Fn): ...
```

in any other position `literal` and `final` are normal names, so a class can be called `literal`

## using the value

a value of a modified type can be used as a normal value of the type:

```by
def f(a: literal str, b: final int):
    a.upper()
    c: str = a
    d: int = b + 1
```

## transpilation

`literal str` becomes `LiteralString`. the other modifiers are removed:

| basedpython            | python                   |
| ---------------------- | ------------------------ |
| `a: literal str`       | `a: LiteralString`       |
| `b: list[literal str]` | `b: list[LiteralString]` |
| `c: literal int`       | `c: int`                 |
| `d: final int`         | `d: int`                 |

for a target before python 3.11, `LiteralString` is imported from `typing_extensions`

converting python to basedpython with `by transpile --reverse` turns `LiteralString` into `literal str`. the other
modifiers are not restored

## limitations

- `final` on a [callable type](callable.md) or a [protocol](inline-protocol.md) only accepts a value of the same type
- for a type parameter, a `literal T` argument gives the type of the literal
- a `dynamic` value is accepted by both modifiers
