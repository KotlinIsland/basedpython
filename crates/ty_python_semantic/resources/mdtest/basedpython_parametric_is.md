# basedpython: parametric type tests

`x is C[args]` (keyword form) tests a value against a *specialization*. The test always runs: the
value's static type is what the checker claims of it, and the test is what asks the value itself.
Where the value is a type parameter's, the test compares the type argument the call supplied. Where
it isn't, a runtime probe unwinds the value: its reified `__orig_class__` (stamped on a user generic
by `A[int](…)`) and every generic base declared across `type(value).__mro__` (`__orig_bases__`). A
concrete subclass that fixes its arguments (`class B(Sequence[int])`) is checkable this way. A value
made where nothing recorded its arguments answers `False`; the narrowing is positive-only, so that
`False` is sound.

A builtin collection other than a tuple can't hold a record at all, so a test against its
specialization (`list[int]`) is rejected unless the arguments come from a type parameter.

A protocol target has no `__orig_class__` to unwind, but basedpython reifies annotations, so a
protocol is checked structurally against them instead: a data member against the value class's
annotation, a method member against the value method's reified parameter (contravariant) and return
(covariant) annotations. Only a protocol with a member whose specialized type has no runtime
spelling (a callable attribute, a dynamic type) has no runtime residue and stays an error.

## a builtin collection's specialization is rejected

A `list` records nothing about its arguments, so `[1, 2]` would answer `False` to `list[int]`. The
test could only be right where the checker already knew the answer, so it is rejected, whatever the
value's type says:

```by
xs = [1, 2]

# error: [erased-type-check] "`is list[int]` cannot be checked at runtime: a builtin collection's instances don't record their type arguments"
b1 = xs is list[int]

def f(x: object) -> bool:
    # error: [erased-type-check]
    return x is list[int]

def g(x) -> bool:
    # error: [erased-type-check]
    return x is dict[str, int]
```

An alias names the same specialization, and is rejected the same way:

```by
X = list[int]
type Y = list[int]

def f(x: object) -> bool:
    # error: [erased-type-check]
    return x is X

def g(x: object) -> bool:
    # error: [erased-type-check]
    return x is Y
```

## a tuple target tests each element

A tuple can't change, so its elements say what it is, and a tuple target is tested element by
element:

```by
def f(x: object) -> bool:
    return x is (int, str)

assert f((1, "a"))
assert not f((1, 2))
```

An element that is itself a builtin collection's specialization is rejected, as it would be on its
own:

```by
def g(x: object) -> bool:
    # error: [erased-type-check]
    return x is (int, list[int])
```

So is one an alias names:

```by
type Ints = list[int]

def h(x: object) -> bool:
    # error: [erased-type-check]
    return x is tuple[Ints]
```

## reified type parameters carry the answer

The test on `x: T` lowers to an equality check of the reified `T` cell, so it is verified — and it
reifies `T` (the function transpiles with the `@generic` wrapper).

```by
def f[T](x: T) -> bool:
    return x is list[int]

def g[T](x: list[T]) -> bool:
    return x is list[int]
```

The arguments come from the cell, and the class from the value, which is asked for it as the target
writes it. A class no bare name spells, such as one nested in another, is checked all the same:

```by
class Outer:
    class Box[T]:
        def __init__(self, t: T):
            self.t = t

def h[U](x: Outer.Box[U]) -> bool:
    return x is Outer.Box[int]

print(h(Outer.Box[int](1)))  # True
print(h(Outer.Box[str]("a")))  # False
```

## a concrete subclass fixes the arguments

A class that inherits from a specialization records it in `__orig_bases__`, so the probe recovers
the arguments accurately — no heuristic, no element inspection. `A` fixes `Sequence[int]` directly;
`B` fixes `list[int]`, and a `list[int]` is a `Sequence[int]`, so both hold at runtime.

```by
from collections.abc import Sequence

class A(Sequence[int]):
    def __getitem__(self, i): ...
    def __len__(self): ...

class B(list[int]): ...

def f(x: object) -> bool:
    return x is Sequence[int]

assert f(A())
assert f(B())
assert not f(object())
```

A test against the builtin origin itself is still rejected, though `B` records it: a plain list
records nothing, so the test would answer `False` for one that is a `list[int]`.

```by
class B(list[int]): ...

def g(x: object) -> bool:
    # error: [erased-type-check]
    return x is list[int]
```

## a base's arguments are resolved, not assumed positional

A subclass's type arguments are resolved *down the declared base chain*, so a base that fixes or
reorders its arguments is followed faithfully. `Odd` is a `Box[int]` whatever `T` is.

```by
class Box[T]:
    value: T

class Pair[K, V]:
    key: K
    value: V

class Odd[T](Box[int]): ...

class Swap[A, B](Pair[B, A]): ...

def is_box_int(x: object) -> bool:
    return x is Box[int]

def is_box_str(x: object) -> bool:
    return x is Box[str]

def is_pair_str_int(x: object) -> bool:
    return x is Pair[str, int]

def is_pair_int_str(x: object) -> bool:
    return x is Pair[int, str]

assert is_box_int(Odd[str]())  # the base fixes `int`
assert not is_box_str(Odd[str]())  # `T` is not the box's argument
assert is_pair_str_int(Swap[int, str]())  # the base reorders
assert not is_pair_int_str(Swap[int, str]())
```

## a pep 696 default fixes the arguments

A class records its generic bases *unsubstituted* — `class L[T = Never](Box[T])` stores `Box[T]`,
never `Box[Never]` — so the probe resolves a type parameter left at its default to that default. An
explicit specialization wins over the default, which must never be read over the top of it.

```by
class Box[T]:
    value: T

class L[T = Never](Box[T]): ...

class M[T = int](Box[T]): ...

def f(x: object) -> bool:
    return x is Box[Never]

def g(x: object) -> bool:
    return x is Box[int]

def h(x: object) -> bool:
    return x is Box[str]

assert f(L())  # `T` defaults to `Never`, so `L()` is a `Box[Never]`
assert not g(L())
assert g(M())  # the same for a non-`Never` default
assert h(M[str]())  # an explicit argument is used as written
assert not g(M[str]())  # and the default does not leak in over it
```

A parameter that appears *only* in the class's own identity is recorded in no base, so it is read
straight off the class. This is the case type reification cannot cover: `Never` has no runtime
spelling, so the constructor is left bare and there is nothing else to read.

```by
class Own[T = Never]:
    a: T

def f(x: object) -> bool:
    return x is Own[Never]

def g(x: object) -> bool:
    return x is Own[int]

assert f(Own())
assert not g(Own())
```

## variance is respected

`a is C[args]` means `type(a) <: C[args]`, so it follows `C`'s declared variance. With a covariant
`out T`, `A[bool]` is an `A[int]` (because `bool <: int`), so an `A[bool]` passes the test. Every
`A` is an `A[object]`, which is what `A` on its own means, so that test is of the class alone.

```by
class A[out T]:
    def __init__(self): ...

def e(a: A[bool]) -> bool:
    return a is A[int]

def f(a: A[int]) -> bool:
    return a is A[object]  # error: [redundant-type-test]

def g(a: A[object]) -> bool:
    return a is A[int]
```

## use-site variance is respected

A target may spell its own variance (`A[out int]`), which projects an invariant `T` covariantly for
this one test — so `A[bool]` is an `A[out int]`, exactly as it is assignable to one.

```by
class A[in out T]:
    def __init__(self): ...

def f(a: A[bool]) -> bool:
    b: A[out int] = a  # assignable, so the test below is `True`
    return a is A[out int]

def g(a: A[*]) -> bool:
    return a is A[out int]

def h(a: A[*]) -> bool:
    return a is A[in int]

# without a projection `T` stays invariant, so a wider value is not a match
def i(a: A[bool]) -> bool:
    # error: [non-overlapping-type-test]
    return a is A[int]
```

Narrowing keeps the projection rather than discarding it to `Unknown`:

```by
class B[in out T]:
    def __init__(self): ...

def f(b: B[*]):
    if b is B[out int]:
        reveal_type(b)  # revealed: B[*] & B[out int]
```

A projection cannot widen a declared-variant parameter beyond what it already allows — the declared
variance wins, so these behave exactly as the unprojected forms do:

```by
class C[out T]:
    def __init__(self): ...

def e(c: C[bool]) -> bool:
    return c is C[out int]

def f(c: C[int]) -> bool:
    return c is C[out object]

def g(c: C[*]) -> bool:
    return c is C[out int]
```

## a type argument relates as the class it is an argument of says

A probe answers what the checker would for every argument it reads, however deep. Each generic
argument goes through the variance of its own class, so an `In` nested in an `Out` flips, and a
target argument may be a union, or an abstract class the value's argument only registers with:

```by
from collections.abc import Sequence

class Out[out T]: pass
class In[in T]: pass
class Box[T]:
    value: T

def v(value: object) -> object:
    return value

assert v(Out[Out[int]]()) is Out[Out[object]]
assert v(Out[In[object]]()) is Out[In[int]]
assert v(Out[int]()) is Out[int | str]
assert v(Out[None]()) is Out[int | None]
assert v(Out[list[int]]()) is Out[Sequence[int]]
assert v(Out[tuple[int]]()) is Out[tuple[object]]
assert not v(Out[object]()) is Out[int]
assert not v(Box[int]()) is Box[object]
```

A projection belongs to the one argument it is written on, wherever that argument is:

```by
class Out[out T]: pass
class Box[T]:
    value: T

def v(value: object) -> object:
    return value

assert v(Box[int]()) is Box[out object]
assert v(Out[Box[int]]()) is Out[Box[out object]]
assert not v(Out[Box[int]]()) is Out[Box[object]]
```

The variance is what the checker read, whether the class declares it, infers it or inherits it from
a class of the standard library:

```by
from collections.abc import Sequence
from typing import override

class Inf[T]:
    def get(self) -> T:
        raise NotImplementedError

class Seq[T](Sequence[T]):
    @override
    def __len__(self) -> int:
        return 0

    @override
    def __getitem__(self, index):
        return self

def v(value: object) -> object:
    return value

assert v(Inf[int]()) is Inf[object]
assert not v(Inf[object]()) is Inf[int]
assert v(Seq[int]()) is Sequence[object]
assert not v(Seq[object]()) is Sequence[int]
```

## a reified target answers as a written one does

A reified `T` holds what the call supplied, which the test reads the way it reads a target written
in place. An argument written where the call is spelled the same as one the call's arguments solve:

```by
from collections.abc import Sequence

class Out[out T]: pass
class Box[T]:
    value: T

def holds[T](value: object) -> bool:
    return value is T

assert holds[Out[object]](Out[int]())
assert holds[Out[Out[object]]](Out[Out[int]]())
assert holds[Out[int | str]](Out[int]())
assert holds[Out[Sequence[int]]](Out[list[int]]())
assert holds[Box[out object]](Box[int]())
assert not holds[Out[int]](Out[object]())
assert not holds[Box[object]](Box[int]())

assert holds[1](1)
assert not holds[1](2)
assert holds["a"]("a")
assert holds[Out[1]](Out[1]())
assert holds[Out[int]](Out[1]())
```

## a user-generic union is discriminated by the probe

`A`'s instances carry `__orig_class__`, so each arm is distinguishable at runtime (an invariant
field keeps ty from collapsing the union).

```by
class A[T]:
    def __init__(self, t: T):
        self.v: list[T] = [t]

def f(x: A[int] | A[str]) -> bool:
    return x is A[int]
```

## a value built inside a generic function records its specialization

`A(t)` builds an `A[T]`, and a test of the value needs to know what `T` was, so `f` is given `T` as
a [reified](basedpython_reified_generics.md) type parameter without saying so. `f(1)` solves `T` to
`1`, so the value is an `A[1]` and not an `A[int]`:

```by
class A[T]:
    init(var t: T)

def f[T](t: T) -> object:
    a = A(t)
    return a

assert f(1) is A[1]
assert not f(1) is A[2]
assert not f(1) is A[int]
assert not f(1) is A[str]
assert f(int(1)) is A[int]
```

The value records what the checker solved, which is not always the literal. Nothing can read a
different type back out of a covariant parameter, so it keeps the literal, and still passes for the
wider type. An invariant parameter widens as soon as it is a parameter of the type being returned:

```by
class Fixed[T]:
    init(var t: T)

class Out[out T]:
    init(let t: T)

def fixed[T](t: T) -> Fixed[T]:
    return Fixed(t)

def opaque(value: object) -> object:
    return value

assert opaque(Fixed(1)) is Fixed[int]
assert not opaque(Fixed(1)) is Fixed[1]
assert opaque(fixed(1)) is Fixed[int]
assert not opaque(fixed(1)) is Fixed[1]

assert opaque(Out(1)) is Out[1]
assert opaque(Out(1)) is Out[int]
assert not opaque(Out(1)) is Out[2]
assert not opaque(Out(1)) is Out[str]
```

It carries on through a function that only passes the value along, and through a method:

```by
class B[T]:
    init(var t: T)

def build[T](t: T) -> object:
    return B(t)

def hop[U](u: U) -> object:
    return build(u)

class Maker:
    def make[T](self, t: T) -> object:
        return B(t)

assert hop("x") is B["x"]
assert Maker().make(1) is B[1]
```

An override that forwards nothing is still called correctly through the method that does:

```by
from typing import override

class C[T]:
    init(var t: T)

class Maker:
    def make[T](self, t: T) -> object:
        return C(t)

class Plain(Maker):
    @override
    def make[T](self, t: T) -> object:
        return t

def run(maker: Maker) -> object:
    return maker.make(1)

assert run(Maker()) is C[1]
assert run(Plain()) == 1
```

What a call is solved to depends on what is expected of it as much as on its arguments, and that is
the specialization it is given, so the value is what the program goes on to take it for:

```by
class E[T]:
    init(var t: T)

def build[T](t: T) -> E[T]:
    return E(t)

def takes(e: E[object]) -> bool:
    return e is E[object]

wide: E[object] = build(1)
print(wide.t)
assert takes(build(1))
```

A call the solver has no spelling for still runs. Nothing is known about the argument, so nothing is
recorded and the test answers `False`:

```by
class D[T]:
    init(var t: T)

def build[T](t: T) -> object:
    return D(t)

def dynamic(x) -> object:
    return build(x)

assert not dynamic(1) is D[int]
```

A value that records nothing is not held to any specialization either, so the same goes for an
annotated function that the checker believes it knows the answer for:

```by
class F[T]:
    init(var t: T)

def annotated[T](t: T) -> F[T]:
    return F(t)

unpacked = annotated(*(1,))
assert unpacked.t == 1
assert list(map(annotated, [1]))[0].t == 1
```

## a target the runtime cannot subscript is rejected

The probe has to name the target specialization when the program runs, and some classes are generic
to the type checker but not subscriptable at runtime. `array.array` only grew a `__class_getitem__`
in 3.12, so on 3.11 evaluating `array.array[int]` raises `TypeError`.

```toml
[environment]
python-version = "3.11"
```

```by
import array

def f(x) -> bool:
    return x is array.array[int]  # error: [erased-type-check]
```

## a bare target the runtime cannot subscript is an ordinary instance test

Dropping the type arguments leaves a plain `isinstance`, which needs no subscript.

```toml
[environment]
python-version = "3.11"
```

```by
import array

def f(x) -> bool:
    return x is array.array
```

## a target subscriptable on the target version probes

The same test on 3.12, where `array.array` does support subscription, is a legitimate probe.

```toml
[environment]
python-version = "3.12"
```

```by
import array

def f(x) -> bool:
    return x is array.array[int]
```

## a user-defined generic target is valid

`A`'s instances carry `__orig_class__` (stamped by `A[int](…)`), so the runtime probe is a
legitimate check — no diagnostic.

```by
class A[T]:
    def __init__(self, t: T): ...

def f(x) -> bool:
    return x is A[int]

def g(x: object) -> bool:
    return x is A[int]
```

## a method-bearing protocol target is checked structurally

A protocol's instances record their own concrete class in `__orig_class__`, never the protocol, so a
probe could never match. But basedpython reifies method annotations too, so a *method* member is
checked against the value method's reified parameters (contravariant) and return (covariant) — no
error, and the test is a plain `bool`.

```by
from typing import Protocol

class P[T](Protocol):
    def get(self) -> T: ...

def f(x: object) -> bool:
    reveal_type(x is P[int])  # revealed: bool
    return x is P[int]
```

## a data-member protocol target is checked structurally

A protocol whose members are all data members *can* be checked: basedpython reifies class attribute
annotations, so the value's class is inspected member by member at runtime — each reified annotation
against the member's specialized type. No error, and the test is a plain `bool`.

```by
from typing import Protocol

class HasA[T](Protocol):
    a: T

def f(x: object) -> bool:
    reveal_type(x is HasA[int])  # revealed: bool
    return x is HasA[bool]
```

A value whose class has the members is checked all the same: its type is what the checker claims of
it, and the test is what asks the value.

```by
from typing import Protocol

class HasA[T](Protocol):
    a: T

class C:
    a: bool

def f(c: C) -> bool:
    reveal_type(c is HasA[bool])  # revealed: bool
    return c is HasA[bool]
```

## a literal type argument is checked

`A[True]` specializes the member to `Literal[True]`. A literal has no bare runtime spelling, but the
structural check rebuilds it, so the test is valid — not an `erased-type-check`.

```by
from typing import Protocol

class A[in out T](Protocol):
    def f(self, other: T): ...

def f(x: object) -> bool:
    reveal_type(x is A[True])  # revealed: bool
    return x is A[True]
```

The check stays exact where the member is invariant, and follows literal subtyping where it isn't.
These assertions run for real:

```by
from typing import Literal, Protocol

class D[in out T](Protocol):
    a: T

class BoolAttr:
    a: bool

class TrueAttr:
    a: Literal[True]

def is_true(x: object) -> bool:
    return x is D[True]

# an invariant member is exact: `bool` is not `Literal[True]`
assert not is_true(BoolAttr())
assert is_true(TrueAttr())
```

A method parameter is contravariant, so a wider annotation accepts the literal the protocol asks
for:

```by
from typing import Protocol

class A[in out T](Protocol):
    def f(self, other: T): ...

class C:
    def f(self, other: bool):
        pass

def is_int(x: object) -> bool:
    return x is A[int]

def is_true(x: object) -> bool:
    return x is A[True]

assert not is_int(C())  # `bool` does not accept `int`
assert is_true(C())  # `bool` does accept `Literal[True]`
```

## a range type argument is checked

A range has a runtime object of its own, which a reified annotation evaluates to, so a member
specialized to a range is checked as a literal one is, against the range's ends, and the test is not
an `erased-type-check`:

```by
from typing import Protocol
from _basedpython_extensions import LiteralRange

class Getter[T](Protocol):
    def get(self) -> T: ...

class Holder[in out T](Protocol):
    a: T

def f(x: object):
    reveal_type(x is Getter[LiteralRange[0, 3]])  # revealed: bool
    reveal_type(x is Holder[LiteralRange[0, 3]])  # revealed: bool
```

## a protocol mixing data and method members is checked

A protocol with both data and method members is checked member by member — each contributes its own
structural check.

```by
from typing import Protocol

class Mixed[T](Protocol):
    a: T
    def get(self) -> T: ...

def f(x: object) -> bool:
    reveal_type(x is Mixed[int])  # revealed: bool
    return x is Mixed[int]
```

Only a member whose specialized type has no runtime spelling makes the whole protocol uncheckable: a
callable attribute erases to nothing a reified annotation could pin down, so the test stays an
error.

```by
from typing import Protocol
from collections.abc import Callable

class WithCallable[T](Protocol):
    a: T
    cb: Callable[[T], T]

def f(x: object) -> bool:
    return x is WithCallable[int]  # error: [erased-type-check]
```

## a data-member protocol arm of a union is checked structurally

A data-member protocol is a legitimate arm of a union target — it contributes its structural check,
not an error.

```by
from typing import Protocol

class HasA[T](Protocol):
    a: T

def f(a: object) -> bool:
    return a is HasA[int] | int
```

## a tuple target compares each element cell

`x: tuple[T, U]` carries both parameters in reified cells, so the test unifies position by position
against the tuple target.

```by
def f[T, U](x: tuple[T, U]) -> bool:
    return x is tuple[int, str]
```

## a nested generic value unifies structurally

`x: A[list[T]]` reaches `T` through two levels; the test descends the target structure to the cell.

```by
class A[T]:
    def __init__(self): ...

def f[T](x: A[list[T]]) -> bool:
    return x is A[list[int]]
```

## a multi-parameter target probes each argument

`Pair`'s two invariant parameters each get matched by the probe.

```by
class Pair[K, V]:
    def __init__(self, k: K, v: V):
        self.k: K = k
        self.v: V = v

def f(x: object) -> bool:
    return x is Pair[int, str]
```

## a bivariant parameter matches any specialization

A type parameter never used in the class body is bivariant, so every specialization is mutually
assignable and the probe matches either way.

```by
class Box[T]:
    def __init__(self): ...

def f(x: object) -> bool:
    return x is Box[int]
```

## a declared-contravariant target follows its variance

With `in T`, `Sink[int]` is a `Sink[bool]` (because `bool <: int`), so a `Sink[int]` passes the
test.

```by
class Sink[in T]:
    def __init__(self): ...
    def put(self, x: T) -> None: ...

def f(s: Sink[int]) -> bool:
    return s is Sink[bool]

def g(s: Sink[bool]) -> bool:
    return s is Sink[int]
```

## an alias name targets its specialization

A name bound to a specialization (`X = A[int]`) is that specialization, so `y is X` resolves exactly
as `y is A[int]` — a probe of a user generic here, no diagnostic.

```by
class A[T]:
    def __init__(self, t: T):
        self.v: list[T] = [t]

X = A[int]

def f(y: object) -> bool:
    return y is X
```

## a PEP 695 type alias targets its value

`type X = A[int]` resolves to `A[int]` the same way; the runtime probe unwraps the alias.

```by
class A[T]:
    def __init__(self, t: T):
        self.v: list[T] = [t]

type X = A[int]

def f(y: object) -> bool:
    return y is X
```

## a reified class answers the probe from its specialization

A [reified class](basedpython_reified_class_generics.md) specializes to a subclass rather than to a
`typing` alias, and the probe reads that specialization the same way it reads the alias one — down
the base chain too, so a subclass answers for what its base was given:

```by
class A[T]:
    def kind(self) -> object:
        return T

class B[U](A[U]):
    pass

def is_a_int(x: object) -> bool:
    return x is A[int]

assert is_a_int(A[int]())
assert not is_a_int(A[str]())
assert is_a_int(B[int]())
assert not is_a_int(B[str]())
```

## a bare class name is an ordinary instance test

A name that is not a specialization keeps plain `isinstance` semantics — never an erased-target
error.

```by
def f(y: object) -> bool:
    return y is int
```

## a bare target asks only about the class

Whatever the class's type parameters are, a generic on its own holds every instance of the class, so
nothing about the arguments is asked and there is nothing a value could fail to record:

```by
from collections.abc import Callable, Collection, Iterable, Iterator, Mapping, Sequence

class Bounded[out T: int]
class Contravariant[in T]
class Mixed[K, out V]
class Pack[*Ts]
class Parameters[P: (...)]

type Alias = tuple

def f(x: object):
    x is tuple  # ok
    x is Alias  # ok
    x is frozenset  # ok
    x is Sequence  # ok
    x is Mapping  # ok
    x is Iterable  # ok
    x is Iterator  # ok
    x is Collection  # ok
    x is Bounded  # ok
    x is Contravariant  # ok
    x is Mixed  # ok
    x is Pack  # ok
    x is Parameters  # ok

def g(x: object):
    x is tuple | None  # ok
    x is frozenset | None  # ok
    x is Iterable | None  # ok
    x is Mixed | None  # ok
    x is Callable | None  # ok
```

A cast to one drops nothing, since no argument was written:

```by
def k(x: object):
    x cast? tuple  # ok
    x cast? frozenset | None  # ok
    x cast? frozenset[int]  # error: [erased-cast-argument]
```

Python refuses an `isinstance` against a protocol that is not `@runtime_checkable`, so a bare one is
tested by its members, and rejected where they have nothing to test:

```by
from typing import Protocol

class Data[T](Protocol):
    a: T

def p(x: object):
    x is Data  # ok
    x is Data | None  # ok
```

So is a specialization that every instance of the class has:

```by
def h(x: object):
    x is frozenset[*]  # ok
    x is (*: object)  # ok
    x is list[*]  # ok
    x is frozenset[int]  # error: [erased-type-check]
```

## a test that can never hold is reported

Where the value's type rules the specialization out, the test is a constant, and
`non-overlapping-type-test` reports it. A use-site variance projection that makes the test possible
keeps it quiet.

```by
class A[in out T]:
    def __init__(self): ...

def never(a: A[bool]) -> bool:
    # error: [non-overlapping-type-test] "`A[bool]` and `A[int]` are non-overlapping types, so this test is always `False`"
    return a is A[int]

def projected(a: A[bool]) -> bool:
    return a is A[out int]
```

## a union target is left alone

Any arm matching makes the whole test hold, so one arm ruled out proves nothing.

```by
class A[in out T]:
    def __init__(self): ...

def f(a: A[bool]) -> bool:
    return a is A[int] | A[bool]
```

## a union target tests each arm

`a is T1 | T2` matches when `a` matches any arm, so it lowers to the disjunction of the per-arm
tests — each arm resolved by its own kind (a bare class by `isinstance`, a specialization by a
probe). It never builds a runtime `isinstance(a, T1 | T2)`, which would fail on a parameterized arm.

```by
class A[T]:
    def __init__(self, t: T):
        self.v: list[T] = [t]

def f(a: object) -> bool:
    return a is A[int] | str

def g(a: object) -> bool:
    return a is int | str | bytes
```

## a `None` arm is an identity check

`X | None` — an optional — tests the `None` arm by identity, not `isinstance(_, None)` (`None` is a
value, not a class).

```by
def f(a: object) -> bool:
    return a is int | None
```

## a builtin arm of a union is rejected

An arm that is a builtin collection's specialization is rejected, as it is on its own: the other
arms holding doesn't make its answer right.

```by
def f(a: object) -> bool:
    # error: [erased-type-check] "`is list[int] | int` cannot be checked at runtime: a builtin collection's instances don't record their type arguments"
    return a is list[int] | int
```

## an uncheckable protocol arm of a union is still rejected

A protocol arm with no runtime residue — a member whose specialized type has no runtime spelling —
remains an error inside a disjunction; it may not silently fold to `False`.

```by
from typing import Protocol
from collections.abc import Callable

class P[T](Protocol):
    cb: Callable[[T], T]

def f(a: object) -> bool:
    return a is P[int] | int  # error: [erased-type-check]
```

A *checkable* protocol arm, by contrast, contributes its structural check rather than an error.

```by
from typing import Protocol

class Q[T](Protocol):
    def get(self) -> T: ...

def f(a: object) -> bool:
    return a is Q[int] | int
```

## positive narrowing

The positive branch narrows to the tested specialization. The negative branch does not narrow: an
unreified value answers `False` even when its static type matches, so the test does not prove the
negation.

```by
class A[T]:
    def __init__(self, t: T):
        self.v: list[T] = [t]

def f(x: A[int] | A[str]):
    if x is A[int]:
        reveal_type(x)  # revealed: A[int]
    else:
        reveal_type(x)  # revealed: A[int] | A[str]
```

## `===` keeps identity semantics

```by
xs = [1]

b = xs === list[int]
```

## an erased union answers from the call site

A union of specializations of one erased origin (`list[int] | list[str]`) cannot be told apart by
looking at a value — both arms are the same C-level `list`, which rejects the `__orig_class__`
stamp. The specialization is a static fact about the *binding*, known wherever the argument was
written, so it travels with the call instead: the parameter is given a reified type parameter and
the test compares that cell.

The cell is a python 3.12 type parameter:

```toml
[environment]
python-version = "3.12"
```

This is invisible in the checker — the parameter keeps the union it was declared with:

```by
def f(data: list[int] | list[str]) -> str:
    reveal_type(data)  # revealed: list[int] | list[str]
    if data is list[int]:
        return "ints"
    return "strs"

# an *empty* list, so no element could ever have witnessed this
print(f(list[int]()))  # ints
print(f(list[str]()))  # strs
```

## an erased union is rejected before python 3.12

Older python has no type parameter cell for the call to fill, so the test is a test of a `list`
alone, and is rejected:

```toml
[environment]
python-version = "3.11"
```

```by
def f(data: list[int] | list[str]) -> str:
    # error: [erased-type-check]
    if data is list[int]:
        return "ints"
    return "strs"
```

## an erased union survives a forwarding hop

An intermediate function that only passes the value along is reified from its own signature, so the
specialization is not lost at the boundary:

```toml
[environment]
python-version = "3.12"
```

```by
def inner(data: list[int] | list[str]) -> str:
    if data is list[int]:
        return "ints"
    return "strs"

def outer(data: list[int] | list[str]) -> str:
    return inner(data)

print(outer(list[int]()))  # ints
print(outer(list[str]()))  # strs
```

## an erased union of a method answers from the call site

A method's call carries the specialization as a function's does:

```toml
[environment]
python-version = "3.12"
```

```by
class Reader:
    def read(self, data: list[int] | list[str]) -> str:
        if data is list[int]:
            return "ints"
        return "strs"

    static def made(data: list[int] | list[str]) -> str:
        if data is list[int]:
            return "ints"
        return "strs"

assert Reader().read([1]) == "ints"
assert Reader().read(["a"]) == "strs"
assert Reader.made([1]) == "ints"
assert Reader.made(["a"]) == "strs"
```

## an erased union no call can answer for

Python makes the call of an operator's method or a constructor itself, and a `classmethod` or a
`property` hides the function it calls. None of them can be told which arm it was given, so the test
is a test of a `list` alone, and is rejected:

```toml
[environment]
python-version = "3.12"
```

```by
class Reader:
    init(data: list[int] | list[str]):
        # error: [erased-type-check]
        self.ints = data is list[int]

    def __add__(self, data: list[int] | list[str]) -> bool:
        # error: [erased-type-check]
        return data is list[int]

    class def read(cls, data: list[int] | list[str]) -> bool:
        # error: [erased-type-check]
        return data is list[int]

    @property
    def source(self) -> object:
        return None

    @source.setter
    def source(self, data: list[int] | list[str]):
        # error: [erased-type-check]
        print(data is list[int])
```

The implementation of an overloaded function is called through its overloads, which don't say which
arm either:

```by
from typing import overload

@overload
def kind(data: list[int]) -> int: ...
@overload
def kind(data: list[str]) -> str: ...
def kind(data: list[int] | list[str]) -> int | str:
    # error: [erased-type-check]
    if data is list[int]:
        return 1
    return "a"
```

## an erased union is answered where the parameter's binding is read

The cell describes the argument the call passed, so a test reads it wherever the parameter still
holds that argument, a comprehension or a nested function included:

```toml
[environment]
python-version = "3.12"
```

```by
def listed(data: list[int] | list[str]) -> list[bool]:
    return [data is list[int] for _ in range(1)]

def nested(data: list[int] | list[str]) -> bool:
    def inner() -> bool:
        return data is list[int]
    return inner()

print(listed([1]))  # [True]
print(nested(["a"]))  # False
```

Once the function puts another value in the parameter, the cell says nothing about it, and the test
is a test of a `list` alone:

```by
def rebound(data: list[int] | list[str], other: list[int] | list[str]) -> bool:
    data = other
    # error: [erased-type-check]
    return data is list[int]
```

The class is asked as the target writes it, so a parameter that hides the builtin's name leaves the
test intact:

```by
import builtins

def hidden(data: builtins.list[int] | builtins.list[str], list: int) -> bool:
    return data is builtins.list[int]

print(hidden([1], 2))  # True
```

## the target is a type expression

The right-hand side of a type test is a type expression, so it names its target the way an
annotation does — and an unusable target is reported the same way too.

```by
import os

def fn() -> None: ...

def f(v: object) -> None:
    # error: [invalid-type-form] "Module `os` is not valid in a type expression"
    print(v is os)
    # error: [invalid-type-form] "Function `fn` is not valid in a type expression"
    print(v is fn)
```

A bare generic class is complete without arguments: the test asks whether the value is one, and the
arguments are what the runtime cannot see either way.

```by
def f(v: object) -> None:
    print(v is list)
    print(v is dict)
```

A tuple names the tuple *type*, not the "any of these" that `isinstance` spells with one. Write a
union for that.

```by
def is_pair(v: object) -> bool:
    return v is (int, str)

def is_either(v: object) -> bool:
    return v is int | str

assert not is_pair(1)
assert is_pair((1, "a"))
assert is_either(1)
```

## a target with no runtime form is rejected

A test must *earn* its `True` — it narrows — so a target the runtime can only partly check is
rejected rather than approximated. `Any` admits every value, and a test that can only answer `True`
narrows nothing.

```by
from typing import Any

def f(v: object) -> None:
    # error: [erased-type-check] "`is Any` cannot be checked at runtime: `Any` admits every value, so there is nothing for the test to look for"
    print(v is Any)
```

A callable type's parameter and return types are not recorded on the value, so a runtime check would
assume the signature rather than test it. A bare `Callable` asks only what the runtime does record,
and is the test `callable()` performs.

```by
from typing import Callable

def f(v: object) -> None:
    # error: [erased-type-check] "`is Callable[[], int]` cannot be checked at runtime: a callable's parameter and return types are not recorded on the value"
    print(v is Callable[[], int])
    print(v is Callable)
```

A `float` or `complex` literal names a type equality cannot decide — `0.0 == -0.0` and `nan != nan`
— and `LiteralString` is a property of how a value was written rather than of the value.

```by
from typing import LiteralString

def f(v: object) -> None:
    # error: [erased-type-check] "`is 1.5` cannot be checked at runtime: equality does not decide membership of `1.5`"
    print(v is 1.5)
    # error: [erased-type-check] "`is LiteralString` cannot be checked at runtime: equality does not decide membership of `LiteralString`"
    print(v is LiteralString)
```

An intersection has no single runtime form, and `issubclass` cannot be asked what a `type[Any]` is
parameterized by.

```by
from typing import Any

class A: ...

class B: ...

def f(v: object) -> None:
    # error: [erased-type-check] "`is A & B` cannot be checked at runtime: an intersection has no single runtime form"
    print(v is A & B)
    # error: [erased-type-check] "`is type[Any]` cannot be checked at runtime: `issubclass` cannot take what `type[Any]` is parameterized by"
    print(v is type[Any])
```

A `TypedDict`'s instances are plain dicts, so the test could only ask whether the value is a `dict`
and assume every key.

```by
from typing import TypedDict

class Movie(TypedDict):
    title: str

def f(v: dict[str, str]) -> None:
    # error: [erased-type-check] "`is Movie` cannot be checked at runtime: a `TypedDict`'s instances are plain dicts"
    print(v is Movie)
```

A protocol whose members all have a runtime spelling is checked against the value's own reified
annotations, member by member — `isinstance` could not, since a conforming class need not be a
subclass. One with a member the emitted python cannot name leaves nothing to check against.

```by
from typing import Callable, Protocol

class Handler(Protocol):
    on_event: Callable[[], int]

def f(v: object) -> None:
    # error: [erased-type-check] "`is Handler` cannot be checked at runtime: `Handler` has a member with no runtime spelling"
    print(v is Handler)
```

## a `@runtime_checkable` protocol target is an ordinary instance test

Decorating the protocol is the author's own statement that `isinstance` may take it, so the test is
the check python itself performs — that the members are present.

```by
from typing import Protocol, runtime_checkable

@runtime_checkable  # error: [runtime-checkable]
class HasName(Protocol):
    name: str

def f(v: object) -> None:
    print(v is HasName)
```

## a literal target tests the value, not its class

A literal names the type holding exactly the values equal to it, so the runtime check is that
equality — with the class pinned, because python's `1 == True` would otherwise let a `bool` satisfy
`Literal[1]`.

```by
from typing import Literal

def f(v: object) -> None:
    print(v is Literal[1])
    print(v is Literal["a", "b"])
```

An alias to a union of literals is the same test, arm by arm — the source spells the union with one
word, and `isinstance` could take neither that word nor the literals it stands for.

```by
from typing import Literal

type Small = Literal[1, 2]

def f(v: object) -> None:
    print(v is Small)
```

## a `type[C]` target tests the class

`type[C]` is one of the few parameterized types the runtime can check in full: the value must be a
class, and a subclass of `C`.

```by
class A: ...

def f(v: object) -> None:
    print(v is type[A])
```

## a template literal type tests the string

A template literal type is the set of strings its pattern produces, and a value is one of them or it
is not — so a test against it is decided by the pattern.

```by
def f(s: str) -> None:
    print(s is f"item-{int}")

# error: [redundant-type-test] "`"item-12"` is a subtype of `f"item-{int}"`, so this test is always `True`"
reveal_type("item-12" is f"item-{int}")  # revealed: True
# error: [non-overlapping-type-test] "`"item-ab"` and `f"item-{int}"` are non-overlapping types, so this test is always `False`"
reveal_type("item-ab" is f"item-{int}")  # revealed: False
```

## a union target the source spells with one word

A PEP 695 alias names a whole union with a single identifier, which `isinstance` cannot take — the
test is the disjunction of the arms all the same.

```by
type Key = int | str

def f(v: object) -> None:
    print(v is Key)
```

## a test the runtime answers has the answer an assignment has

what a test through a cell says of two specializations is what assigning one to the other says. each
pair here is checked both ways, so that a block that checks clean is also the runtime agreeing

### a class of a stub has the bases its stub gives it

```by
from collections.abc import Iterable, Mapping, Sequence
from typing import Hashable, NamedTuple, Sized, TypedDict
import numbers

class Out[out T]: pass

def chk[T](x: object) -> bool:
    return x is T

a: Out[Sequence[str]] = Out[str]()  # no diagnostic
assert chk[Out[Sequence[str]]](Out[str]())
b: Out[Iterable[object]] = Out[dict[str, int]]()  # no diagnostic
assert chk[Out[Iterable[object]]](Out[dict[str, int]]())
c: Out[Sequence[int | str]] = Out[(int, str)]()  # no diagnostic
assert chk[Out[Sequence[int | str]]](Out[(int, str)]())

class TD(TypedDict):
    a: int
class NT(NamedTuple):
    a: int

d: Out[Mapping[str, object]] = Out[TD]()  # no diagnostic
assert chk[Out[Mapping[str, object]]](Out[TD]())
e: Out[Sequence[int]] = Out[NT]()  # no diagnostic
assert chk[Out[Sequence[int]]](Out[NT]())
```

a registration with an abc is something only the runtime says, and a protocol has only what it
declares

```by
from typing import Hashable, Sized
import numbers

class Out[out T]: pass

def chk[T](x: object) -> bool:
    return x is T

# error: [invalid-assignment]
a: Out[numbers.Number] = Out[int]()
# error: [invalid-assignment]
b: Out[Hashable] = Out[Sized]()
```

```by
from typing import Hashable, Sized
import numbers

class Out[out T]: pass

def chk[T](x: object) -> bool:
    return x is T

assert not chk[Out[numbers.Number]](Out[int]())
assert not chk[Out[Hashable]](Out[Sized]())
```

### a class is called as its constructor says

```by
class Out[out T]: pass

def chk[T](x: object) -> bool:
    return x is T

a: Out[() -> int] = Out[type[int]]()  # no diagnostic
assert chk[Out[() -> int]](Out[type[int]]())
b: Out[(bool) -> object] = Out[type[int]]()  # no diagnostic
assert chk[Out[(bool) -> object]](Out[type[int]]())
assert not chk[Out[(object) -> int]](Out[type[int]]())
```

### an intersection is what all of its members are

```by
class A: pass
class C: pass
class D(A, C): pass
class Out[out T]: pass

def chk[T](x: object) -> bool:
    return x is T

a: Out[A & C] = Out[D]()  # no diagnostic
assert chk[Out[A & C]](Out[D]())
b: Out[A] = Out[A & C]()  # no diagnostic
assert chk[Out[A]](Out[A & C]())
```

### `type[A]` through a cell

```by
class A: pass
class B(A): pass

def in_place(x: object) -> bool:
    return x is type[A]

def cell[T](x: object) -> bool:
    return x is T

assert in_place(B) and cell[type[A]](B)
assert not in_place(int) and not cell[type[A]](int)
assert not in_place(A()) and not cell[type[A]](A())
```

### a parameter nothing mentions

it is bivariant, so each specialization is assignable to the other, and a test agrees

```toml
[analysis]
bivariant-unused-type-parameters = true
```

```by
class P[T]: pass

def chk[T](x: object) -> bool:
    return x is T

a: P[object] = P[bool]()  # ok
b: P[bool] = P[object]()  # ok
assert chk[P[object]](P[bool]())
assert chk[P[bool]](P[object]())
```

### a parameter only a constructor mentions

it is covariant, and a test agrees

```by
class P[T]:
    def __init__(self, *values: T): ...

def chk[T](x: object) -> bool:
    return x is T

a: P[object] = P[bool]()  # ok
assert chk[P[object]](P[bool]())
assert not chk[P[bool]](P[object]())
```

```by
class P[T]:
    def __init__(self, *values: T): ...

def a(x: P[object]) -> P[bool]:
    return x  # error: [invalid-explicit-return]
```

### a pack, `LiteralString` and `Self`

```by
from typing import LiteralString, Self

class V[*Ts]:
    def values(self) -> tuple[*Ts]:
        raise NotImplementedError
class Out[out T]: pass

def chk[T](x: object) -> bool:
    return x is T

assert chk[V[()]](V[()]())
assert chk[V[*=int]](V[int, int]())
assert not chk[V[*=int]](V[int, str]())
assert chk[Out[str]](Out[LiteralString]())
assert chk[Out[LiteralString]](Out["a"]())

class K:
    def m(self) -> bool:
        return chk[Out[K]](Out[Self]())

assert K().m()
```

### a forward reference relates as the class it names

```by
class Out[out T]: pass

def chk[T](x: object) -> bool:
    return x is T

class Other: pass
x = Out[Later]()
class S(Out[Later]): pass
class Later(Other): pass

assert chk[Out[Later]](x)
assert chk[Out[Other]](x)
assert chk[Out[Later]](S())
```

### a type argument substituted through a base

```by
class Out[out T]: pass

class Box[T]:
    value: T

def chk[T](x: object) -> bool:
    return x is T

class A[T]:
    def t(self) -> object:
        return T
    def holds(self, x: object) -> bool:
        return chk[T](x)

class C[U](A[Box[U]]): pass
class D(C[str]): pass
class G[U](A[Out[U]]): pass
class Same[T](A[Box[T]]):
    def own(self) -> object:
        return T

assert C[int]().t() == Box[int]
assert D().t() == Box[str]
assert G[bool]().holds(Out[bool]())
assert Same[int]().t() == Box[int]
assert Same[int]().own() == int
```

### what a type isn't

nothing at runtime can say what a type isn't, in the target or anywhere in its arguments

```by
from ty_extensions import Not

class A: pass
class Out[out T]: pass

def f(x: object) -> bool:
    # error: [erased-type-check]
    return x is Out[Not[A]]

def chk[T](x: object) -> bool:
    return x is T

chk[Out[Not[A]]](Out[Not[A]]())  # error: [erased-type-check]
```

### what is left when a test fails

a value that records no arguments isn't one of `Box[int]` as far as a test can tell, so failing the
test doesn't rule it out, in the cell as in place

```by
class Box[T]: pass

def in_place(x: Box[int] | str) -> None:
    if x is Box[int]:
        reveal_type(x)  # revealed: Box[int]
    else:
        reveal_type(x)  # revealed: Box[int] | str

def through_a_cell[T](x: T | str) -> None:
    if x is T:
        reveal_type(x)  # revealed: T
    else:
        reveal_type(x)  # revealed: T | str
```
