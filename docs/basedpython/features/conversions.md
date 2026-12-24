# conversions

a class can declare how other values convert to it. the conversion is called
wherever a value of the class is expected:

```by
class Celsius:
    init(let degrees: float)

class Fahrenheit:
    init(let degrees: float)

    @classmethod
    def __from__(cls, value: Celsius) -> Self:
        return cls(value.degrees * 9 / 5 + 32)

def report(temperature: Fahrenheit) -> None: ...

report(Celsius(100.0))          # `report(Fahrenheit.__from__(Celsius(100.0)))`
```

`let` makes the parameter an attribute, see
[the init shorthand](init-method.md#let-parameter-modifier)

there are three conversion methods:

| dunder     | declared on | converts                          | transpiles to   |
| ---------- | ----------- | --------------------------------- | --------------- |
| `__from__` | the target  | a value of the parameter type     | `T.__from__(x)` |
| `__into__` | the source  | itself, into its return type      | `x.__into__()`  |
| `__of__`   | the target  | a *literal* of the parameter type | `T.__of__(x)`   |

two more conversions need no method:

- a callable passed where one returning `None` is expected has its
    [return value discarded](#discarding-a-return-value)
- a value passed where a wrapped optional is expected becomes
    [its present case](#the-present-case-of-a-wrapped-optional)

a value that already has the expected type is never converted

## `__from__`

a classmethod on the target, taking the value to convert and returning `Self`:

```by
class UserId:
    init(raw: str)

    @classmethod
    def __from__(cls, value: int) -> Self:
        return cls(str(value))
```

it may be overloaded, to convert from several types:

```by
class Path:
    @overload
    @classmethod
    def __from__(cls, value: str) -> Self: ...
    @overload
    @classmethod
    def __from__(cls, value: bytes) -> Self: ...
```

## `__into__`

an instance method on the source, whose return type is the target:

```by
class Celsius:
    init(let degrees: float)

    def __into__(self) -> Kelvin:
        return Kelvin(self.degrees + 273.15)
```

it cannot be overloaded or take other parameters. for a source that converts to several
types, declare `__from__` on each of them

## `__of__`

a classmethod on the target, which only converts a literal:

```by
class Vec3:
    init(x: float, y: float, z: float)

    @classmethod
    def __of__(cls, value: tuple[float, float, float]) -> Self:
        return cls(*value)

v: Vec3 = (1.0, 2.0, 3.0)       # `Vec3.__of__((1.0, 2.0, 3.0))`
```

it accepts the literals that are assignable to its parameter's type:

```by
@classmethod
def __of__(cls, value: int) -> Self: ...           # `1`
@classmethod
def __of__(cls, value: None) -> Self: ...          # `None`
@classmethod
def __of__(cls, value: list[*]) -> Self: ...       # any list display
@classmethod
def __of__(cls, value: list[int | str]) -> Self: ...
```

these are literals:

- `None`, `True`, `False`, `...`
- a number, string, bytes or f-string literal
- a list, set, dict or tuple display

the elements of a display need not be literals, so `[1, 2, foo()]` is one. a
comprehension is not a literal, and neither is a variable:

```by
v: Vec3 = (1.0, 2.0, 3.0)       # converts
t = (1.0, 2.0, 3.0)
v2: Vec3 = t                    # error: `t` is not a literal
```

to convert both literals and other values, declare both `__of__` and `__from__`

## conversions from an extension

an [extension](extensions.md) can add a conversion method to a class defined elsewhere:

```by
from pathlib import Path

extension Path:
    class def __of__(cls, value: str) -> Path:
        return Path(value)

p: Path = "/tmp/x"
```

this transpiles to a call of the extension's function, with the class as its first argument:

```python
p: Path = _by_ext__Path____of__(..., "/tmp/x")
```

a conversion method that the class declares itself takes precedence over an extension's. the
builtin frozen containers are converted this way, see
[frozen container displays](frozen-displays.md)

## discarding a return value

a callable that returns a value can be passed where one returning `None` is expected:

```by
def on_click(cb: () -> None): ...

def handler() -> int:
    return 1

on_click(handler)
```

transpiles to:

```python
on_click(_by_discard(handler))
```

`_by_discard` returns a wrapper that calls `handler` and returns `None`. the wrapper compares
equal to the callable it wraps, and has its attributes, so a callback can be removed
from a list it was added to:

```by
observers: list[() -> None] = []

def subscribe(cb: () -> None):
    observers.append(cb)

def unsubscribe(cb: () -> None):
    observers.remove(cb)      # finds the callback `subscribe` added
```

this only applies when the expected return type is `None` itself:

```by
def wants_object(cb: () -> object): ...
def wants_str(cb: () -> str): ...

wants_object(handler)         # ok, and not wrapped
wants_str(handler)            # error: `int` is not assignable to `str`
```

the parameters still have to match:

```by
def needs_argument(a: int) -> int:
    return a

on_click(needs_argument)      # error
```

a `list[() -> int]` is not a `list[() -> None]`, see
[what is not converted](#what-is-not-converted)

## the present case of a wrapped optional

a [wrapped optional](optional-types.md#over-a-type-variable-is-the-wrapped-form) is `None`
or `Some(…)`. a value assigned to one is wrapped in `Some(…)`:

```by
class Box[Element]:
    var value: Element? = None

    def set(self, value: Element):
        self.value = value

    def get(self) -> Element?:
        return self.value
```

the assignment transpiles to `self.value = Optional(value)`

so a `Box[int?]` that was set to `None` is different from one that was never set:

```by
b = Box[int?]()
print(b.get())                # None
b.set(None)
print(b.get())                # Some(None)
```

a nested optional is also a wrapped optional, so `x: int?? = 5` stores `Some(5)`. for
`def take[T](t: T?)`, the call `take(1)` solves `T` from `1`, as `take(Some(1))` does

a value that may be `None` is not wrapped, because it is unclear which `None` is meant.
write `Some(…)` or `None`:

```by
def first[E](d: dict[str, E]) -> E?:
    return d.get("k")         # error

def nested(v: int?) -> int??:
    return v                  # error
    return Some(v)            # ok
```

two present values are equal when the values they wrap are equal, so `xs.remove(1)` on a
`list[int??]` removes the `Some(1)` that `xs.append(1)` added

## conversion sites

a value is converted in these places:

```by
f(c)                            # argument to a parameter declared `Fahrenheit`
x: Fahrenheit = c               # annotated assignment
x = c                           # assignment to a name with a declared type
self.field = c                  # a declared attribute
def g() -> Fahrenheit: return c # return in a function declared `-> Fahrenheit`
xs: list[Fahrenheit] = [c1, c2] # each element of a literal with a declared target
d: dict[str, Fahrenheit] = {"k": c}
```

each element of a collection literal is converted:

```by
class Meters:
    init(value: float)

    @classmethod
    def __of__(cls, value: int | float) -> Self:
        return cls(float(value))

lengths: list[Meters] = [1, 2, 3]
```

transpiles to:

```python
lengths: list[Meters] = [Meters.__of__(1), Meters.__of__(2), Meters.__of__(3)]
```

when the target has its own conversion for the whole collection, that is used instead

### what is not converted

the elements of an existing collection are not converted:

```by
cs: list[Celsius] = [...]
report_all(cs)   # error: `list[Celsius]` is not assignable to `list[Fahrenheit]`
```

convert them explicitly:

```by
report_all([Fahrenheit.__from__(c) for c in cs])
```

these are not converted either:

- an argument unpacked with `*` or `**`, or an element unpacked into a literal, `[c, *cs]`
- the targets of an unpacking, `x, y = ...`
- the value of a chained assignment, `x = y = c`
- an argument of an overloaded function
- an argument whose parameter's type is a type variable that is solved from it

an argument of a union of functions is converted when one of them takes a type that all the
others take too:

```by
def report(f: ((Fahrenheit) -> None) | ((object) -> None), c: Celsius):
    f(c)  # converted to `Fahrenheit`
```

a union target is converted through any member, so `x: Fahrenheit? = c` works. a value whose
type is a union is converted only when every member declares `__into__`

only one conversion is applied. if `A` converts to `B` and `B` converts to `C`, an `A` is not
accepted where a `C` is expected

## ambiguity

when more than one conversion applies, or a conversion and a
[conformance](extensions.md#conformance), it is an error (`ambiguous-conversion`):

```by
class B:
    def __into__(self) -> A:
        return A()

class A:
    @classmethod
    def __from__(cls, value: B) -> Self:
        return cls()

def takes_a(a: A): ...

takes_a(B())    # error: `A.__from__` and `B.__into__` both apply
```

remove one of them, or convert explicitly

## lowering

the call is written around the expression:

| method     | source          | python                       |
| ---------- | --------------- | ---------------------------- |
| `__from__` | `f(c)`          | `f(Fahrenheit.__from__(c))`  |
| `__of__`   | `v: Vec3 = [1]` | `v: Vec3 = Vec3.__of__([1])` |
| `__into__` | `f(c)`          | `f((c).__into__())`          |

when the target class is defined in another module, the transpiled python imports it under
another name:

```python
from temperatures import Fahrenheit as _by_conv__temperatures__Fahrenheit
```

transpiling fails when a local variable shadows the target class between the conversion and
the class's definition:

```by
def use(c: Celsius) -> None:
    Fahrenheit = 3
    report(c)   # error: `Fahrenheit` is shadowed here
```

it also fails when a conversion runs while the module is being imported and comes before the
target class, which is possible with a [forward reference](forward-references.md). move the
class above the conversion

reverse transpiling keeps the calls. `Fahrenheit.__from__(c)` and `c.__into__()` are valid
basedpython

## diagnostics

- `invalid-conversion`: a conversion method is declared incorrectly. `__from__` and `__of__`
    have to be class methods that take one value and return the class. `__into__` has to be an
    instance method with no parameters and no overloads
- `ambiguous-conversion`: more than one conversion applies

both are errors by default. a value that needs an incorrectly declared conversion also has its
usual assignment error
