# extensions

an extension adds methods and computed properties to an existing type without subclassing it. the
extended type's own type parameters are in scope under the names its declaration bound (`Element` on
`list`)

## a method on a builtin reuses its type parameter

```by
extension list:
    def second(self) -> Element:
        return self[1]

xs = [1, 2, 3]
reveal_type(xs.second())  # revealed: int

names = ["a", "b"]
reveal_type(names.second())  # revealed: str
```

## `self` in the body is `Self`, bounded by the extended type

`self` is typed the way it is in a method the class declares itself: as `Self`, whose bound is the
extended type. everything the extended type has is available on it

```by
extension list:
    def first_or(self, default: Element) -> Element:
        reveal_type(self)  # revealed: Self
        if len(self) > 0:
            return self[0]
        return default
```

so a method that hands back `self` hands back the receiver's own type, including a subclass and the
receiver's type arguments

```by
class Shape: ...
class Square(Shape): ...

extension Shape:
    def itself(self):
        return self

reveal_type(Shape().itself())  # revealed: Shape
reveal_type(Square().itself())  # revealed: Square

extension list:
    def same(self):
        return self

reveal_type([1].same())  # revealed: list[int]
```

a conditional extension's `Self` is bounded by the extended type at its bracket bound, and a
subclass of the extended type is still the receiver it hands back

```by
class Flags[T](list[T]): ...

extension list[Element: int]:
    def same_ints(self):
        return self

reveal_type(Flags[bool]().same_ints())  # revealed: Flags[bool]
reveal_type([True].same_ints())  # revealed: list[bool]
```

## a method may declare its own fresh type parameters

```by
extension list:
    def pair[R](self, other: R) -> tuple[Element, R]:
        return (self[0], other)

xs = [1, 2]
reveal_type(xs.pair("a"))  # revealed: (int, "a")
```

## a method may read its own type parameter

Reading a type parameter as a value reifies it, on an extension's method as on any function. A call
gives the type argument it infers or is written with. One written through an optional chain is given
where the receiver is present.

```by
extension str:
    def kind[T](self, x: T) -> object:
        return T

def inferred(number: int) -> object:
    return "a".kind(number)

def through(text: str?) -> object:
    return text?.kind[int](1)

assert inferred(1) == int
assert "a".kind[str]("b") == str
assert ("a".kind)[int](1) == int

bound = "a".kind[int]
assert bound(1) == int

assert through("a") == int
assert through(None) is None
```

## a method may forward its own type parameter

```by
class Box[T]:
    init(let item: T)

extension str:
    def boxed[T](self, item: T) -> Box[T]:
        return Box(item)

def boxed(number: int):
    box = "a".boxed(number)
    reveal_type(box)  # revealed: Box[int]
    assert box is Box[int]

boxed(1)
```

## a parameter may be `local` or `once`

```by
extension str:
    def each(self, local times: int, once f: (str) -> None):
        f(self * times)

seen: list[str] = []
"ab".each(2):
    seen.append(it)
assert seen == ["abab"]
```

## a method may say how its result is treated

```by
extension str:
    @ignorable_return_value
    def shown(self) -> int:
        return len(self)

    @must_use_return_value
    static def made() -> int:
        return 1

"ab".shown()
assert str.made() == 1
```

## a method may have a `raises` clause

```by
extension int:
    def checked(self) -> int raises ValueError:
        if self > 2:
            raise ValueError("big")
        return self

assert (2).checked() == 2
```

## extensions on a first-party class

```by
class Stack[T]:
    def __init__(self, items: list[T]) -> None:
        self.items = items

extension Stack:
    def peek(self) -> T:
        return self.items[-1]

s = Stack([1, 2, 3])
reveal_type(s.peek())  # revealed: int
```

## conditional extensions constrain the receiver

a bound on a reused parameter narrows where the extension applies

```by
extension list[Element: int]:
    def total(self) -> int:
        return sum(self)

ints = [1, 2, 3]
reveal_type(ints.total())  # revealed: int

flags = [True, False]
reveal_type(flags.total())  # revealed: int

words = ["a", "b"]
words.total()  # error: [missing-attribute]
```

## computed properties

```by
extension str:
    @property
    def shouty(self) -> str:
        return self.upper()

greeting = "hello"
reveal_type(greeting.shouty)  # revealed: str
```

## `static def` and `class def` members resolve on the class object

```by
extension str:
    static def joined(parts: list[str]) -> str:
        return "-".join(parts)

    class def empty(cls) -> str:
        return cls()

reveal_type(str.joined(["a", "b"]))  # revealed: str
reveal_type(str.empty())  # revealed: str
```

## a `type[…]` receiver is a class object too

A parameter annotated `type[C]` holds a class object just as much as the name `C` does, so it
reaches the same `static def` and `class def` members.

```by
class Widget:
    pass

extension Widget:
    static def joined(parts: list[str]) -> str:
        return "-".join(parts)

    class def empty(cls) -> Widget:
        return cls()

    def label(self) -> str:
        return "instance"

def f(t: type[Widget]):
    reveal_type(t.joined(["a", "b"]))  # revealed: str
    reveal_type(t.empty())  # revealed: Widget
```

An instance member stays unreachable through it, exactly as it is through the class itself.

```by
class Gadget:
    pass

extension Gadget:
    def label(self) -> str:
        return "instance"

def f(t: type[Gadget]):
    # error: [missing-attribute]
    t.label()
```

A subclass of the extended class reaches it as well, because `type[C]` covers every subclass of `C`.

```by
class Base:
    pass

class Derived(Base):
    pass

extension Base:
    class def make(cls) -> Base:
        return cls()

def f(t: type[Derived]):
    reveal_type(t.make())  # revealed: Base
```

## extensions never shadow declared members

```by
class Widget:
    def label(self) -> str:
        return "real"

extension Widget:
    def label(self) -> int:
        return 0

w = Widget()
reveal_type(w.label())  # revealed: str
```

## importing a module makes its extensions applicable

`ext.by`:

```by
extension list:
    def second(self) -> Element:
        return self[1]
```

`main.by`:

```by
import ext

xs = [1, 2, 3]
reveal_type(xs.second())  # revealed: int
```

## without the import, the extension does not apply

`ext.by`:

```by
extension list:
    def second(self) -> Element:
        return self[1]
```

`main.by`:

```by
xs = [1, 2, 3]
xs.second()  # error: [missing-attribute]
```

## an ambiguous member is an error

```by
extension list:
    def twice(self) -> Element:
        return self[0]

extension list:
    def twice(self) -> Element:
        return self[1]

xs = [1, 2]
xs.twice()  # error: [ambiguous-extension-member]
```

## invalid declarations

the extended name must resolve to a class

```by
extension missing:  # error: [invalid-extension]
    def m(self) -> int:
        return 0
```

such an extension extends nothing, so its `self` is gradual rather than a source of further errors

```by
extension absent:  # error: [invalid-extension]
    def m(self):
        reveal_type(self)  # revealed: Unknown
        return self.anything
```

bracket parameters must reuse names the extended type declares

```by
extension list[T: int]:  # error: [invalid-extension]
    def total(self) -> int:
        return 0
```

an extension adds behaviour, not state

```by
extension list:
    count = 0  # error: [invalid-extension]
```

## an accessor-block property

a computed property may be written as an accessor block rather than a decorated `def`.

```by
class Box: ...

extension Box:
    let size: int
        get() = 1

reveal_type(Box().size)  # revealed: int
```

## a `static let` property reads off the class

a class-level computed property needs no descriptor here: the access site is rewritten, so the
backing function simply receives the class. it answers on an instance receiver too.

```by
class Widget: ...

extension Widget:
    static let kind: str
        get() = "widget"

reveal_type(Widget.kind)  # revealed: str
reveal_type(Widget().kind)  # revealed: str
```

## a `static let` property receives the extended class

```by
class Thing: ...

extension Thing:
    static let name: str
        get() = cls.__name__

reveal_type(Thing.name)  # revealed: str
```

## an instance property is not reachable on the class

only the class-level member kinds answer on a class receiver.

```by
class Crate: ...

extension Crate:
    let size: int
        get() = 1

# error: [missing-attribute]
reveal_type(Crate.size)  # revealed: Unknown
```

## a member is reachable from more than one narrowing statement

resolving an extension declaration infers module-level code, and that inference asks which
extensions apply — a re-entry the query recovers from rather than crashing on.

```by
extension list:
    def tagged(self) -> int:
        return 1

assert [1].tagged()
assert [1].tagged()

reveal_type([1].tagged())  # revealed: int
```

## an extension supplies an operator's dunder

an operator never goes through attribute lookup, so it consults applicable extensions directly. the
precedence is the same one every extension member follows: the operand's own dunder wins.

```by
class Money:
    cents: int

extension Money:
    def __neg__(self) -> Money:
        return self

    def __add__(self, other: Money) -> Money:
        return self

    def __lt__(self, other: Money) -> bool:
        return self.cents < other.cents

def f(a: Money, b: Money) -> None:
    reveal_type(-a)  # revealed: Money
    reveal_type(a + b)  # revealed: Money
    reveal_type(a < b)  # revealed: bool
```

## a reflected binary dunder answers for the right operand

```by
class Money:
    cents: int

extension Money:
    def __radd__(self, other: int) -> Money:
        return self

def f(a: Money) -> None:
    reveal_type(1 + a)  # revealed: Money
```

## a membership test resolves against the container

`a in b` calls `b.__contains__(a)`, and python coerces the result, so the test is a `bool` whatever
the extension declares.

```by
class Wallet:
    held: list[int]

extension Wallet:
    def __contains__(self, m: int) -> int:
        return m

def f(w: Wallet) -> None:
    reveal_type(1 in w)  # revealed: bool
    reveal_type(1 not in w)  # revealed: bool
```

## an operand that does not fit the declared parameter is still an error

```by
class Money:
    cents: int

extension Money:
    def __add__(self, other: Money) -> Money:
        return self

def f(a: Money) -> None:
    a + 1  # error: [unsupported-operator]
```

## an extension does not shadow the operand's own dunder

`str` declares `__add__`, so the extension never answers for it — the ordinary error stands.

```by
extension str:
    def __add__(self, other: int) -> str:
        return self

def f(s: str) -> None:
    s + 1  # error: [unsupported-operator]
```

## an augmented assignment is not rewritten

`a += b` has no lowering to the backing function — rewriting it re-evaluates the target — so the
operator stays unsupported, keeping the checker and the runtime in agreement.

```by
class Money:
    cents: int

extension Money:
    def __add__(self, other: Money) -> Money:
        return self

def f(a: Money, b: Money) -> None:
    a += b  # error: [unsupported-operator]
```

## a comparison chain is not rewritten

```by
class Money:
    cents: int

extension Money:
    def __lt__(self, other: Money) -> bool:
        return True

def f(a: Money, b: Money, c: Money) -> None:
    # error: [unsupported-operator]
    # error: [unsupported-operator]
    a < b < c
```

## an extension member resolves unqualified inside a block

A [trailing lambda](basedpython_trailing_lambda.md) block whose callback declares a receiver puts
that receiver's members in scope unqualified. An extension of the receiver's type supplies members
too, so they resolve the same way — reached last, after the receiver's own.

```by
class Tag:
    name: str

class Doc:
    def div(self, block: Tag.() -> None) -> None:
        block(Tag())

extension Tag:
    def p(self, block: Tag.() -> None) -> None:
        block(self)

    @property
    def label(self) -> str:
        return self.name

def build(doc: Doc) -> None:
    doc.div:
        reveal_type(label)  # revealed: str
        p:
            reveal_type(self)  # revealed: Tag
```

## the receiver's own member still wins

```by
class Tag:
    def label(self) -> int:
        return 1

class Doc:
    def div(self, block: Tag.() -> None) -> None:
        block(Tag())

extension Tag:
    @property
    def label(self) -> str:
        return "x"

def build(doc: Doc) -> None:
    doc.div:
        reveal_type(label)  # revealed: bound method Tag.label() -> int
```
