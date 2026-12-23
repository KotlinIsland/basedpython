# operator dispatch

when an operator method cannot handle its operand, python tries the next one. for example, it
tries `__add__` after `__iadd__`. the type checker follows the same steps:

```python
class Foo:
    def __iadd__(self, other: int) -> int: ...
    def __add__(self, other: str) -> str: ...

foo = Foo()
foo += "a"  # `__iadd__` does not take a `str`, so this is `foo.__add__("a")`
reveal_type(foo)  # str

xs: list[int] = [1, 2, 3]
xs += ["a"]  # error: [unsupported-operator]
```

`list.__iadd__` accepts any iterable when the program runs, so `xs += ["a"]` would add a `str` to
a `list[int]`. python does not try `list.__add__` for it

this applies to binary operators, augmented assignment and comparisons

## which operands a method takes

a method can only test the class of its operand, and not its type arguments. there are three
cases for an operand:

| operand                                          | result                            |
| ------------------------------------------------ | --------------------------------- |
| it matches the annotation                        | the method is called              |
| its class matches, and its type arguments do not | an error (`unsupported-operator`) |
| its class does not match                         | python tries the next method      |

if there is no next method, the operation is an error. `==` and `!=` compare by identity instead

```python
class V[T]:
    items: list[T]

    def __add__(self, other: "V[T]") -> "V[T]": ...
    def __radd__(self, other: object) -> str: ...

def f(a: V[int], b: V[str]):
    a + b  # error: `__add__` is called with any `V`
```

the class that is tested, for each kind of annotation:

- a literal, `None` or a protocol is tested as it is
- for a type variable, it is the bound of the type variable. in a class `Box[T]`, the method
    `__add__(self, other: T)` is called with every operand
- for a union, each part of it is tested. each part of a union operand is also handled separately
- for an overloaded method, it is the classes of all the overloads:

```python
class C:
    @overload
    def __add__(self, other: int) -> int: ...
    @overload
    def __add__(self, other: list[int]) -> str: ...

def f(c: C, strings: list[str]):
    c + strings  # error: the second overload is called with any `list`
```

when the left operand is a union, each part of it is handled separately. `x + 1.0` is a `float`
when `x` is an `int | float`

### an operand that may match

a class can inherit from two unrelated classes, so a value of one can also be a value of the
other. the result is then either of the two:

```by
class Money: ...

class Wallet:
    def __add__(self, other: Money) -> int: ...

class Coupon:
    def __radd__(self, other: object) -> str: ...

class MoneyCoupon(Coupon, Money): ...

def f(w: Wallet, c: Coupon):
    reveal_type(w + c)  # int | str
```

this is not possible, and only the second method is used, when:

- the operand has an exact type, such as `c: final Coupon` or the value of `Coupon()` in a `.by`
    file
- its class is `@final`, or it is a literal
- both classes are a `@disjoint_base` ([PEP 800](https://peps.python.org/pep-0800/))
- the classes have different memory layouts, such as `int` and `float`

in a `.py` file, this only applies to a method that is
[checked](#a-py-dunder-tests-its-operand-itself)

## in a basedpython file

an operator method in a `.by` file tests its operand before the body runs:

```by
class A:
    def __add__(self, other: int) -> int:
        return other + 1
```

transpiles to:

```python
class A:
    def __add__(self, other: int) -> int:
        if not isinstance(other, int): return NotImplemented
        return other + 1
```

the test is the same as for [`other is int`](types-at-runtime.md#type-tests)

- an `override` without an annotation uses the type from the method that it overrides
- an operand of type `object`, or without any type, is not tested
- the methods of a protocol are not tested
- an annotation that cannot be tested at runtime is an error (`erased-type-check`). examples are
    a `typing` protocol without `@runtime_checkable`, and a class that is only imported under
    `if TYPE_CHECKING:`

```by
from typing import Protocol

class HasX(Protocol):
    x: int

class A:
    def __add__(self, other: HasX) -> int:  # error: [erased-type-check]
        return other.x
```

### methods without the test

the test is only added to an ordinary `def` in a class body. these are called with any operand,
so an operand that they do not accept is an error (`unsupported-operator`):

- a decorated method, including a `@staticmethod` or `@classmethod`
- an `async def` or a generator
- a method that takes its operand in `*args`
- a function that is assigned to the name, as in `__add__ = add`
- a method of an [extension](extensions.md)

## a `.py` dunder tests its operand itself

in a `.py` file, the method has to contain the test. until then, the operand can be anything:

```python
class Money:
    def __add__(self, other: "Money") -> "Money":
        reveal_type(other)  # object
        if not isinstance(other, Money):
            return NotImplemented
        reveal_type(other)  # Money
        return Money()
```

returning or raising before the operand is tested is an error (`unguarded-operand`):

```python
class Bad:
    def __add__(self, other: int) -> int:
        return 1  # error: [unguarded-operand]
```

this includes reaching the end of the method, and an `assert` that can fail. an operand of type
`object`, or without an annotation, does not need a test

to turn this off:

```toml
[tool.basedpython.analysis]
checked-operator-operands = false
```

it is on by default, and off with the `ty-compatible`
[preset](../configuration.md#the-preset)

## rejecting by value

a method can also reject an operand because of its value. it then has `NotImplementedType` in its
return type:

```python
from types import NotImplementedType

class Small:
    def __add__(self, other: int) -> int | NotImplementedType:
        if not isinstance(other, int) or other > 1:
            return NotImplemented
        return 0

Small() + 1  # error: [unsupported-operator]
```

the operation can then use the next method as well:

- for a binary operator, the reflected method of the other operand, if the operands have
    different types. it is an error if there is none that takes the operand
- for an augmented assignment, the binary method
- for `==` and `!=`, a comparison by identity

the type of the operation never includes `NotImplementedType`

in a checked `.py` file, only the operands that reach a `return NotImplemented` are affected:

```python
from types import NotImplementedType
from typing import final

@final
class Money:
    def __add__(self, other: "Money | int") -> "Money | NotImplementedType":
        if isinstance(other, int):
            if other == 0:
                return self
            return NotImplemented
        if not isinstance(other, Money):
            return NotImplemented
        return Money()

Money() + Money()  # Money
Money() + 1  # error: [unsupported-operator]
```

without `@final`, `Money() + Money()` is an error too, because a subclass of `Money` can
[also be an `int`](#an-operand-that-may-match)

### declaring it

`return NotImplemented` without `NotImplementedType` in the return type is an error:

```by
class A:
    def __add__(self, other: int) -> int:
        return NotImplemented  # error: [invalid-explicit-return]
```

the same applies in a checked `.py` file, except when the operand has the wrong class:

```python
class A:
    def __add__(self, other: int) -> int:
        if not isinstance(other, int):
            return NotImplemented
        return NotImplemented  # error: [invalid-explicit-return]
```

in other `.py` files it is always accepted

## overriding operators

a subclass can change which method python calls for an operation. a class that changes the type of
the operation in this way is an error (`invalid-operator-override`)

### reflected methods

python calls the reflected method of the right operand first when its class is a subclass of the
left one. it has to return the same type as the method of the base class:

```by
class A:
    def __add__(self, other: object) -> int: ...

class B(A):
    def __radd__(self, other: object) -> str: ...  # error: [invalid-operator-override]

def f(a1: A, a2: A):
    reveal_type(a1 + a2)  # int
```

- a reflected method that does not take an `A` is accepted, such as
    `__radd__(self, other: int)`
- an inherited reflected method is checked too, as in `class Both(Mixin, A)`
- for comparisons, `__lt__` and `__gt__` of one class have to agree, unless the class is
    `@final`

in a `.py` file this is only checked with `checked-operator-operands`

### in-place methods

a class that adds an `__iadd__` to a base class without one has to be compatible with the
`__add__` of the base class:

```by
class Foo:
    def __add__(self, x: str) -> str: ...

class Bar(Foo):
    def __iadd__(self, x: object) -> int: ...  # error: [invalid-operator-override]

def f(x: Foo):
    foo = x
    foo += "a"
    reveal_type(foo)  # str
```

the `__iadd__` can take fewer classes, because python calls `__add__` for the others. it cannot
take the same class with different type arguments:

```by
class Vec:
    def __add__(self, other: Vec) -> Vec: ...

class MutableVec(Vec):
    def __iadd__(self, other: MutableVec) -> Self: ...  # ok

class Items:
    def __add__(self, other: list[int]) -> int: ...

class StrItems(Items):
    def __iadd__(self, other: list[str]) -> int: ...  # error: [invalid-operator-override]
```

if the `__add__` of the base class returns `Self`, the `__iadd__` has to return `Self` too

### wider parameters

an override of an operator method cannot take more operands than the method of the base class:

```by
@final
class S:
    def __radd__(self, other: object) -> str: ...

class A:
    def __add__(self, other: int) -> int: ...

class Wide(A):
    override def __add__(self, other: object) -> int: ...  # error: [invalid-operator-override]

def f(a: A, s: S):
    reveal_type(a + s)  # str
```

### `__eq__` and `__ne__`

an override of `__eq__` or `__ne__` can take fewer operands. other operands are compared by
identity:

```by
class Point:
    let x: int = 0

    override def __eq__(self, other: Point) -> bool:
        return self.x == other.x

Point() == 1  # `bool`
```

the return type has to be compatible with the method that it overrides. for other operators, and
in a `.py` file without `checked-operator-operands`, an override that takes fewer operands is an
error (`incompatible-method-override`)

## what is not reported

- a method that is only defined on a subclass. in `o + t` with `o: object`, a subclass of
    `object` can have an `__add__`. the same applies to an `__iadd__` on a class that matches a
    protocol without one
- classes of the standard library, such as `MutableSet.__ior__`, and classes that inherit such a
    method
- some differences between an `__iadd__` and an overloaded or generic `__add__` of the base class

a `dataclass(order=True)` that inherits from a class with its own `__lt__` is reported, although
its comparisons reject other classes
