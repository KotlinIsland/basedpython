# basedpython: `Overlapping` — overlap-checked input on a covariant typevar

`basedpython_extensions.Overlapping[Key]` is a "safe variance" escape hatch for input positions. It
lets a covariant class take a `Key` argument without giving up covariance:

- at the call site, an argument is accepted iff it is *not disjoint from* `Key` (its type overlaps
    `Key`). so a provably-unrelated argument is rejected, but a could-be-a-`Key` argument is allowed
- inside the body, the parameter is seen as `Key`'s upper bound, so the consumed value can never be
    written back into `Key`-typed covariant storage

```toml
[environment]
python-version = "3.12"
```

## the `__contains__` use case

```py
from _basedpython_extensions import Overlapping

class Mapping[Key, Value]:
    def __contains__(self, key: Overlapping[Key]) -> bool:
        reveal_type(key)  # revealed: object
        return True

def f(m: Mapping[int, object]):
    1 in m  # ok — `int` overlaps `int`
    object() in m  # ok — `object` overlaps `int` (it could be an `int`)
    # error: [unsupported-operator]
    "a" in m  # `str` is disjoint from `int`
```

## a direct method call is checked the same way

```py
from _basedpython_extensions import Overlapping

class Mapping[Key, Value]:
    def __contains__(self, key: Overlapping[Key]) -> bool:
        return True

def f(m: Mapping[int, object]):
    m.__contains__(1)  # ok
    m.__contains__(object())  # ok
    # error: [invalid-argument-type]
    m.__contains__("a")
```

## the body is erased to the bound

```py
from _basedpython_extensions import Overlapping

class Box[Key]:
    def consume(self, key: Overlapping[Key]) -> None:
        reveal_type(key)  # revealed: object
```

## a bounded typevar is erased to its bound

```py
from _basedpython_extensions import Overlapping

class Box[Key: int]:
    def consume(self, key: Overlapping[Key]) -> None:
        reveal_type(key)  # revealed: int

def f(b: Box[int]):
    b.consume(1)  # ok — `int` overlaps `int`
    b.consume(True)  # ok — `bool` overlaps `int`
    # error: [invalid-argument-type]
    b.consume("a")
```

an argument has to be one the body can take as well, so `object()`, which overlaps `int`, is
rejected where the body sees `int`

```py
def g(b: Box[int]):
    # error: [invalid-argument-type]
    b.consume(object())
```

so is a key a call solves, where the body sees that key's bound

```py
def bits[T: int](x: Overlapping[T]) -> int:
    return x.bit_length()

# error: [invalid-argument-type]
bits("a")
```

## a type variable inside a key is erased too

the body of a method taking `Overlapping[tuple[Key, Value]]` sees `tuple[object, object]`, so a call
accepts any pair that overlaps `tuple[Key, Value]`

```py
from _basedpython_extensions import Overlapping

class Pairs[Key, Value]:
    def __contains__(self, item: Overlapping[tuple[Key, Value]], /) -> bool:
        reveal_type(item)  # revealed: tuple[object, object]
        return True

def f(pairs: Pairs[int, str], o: object):
    (1, o) in pairs  # ok
    # error: [unsupported-operator]
    ("a", "b") in pairs
```

only where the key is covariant in the type variable: `list[object]` is no supertype of `list[int]`,
nor `(int) -> None` of `(bool) -> None`, so in those keys the type variable is kept

```py
from collections.abc import Callable

class Lists[Key]:
    def has(self, key: Overlapping[list[Key]], /) -> bool:
        reveal_type(key)  # revealed: list[Key@Lists]
        return True

class Callbacks[Key: int]:
    def has(self, key: Overlapping[Callable[[Key], None]], /) -> bool:
        reveal_type(key)  # revealed: (Key@Callbacks, /) -> None
        return True

def takes_bool(x: bool) -> None: ...
def g(lists: Lists[int], callbacks: Callbacks[bool], xs: list[int]):
    lists.has(xs)  # ok
    callbacks.has(takes_bool)  # ok
```

## overlap is exact: a sibling literal is disjoint

`Literal[1]` is not a `bool` (its only inhabitant is the int `1`), so it is disjoint from `bool` and
rejected for a `Box[bool]`:

```py
from _basedpython_extensions import Overlapping

class Box[Key]:
    def consume(self, key: Overlapping[Key]) -> None: ...

def f(b: Box[bool]):
    b.consume(True)  # ok
    # error: [invalid-argument-type]
    b.consume(1)
```

## `Any` always overlaps

```py
from _basedpython_extensions import Overlapping
from typing import Any

class Mapping[Key, Value]:
    def __contains__(self, key: Overlapping[Key]) -> bool:
        return True

def f(m: Mapping[int, object], a: Any):
    a in m  # ok — `Any` overlaps everything
```

## stdlib `dict` lookup uses it too

`dict.__getitem__` and `dict.get` consume the covariant key as `Overlapping[Key]`, so a lookup with
a provably-unrelated key is rejected, consistent with the membership check:

```py
def f(d: dict[int, str]):
    reveal_type(d[1])  # revealed: str
    d[object()]  # ok — object overlaps int
    # error: [invalid-argument-type]
    d["a"]
    d.get(1)  # ok
    # error: [invalid-argument-type]
    d.get("a")
```

that the key's class has an `__eq__` of its own doesn't change it: a `UUID` is no `str`

```py
from uuid import UUID

def g(names: dict[str, int], id: UUID):
    # error: [invalid-argument-type]
    names[id]
    # error: [unsupported-operator]
    id in names
```

A subclass may still override with the bare key type (or its upper bound): an override check reads
an `Overlapping[Key]` parameter of the base as `Key`

```py
class MyDict[Key, Value](dict[Key, Value]):
    def __getitem__(self, key: Key) -> Value:  # ok — compatible override
        raise NotImplementedError
```

this is a hole the design accepts: the base's body would have seen `object`, so a value the override
can't take reaches it wherever the base is used, as `m[object()]` does through a
`Mapping[str, int]`. an override that narrows to anything other than the key is still reported

```py
from collections.abc import Iterator, Mapping

class Names(Mapping[str, int]):
    def __getitem__(self, key: str, /) -> int:  # ok
        raise KeyError(key)

    def __len__(self) -> int:
        return 0

    def __iter__(self) -> Iterator[str]:
        return iter(())

class Lengths(dict[str, int]):
    # error: [incompatible-method-override]
    def __getitem__(self, key: bytes, /) -> int:
        raise KeyError(key)
```

a marker in a union is read as its key the same way

```py
from _basedpython_extensions import Overlapping

class Lookup[Key]:
    def get(self, key: Overlapping[Key] | None = None) -> None: ...

class IntLookup(Lookup[int]):
    def get(self, key: int | None = None) -> None: ...  # ok
```

## the stdlib `Mapping.__contains__` uses it

basedpython's typeshed types `typing.Mapping.__contains__` as `Overlapping[Key]`, so a membership
test against a `Mapping[int, ...]` rejects a provably-unrelated key:

```py
from typing import Mapping

def f(m: Mapping[int, object]):
    1 in m  # ok
    object() in m  # ok
    # error: [unsupported-operator]
    "a" in m
```

## unions overlap if any member does

```py
from _basedpython_extensions import Overlapping

class Mapping[Key, Value]:
    def __contains__(self, key: Overlapping[Key]) -> bool:
        return True

def f(m: Mapping[int | str, object]):
    1 in m  # ok
    "a" in m  # ok
    # error: [unsupported-operator]
    b"x" in m  # `bytes` is disjoint from `int | str`
```

## `Overlapping` relates as what the body sees

outside a call, a parameter `Overlapping[Key]` is the type its body sees, and a call checks overlap
where it is made, not in assignability. a function taking `Overlapping[int]` has a body that sees
`int`, so it and one taking `int` can each stand in for the other, while one taking `object` can
stand in only for it. none of them is equivalent to it: a call checks its argument against `int` for
overlap, which a call of the others does not

```py
from _basedpython_extensions import Overlapping
from ty_extensions import static_assert
from ty_extensions._internal import RegularCallableTypeOf, is_equivalent_to, is_subtype_of

def overlapping(x: Overlapping[int], /) -> bool:
    return True

def anything(x: object, /) -> bool:
    return True

def exact(x: int, /) -> bool:
    return True

static_assert(is_subtype_of(RegularCallableTypeOf[overlapping], RegularCallableTypeOf[exact]))
static_assert(is_subtype_of(RegularCallableTypeOf[exact], RegularCallableTypeOf[overlapping]))
static_assert(is_subtype_of(RegularCallableTypeOf[anything], RegularCallableTypeOf[overlapping]))
static_assert(not is_subtype_of(RegularCallableTypeOf[overlapping], RegularCallableTypeOf[anything]))
static_assert(not is_equivalent_to(RegularCallableTypeOf[overlapping], RegularCallableTypeOf[exact]))
```

used anywhere other than a parameter, it admits only the type itself

```py
# error: [invalid-assignment]
x: Overlapping[int] = object()
```

a union keeps its other members apart from the marker, since a call checks overlap only for what it
admits through the marker: `None` is taken by the union's other member, and `"a"`, taken by neither,
is reported

```py
class Base[K]:
    def opt(self, key: Overlapping[K] | None = None) -> bool:
        reveal_type(key)  # revealed: object
        return key is None

Base[int]().opt(None)  # ok
Base[int]().opt(1)  # ok
# error: [invalid-argument-type]
Base[int]().opt("a")

def either(x: Overlapping[int] | Overlapping[bool]):
    reveal_type(x)  # revealed: int
```

and so does a type alias of one

```py
type MaybeKey[K] = Overlapping[K] | None

class Aliased[K]:
    def opt(self, key: MaybeKey[K] = None) -> None:
        reveal_type(key)  # revealed: object

Aliased[int]().opt(1)  # ok
# error: [invalid-argument-type]
Aliased[int]().opt("a")
```

## a protocol member is checked by what the body sees

a method whose parameter is `Overlapping[Key]` satisfies a protocol member whose parameter takes no
more than the body sees. through the protocol, `"a" in b` is simply `False`

```py
from typing import Protocol
from _basedpython_extensions import Overlapping

class HasContains(Protocol):
    def __contains__(self, x: object, /) -> bool: ...

class HasStrContains(Protocol):
    def __contains__(self, x: str, /) -> bool: ...

class Box[Key]:
    def __contains__(self, key: Overlapping[Key], /) -> bool:
        return True

def check(b: Box[int]):
    x: HasContains = b  # ok
    y: HasStrContains = b  # ok
```

where the body sees the key's bound, a protocol member taking more than that bound is not satisfied

```py
class Bits[Key: int]:
    def __contains__(self, key: Overlapping[Key], /) -> bool:
        return key.bit_length() > 3

def check_bits(b: Bits[int]):
    # error: [invalid-assignment]
    x: HasContains = b
```

two protocols that differ only in the key of an `Overlapping` member are not interchangeable,
because a call checks each against its own key, so a union keeps both

```py
class Keyed[Key](Protocol):
    def __contains__(self, x: Overlapping[Key], /) -> bool: ...

def either(a: Keyed[int], b: Keyed[str], flag: bool):
    x = a if flag else b
    reveal_type(x)  # revealed: Keyed[int] | Keyed[str]
    # error: [unsupported-operator]
    1 in x
```

the stdlib collections take their element as `Overlapping`, so they satisfy such a protocol too.
`str.__contains__` takes a plain `str`, which `object` is not assignable to

```py
a: HasContains = (1, 2)
b: HasContains = [1, 2]
c: HasContains = {1, 2}
d: HasContains = frozenset({1, 2})
e: HasStrContains = (1,)  # ok
# error: [invalid-assignment]
f: HasContains = "ab"
```

## inferring through `Overlapping` solves to the wrapped type

`Overlapping` only marks a parameter; inferring a type variable from a protocol that uses it solves
to the type the marker wraps, whether the argument names the protocol or only matches it

```py
from typing import Protocol
from _basedpython_extensions import Overlapping

class Container[Element](Protocol):
    def has(self, x: Overlapping[Element], /) -> bool: ...

def element[T](items: Container[T]) -> T:
    raise NotImplementedError

class Named[Element](Container[Element]):
    def has(self, x: Overlapping[Element], /) -> bool:
        return True

class Matching[Element]:
    def has(self, x: Overlapping[Element], /) -> bool:
        return True

def f(named: Named[str], matching: Matching[int]):
    reveal_type(element(named))  # revealed: str
    reveal_type(element(matching))  # revealed: int
```

a bound is solved through the key the same way

```py
from collections.abc import Callable

def measurer[T: int](items: Container[T]) -> Callable[[T], int]:
    return lambda value: value.bit_length()

class Anything:
    def has(self, x: object, /) -> bool:
        return True

def g(anything: Anything):
    # error: [invalid-argument-type]
    measurer(anything)("a")
```

a key bounds the type variable from above, so the class's other members still decide it: a
collection whose `__contains__` takes `object` solves to what it iterates, and a sink that takes
`object` takes a list of ints

```py
from collections.abc import Collection, Iterator

class Bag:
    def __len__(self) -> int:
        return 0

    def __iter__(self) -> Iterator[int]:
        return iter(())

    def __contains__(self, x: object, /) -> bool:
        return False

def first[T](items: Collection[T]) -> T:
    raise NotImplementedError

class Sink[T](Protocol):
    def has(self, x: Overlapping[T], /) -> bool: ...
    def add(self, x: T, /) -> None: ...

class Bin[Element]:
    def has(self, x: Overlapping[Element], /) -> bool:
        return True

    def add(self, x: Element, /) -> None: ...

def fill[T](sink: Sink[T], items: list[T]) -> None: ...
def m(bag: Bag, bin: Bin[object], ints: list[int]):
    reveal_type(first(bag))  # revealed: int
    fill(bin, ints)  # ok
```

a method taking `Overlapping[str]` has a body that sees `str`, so it can't stand in for `has`, whose
body sees `object`

```py
class Strict:
    def has(self, x: Overlapping[str], /) -> bool:
        return True

def h(strict: Strict):
    # error: [invalid-argument-type]
    element(strict)
```
