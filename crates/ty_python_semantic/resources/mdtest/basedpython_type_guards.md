# basedpython: narrowing return annotations

A function's return annotation can name the place a call narrows. `-> x is T` is PEP 742 narrowing,
applied where the call evaluates truthy; `-> asserts x` narrows once the call returns, for the rest
of the flow.

the examples narrow an optional value by testing its truthiness on purpose, so the lint that flags
such a test is off

```toml
[rules]
truthiness-test-of-none-union = "ignore"
```

## the annotation names which parameter is narrowed

`TypeIs` narrows a function's first parameter. Naming the parameter picks any of them.

```by
def is_str(first: object, second: object) -> second is str:
    return isinstance(second, str)

def f(a: object, b: object):
    if is_str(a, b):
        reveal_type(b)  # revealed: str
        reveal_type(a)  # revealed: object
```

## the named parameter is found through a keyword argument

```by
def is_str(first: object, second: object) -> second is str:
    return isinstance(second, str)

def f(a: object, b: object):
    if is_str(second=b, first=a):
        reveal_type(b)  # revealed: str
```

## a name that is not a parameter is a place

`def f() -> a is int` narrows `a` itself, so a predicate needs no argument to narrow.

```by
def src() -> int | None:
    return 1

a = src()

def f() -> a is int:
    return a is not None

def m():
    if f():
        reveal_type(a)  # revealed: int
    else:
        reveal_type(a)  # revealed: None
    reveal_type(a)  # revealed: int | None
```

## the place is resolved where the call is written

A local of that name is what narrows.

```by
def src() -> int | None:
    return 1

a = src()

def f() -> a is int:
    return a is not None

def m():
    a = src()
    if f():
        reveal_type(a)  # revealed: int
```

## a guard from another file names a place in that module

A same-named place here is a different symbol, so it narrows nothing.

`guard.by`:

```by
def src() -> int | None:
    return 1

a = src()

def f() -> a is int:
    return a is not None
```

`main.by`:

```by
from guard import f, src

a = src()

def m():
    if f():
        reveal_type(a)  # revealed: int | None
```

## a predicate on a place has no parameter to check

`TypeIs` must narrow a parameter, and the narrowed type must be assignable to it. Neither applies to
a place, whose type is whatever the calling scope has.

```by
a: str = "s"

def f() -> a is int:
    return True
```

## what a predicate returns can be tested against one

A predicate written as a type is a type, so a test against one tests the value for that type, and
the predicate inside it tests nothing: what a predicate returns is a `bool`, so the test asks for
one.

```by
def is_int(x: object) -> x is int:
    return isinstance(x, int)

def is_result(v: object) -> bool:
    return v is (x is int)

def is_optional_result(v: object) -> bool:
    return v is ((x is int) | None)

assert is_result(is_int(1))
assert is_result(False)
assert not is_result(1)
assert is_optional_result(None)
```

A value of the predicate's type always is one, which the test reports as it reports any test that
always holds:

```by
def is_int(x: object) -> x is int:
    return isinstance(x, int)

# error: [redundant-type-test] "`TypeIs[int]` is a subtype of `TypeIs[int]`, so this test is always `True`"
reveal_type(is_int(1) is (x is int))  # revealed: True
```

## a predicate in another type

```by
class Holder:
    nested: (int, (x is int)) | None = None
    named: (n: (x is int), m: int) | None = None
    keyed: {"k": (x is int)} | None = None

Predicates = list[(x is int)]
assert Holder().nested is None
```

A predicate tests nothing however deep it is, and the type it names is a type too.

```by
type Named = (n: (int, (z is None)), m: int)
type Keyed = {"k": list[(str, (z is (int, "a")))]}
type Shaped = protocol(a: (int, (z is "a"))?)
type Passed = ((int, (z is int)), list[(z is list[1])]) -> ((z is (int, str)) | None)

Deep = list[(int, (int, (z is list["a"])))]

def deepest(value: (n: (int, (z is bool)), m: int)?) -> None:
    assert value is None

deepest(None)
```

## a predicate is a test in the operand of a `typeof`

```by
def f(a: object):
    tested: typeof (a is int) = True
    reveal_type(tested)  # revealed: True
    return tested

assert f(1)
```

## `else` says what a false result means

`x is T` narrows to `T` where the call is true and away from `T` where it is false. When the two
outcomes say different things, `else` writes what a false one means: here a true result means `x` is
an `int` or a `str`, and a false one only that it is not an `int`.

```by
def check(x: int | str | bytes) -> x is int | str else x is not int:
    return isinstance(x, int) or (isinstance(x, str) and len(x) > 0)

def f(x: int | str | bytes):
    if check(x):
        reveal_type(x)  # revealed: int | str
    else:
        reveal_type(x)  # revealed: str | bytes

reveal_type(check)  # revealed: def check(x: int | str | bytes) -> x is int | str else x is not int
```

## `else False` says a false result means nothing

`TypeGuard` narrows only where the call is true. `else False` writes that for any parameter: a false
result is only `False`, and says nothing about `x`.

```by
def maybe(x: int | str) -> x is int else False:
    return isinstance(x, int) and x > 0

def f(x: int | str):
    if maybe(x):
        reveal_type(x)  # revealed: int
    else:
        reveal_type(x)  # revealed: int | str
```

## the `else` side names the same place

```by
# error: [invalid-type-form] "A narrowing predicate with `else` narrows one place: `place is T else place is not U`, or `place is T else False`"
def f(x: object, y: object) -> x is int else y is not str:
    return True

# error: [invalid-type-form]
def g(x: object) -> x is int else x is str:
    return True

# error: [invalid-type-form]
def h(x: object) -> x is int else ...:
    return True
```

## the `else` side rules out only what the predicate narrows to

A call is true only where the place is what the predicate narrows to, and false only where it is not
what the `else` side rules out. A value that is both could make the call neither, so what the `else`
side rules out has to be among what the predicate narrows to. A guard that breaks this is reported,
and narrows nothing:

```by
# error: [invalid-type-form] "The `else` side rules out `str`, which the predicate does not narrow to"
def odd(x: int | str) -> x is int else x is not str:
    return isinstance(x, int)

def f(x: str):
    if odd(x):
        reveal_type(x)  # revealed: str
    else:
        reveal_type(x)  # revealed: str
```

A type parameter bounded by the one the predicate narrows to is among it:

```by
class Exits[M: BaseException, S: M]:
    def check(self, value: object) -> value is M else value is not S:  # no diagnostic
        return isinstance(value, BaseException)
```

## a generic `else` predicate narrows by what the call solved

```by
from typing import TypeVar

def same[T](x: object, t: type[T]) -> x is T else False:
    return isinstance(x, t)

L = TypeVar("L")

def legacy_same(x: object, t: type[L]) -> x is L else False:
    return isinstance(x, t)

def f(v: int | str):
    if same(v, int):
        reveal_type(v)  # revealed: int
    if legacy_same(v, str):
        reveal_type(v)  # revealed: str
```

## a type parameter named only by an `else` predicate is the function's

```by
from typing import TypeVar

T = TypeVar("T")

def only_here(x: object) -> x is object else x is not T:
    return True

reveal_type(only_here)  # revealed: def only_here[T](x: object) -> x is object else x is not T
```

## a method's `else` predicate decides its class's variance

A caller relying on a true result relies on the place being within what the predicate narrows to, so
a narrower type promises more there: the class is covariant in it. A caller relying on a false
result relies on the place being outside what the `else` side rules out, so a wider type promises
more there: the class is contravariant in it.

```by
class Narrows[M]:
    def check(self, value: object) -> value is M else False:
        return False

class RulesOut[S]:
    def check(self, value: object) -> value is object else value is not S:
        return True

def f(narrows: Narrows[KeyError], rules_out: RulesOut[LookupError]):
    a: Narrows[LookupError] = narrows  # no diagnostic
    b: RulesOut[KeyError] = rules_out  # no diagnostic
```

A type parameter on both sides is invariant, as it is in `-> value is S`:

```by
class Both[S]:
    def check(self, value: object) -> value is S else value is not S:
        return False

def g(both: Both[KeyError]):
    c: Both[LookupError] = both  # error: [invalid-assignment]
```

## a protocol's `else` predicate is matched outcome by outcome

A method satisfies a protocol's `else` predicate when it narrows a true result at least as far, and
rules out at least as much on a false one. `-> value is T` narrows to `T` and rules out `T`:

```by
from typing import Protocol

class Swallows(Protocol):
    def check(self, value: object) -> value is LookupError else value is not LookupError: ...

class Exactly:
    def check(self, value: object) -> value is LookupError:
        return isinstance(value, LookupError)

class RulesOutLess:
    def check(self, value: object) -> value is KeyError else value is not KeyError:
        return isinstance(value, KeyError)

class NarrowsLess:
    def check(self, value: object) -> value is Exception else value is not Exception:
        return isinstance(value, Exception)

class NarrowsNothing:
    def check(self, value: object) -> bool:
        return True

a: Swallows = Exactly()  # no diagnostic
b: Swallows = RulesOutLess()  # error: [invalid-assignment]
c: Swallows = NarrowsLess()  # error: [invalid-assignment]
d: Swallows = NarrowsNothing()  # error: [invalid-assignment]
```

## `asserts` narrows once the call returns

```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None):
    reveal_type(a)  # revealed: int | None
    check(a)
    reveal_type(a)  # revealed: int & not AlwaysFalsy
```

## an assertion guard's value is only `None`

It raises when the assertion doesn't hold, which is why using its value gets no narrowing.

```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None):
    # error: [narrowing-guard-as-value] "an assertion guard narrows when it is called as a statement, and its value is only the `None` it returns"
    reveal_type(check(a))  # revealed: None
```

## `asserts not` narrows the other way

```by
def check_empty(x: str | None) -> asserts not x:
    if x:
        raise ValueError

def f(a: str | None):
    check_empty(a)
    reveal_type(a)  # revealed: (str & not AlwaysTruthy) | None
```

## `asserts x is T` narrows to a type

```by
def check(x: int | str | None) -> asserts x is int:
    if x is not int:
        raise ValueError

def f(a: int | str | None):
    check(a)
    reveal_type(a)  # revealed: int
```

## `asserts x is None` narrows to `None`

```by
def check(x: int | None) -> asserts x is None:
    if x is not None:
        raise ValueError

def f(a: int | None):
    check(a)
    reveal_type(a)  # revealed: None
```

## `asserts x is not T` removes a type

```by
def check(x: int | None) -> asserts x is not None:
    if x is None:
        raise ValueError

def f(a: int | None):
    check(a)
    reveal_type(a)  # revealed: int
```

## an asserted type must fit the parameter it narrows

```by
def check(x: int) -> asserts x is str:  # error: [disjoint-type-is-narrowing] "Narrowed type `str` is disjoint from the declared parameter type `int`"
    raise ValueError
```

Removing a type constrains nothing, so `is not` is unrestricted.

```by
def check(x: int) -> asserts x is not str:
    return None
```

## the body has to establish what it asserts

Every call narrows its argument once it returns, so a body that can return without having
established the assertion narrows an argument to something it may not be.

```by
# error: [unestablished-assertion-guard] "`x` is `int | None` where the body ends, but this function asserts it is truthy"
def check(x: int | None) -> asserts x:
    pass
```

Ruling out `None` does not establish truthiness: `0` is still falsy.

```by
# error: [unestablished-assertion-guard] "`x` is `int` where the body ends, but this function asserts it is truthy"
def check(x: int | None) -> asserts x:
    if x is None:
        raise ValueError
```

## each `return` has to establish it too

A `return` is reported where it is.

```by
def check(x: int | None) -> asserts x:
    if x is None:
        # error: [unestablished-assertion-guard] "`x` is `None` where this returns, but this function asserts it is truthy"
        return
    if not x:
        raise ValueError
```

A `return` after the assertion holds is fine, and so is a body that never returns at all.

```by
def check(x: int | None) -> asserts x:
    if x:
        return
    raise ValueError

def never(x: int | None) -> asserts x:
    raise ValueError
```

## a failure the body catches establishes nothing

```by
# error: [unestablished-assertion-guard] "`x` is `int | None` where the body ends, but this function asserts it is truthy"
def check(x: int | None) -> asserts x:
    try:
        assert x
    except AssertionError:
        pass
```

## the declared type is part of what the body establishes

Ruling out `None` leaves only `1`, which is truthy, so the assertion holds — where the same body
under `int | None` would leave `0`.

```by
from typing import Literal

def check(x: Literal[1] | None) -> asserts x:
    if x is None:
        raise ValueError
```

## removing a type has to be established too

```by
# error: [unestablished-assertion-guard] "`x` is `object` where the body ends, but this function asserts it is not `str`"
def require(x: object) -> asserts x is not str:
    pass
```

## a body that rebinds the parameter asserts nothing about the argument

The caller's argument is whatever it was; only the parameter holds what the body assigned.

```by
# error: [unestablished-assertion-guard] "the body puts another value in `x`, so what it establishes is not about the argument this guard narrows"
def check(x: int | None, y: int | None) -> asserts x:
    x = y
    assert x
```

## a member the body assigns is established

Unlike a parameter, a member is read back by the caller after the call, so an assignment is what it
reads.

```by
class Holder:
    data: int | None = None

    def load(self) -> asserts self.data is not None:
        self.data = 1

    # error: [unestablished-assertion-guard] "`self.data` is `int | None` where the body ends, but this function asserts it is not `None`"
    def forget(self) -> asserts self.data is not None:
        pass
```

## an assertion about a place is checked too

```by
def src() -> int | None:
    return 1

a = src()

def check() -> asserts a is not None:
    assert a is not None

# error: [unestablished-assertion-guard] "`a` is `int | None` where the body ends, but this function asserts it is not `None`"
def forget() -> asserts a is not None:
    pass
```

## a `def` that only declares one has no body to establish it

A `...` body says the function is declared elsewhere — in a stub file, as an `@overload`, or as a
member of a `Protocol` — so there is nothing there to establish the assertion. A `pass` body is an
implementation, and an empty one establishes nothing.

```by
from typing import Protocol

class Reader(Protocol):
    def ensure(self, x: int | None) -> asserts x: ...
```

## a `return` a `finally` suite can follow is left alone

A `finally` suite runs before the `return` hands control back, and can swallow the exception that
was on its way out or change what the caller reads. What a caller sees is the state after that
suite, which is not the state at the `return`, so such a body is neither read as establishing the
assertion nor reported for failing to.

```by
def check(x: int | None) -> asserts x:
    try:
        assert x
    finally:
        return
```

## an unannotated parameter is not an established one

`Any` fits every assertion, which is the reason it says nothing about one.

```by
from typing import Any

# error: [unestablished-assertion-guard] "`x` is `Any` where the body ends, but this function asserts it is truthy"
def check(x: Any) -> asserts x:
    pass
```

## ruling out every value of a type establishes the assertion

`bool` is `True` and `False` and nothing else, so ruling both out rules out `bool` itself.

```by
def check(x: object) -> asserts x is not bool:
    if x is True or x is False:
        raise ValueError
```

## a body that binds the place asserts nothing about the caller's

A local of the place's name is a different place from the one a call narrows.

```by
def src() -> int | None:
    return 1

a = src()

# error: [unestablished-assertion-guard] "the body puts another value in `a`, so what it establishes is not about the place this guard narrows"
def check() -> asserts a is not None:
    a = 1
```

Writing to the place itself is another matter: `global` names the place the caller reads.

```by
def src() -> int | None:
    return 1

b = src()

def check() -> asserts b is not None:
    global b
    b = 1
```

## rebinding what a member is read off ends what was established about it

`a.c` is read off `a`, so replacing it leaves what the body established about `a.c.b` describing a
value the caller never sees.

```by
class Inner:
    b: int | None = None

class Outer:
    c: Inner = Inner()

# error: [unestablished-assertion-guard] "`a.c.b` is `int | None` where the body ends, but this function asserts it is not `None`"
def check(a: Outer) -> asserts a.c.b is not None:
    assert a.c.b is not None
    a.c = Inner()
```

## an override has to establish what the method it overrides asserts

A call through the base narrows on the strength of the base's assertion, and what it is called on
may be an instance of the subclass, so the override makes the same assertion — and has to establish
it.

```by
from typing import override

class Base:
    def ensure(self, x: int | None) -> asserts x:
        assert x

class Silent(Base):
    @override
    # error: [unestablished-assertion-guard] "`x` is `int | None` where the body ends, but `Base.ensure`, which this overrides, asserts it is truthy"
    def ensure(self, x: int | None):
        pass

class Loud(Base):
    @override
    def ensure(self, x: int | None):
        assert x

def f(base: Base, loud: Loud, a: int | None, b: int | None):
    base.ensure(a)
    reveal_type(a)  # revealed: int & not AlwaysFalsy
    # the override carries the assertion for its own callers too
    loud.ensure(b)
    reveal_type(b)  # revealed: int & not AlwaysFalsy
```

## an override is free to rename a positional-only parameter

The guard names a parameter of the base by name, and follows it by position into the override, which
is what lets a positional-only parameter be renamed.

```by
from typing import override

class Base:
    def ensure(self, x: int | None, /) -> asserts x:
        assert x

class Renamed(Base):
    @override
    def ensure(self, value: int | None, /):
        assert value

def f(r: Renamed, a: int | None):
    r.ensure(a)
    reveal_type(a)  # revealed: int & not AlwaysFalsy
```

## `asserts` can name a place with a type too

```by
def src() -> int | str | None:
    return 1

a = src()

def check() -> asserts a is int:
    if a is not int:
        raise ValueError

def m():
    check()
    reveal_type(a)  # revealed: int
```

## the asserted parameter is named, like a predicate

```by
def check(first: object, second: int | None) -> asserts second:
    assert second

def f(a: object, b: int | None):
    check(a, b)
    reveal_type(b)  # revealed: int & not AlwaysFalsy
    reveal_type(a)  # revealed: object
```

## an asserted parameter is found through a keyword argument

```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None):
    check(x=a)
    reveal_type(a)  # revealed: int & not AlwaysFalsy
```

## a keyword of a positional-only parameter's name reaches a different parameter

`check(x, a=y)` passes `x` for `a` and collects `a=y` into `**kw`, so `x` is the argument the
assertion is about.

```by
def check(a: int | None = 1, /, **kw: str) -> asserts a:
    assert a

def f(x: int | None, y: str):
    check(x, a=y)
    reveal_type(x)  # revealed: int & not AlwaysFalsy
    reveal_type(y)  # revealed: str
```

## a `classmethod` is called on the class, not on the receiver

A bound method takes the value it was called on as its first parameter, so a guard on that
parameter's member narrows the receiver's. A `classmethod` takes the class instead, so `cls.value`
is not the place `c.value` names.

```by
class C:
    value: int | None = None

    @classmethod
    def ensure(cls) -> asserts cls.value is not None:
        assert cls.value is not None

def f(c: C):
    c.ensure()
    reveal_type(c.value)  # revealed: int | None
```

## a method asserts its own parameter

```by
class C:
    def check(self, y: int | None) -> asserts y:
        assert y

def f(c: C, a: int | None):
    c.check(a)
    reveal_type(a)  # revealed: int & not AlwaysFalsy
```

## `asserts` can name a place too

```by
def src() -> int | None:
    return 1

a = src()

def check() -> asserts a:
    assert a

def m():
    check()
    reveal_type(a)  # revealed: int & not AlwaysFalsy
```

## an awaited assertion narrows too

```by
async def check(x: int | None) -> asserts x:
    assert x

async def f(a: int | None):
    await check(a)
    reveal_type(a)  # revealed: int & not AlwaysFalsy
```

## an assertion narrows an attribute

```by
class Holder:
    value: int | None = None

def check(x: int | None) -> asserts x:
    assert x

def f(h: Holder):
    check(h.value)
    reveal_type(h.value)  # revealed: int & not AlwaysFalsy
```

## an assertion only reaches the code after the call

```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None, flag: bool):
    if flag:
        check(a)
        reveal_type(a)  # revealed: int & not AlwaysFalsy
    reveal_type(a)  # revealed: int | None
```

## a later assignment ends an assertion

```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None, b: int | None):
    check(a)
    a = b
    reveal_type(a)  # revealed: int | None
```

## a walrus later in the call ends what a guard says about an argument

the guard tests the value the argument read, and the walrus binds another one before the callee runs

```by
def assert_int(x: object, log: object = None) -> asserts x is int:
    assert isinstance(x, int)

def check_int(x: object, log: object = None) -> x is int:
    return isinstance(x, int)

def f(a: object):
    assert_int(a, (a := "done"))
    reveal_type(a)  # revealed: "done"

def g(a: object):
    if check_int(a, (a := "done")):
        reveal_type(a)  # revealed: "done"

def h(v: object):
    assert_int(a := v)
    reveal_type(a)  # revealed: int
```

## an unpacked argument doesn't say which parameter it reaches

```by
def check(x: int | None) -> asserts x:
    assert x

def f(args: list[int | None]):
    check(*args)  # error: [refutable-unpacking]
```

## a guard narrows a member of what it names

```by
class Holder:
    data: str | None = None

    def ensure(self) -> asserts self.data is not None:
        if self.data is None:
            raise ValueError

def f(h: Holder):
    h.ensure()
    reveal_type(h.data)  # revealed: str
```

## a predicate narrows a member too

```by
class Holder:
    data: str | None = None

    def loaded(self) -> self.data is str:
        return self.data is not None

def f(h: Holder):
    if h.loaded():
        reveal_type(h.data)  # revealed: str
```

## a member guard follows the receiver it was called on

```by
class Holder:
    data: str | None = None

    def ensure(self) -> asserts self.data is not None:
        if self.data is None:
            raise ValueError

class Outer:
    holder: Holder = Holder()

def f(o: Outer, other: Holder):
    o.holder.ensure()
    reveal_type(o.holder.data)  # revealed: str
    reveal_type(other.data)  # revealed: str | None
```

## a guard on a parameter's member narrows the argument's

```by
class Holder:
    data: str | None = None

def ensure(h: Holder) -> asserts h.data is not None:
    if h.data is None:
        raise ValueError

def f(a: Holder):
    ensure(a)
    reveal_type(a.data)  # revealed: str
```

## a receiver that was constructed is narrowed too

```by
class Holder:
    data: str | None = None

    def ensure(self) -> asserts self.data is not None:
        if self.data is None:
            raise ValueError

def f():
    h = Holder()
    h.ensure()
    reveal_type(h.data)  # revealed: str
```

## a guard called at module level narrows there

```by
class Holder:
    data: str | None = "ready"

    def ensure(self) -> asserts self.data is not None:
        if self.data is None:
            raise ValueError

h = Holder()
h.ensure()
reveal_type(h.data)  # revealed: str
```

## `and` asserts every place it names

```by
def check(a: int | None, b: str | None) -> asserts a is int and b:
    if a is None or not b:
        raise ValueError

def f(x: int | None, y: str | None):
    check(x, y)
    reveal_type(x)  # revealed: int
    reveal_type(y)  # revealed: str & not AlwaysFalsy
```

## a guard has to name a place that exists

```by
def check(value: int | None) -> asserts values:  # error: [unresolved-narrowing-guard] "`values` is neither a parameter nor a place here, so this guard narrows nothing"
    if value is None:
        raise ValueError
```

## a place the guard can see is enough, wherever it is written

```by
def src() -> int | None:
    return 1

def outer():
    a = src()

    def check() -> asserts a:
        assert a

    check()
    reveal_type(a)  # revealed: int & not AlwaysFalsy
```

## an assertion guard is called as a statement

Testing its value gets no narrowing — the value is `None`, so the test is always false.

```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None):
    # error: [redundant-condition]
    if check(a):  # error: [narrowing-guard-as-value]
        reveal_type(a)  # revealed: Never
```

## binding an assertion guard's value gets no narrowing either

```by
def check(x: int | None) -> asserts x:
    assert x

def f(a: int | None):
    ok = check(a)  # error: [narrowing-guard-as-value]
    reveal_type(a)  # revealed: int | None
```

## a predicate is the guard whose value is the test

So it is unaffected.

```by
def is_str(x: object) -> x is str:
    return isinstance(x, str)

def f(a: object):
    ok = is_str(a)
    reveal_type(ok)  # revealed: TypeIs[str @ a]
```

## a callable type narrows what its predicate names

A callable type returns a predicate the way a `def` does, parenthesized: its return binds tighter
than a comparison. Calling a value of the type narrows the argument matched to the parameter the
predicate names, and a `def` whose predicate names the same parameter is such a callable.

```by
def f(check: (first: object, second: object) -> (second is int), a: int | str, b: int | str):
    if check(a, b):
        reveal_type(a)  # revealed: int | str
        reveal_type(b)  # revealed: int
    else:
        reveal_type(b)  # revealed: str

def is_int(first: object, second: object) -> second is int:
    return isinstance(second, int)

f(is_int, 1, "b")
```

## a callable type's predicate can name a place

A name that is not one of the callable's parameters is a place, narrowed where the call is written,
as it is for a `def`.

```by
def src() -> int | None:
    return 1

a = src()

def f(check: (x: object) -> (a is int)):
    if check(1):
        reveal_type(a)  # revealed: int
```

## a narrowing return reads back as the guard it was written as

`TypeIs[int]` does not say which place a predicate narrows, and an assertion returns `None`, so a
signature shows the guard its return annotation wrote — parenthesized in a callable type, as it is
written there.

```by
def is_int_second(first: object, second: object) -> second is int:
    return isinstance(second, int)

def ensure(x: int | None, y: str | None) -> asserts x is int and not y:
    if x is None or y:
        raise ValueError()

def f(check: (first: object, second: object) -> (second is int)):
    reveal_type(is_int_second)  # revealed: def is_int_second(first: object, second: object) -> second is int
    reveal_type(check)  # revealed: (first: object, second: object) -> (second is int)
    reveal_type(ensure)  # revealed: def ensure(x: int | None, y: str | None) -> asserts x is int and not y
```

## a callable narrowing another parameter is not such a callable

A caller narrows the argument the expected callable type names, so a function that tests a different
one would have it narrow an argument nothing was checked about. The two have to name the same
parameter, not just the same type.

```by
def want_second(check: (first: object, second: object) -> (second is int)): ...

def is_int_first(first: object, second: object) -> first is int:
    return isinstance(first, int)

def is_int_second(first: object, second: object) -> second is int:
    return isinstance(second, int)

want_second(is_int_second)
# snapshot: invalid-argument-type
want_second(is_int_first)
```

```snapshot
error[invalid-argument-type]: Argument to function `want_second` is incorrect
  --> src/mdtest_snippet.by:11:13
   |
11 | want_second(is_int_first)
   |             ^^^^^^^^^^^^ Expected `(first: object, second: object) -> (second is int)`, found `def is_int_first(first: object, second: object) -> first is int`
info: the return type narrows `first`, where `second` is expected
info: Function defined here
 --> src/mdtest_snippet.by:1:5
  |
1 | def want_second(check: (first: object, second: object) -> (second is int)): ...
  |     ^^^^^^^^^^^ --------------------------------------------------------- Parameter declared here
```

A callable type is held to the same rule, in both directions.

```by
def want_first(check: (first: object, second: object) -> (first is int)): ...

def f(second_checker: (first: object, second: object) -> (second is int)):
    want_second(second_checker)
    # snapshot: invalid-argument-type
    want_first(second_checker)
```

```snapshot
error[invalid-argument-type]: Argument to function `want_first` is incorrect
  --> src/mdtest_snippet.by:17:16
   |
17 |     want_first(second_checker)
   |                ^^^^^^^^^^^^^^ Expected `(first: object, second: object) -> (first is int)`, found `(first: object, second: object) -> (second is int)`
info: the return type narrows `second`, where `first` is expected
info: Function defined here
  --> src/mdtest_snippet.by:12:5
   |
12 | def want_first(check: (first: object, second: object) -> (first is int)): ...
   |     ^^^^^^^^^^ -------------------------------------------------------- Parameter declared here
```

## a parameter a caller passes by keyword is matched by name

A keyword-only parameter is reached only by its name, so the function has to narrow the parameter of
that name, wherever it is declared.

```by
def want_key(check: (*, key: object, other: object) -> (key is int)): ...

def by_key(*, other: object, key: object) -> key is int:
    return isinstance(key, int)

def by_other(*, other: object, key: object) -> other is int:
    return isinstance(other, int)

want_key(by_key)
# error: [invalid-argument-type]
want_key(by_other)
```

## a `TypeIs` that names no parameter narrows the first

PEP 742 narrows the first positional parameter, so that is the parameter such a function is matched
on.

```by
from typing_extensions import TypeIs

def want_first(check: (first: object, second: object) -> (first is int)): ...
def want_second(check: (first: object, second: object) -> (second is int)): ...

def is_int(first: object, second: object) -> TypeIs[int]:
    return isinstance(first, int)

want_first(is_int)
# error: [invalid-argument-type]
want_second(is_int)
```

## a `Callable` narrows the first argument

A `Callable` has no parameter names, so what it narrows is the first argument a caller passes.

```by
from typing import Callable
from typing_extensions import TypeIs

def want_first_argument(check: Callable[[object, object], TypeIs[int]]): ...

def is_int_first(first: object, second: object) -> first is int:
    return isinstance(first, int)

def is_int_second(first: object, second: object) -> second is int:
    return isinstance(second, int)

want_first_argument(is_int_first)
# error: [invalid-argument-type]
want_first_argument(is_int_second)
```

A method's `TypeIs` narrows the parameter after `self`, which a caller of the unbound method passes
second.

```by
class Checker:
    def is_int(self, value: object) -> TypeIs[int]:
        return isinstance(value, int)

def want_checker_first(check: Callable[[Checker, object], TypeIs[int]]): ...
def want_value_first(check: Callable[[object], TypeIs[int]]): ...

# error: [invalid-argument-type]
want_checker_first(Checker.is_int)
want_value_first(Checker().is_int)
```

## a function stored on a class narrows its receiver

A plain function read off an instance is bound to it, so the parameter its `TypeIs` narrows is the
receiver, not the first argument the call writes.

```py
from typing_extensions import TypeIs

def is_int(first: object, second: object) -> TypeIs[int]:
    return isinstance(first, int)

class K:
    check = is_int

def f(v: int | str):
    if K().check(v):
        reveal_type(v)  # revealed: int | str
```

## a callable naming a place narrows that place

```by
def src() -> int | None:
    return 1

a = src()
b = src()

def on_a() -> a is int:
    return a is not None

def on_b() -> b is int:
    return b is not None

def want_a(check: () -> (a is int)): ...

want_a(on_a)
# error: [invalid-argument-type]
want_a(on_b)
```

## an override narrows what the base narrows

A call through the base narrows the argument the base names, so an override has to test the same
one.

```by
from typing import override

class Base:
    def check(self, first: object, second: object) -> first is int:
        return isinstance(first, int)

class Sub(Base):
    @override
    # error: [incompatible-method-override]
    def check(self, first: object, second: object) -> second is int:
        return isinstance(second, int)
```

## an implementation asserts what the protocol asserts

A call through a protocol narrows what the protocol's member asserts, once the call returns, so a
class standing in for it has to assert the same thing about the same argument. Asserting it about
another argument leaves the one the caller relies on unchecked.

```by
from typing import Protocol

class Checker(Protocol):
    def check(self, first: int | None, second: int | None) -> asserts first is int: ...

class SecondChecker:
    def check(self, first: int | None, second: int | None) -> asserts second is int:
        if second is None:
            raise ValueError()

class Silent:
    def check(self, first: int | None, second: int | None) -> None:
        pass

def use(checker: Checker): ...

# snapshot: invalid-argument-type
use(SecondChecker())
# snapshot: invalid-argument-type
use(Silent())
```

```snapshot
error[invalid-argument-type]: Argument to function `use` is incorrect
  --> src/mdtest_snippet.by:18:5
   |
18 | use(SecondChecker())
   |     ^^^^^^^^^^^^^^^ Expected `Checker`, found `final SecondChecker`
info: type `SecondChecker` is not assignable to protocol `Checker`
info: └── protocol member `check` is incompatible
info:     └── the function asserts nothing about `first`, where `int` is expected
info: Function defined here
  --> src/mdtest_snippet.by:15:5
   |
15 | def use(checker: Checker): ...
   |     ^^^ ---------------- Parameter declared here

error[invalid-argument-type]: Argument to function `use` is incorrect
  --> src/mdtest_snippet.by:20:5
   |
20 | use(Silent())
   |     ^^^^^^^^ Expected `Checker`, found `final Silent`
info: type `Silent` is not assignable to protocol `Checker`
info: └── protocol member `check` is incompatible
info:     └── the function asserts nothing about `first`, where `int` is expected
info: Function defined here
  --> src/mdtest_snippet.by:15:5
   |
15 | def use(checker: Checker): ...
   |     ^^^ ---------------- Parameter declared here
```

An assertion at least as narrow is enough, and so is asserting more than the protocol does.

```by
class FirstChecker:
    def check(self, first: int | None, second: int | None) -> asserts first is int and second is int:
        if first is None or second is None:
            raise ValueError()

class TruthyChecker:
    def check(self, first: int | None, second: int | None) -> asserts first:
        assert first

use(FirstChecker())
# snapshot: invalid-argument-type
use(TruthyChecker())
```

```snapshot
error[invalid-argument-type]: Argument to function `use` is incorrect
  --> src/mdtest_snippet.by:32:5
   |
32 | use(TruthyChecker())
   |     ^^^^^^^^^^^^^^^ Expected `Checker`, found `final TruthyChecker`
info: type `TruthyChecker` is not assignable to protocol `Checker`
info: └── protocol member `check` is incompatible
info:     └── the function asserts `first` is truthy, where `int` is expected
info: Function defined here
  --> src/mdtest_snippet.by:15:5
   |
15 | def use(checker: Checker): ...
   |     ^^^ ---------------- Parameter declared here
```

## a function assigned over a method asserts what the method asserts

A function stored on a subclass under the method's name is an override like a `def` there, but it
brings its own assertions rather than taking on the method's, so they are compared.

```by
class Base:
    def check(self, first: int | None, second: int | None) -> asserts first is int:
        if first is None:
            raise ValueError()

def check_second(self: object, first: int | None, second: int | None) -> asserts second is int:
    if second is None:
        raise ValueError()

class Sub(Base):
    check = check_second  # error: [unestablished-assertion-guard]
```

## a callable type's predicate is parenthesized

Unparenthesized, `is` takes the whole callable type.

```by
# error: [invalid-type-form] "`is` takes the whole callable type here: a callable type's return binds tighter than a comparison"
def f(check: (x: object) -> x is int): ...
```

## a predicate cannot be negated

A predicate is PEP 742 narrowing, which narrows to the type it names where the call is truthy.
Nothing in Python's typing narrows to everything but a type there, so `-> x is not T` has no meaning
to give it. `asserts x is not T` is allowed: an assertion removes a type once the call returns, and
has no truthy side.

```by
# error: [invalid-type-form] "A narrowing predicate cannot be negated: `is not` would narrow to everything but the type, which `TypeIs` cannot express"
def not_str(x: object) -> x is not str:
    return not isinstance(x, str)
```

Nor can a callable type's.

```by
# error: [invalid-type-form] "A narrowing predicate cannot be negated: `is not` would narrow to everything but the type, which `TypeIs` cannot express"
def f(check: (x: object) -> (x is not str)): ...
```

## `asserts` must name a place

```by
def check(x: int) -> asserts 1 + 1:  # error: [invalid-type-form] "`asserts` must name a place, optionally negated with `not` or tested against a type with `is`"
    return None
```

## `asserts` is basedpython syntax

```py
def check(x: int | None) -> asserts x:  # error: [invalid-syntax] "`asserts` return annotations are not valid in .py files"
    assert x
```

## an assertion guard beside a callable that never returns

once the call has returned, it was the assertion guard that was called:

```by
def check(x: object) -> asserts x is int:
    assert isinstance(x, int)

def fail(x: object) -> Never:
    raise ValueError

def f(flag: bool, x: int | str):
    run = check if flag else fail
    run(x)
    reveal_type(x)  # revealed: int
```
