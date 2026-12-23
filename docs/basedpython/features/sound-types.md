# sound types

when an annotation is missing, the type checker infers a precise type instead of falling back to
`Any` or `Unknown`:

```python
def f(a=1):
    ...

f("nonsense")  # error: `a` is an `int`
```

this breaks python's [gradual guarantee], which says that unannotated code should not cause type
errors

an annotation always takes priority over an inferred type

## options

three options control this. all of them are on by default, and off under the `ty-compatible`
[type checking preset](../configuration.md#the-preset):

| option                         | infers                                                    |
| ------------------------------ | --------------------------------------------------------- |
| `infer-unannotated-signatures` | the types of unannotated parameters                       |
| `return-type-inference`        | return types. the values are `"always"` and `"never"`     |
| `sound-types`                  | the element type of an empty collection literal (`Never`) |

`sound-types = true` turns the other two on as well, unless they are set. `sound-types = false` does
not turn them off:

```toml
[tool.basedpython.analysis]
# a function without a return annotation returns `Unknown`
return-type-inference = "never"
```

### per module

the options can be set for a part of a project with an override. this turns them off everywhere
except in `src/core`:

```toml
[tool.basedpython.analysis]
sound-types = false
infer-unannotated-signatures = false
return-type-inference = "never"

[[tool.basedpython.overrides]]
include = ["src/core/**"]

[tool.basedpython.overrides.analysis]
sound-types = true
```

the settings of the module that declares a function are used, wherever it is called from:

```python
# src/core/lib.py
def f(a=1): ...

# src/legacy/main.py
from core.lib import f
f("wrong")  # error: `f` is declared in `src/core`
```

a function declared in `src/legacy` is not checked in this way, even when `src/core` calls it

## unannotated parameters

an unannotated parameter gets a type parameter of its own, as if it was written with
[`some`](some-parameters.md). this connects the return type to the argument:

```python
def ident(x):
    return x

reveal_type(ident)     # def ident(x) -> x
reveal_type(ident(1))  # Literal[1]
```

its bound is inferred from the default value, from how the body uses it, and from an `assert`. when
none of them gives a bound, the parameter accepts anything

in a `.by` file the inferred bound is shown as an [inline protocol](inline-protocol.md). the comments
below show the signature that `reveal_type` prints there

### a default value

the parameter has the type of its default value:

```python
def f(a=1):
    return a

reveal_type(f())   # Literal[1]
reveal_type(f(2))  # Literal[2]
f("x")             # error: invalid-argument-type
```

- a default of `None` gives no bound, because it usually means that the argument can be left out
- a default of `[]`, `{}` or `()` only accepts an empty collection, so annotate the parameter
- a lambda parameter has the type of its default too: `lambda a=1: a` only accepts an `int`. where
    a callable type is expected, the type comes from there instead

### how the body uses it

an attribute that the body reads has to exist on the argument, and a method that it calls has to
accept the same arguments:

```by
def f(x):
    x.foo()
    return 1
# def f(x: some protocol(def foo(self, /) -> Unknown)) -> 1
```

operators, subscripts, iteration and calls of the parameter itself are included:

```by
def f(s):
    a = s.rstrip("\r\n")
    b = s[:5]
# def f(s: some protocol(def __getitem__(self, slice[None, 5, None], /) -> Unknown; def rstrip(self, str, /) -> Unknown))

def total(xs):
    for x in xs:
        x.bit_length()
# def total(xs: some protocol(def __iter__(self, /) -> protocol(def __next__(self, /) -> protocol(def bit_length(self, /) -> Unknown))))
```

so are values that are passed on, assigned to an annotated variable, or returned from a function
with a return annotation:

```by
def takes_int(a: int): ...

def f(x):
    takes_int(x)
# def f(x: some int)

def g(x):
    a: int = x.foo()
    return x
# def g(x: some protocol(def foo(self, /) -> int)) -> x

def h(x) -> str:
    return x
# def h(x: some str) -> str
```

### an `assert`

an `assert` at the top level of the body gives a bound. a test in an `if` does not:

```python
def f(x):
    assert isinstance(x, int)
    return x

f("a")  # error: invalid-argument-type
```

### uses that give no bound

these uses are ignored:

- `in`, `await`, `async for`, `with`, `raise`, `match`, `del x.a`, and assigning to an attribute
- a call with unpacked arguments, `x.foo(*args)`
- passing the parameter to a function whose own parameter is unannotated
- a use where the parameter has been narrowed, for example by an `if`
- a use where any object is accepted, such as `print(x)`, `f"{x}"` or `if x`

the parameter accepts anything when:

- it is assigned to in the body

- it is the right operand of an operator, as in `2 * r`, even if there are other uses. python calls
    a method of `r` only when the left operand does not support the operation, so the type of `r` is
    not known:

    ```python
    def area(r):
        a = r.bit_length()
        return 2 * r
    # def area(r)
    ```

- its uses contradict each other, such as assigning it to both an `int` and a `str`

when the body calls a method with a different number of arguments in different places, the method
only has to exist

## unannotated return types

the return type is the union of the types that the body returns, and `None` if the end of the body
can be reached:

```python
def f():
    return 1

reveal_type(f())  # Literal[1]
```

- an empty body returns `None`. this includes stubs, protocol members and abstract methods

- a body that never finishes returns `Never`: it always raises, loops forever, or calls a function
    that returns `Never`

- a generator returns a `GeneratorType`. the send type is `Unknown`:

    ```python
    def gen():
        yield 1
        return "done"

    reveal_type(gen())  # GeneratorType[Literal[1], Unknown, Literal["done"]]
    ```

the code after a call that returns `Never` is [unreachable](editor.md#unreachable-code):

```python
import sys

def die():
    sys.exit(1)

def f() -> int:
    die()  # ok, the end of `f` cannot be reached
```

the return type of a recursive function comes from the calls that do not recurse. when a function
wraps its own result, the part that repeats is shown as `Divergent`:

```python
def fact(n: int):
    if n < 2:
        return 1
    return n * fact(n - 1)

reveal_type(fact(5))  # int

def recur(a):
    return [recur(b) for b in a]

reveal_type(recur([]))  # list[Divergent]
```

a class declared in the function is returned as `type[C]`, because it is a new class each time the
function runs:

```python
def make():
    class Point:
        x: int
    return Point

reveal_type(make())            # type[Point]
reveal_type(make() is make())  # bool
reveal_type(make()())          # Point
```

the return type can refer to a parameter:

```by
def f(x="asdf"):
    return x.startswith("foo")

reveal_type(f)            # def f(x: some str = "asdf") -> x.startswith("foo")
reveal_type(f("foobar"))  # True
```

a function that returns a test of its argument is inferred as a [type guard](type-is.md)

### narrowed attributes

when an attribute of the returned value has been narrowed, the return type includes it:

```by
class Config:
    debug: object

def checked(c: Config):
    assert isinstance(c.debug, bool)
    return c
# def checked(c: Config) -> Config & protocol(let debug: bool)

reveal_type(checked(Config()).debug)  # bool
```

the narrowing has to apply where the value is returned. assigning to the attribute first removes it
as with any narrowing of an attribute, a later change to the attribute is not noticed

a narrowed attribute also counts when the value is used as a protocol:

```by
protocol HasCount:
    let count: int

class Row:
    init(let count: object)

def f(row: Row):
    if row.count is int:
        counted: HasCount = row  # ok
```

this does not work for a protocol that can write the attribute

### redundant `-> None`

a `-> None` annotation that does not change the return type is reported
(`redundant-return-annotation`):

```python
def f() -> None:  # warning: redundant `-> None`
    print("hi")
```

it is not reported where the inferred type would be different:

```python
def f() -> None:  # ok, it would be `Never`
    raise ValueError

class Base:
    def m(self) -> int | None: ...

class Sub(Base):
    @override
    def m(self) -> None:  # ok, it would be `int | None`
        print("hi")
```

nothing is reported when `return-type-inference` is `"never"`

## unannotated overrides

a method that overrides another one inherits its parameter types and return type:

```python
class Base:
    def m(self, a: int, b: str = "x") -> bytes:
        return b""

class Sub(Base):
    @override
    def m(self, a, b="y"):
        reveal_type(a)  # int
        reveal_type(b)  # str
        return b""

Sub().m("nope")  # error: invalid-argument-type
```

`Protocol` members and abstract methods count as base methods. a [pytest](../frameworks/pytest.md)
fixture method does not inherit types

see [inherited parameter types](inherited-parameter-types.md) for how parameters are matched

## bare `ClassVar`

a `ClassVar` without a type has the type of its value:

```python
class C:
    x: ClassVar = 1  # int
```

## empty collections

an empty collection literal has the element type `Never`, so for a `def first[T](x: list[T]) -> T`,
the type of `first([])` is `Never`. see also
[precise unsolved type variables](precise-unsolved-typevars.md)

## limitations

these types are still gradual:

- `*args` and `**kwargs` without an annotation are `tuple[Unknown, ...]` and `dict[str, Unknown]`, and
    a call that passes on `**kwargs` is not checked
- a lambda parameter without a default
- a function under an unannotated decorator that returns a `*args, **kwargs` wrapper is
    `(...) -> Unknown`
- `[None]` is `list[None | Unknown]`
- a value that is `Any` in a stub, such as the result of `json.loads`

[gradual guarantee]: https://typing.python.org/en/latest/spec/concepts.html#the-gradual-guarantee
