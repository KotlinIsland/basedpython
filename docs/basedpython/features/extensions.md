# extensions

an extension adds methods and computed properties to an existing type, including a builtin
one. it can also declare that the type [conforms to a protocol](#conformance):

```by
extension list:
    def second(self) -> Element:
        return self[1]

print(["a", "b"].second())  # b
```

`second` is available on every `list` in this file, and in every file that
[imports this module](#implicit-imports)

## type parameters

the type parameters of the extended type are in scope under the names its declaration gave
them:

```by
class Stack[T]:
    items: list[T] = []

extension Stack:
    def peek(self) -> T:
        return self.items[-1]
```

builtin types use the names from the basedpython typeshed, such as `list[Element]`,
`dict[Key, Value]` and `set[Element]`:

```by
extension dict:
    def first_value(self) -> Value:
        return next(iter(self.values()))
```

a method can also declare type parameters of its own:

```by
extension list:
    def first_or[R](self, default: R) -> Element | R:
        return self[0] if self else default
```

## conditional extensions

a bound on a type parameter of the extended type limits which receivers the extension applies
to:

```by
extension list[Element: int]:
    def total(self) -> int:
        return sum(self)
```

`total` is available on `list[int]` and `list[bool]`, but not on `list[str]`

the bracket can only name type parameters that the extended type declares
(`invalid-extension`). the ones that are left out have no bound

## what an extension can add

an extension can add methods, `class def` and `static def` methods, and computed
[properties](properties.md). a stored field is an error (`invalid-extension`)

```by
extension str:
    @property
    def shouty(self) -> str:
        return self.upper()
```

a property can also be written as an accessor block, including a class-level `static let`:

```by
class Widget: ...

extension Widget:
    let size: int
        get() = 1
    static let kind: str
        get() = "widget"

print(Widget().size, Widget.kind)  # 1 widget
```

a member that the type itself declares always takes priority over an extension member of the
same name

## operators

an extension can add an operator by defining its dunder method:

```by
class Money:
    init(let cents: int)

extension Money:
    def __add__(self, other: Money) -> Money:
        return Money(self.cents + other.cents)

    def __neg__(self) -> Money:
        return Money(-self.cents)

    def __lt__(self, other: Money) -> bool:
        return self.cents < other.cents
```

`a + b`, `-a` and `a < b` are then allowed. each becomes a call of the extension function, as
in `_by_ext__Money____add__(a, b)`

these operators are supported:

| form                              | dunder                                             |
| --------------------------------- | -------------------------------------------------- |
| `-a`, `+a`, `~a`                  | `__neg__`, `__pos__`, `__invert__`                 |
| `a + b` and every binary operator | `__add__` …, and the reflected `__radd__` … on `b` |
| `a < b`, `a == b`, …              | `__lt__`, `__eq__`, …                              |
| `a in b`, `a not in b`            | `__contains__` on `b`                              |

these are not supported, and are reported as an unsupported operation:

- a chain of comparisons that an extension supplies, such as `a < b < c`. write two
    comparisons joined with `and`
- an augmented assignment, such as `a += b`. write `a = a + b`
- the syntax for any other dunder, such as `with a:` for `__enter__` or `for x in a:` for
    `__iter__`. the method can still be called by name

## conversions

an extension can also define the [conversion dunders](conversions.md), which are called
implicitly where a value is converted:

```by
from pathlib import Path

extension Path:
    class def __of__(cls, value: str) -> Path:
        return Path(value)

p: Path = "/tmp/x"
```

see [conversions from an extension](conversions.md#conversions-from-an-extension)

## members in a trailing lambda block

in a [trailing lambda](trailing-lambdas.md) block with an
[implicit receiver](implicit-receivers.md), the members of the receiver can be used without
`self.`. this includes members from an extension:

```by
class Tag:
    def text(self, value: str):
        print(value)

    def div(self, block: Tag.() -> None):
        block(self)

extension Tag:
    def p(self, block: Tag.() -> None):
        block(self)

doc = Tag()

doc.div:
    p:  # the extension member
        text("hello")
```

the receiver's own members, and any name defined in an enclosing scope, take priority over an
extension member

## conformance

an argument list on an extension declares that the type *conforms* to those protocols:

```by
protocol Show:
    def show(self) -> str

extension str(Show):
    override def show(self) -> str:
        return self

def render(value: Show) -> str:
    return value.show()

render("hi")
```

the protocol and the type can both come from other packages. only a protocol is allowed here,
so an abstract class is an error (`invalid-conformance`)

### what has to be supplied

each member that the protocol declares has to come from one of these:

- the conformance block
- a default, from an [extension of the protocol](#extending-a-protocol)
- the type itself

a missing member is an error at the header (`invalid-conformance`)

the block can also add members that the protocol does not declare. they are ordinary extension
members

### extending a protocol

an extension of a protocol adds its members to every type that conforms to the protocol:

```by
protocol Show:
    def show(self) -> str

extension Show:
    def shout(self) -> str:
        return self.show().upper()

extension str(Show):
    override def show(self) -> str:
        return self

print("hi".shout())  # HI
```

when the extension defines a member that the protocol declares, that member is the default for
conforming types that do not supply their own

### the type test

`is` is true for a value whose type conforms to the protocol:

```by
def describe(value: object) -> str:
    if value is Show:
        return value.shout()
    return ""

print(describe("hi"))  # HI
```

the value is not wrapped or copied: `value` is the same object inside the branch

### restrictions on a conformance

each of these is an error (`invalid-conformance`):

- a bound on a type parameter, such as `extension list[Element: int](Show)`. conformance is
    recorded for the class, without its type arguments. put the members in a bounded extension,
    and declare the conformance without a bound
- a dunder method in the block. a type that already has the dunder can conform to a protocol
    that declares it
- a protocol or type that is declared further down the file
- a second conformance of the same type to the same protocol, in the same file or in one that
    it imports

## implicit imports

importing a module makes all of its extensions and conformances available in the file. there
is no need to import them by name:

```by
import texttools  # has an extension of `str` with a `dedented` method

greeting = "  hello"
print(greeting.dedented())
```

`from texttools import something` has the same effect. so does an import inside a function,
which applies to the whole file

only a direct import counts. a file that imports `texttools` through another module does not
get its extensions

an import that is only needed for its extensions is not reported as
[unused](unused-imports.md)

a module that declares a conformance is imported eagerly, and not
[lazily](lazy-imports.md), because the conformance is registered when the module runs

## transpilation

each extension member becomes a function at module level that takes the receiver as its first
parameter. it has no annotations, and a comment records the original header:

```by
extension list:
    def second(self) -> Element:
        return self[1]

xs = [1, 2]
x = xs.second()
```

transpiles to:

```python
def _by_ext__list__second(self):  # basedpython: extension method list
    return self[1]

xs = [1, 2]
x = _by_ext__list__second(xs)
```

- a property becomes a call too: `name.shouty` is `_by_ext__str__shouty(name)`
- a `static let` property takes the class: `Widget.kind` is `_by_ext__Widget__kind(Widget)`,
    and `Widget().kind` is `_by_ext__Widget__kind(type(Widget()))`
- a method that is not called becomes a `functools.partial`: `xs.second` is
    `functools.partial(_by_ext__list__second, xs)`
- a second extension of the same type in one module gets a number, as in
    `_by_ext2__list__third`. the number is also used when the module already defines the name
- a method that uses its own type parameter as a value takes its type arguments like any other
    [reified function](types-at-runtime.md#reified-type-parameters-of-a-function): `"a".kind[int](1)` is
    `_by_ext__str__kind[int]("a", 1)`

a member from another module is imported from there:

```by
import texttools

print("  hello".dedented())
```

transpiles to:

```python
from texttools import _by_ext__str__dedented
import texttools

print(_by_ext__str__dedented("  hello"))
```

### conformances

a conformance also registers its members when the module is imported:

```by
extension str(Show):
    override def show(self) -> str:
        return self
```

transpiles to:

```python
def _by_ext__str__show(self):  # basedpython: extension method str(Show)
    return self

_by_conform(Show, str, {"show": _by_ext__str__show})
```

in a project that declares a conformance, a protocol member that is used on a value typed as a
protocol is looked up at runtime. it falls back to the value's own attribute:

```by
def render(value: Show) -> str:
    return value.show()
```

transpiles to:

```python
def render(value: Show) -> str:
    return _by_witness(value, Show, "show")()
```

where the concrete type is known, as in `"hi".show()`, the call goes directly to the extension
function

## converting python

`by transpile --reverse` turns a function with an `# basedpython: extension` comment back into
an `extension` block, and calls of it in the same file back into method calls. a function
without the comment, and a call of a function imported from another module, are left as they are

## limitations

- an extension member is not found on a union, even when every member of the union has it
- a conforming type is accepted where a value is checked against a declared type, such as an
    argument, an assignment or an element of a list literal. an existing generic is not
    converted: a `list[str]` is not a `list[Show]`, even when `str` conforms to `Show`
- when two modules that do not import each other declare the same conformance, and a third file
    imports both, nothing is reported. the module imported last is used
- a protocol member cannot be used through an optional chain (`value?.show()`), or assigned
    through the protocol
