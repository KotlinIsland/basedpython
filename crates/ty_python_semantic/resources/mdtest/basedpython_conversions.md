# basedpython conversions

`__from__`, `__into__` and `__of__` describe how a value becomes one of a type. None of them is a
subtyping edge: the checker accepts the value at a *conversion site* — a position where the
transpiler can emit the call — and nowhere else.

## `__from__` on the target converts a call argument

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

def report(t: Fahrenheit) -> None: ...

report(Celsius())
```

## an annotated assignment is a conversion site

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

t: Fahrenheit = Celsius()
reveal_type(t)  # revealed: Fahrenheit
```

## a `return` is a conversion site

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

def make(c: Celsius) -> Fahrenheit:
    return c
```

## an attribute assignment is a conversion site

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

class Reading:
    temperature: Fahrenheit = Fahrenheit()

r = Reading()
r.temperature = Celsius()
```

## `__into__` on the source converts

```by
class Kelvin:
    degrees: float = 0.0

class Celsius:
    degrees: float = 0.0

    def __into__(self) -> Kelvin:
        return Kelvin()

def report(k: Kelvin) -> None: ...

report(Celsius())
```

## a union target converts through the arm that offers it

`x: T? = value` is as much a conversion site as the bare annotation.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

t: Fahrenheit? = Celsius()
reveal_type(t)  # revealed: Fahrenheit | None
```

## nothing nested inside a generic converts

Converting a `list[Celsius]` would mean an O(n) copy with different identity behind a call, so the
relation stays out of the lattice and only the sites above ask for it.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

def report_all(ts: list[Fahrenheit]) -> None: ...

cs: list[Celsius] = []
report_all(cs)  # error: [invalid-argument-type]
```

## the repair is single-step

```by
class A:
    x: int = 0

class B:
    x: int = 0

    @classmethod
    def __from__(cls, value: A) -> Self:
        return cls()

class C:
    x: int = 0

    @classmethod
    def __from__(cls, value: B) -> Self:
        return cls()

def takes_c(c: C) -> None: ...

takes_c(A())  # error: [invalid-argument-type]
```

## `__of__` converts a literal

```by
class Meters:
    value: float = 0.0

    @classmethod
    def __of__(cls, value: int | float) -> Self:
        return cls()

d: Meters = 5
reveal_type(d)  # revealed: Meters
```

## `__of__` does not convert a value that is not written out

The brackets — or the digits — have to be in the source, which is what makes wrapping them honest.

```by
class Meters:
    value: float = 0.0

    @classmethod
    def __of__(cls, value: int | float) -> Self:
        return cls()

n = 5
d: Meters = n  # error: [invalid-assignment]
```

## `__of__` converts each element of a literal collection

```by
class Meters:
    value: float = 0.0

    @classmethod
    def __of__(cls, value: int | float) -> Self:
        return cls()

lengths: list[Meters] = [1, 2, 3]
reveal_type(lengths)  # revealed: list[Meters]
```

## a whole-value conversion wins over its elements

`Vec3.__of__` takes the list itself, so the literal converts once rather than element-wise — the
choice never depends on ordering.

```by
class Vec3:
    x: float = 0.0

    @classmethod
    def __of__(cls, value: list[float]) -> Self:
        return cls()

v: Vec3 = [1.0, 2.0, 3.0]
reveal_type(v)  # revealed: Vec3
```

## `__of__` accepts a display whose elements are not literals

```by
class Bag:
    @classmethod
    def __of__(cls, value: list[int]) -> Self:
        return cls()

def compute() -> int:
    return 3

b: Bag = [1, 2, compute()]
reveal_type(b)  # revealed: Bag
```

## an empty display converts through a dunder that asks for populated elements

An empty display has nothing in it to disagree with an element type, so `__of__` takes it whatever
that element type is.

```toml
[analysis]
sound-types = false
```

```by
class Bag:
    init(count: int)

    @classmethod
    def __of__(cls, value: dict[str, int]) -> Self:
        return cls(len(value))

b: Bag = {}
reveal_type(b)  # revealed: Bag
```

## an empty display converts the same way under `sound-types`

`sound-types` types `{}` as `dict[Never, Never]` rather than widening it to
`dict[Unknown, Unknown]`. Both are the empty display, so the conversion has to read the same either
way.

```toml
[analysis]
sound-types = true
```

```by
class Bag:
    init(count: int)

    @classmethod
    def __of__(cls, value: dict[str, int]) -> Self:
        return cls(len(value))

b: Bag = {}
reveal_type(b)  # revealed: Bag
```

## a comprehension is not a literal

Its contents come from another collection, which is the line element-wise conversion is drawn on.

```by
class Bag:
    @classmethod
    def __of__(cls, value: list[int]) -> Self:
        return cls()

b: Bag = [x for x in [1, 2, 3]]  # error: [invalid-assignment]
```

## a value that already fits is left alone

A conversion only ever *adds* an assignment that fails without it.

```by
class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: int) -> Self:
        return cls()

def report(t: Fahrenheit) -> None: ...

report(Fahrenheit())
```

## two conversions for one pair are ambiguous

`__from__` and `__into__` are hand-written bodies that can disagree, so which one runs must not
depend on ordering.

```by
class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

class Celsius:
    degrees: float = 0.0

    def __into__(self) -> Fahrenheit:
        return Fahrenheit()

def report(t: Fahrenheit) -> None: ...

report(Celsius())  # error: [ambiguous-conversion]
```

## a `__from__` that is not a classmethod is reported

The lowered call is `Fahrenheit.__from__(value)`, which would bind the value to the first parameter.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    def __from__(cls, value: Celsius) -> Self:  # error: [invalid-conversion]
        return cls
```

## a malformed `__from__` converts nothing

The declaration is reported at its own site, and the assignment keeps its ordinary error rather than
being repaired by a dunder the lowered call cannot use.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    def __from__(cls, value: Celsius) -> Self:  # error: [invalid-conversion]
        return cls

t: Fahrenheit = Celsius()  # error: [invalid-assignment]
```

## a `__from__` that does not return its own class is reported

```by
class Other:
    x: int = 0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: int) -> Other:  # error: [invalid-conversion]
        return Other()
```

## an `__into__` that is a classmethod is reported

```by
class Kelvin:
    degrees: float = 0.0

class Celsius:
    degrees: float = 0.0

    @classmethod
    def __into__(cls) -> Kelvin:  # error: [invalid-conversion]
        return Kelvin()
```

## an overloaded `__into__` is reported

`value.__into__()` carries no target, so there would be nothing to dispatch on at runtime.

```by
from typing import overload

class Kelvin:
    degrees: float = 0.0

class Rankine:
    degrees: float = 0.0

class Celsius:
    degrees: float = 0.0

    @overload
    def __into__(self) -> Kelvin: ...  # error: [invalid-conversion]
    @overload
    def __into__(self) -> Rankine: ...
    def __into__(self) -> Kelvin | Rankine:
        return Kelvin()
```

## an overloaded `__from__` is fine

The target dispatches on its argument, and the lowered call is the same either way.

```by
from typing import overload

class Path:
    @overload
    @classmethod
    def __from__(cls, value: str) -> Self: ...
    @overload
    @classmethod
    def __from__(cls, value: bytes) -> Self: ...
    @classmethod
    def __from__(cls, value: str | bytes) -> Self:
        return cls()

def takes_path(p: Path) -> None: ...

def use(s: str, b: bytes) -> None:
    takes_path(s)
    takes_path(b)
```

## conversion dunders travel with the type, not with imports

A conversion is a property of the type it converts to, so it applies wherever that type reaches —
unlike a conformance, which is scoped to the modules that can see it.

`temps.by`:

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

def report(t: Fahrenheit) -> None: ...
```

`main.by`:

```by
from temps import Celsius, report

report(Celsius())
```

## a plain assignment to a declared name is a conversion site

The declared type lives in another statement, and the name carries it here.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

t: Fahrenheit = Fahrenheit()
t = Celsius()
reveal_type(t)  # revealed: Fahrenheit
```

## an assignment to several names at once is not a conversion site

One value reaches every target, and the targets need not agree about what it should be converted to.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

t: Fahrenheit = Fahrenheit()
u: Fahrenheit = Fahrenheit()
# error: [invalid-assignment]
# error: [invalid-assignment]
t = u = Celsius()
```

## an unpacking is not a conversion site

Each name is bound an element of the value rather than the value itself.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

t: Fahrenheit = Fahrenheit()
u: Fahrenheit = Fahrenheit()
# error: [invalid-assignment]
# error: [invalid-assignment]
t, u = (Celsius(), Celsius())
```

## a plain assignment to an undeclared name converts nothing

There is no declared type to convert towards, so the name simply takes the value's own type.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

t = Fahrenheit()
t = Celsius()
reveal_type(t)  # revealed: final Celsius
```

## a splatted argument is not a conversion site

There is no expression of its own at the call to wrap.

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

def report(t: Fahrenheit) -> None: ...

cs: list[Celsius] = []
report(*cs)  # error: [invalid-argument-type]
```

## a class keyword is not a conversion site

`__init_subclass__` is given the keywords of a class statement by Python, which passes them on as
they are written:

```by
class Meters:
    init(value: int)

    class def __from__(cls, value: int) -> Meters:
        return Meters(value)

class Base:
    class def __init_subclass__(cls, size: Meters): ...

# error: [invalid-argument-type]
class Sub(Base, size=3): ...
```

## a call with a converted argument is checked as any other

The conversion makes the argument fit, and the rest of what the call says is still checked:

```toml
[environment]
python-version = "3.13"
```

```by
from warnings import deprecated

class Meters:
    init(value: int)

    class def __from__(cls, value: int) -> Meters:
        return Meters(value)

@deprecated("use `long`")
def size(m: Meters): ...

size(3)  # error: [deprecated]

def kind[T](m: Meters):
    print(T)

kind[int](3)
kind(3)  # error: [unspecialized-reified-generic]
```

## conversions do not apply in `.py` files

```py
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> "Fahrenheit":
        return cls()

def report(t: Fahrenheit) -> None: ...

report(Celsius())  # error: [invalid-argument-type]
```

## a union source converts only when every arm offers `__into__`

The lowered `x.__into__()` runs against whichever arm the value actually is, so one arm without it
would be an `AttributeError`.

```by
class Kelvin:
    degrees: float = 0.0

class A:
    def __into__(self) -> Kelvin:
        return Kelvin()

class B:
    def __into__(self) -> Kelvin:
        return Kelvin()

class C:
    degrees: float = 0.0

def report(k: Kelvin) -> None: ...

def both(x: A | B) -> None:
    report(x)

def one_missing(x: A | C) -> None:
    report(x)  # error: [invalid-argument-type]
```

## a `__from__` with the wrong arity is reported

```by
class Celsius:
    degrees: float = 0.0

class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius, scale: int) -> Self:  # error: [invalid-conversion]
        return cls()
```

## an `__of__` that takes nothing to convert is reported

```by
class Meters:
    value: float = 0.0

    @classmethod
    def __of__(cls) -> Self:  # error: [invalid-conversion]
        return cls()
```

## an `__into__` that takes parameters is reported

```by
class Kelvin:
    degrees: float = 0.0

class Celsius:
    degrees: float = 0.0

    def __into__(self, offset: int) -> Kelvin:  # error: [invalid-conversion]
        return Kelvin()
```

## an optional value parameter is fine

The lowered call passes exactly one argument, so a default on it changes nothing.

```by
class Meters:
    value: float = 0.0

    @classmethod
    def __of__(cls, value: int = 0) -> Self:
        return cls()

d: Meters = 5
reveal_type(d)  # revealed: Meters
```

## every applicable conversion is named, not just the runner-up

```by
class Fahrenheit:
    degrees: float = 0.0

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

    @classmethod
    def __of__(cls, value: Celsius) -> Self:
        return cls()

class Celsius:
    degrees: float = 0.0

    def __into__(self) -> Fahrenheit:
        return Fahrenheit()

def report(t: Fahrenheit) -> None: ...

# `__of__` needs a literal, so only `__from__` and `__into__` apply here
report(Celsius())  # error: [ambiguous-conversion]
```

## `__of__` accepts every literal form

```by
class Anything:
    @classmethod
    def __of__(cls, value: object) -> Self:
        return cls()

a: Anything = None
b: Anything = True
c: Anything = "text"
d: Anything = f"{1}"
e: Anything = b"bytes"
f: Anything = {"k": 1}
g: Anything = {1, 2}
h: Anything = (1, 2)
i: Anything = ...
reveal_type(a)  # revealed: Anything
reveal_type(d)  # revealed: Anything
reveal_type(f)  # revealed: Anything
reveal_type(i)  # revealed: Anything
```

## a `.py` file's method named `__from__` is left alone

`__from__` and friends are ordinary method names in python. Conversions never apply there, so
neither does the validation — inventing an error for them would be a false positive on valid code.

```py
class Widget:
    def __from__(self, other: int) -> None: ...
    def __of__(self, other: int) -> None: ...
    @classmethod
    def __into__(cls) -> int:
        return 1
```

## an `extension` supplies a conversion for a type it does not own

A conversion dunder is resolved the way any other member is, so an `extension` can offer one for a
type whose definition is out of reach. This is how the builtin frozen containers get theirs.

```by
class Path:
    raw: str = ""

extension Path:
    class def __of__(cls, value: str) -> Path:
        return Path()

p: Path = "/tmp/x"
reveal_type(p)  # revealed: Path
```

## an `extension` supplies `__from__` too

```by
class UserId:
    raw: str = ""

extension UserId:
    class def __from__(cls, value: int) -> UserId:
        return UserId()

def register(u: UserId) -> None: ...

register(3)
```

## a member the class declares itself wins over an extension's

Extensions never shadow declared members, and a conversion is no exception — so a type that grows
its own dunder later does not silently keep converting through someone else's.

```by
class Path:
    raw: str = ""

    @classmethod
    def __of__(cls, value: str) -> Self:
        return cls()

extension Path:
    class def __of__(cls, value: int) -> Path:
        return Path()

p: Path = "/tmp/x"
reveal_type(p)  # revealed: Path
q: Path = 3  # error: [invalid-assignment]
```

## element-wise conversion needs the display's own kind to fit

Wrapping the elements leaves the display alone — `{1, 2}` is still a `set` — so a declared type the
display itself does not satisfy is not repairable this way.

```by
class Meters:
    value: float = 0.0

    @classmethod
    def __of__(cls, value: int) -> Self:
        return cls()

lengths: list[Meters] = [1, 2]  # a list display for a list: fine
fm: frozenset[Meters] = {1, 2}  # error: [invalid-assignment]
tup: tuple[Meters, ...] = [1, 2]  # error: [invalid-assignment]
```

## element-wise conformance still reaches a display whose kind fits

The display-kind rule above rejects a *mismatched* kind. It must not get in the way of the ordinary
element-wise repair, which is what carries a conformance into a collection literal.

```by
protocol Show:
    def show(self) -> str

extension str(Show):
    override def show(self) -> str:
        return self

xs: list[Show] = ["a", "b"]
reveal_type(xs)  # revealed: list[Show]

d: dict[str, Show] = {"k": "v"}
reveal_type(d)  # revealed: dict[str, Show]
```

## a conformance does not reach a display of the wrong kind either

```by
protocol Show:
    def show(self) -> str
    # a `frozenset` element has to be `Hashable`
    def __hash__(self) -> int

extension str(Show):
    override def show(self) -> str:
        return self

frozen: frozenset[Show] = {"a"}  # error: [invalid-assignment]
```

## a callable converts to one that returns `None`

A site that declared a callable returning `None` throws the return value away, so a callable that
returns something else reaches it through an adapter. This is the one route that needs no dunder:
what repairs the value is code the transpiler writes, not code the type declares.

```by
def on_click(cb: () -> None) -> None: ...

def handler() -> int:
    return 1

on_click(handler)
on_click(lambda: 1)
```

## a callable value converts, not just one written out at the site

The adapter forwards whatever it wraps, so it is honest about a callable that arrives in a variable
just as it is about one named at the site.

```by
def on_click(cb: () -> None) -> None: ...

def handler() -> int:
    return 1

held: () -> int = handler
on_click(held)
```

## the site has to promise `None` before a return is dropped

A wider return type is a caller that may still read the value the adapter would have dropped.
`-> object` already accepts every callable without any repair, and `-> int` wants the value.

```by
def wants_object(cb: () -> object) -> None: ...
def wants_int(cb: () -> int) -> None: ...

def handler() -> str:
    return "x"

wants_object(handler)
wants_int(handler)  # error: [invalid-argument-type]
```

## only the return type is repaired

The adapter forwards its arguments unchanged, so it cannot repair a parameter list. A callable that
takes the wrong arguments is as unassignable as it ever was.

```by
def on_click(cb: () -> None) -> None: ...

def needs_argument(a: int) -> int:
    return a

on_click(needs_argument)  # error: [invalid-argument-type]
```

## discarding a return does not reach inside a generic

The adapter is a *different callable* from the one it wraps, so this stays a conversion rather than
a subtyping edge — exactly as `__from__` does, and for the same reason. There is nowhere inside a
constructed generic to put the adapter, and an element read back out would be a callable no one
wrapped.

```by
def handlers() -> list[() -> int]:
    return []

callbacks: list[() -> None] = handlers()  # error: [invalid-assignment]
```

## a callable that already returns `None` is left alone

```by
def on_click(cb: () -> None) -> None: ...

def handler() -> None: ...

on_click(handler)
```

## a discarded return is ambiguous beside a dunder that also applies

A callable object may declare `__into__` as well, and the two produce different runtime values — the
adapter forwards to `__call__`, `__into__` hands back whatever its body built. Which one runs must
not depend on ordering, so the site is reported rather than resolved.

```by
def sink() -> None: ...

class Handler:
    def __call__(self) -> int:
        return 1

    def __into__(self) -> (() -> None):
        return sink

def on_click(cb: () -> None) -> None: ...

on_click(Handler())  # error: [ambiguous-conversion]
```

## an `async` callable is not repaired by a synchronous adapter

An `async def` returns a coroutine rather than the value its body produces, so the return type a
site declares is `Coroutine[..., None]` and not `None`. Requiring the site to promise exactly `None`
is what keeps the adapter away: wrapping one of these would return a coroutine that nothing ever
awaits, and the call would silently do nothing.

```by
def on_click(cb: () -> Coroutine[object, object, None]) -> None: ...

async def handler() -> int:
    return 1

on_click(handler)  # error: [invalid-argument-type]
```

## a reified generic is not repaired by an adapter

A [reified generic](basedpython_reified_generics.md) is a two-step callable — `f[int]()` — and a
plain callable has no slot for the specialization step. Reading it *as* a callable loses that step,
so the question of whether only the return type is wrong is asked of the function itself rather than
of a callable rebuilt from it.

```by
def f[T]():
    print(T)

callback: () -> None = f  # error: [invalid-assignment]
```

## a target that asks for more than a callable is not repaired

The adapter is a callable and nothing else, so a protocol wanting other members alongside `__call__`
is no better served by the wrapped callable than by the bare one.

```by
protocol Handler:
    name: str

    def __call__(self) -> None

def on_click(cb: Handler) -> None: ...

def handler() -> int:
    return 1

on_click(handler)  # error: [invalid-argument-type]
```

## a value converts to the present case of a wrapped optional

`T?` over a type variable is a wrapped optional: it keeps the absent case apart from a present
`None` by wrapping every present value in `Some(…)`. A value reaching a site that declared one is
its present case, so it is wrapped there, at every conversion site, as swift promotes a `T` to an
`Optional<T>`.

```by
class Box[Element]:
    private value: Element? = None

    def set(self, value: Element) -> None:
        self.value = value

    def get(self) -> Element?:
        return self.value

def present[T](t: T) -> T?:
    return t

def stored[T](t: T) -> T?:
    x: T? = t
    return x
```

A nested optional such as `int??` is a wrapped optional too, and a value of the type it wraps is its
present case:

```by
x: int?? = 5
```

## a generic parameter is solved from the present case

An argument for a `T?` parameter is passed as `Some(argument)`, so that is what `T` is solved from:
`take(1)` solves `T` as `int`, and its result is an `int??` rather than a `str??`.

```by
def take[T](t: T?) -> T?:
    return t

def forward[U](u: U) -> U?:
    return take(u)

a: int?? = take(1)
b: str?? = take(1)  # error: [invalid-assignment]
c: int?? = take(t=1)
```

## a value that may be `None` is not promoted

A `None` in the value's own type could be the target's absent case or a present `None`, and nothing
in the type says which: a `dict.get` assigned to an `E?` means absent, an `int?` passed where an
`int??` is declared means present. So neither is promoted, and `Some(…)` or `None` written out says
which.

```by
def from_get[E](d: dict[str, E]) -> E?:
    return d.get("k")  # error: [invalid-explicit-return]

def nested(v: int?) -> int??:
    return v  # error: [invalid-explicit-return]

def explicit(v: int?) -> int??:
    return Some(v)
```

## promotion does not reach inside a generic

As with every other conversion, a value already stored in a collection has no site to be wrapped at,
so a `list[T]` stays unrelated to a `list[T?]`. A list display assigned to one is wrapped element by
element.

```by
def held[T](ts: list[T]) -> list[T?]:
    return ts  # error: [invalid-explicit-return]

def written[T](t: T) -> list[T?]:
    xs: list[T?] = [t, None]
    return xs
```

## a wrapped optional is found through a type alias

A target declared through a type alias, generic or not, is the wrapped optional it names.

```by
type MaybeInt = int??
type Maybe[T] = T?

x: MaybeInt = 1

def promoted[T](t: T) -> Maybe[T]:
    return t
```

## a bounded type variable leaves the present case

A specialization that would take the value as written counts only if it satisfies the type
variable's bound or constraints. No `T` bounded by `str` takes a `1`, so the `1` is promoted to the
`int??` arm.

```by
def bounded[T: str](b: T | (int??)) -> None: ...
def constrained[T in (str, bytes)](b: T | (int??)) -> None: ...

bounded(1)
constrained(1)
bounded("s")
```

## an assignment through `global` is promoted where the name is declared

```by
g: int?? = None

def set_global():
    global g
    g = 1
```

## a union of callees converts to a type all its members take

the conversion is written once, at the argument, and runs whichever member is called. so the
argument converts to what one member takes, when every other member takes that too:

```by
def flag() -> bool:
    return True

def one(t: int??) -> int??:
    return t

def two(t: int??) -> int??:
    return t

either = one if flag() else two
either(1)
either(Some(1))
```

a member can take something wider than the type converted to:

```by
def narrow(xs: frozenset[int]) -> int:
    return 1

def wide(xs: object) -> int:
    return 1

def call(f: (typeof narrow) | (typeof wide)):
    f({1, 2})
```

where no member's type suits the others, there is nothing to convert to:

```by
class Celsius:
    @classmethod
    def __from__(cls, value: int) -> Self:
        return cls()

class Kelvin:
    @classmethod
    def __from__(cls, value: int) -> Self:
        return cls()

def call(f: ((Celsius) -> int) | ((Kelvin) -> int), value: int):
    # error: [invalid-argument-type]
    # error: [invalid-argument-type]
    f(value)
```

## a class converts to a type all its constructor methods take

a call of a class passes its arguments to `__new__` and to `__init__`, so an argument converts to
what both take:

```by
class Tags:
    def __new__(cls, xs: object) -> Self:
        return super().__new__(cls)

    def __init__(self, xs: frozenset[int]):
        self.xs = xs

Tags({1, 2})  # ok
```

and so it does when `__new__` rejects the argument as written:

```by
class Both:
    def __new__(cls, xs: frozenset[int]) -> Self:
        return super().__new__(cls)

    def __init__(self, xs: frozenset[int]):
        self.xs = xs

Both({1, 2})  # ok
```

an `__init__` that is never run doesn't have to take it:

```by
class NotConstructed:
    def __new__(cls, xs: frozenset[int]) -> int:
        return 1

    def __init__(self, xs: set[int]):
        xs.add(1)

reveal_type(NotConstructed({1, 2}))  # revealed: int

class MaybeConstructed:
    def __new__(cls, xs: frozenset[int]) -> Self | int:
        return 1

    def __init__(self, xs: set[int]):
        xs.add(1)

MaybeConstructed({1, 2})  # ok
```

in a union, that holds for every class in it:

```by
class MutableTags:
    def __new__(cls, xs: object) -> Self:
        return super().__new__(cls)

    def __init__(self, xs: set[int]):
        xs.add(1)

def make(cls: type[Tags] | type[MutableTags]):
    cls({1, 2})  # error: [invalid-argument-type]
```

where `__new__` rejects the argument as written, it is converted to what `__new__` takes, and
`__init__` isn't checked:

```by
class Frozen:
    def __new__(cls, xs: frozenset[int]) -> Self:
        return super().__new__(cls)

    def __init__(self, xs: set[int]):
        pass

# TODO: this should be an error, as `__init__` is passed the `frozenset[int]`
Frozen({1, 2})
```

## a conversion several members of a union need is reported once

```by
class Celsius:
    def __into__(self) -> Fahrenheit:
        return Fahrenheit()

class Fahrenheit:
    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls()

def f(show: ((Fahrenheit) -> int) | ((Fahrenheit) -> str), c: Celsius):
    show(c)  # error: [ambiguous-conversion]
```
