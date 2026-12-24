# basedpython: `final` annotation modifier

basedpython spells an explicit `Final` declaration with the `final` modifier before the name:
`final x: T` is `x: Final[T]`. Unlike `let` (which is read-only only at module scope), `final` is
`Final` in every scope.

```toml
[environment]
python-version = "3.12"
```

## `final` is `Final` at module scope

```by
final MOD: int = 5
reveal_type(MOD)  # revealed: 5

MOD = 6  # error: [invalid-assignment]
```

## `final` is `Final` inside a class (unlike `let`)

```by
class C:
    final tag: str = "c"

reveal_type(C.tag)  # revealed: str
C.tag = "x"  # error: [invalid-assignment]

c = C()
c.tag = "y"  # error: [invalid-assignment]
```

## valueless `final` in a stub

`m.byi`:

```byi
final CONST: int

class C:
    final attr: str
```

```by
from m import CONST, C

reveal_type(CONST)  # revealed: int
CONST = 3  # error: [invalid-assignment]

reveal_type(C().attr)  # revealed: str
C().attr = "z"  # error: [invalid-assignment]
```

## complex type expressions

the declared type is shown valueless in a stub; with a value the `Final` narrows to it.

`n.byi`:

```byi
final PAIR: tuple[int, str]
final MAYBE: int | None
```

```by
from n import PAIR, MAYBE

reveal_type(PAIR)  # revealed: (int, str)
reveal_type(MAYBE)  # revealed: int | None
```

## `final` survives in a modifier chain

`final` combined with another modifier still applies `Final` (the other modifier is stripped, but
the qualifier is kept):

```by
class C:
    final override tag: str = "c"

reveal_type(C.tag)  # revealed: str
C.tag = "x"  # error: [invalid-assignment]
```

## a `let` attribute is read-only but may be overridden; `final` may not

A valueless `let x: T` is `Final` (read-only), but it models a read-only *property*, so a subclass
is still allowed to override it. An explicit `final` forbids the override. This is what lets the
`property`-to-`let` typeshed rewrite keep overridable properties overridable.

`base.byi`:

```byi
class Base:
    let name: str
    final tag: str
```

```by
from base import Base

class Sub(Base):
    name: str  # a read-only `let` (property-like) may be overridden
    tag: str  # error: [override-of-final-variable]
```

## a bare, valueless `let x`

A `let x` with neither a type nor an initializer declares an uninitialized `Final`: the type is
inferred from the single later assignment, and a second assignment is rejected.

```by
let a
a = 1
reveal_type(a)  # revealed: 1

a = 2  # error: [invalid-assignment]
```

## `class let` with no declared type

A `class let` may leave its type to its value, as a `let` may. It is `Final` like the typed form, so
neither the class nor an instance may assign it, and a subclass may not override it.

```by
class A:
    class let limit = 1

reveal_type(A.limit)  # revealed: 1

A.limit = 2  # error: [invalid-assignment]
A().limit = 2  # error: [invalid-assignment]

class B(A):
    limit = 2  # error: [override-of-final-variable]
```

## a `class let` with no value

It is reported as a valueless `let` is.

```by
class A:
    # error: [final-without-value]
    class let typed: int
    # error: [final-without-value]
    class let untyped
```

## `class var` with no declared type

`class var x = v` is the class variable `class x = v` is.

```by
class A:
    class var count = 1

A.count = 2
A().count = 2  # error: [invalid-attribute-access]
```

With neither a type nor a value it declares nothing, as a bare `var` does.

```by
class B:
    # error: [invalid-syntax] "`class var` declaration requires a type or an initializer"
    class var count
```
