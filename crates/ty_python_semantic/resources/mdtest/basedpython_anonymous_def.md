# basedpython: anonymous functions

A `def` with no name can be written where a value is expected. Its value is the function itself, so
it is checked exactly like a named function, and a multi-line body is no longer limited to a
lambda's single expression.

## the value is the function

```by
let a = def (x: int) -> int:
    print(x)
    return x

reveal_type(a)  # revealed: def (x: int) -> int
```

## a return type is inferred from the body when it is not written

```by
let a = def (x: int):
    return x + 1

reveal_type(a)  # revealed: def (x: int) -> int
```

## calls are checked against its signature

A function without a name is described without one, as a lambda is.

```by
let a = def (x: int) -> str:
    return str(x)

a(1)  # ok
a("one")  # error: [invalid-argument-type] "Argument is incorrect: Expected `int`, found `"one"`"
```

## the body is checked against the return type

```by
let a = def (x: int) -> str:
    return x  # error: [invalid-explicit-return]
```

## a returned anonymous function is a closure

```by
def make_adder(n: int) -> (int) -> int:
    return def (x: int) -> int:
        return x + n

reveal_type(make_adder(1)(2))  # revealed: int
```

## an anonymous function may be generic

```by
let ident = def [T](x: T) -> T:
    return x

reveal_type(ident("s"))  # revealed: "s"
```

## an anonymous function may be asynchronous

```by
let fetch = async def (x: int) -> int:
    return x

async def main():
    reveal_type(await fetch(1))  # revealed: int
```

## its body may be written on the line of its header

```by
let double = def (x: int) -> int: return x * 2

reveal_type(double)  # revealed: def (x: int) -> int
```

## a declared type is checked against the function

```by
from typing import Callable

f: Callable[[int], str] = def (x: int) -> str:  # ok
    return str(x)

g: Callable[[int], str] = def (x: int) -> int:  # error: [invalid-assignment]
    return x
```

## in a class body it is a method

```by
class C:
    size: int = 3
    area = def (self) -> int:
        return self.size * self.size

reveal_type(C().area())  # revealed: int
```

## a method assigns the attributes of an instance

```by
class Point:
    __init__ = def (self, x: int):
        self.x = x

reveal_type(Point(1).x)  # revealed: int
```

## a class's members are the names it binds

The function is a member of the class only under the name it is assigned to. Here the two anonymous
`def`s start at the same offset of their files, and `B` overrides nothing of `A`'s.

`base.by`:

```by
from typing import Any
class A:
    a = def (self) -> int:
        return 1
```

`sub.by`:

```by
from base import A

class B(A):
    b = def (self) -> str:
        return ""

reveal_type(B().a())  # revealed: int
reveal_type(B().b())  # revealed: str
```

## it can call itself through the name it is bound to

```by
let fact = def (n: int) -> int:
    return 1 if n <= 1 else n * fact(n - 1)

reveal_type(fact(5))  # revealed: int
```

## anonymous functions in one scope are distinct

None of them binds a name of its own, so they cannot take each other's place.

```by
let a = def () -> int:
    return 1
let b = def () -> str:
    return ""

reveal_type(a)  # revealed: def () -> int
reveal_type(b)  # revealed: def () -> str
```

## it can be the value of a branch

On a line of its own, `def (` starts an anonymous function, since a named one always follows `def`
with its name.

```by
def pick(k: int):
    return match k:
        case 1:
            def (x: int) -> int:
                return x + 1
        case _:
            def (x: str) -> str:
                return x

reveal_type(pick(1))  # revealed: ((x: int) -> int) | ((x: str) -> str)
```

## it can be assigned to a subscript

```by
table = {}
table["k"] = def () -> str:
    return "k"

reveal_type(table["k"]())  # revealed: str
```

## its suite must be the whole value of its statement

```by
x = 1 + def () -> int:  # error: [invalid-syntax]
    return 1
```

## it needs a body

a `def` written without a body declares a signature for the name it is given, which an anonymous one
does not have

```by
let a = def (x: int) -> int  # error: [invalid-syntax]
```

## its value must be used

an anonymous `def` written as a statement of its own is the value of the branch it ends. anywhere
else nothing reads it, so it is a function whose name was left out

```by
class C:
    def (self) -> int:  # error: [invalid-syntax] "a `def` needs a name unless its value is used"
        return 1
```

## it cannot be decorated

a decorator is applied to what a name is bound to, and an anonymous `def` binds none

```by
@staticmethod
def (x: int) -> int:  # error: [invalid-syntax] "a decorated `def` needs a name"
    return x
```

## a diagnostic names it by the name it is called through

```by
let f = def [T]() -> None:
    print(T)

f()  # error: [unspecialized-reified-generic] "Cannot call reified generic function `f` without explicit specialization"
```
