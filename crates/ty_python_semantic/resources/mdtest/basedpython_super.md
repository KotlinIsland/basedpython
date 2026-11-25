# basedpython: `super` keyword

basedpython lets you write `super` and `super[T]` as if they were values, dropping the trailing `()`
/ `(pivot, owner)`. The transpile lowers them to the standard python forms:

- `super.x` → `super().x`
- `super[T].x` → `super(<MRO predecessor of T>, self).x`

In `.by` files ty resolves the same attribute via the bound super object, so type lookups follow the
MRO exactly the way the runtime does.

```toml
[environment]
python-version = "3.12"
```

## bare `super` — looks up after the enclosing class

```by
class A:
    def f(self) -> int:
        return 1

class B(A):
    def f(self) -> int:
        reveal_type(super.f())  # revealed: int
        return super.f() + 1
```

## bare `super` resolves attributes too

```by
class A:
    a: int = 1

class B(A):
    def get(self):
        reveal_type(super.a)  # revealed: int
```

## `super[T]` — pivots to the MRO entry preceding `T`

For `class C(A, B)` the MRO is `(C, A, B, object)`. `super[B]` therefore picks the entry that
precedes `B` — i.e. `A` — and starts the lookup after `A`, finding `B.f`.

```by
class A:
    def f(self) -> int:
        return 1
    a: int = 1

class B:
    def f(self) -> str:
        return "x"
    b: str = "x"

class C(A, B):
    def f(self):  # error: [incompatible-method-override]
        reveal_type(super.f())     # revealed: int
        reveal_type(super[A].f())  # revealed: int
        reveal_type(super[B].f())  # revealed: str
        reveal_type(super.a)       # revealed: int
        reveal_type(super[B].b)    # revealed: str
```

## attribute lookup that misses the MRO is reported

```by
class A:
    pass

class B(A):
    def f(self):
        super.does_not_exist  # error: [missing-attribute]
```

## `super[T]` looks past a generic base

The class before `T` in the MRO may be a generic class's specialization. The lookup starts after
that class:

```by
class Box[T]:
    def value(self) -> T:
        raise NotImplementedError

class Named:
    def name(self) -> str:
        return "named"

class C(Box[int], Named):
    def g(self) -> None:
        reveal_type(super[Box].value())   # revealed: int
        reveal_type(super[Named].name())  # revealed: str
```

## `super[T]` needs a class in the MRO

`super[T]` finds the class before `T` in the MRO of the class it is written in when it runs. A class
that is not in that MRO raises `ValueError` there, so it is reported, as `super(T, self)` with a `T`
that `self` is no instance of is:

```by
class A:
    pass

class Other:
    x: int = 1

class B(A):
    def f(self):
        super[Other].x  # error: [invalid-super-argument] "`Other` is not in the MRO of `B`"
```

The class it is written in has no class before it, so it names no class to look up past:

```by
class C(A):
    def f(self):
        super[C].f  # error: [invalid-super-argument] "`C` comes first in its own MRO, so `super[C]` has no class to look up past"
```

`T` has to be the very class in the MRO. A value of a `type[...]` type may be any subclass, and a
specialization of a generic class is not a class at all:

```by
class Box[T]:
    pass

class D(Box[int]):
    def f(self, cls: type[A]):
        super[cls].x  # error: [invalid-super-argument] "`type[A]` is not known to be a class in the MRO of `D`"
        super[Box[int]].x  # error: [invalid-super-argument] "`types.GenericAlias` instance `Box[int]` is not a valid class"
        super[1].x  # error: [invalid-super-argument] "`1` is not a valid class"
```

`T` has to be one class, too. A choice between classes looks up past a different class depending on
which one it picks, and the lookup is resolved against one class, so it is reported:

```by
class E(B):
    def g(self, c: bool):
        # snapshot
        super[A if c else B].x
```

```snapshot
error[invalid-super-argument]: `super[...]` takes a single class, not a choice between `A` and `B`
  --> src/mdtest_snippet.by:24:9
   |
24 |         super[A if c else B].x
   |         ^^^^^^^^^^^^^^^^^^^^
help: Write a separate `super[...]` for each class
```

## chained calls work the same as the desugared form

```by
class A:
    def greet(self) -> str:
        return "hi"

class B(A):
    def greet(self) -> str:
        prefix = super.greet()
        reveal_type(prefix)  # revealed: str
        return prefix + "!"
```

## `super` outside a method

`super` needs the implicit arguments a method supplies — the `__class__` cell and the receiver.
Directly in a class body there is neither, so it is reported rather than lowered (a `super()`
emitted there raises at runtime).

```by
class A:
    let a: int
        get() = 1

class B(A):
    # error: [unavailable-implicit-super-arguments]
    override let a = super.a + 1
```

The unavailable cases answer `Unknown` rather than declining, so nothing adds a second, less useful
"has no attribute" error on top. A function with no class around it is the same failure and says so,
rather than falling through to that generic message:

```by
def outside() -> int:
    # error: [unavailable-implicit-super-arguments] "no class encloses this function"
    return super.a
```

## a function nested in a method passes its own receiver

`super` reads its implicit arguments where it is written, as zero-argument `super()` does: the
receiver is the first parameter of the function or lambda around it. A function nested in a method
passes its own first parameter, which has to be an instance of the class.

```by
class A:
    def f(self) -> int:
        return 1

class B(A):
    def f(self) -> int:
        def inner(other: B) -> int:
            return super.f()
        def wrong(n: int) -> int:
            # error: [invalid-super-argument]
            return super.f()
        return inner(self)
```

## a lambda passes its own receiver

A lambda reads its own first parameter too, not the method's, so one with no parameter has no
receiver to pass.

```by
class A:
    def f(self) -> int:
        return 1

class B(A):
    def f(self) -> int:
        # error: [unavailable-implicit-super-arguments] "has no parameter to read the receiver from"
        g = lambda: super.f()
        return 1
```

## a comprehension has no receiver

A comprehension runs as a function of its own, whose first argument is the iterator it walks, so it
has no receiver to pass either.

```by
class A:
    def f(self) -> int:
        return 1

class B(A):
    def f(self) -> int:
        # error: [unavailable-implicit-super-arguments] "in a comprehension"
        return [super.f() for _ in range(1)][0]
```

## `super[T]` anywhere but an attribute's base is a subscript

`super[T]` is the keyword only as an attribute's base. Anywhere else it is the subscript of the
name, as python reads it: of the builtin class, which takes no subscript.

```by
class A:
    def f(self) -> int:
        return 1

class B(A):
    def f(self) -> int:
        # error: [not-subscriptable]
        pivot = super[A]
        return 1
```

## `super[T]` anywhere but an attribute's base reads the module's binding

A module that binds the name `super` itself is subscripted as what it binds, while `super.f` stays
the keyword.

```by
super = {1: "one"}

class A:
    def f(self) -> int:
        return 1

class B(A):
    def f(self) -> int:
        reveal_type(super[1])  # revealed: str
        return super.f()
```

## `super` in a property accessor

An accessor is a method like any other, so `super` stays available there.

```by
class A:
    let a: int
        get() = 1

class B(A):
    override let a
        get() = super.a + 1

assert B().a == 2
```

## `super` in a `NamedTuple` method

A `NamedTuple` class cannot use `super()` in its methods, and the keyword is written as a `super()`
call, so it is reported the same way.

```by
from typing import NamedTuple

class Point(NamedTuple):
    x: int

    def describe(self) -> str:
        # error: [super-call-in-named-tuple-method]
        return super.__repr__()
```

## an attribute of `super` is not assigned or deleted

A `super()` object has no attributes of its own, and does not pass an assignment or a deletion on to
the class it reads past, so python raises `AttributeError` for either. The keyword is that object
wherever it is an attribute's base, so a write through it is reported as one through `super()` is.

```by
class A:
    x: int = 0

class B(A):
    def f(self):
        super.x = 1  # error: [invalid-assignment] "Cannot assign to attribute `x`"
        super.x += 1  # error: [invalid-assignment] "Cannot assign to attribute `x`"
        del super.x  # error: [invalid-assignment] "Cannot delete attribute `x`"
        del super().x  # error: [invalid-assignment] "Cannot delete attribute `x`"
```
