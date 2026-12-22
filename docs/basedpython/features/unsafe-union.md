# unsafe unions

`UnsafeUnion[A, B]` is a type that is either `A` or `B`, where the type checker lets you use it as both:

```by
from basedpython_extensions import UnsafeUnion

def f(a: UnsafeUnion[int, str]):
    a.imag     # ok, `int` has it
    a.upper()  # ok, `str` has it

f(1)    # ok
f("s")  # ok
```

it is less strict than `A | B`, and stricter than [`dynamic`](dynamic.md). an operation that none of the types support is
still an error:

```by
from basedpython_extensions import UnsafeUnion

def takes_bytes(x: bytes): ...

def f(a: UnsafeUnion[int, str]):
    takes_bytes(a)  # error
    a.nonexistent   # error
```

## assignability

- a value can be assigned to `UnsafeUnion[A, B]` when it can be assigned to `A | B`
- an `UnsafeUnion[A, B]` can be assigned to a type when `A` or `B` can be

a test that cannot be true for any of the types, such as `a is None` above, is reported as
[`non-overlapping-type-test`](identity-swap.md#a-test-that-can-never-hold)

## where it comes from

the type checker infers it for a call of an overloaded function, when a [`dynamic`](dynamic.md) argument matches more
than one overload:

```by
from typing import overload

@overload
def f(a: int) -> int: ...
@overload
def f(a: str) -> str: ...
def f(a: int | str) -> int | str:
    return a

def m(a: dynamic):
    reveal_type(f(a))  # UnsafeUnion[int, str]
```

in the [typing specification][overloads] the result of this call is `Any`

the same goes for a class with an overloaded `__new__`

## simplification

| type                                        | is the same as                 |
| ------------------------------------------- | ------------------------------ |
| `UnsafeUnion[int, int]`                     | `int`                          |
| `UnsafeUnion[int, UnsafeUnion[str, bytes]]` | `UnsafeUnion[int, str, bytes]` |
| `UnsafeUnion[int, Any]`                     | `Any`                          |
| `UnsafeUnion[int, Never]`                   | `int`                          |

the order does not matter

[overloads]: https://typing.python.org/en/latest/spec/overload.html#overload-call-evaluation
