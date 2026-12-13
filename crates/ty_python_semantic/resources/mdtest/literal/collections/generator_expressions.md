# Generator expressions

## Basic

We infer specialized `GeneratorType` instance types for generator expressions:

```py
# revealed: GeneratorType[LiteralRange[0, 10], None, None]
reveal_type(x for x in range(10))

# revealed: GeneratorType[tuple[LiteralRange[0, 3], str], None, None]
reveal_type((x, str(y)) for x in range(3) for y in range(3))
```

## PEP 798 unpacking generator expressions

```toml
[environment]
python-version = "3.15"
```

```py
list_of_lists: list[list[int]] = [[1], [2, 3]]
not_iterables: list[int] = [1, 2]

# revealed: GeneratorType[int, None, None]
reveal_type(*xs for xs in list_of_lists)

(*value for value in not_iterables)  # error: [not-iterable] "Object of type `int` is not iterable"
```

When used in a loop, the yielded type can be inferred:

```py
squares = (x**2 for x in range(10))

for s in squares:
    reveal_type(s)  # revealed: int
```

`GeneratorType` is covariant in its yielded type, so it can be used where a wider yielded type is
expected:

```py
from typing import Iterator

def process_numbers(x: Iterator[float]): ...

numbers = (x for x in range(10))
reveal_type(numbers)  # revealed: GeneratorType[LiteralRange[0, 10], None, None]
process_numbers(numbers)
```

## Known number of items

A generator expression whose `for` clauses iterate things of known length yields a known number of
items, each of the generator's yielded type. Whatever iterates the generator sees them.

### Fixed-length iterables

```py
reveal_type(tuple(str(x) for x in (1, 2, 3)))  # revealed: tuple[str, str, str]
reveal_type(tuple(x for x in (1, "a")))  # revealed: tuple[Literal[1, "a"], Literal[1, "a"]]
reveal_type(tuple(x for x in ()))  # revealed: tuple[()]
reveal_type((*(str(x) for x in (1, 2)),))  # revealed: tuple[str, str]

a, b, c = (str(x) for x in (1, 2, 3))  # ok
d, e = (str(x) for x in (1, 2, 3))  # error: [invalid-assignment] "Too many values to unpack: Expected 2"

def two(a: int, b: int) -> None: ...

two(*(int(x) for x in (1, 2)))  # ok
two(*(int(x) for x in (1, 2, 3)))  # error: [too-many-positional-arguments]
```

### Nested clauses

Each `for` clause runs once for every item of the clauses before it:

```py
# revealed: tuple[str, str, str, str, str, str]
reveal_type(tuple(str(x * y) for x in (1, 2) for y in (10, 20, 30)))

reveal_type(tuple(x for x in (1, 2) for _ in ()))  # revealed: tuple[()]
```

Past 128 items, the generator is left as one of unknown length:

```py
reveal_type(tuple(x for x in (1,) * 16 for _ in (1,) * 16))  # revealed: tuple[Literal[1], ...]
```

### Variable-length iterables and filters

A variable-length iterable gives the generator a minimum number of items, and a clause with an `if`
can drop any of them, so only a filter over nothing has a known number:

```py
def _(at_least_one: tuple[int, *tuple[int, ...]], any_length: tuple[int, ...]):
    reveal_type(tuple(x for x in at_least_one))  # revealed: tuple[int, *tuple[int, ...]]
    reveal_type(tuple(x for x in any_length))  # revealed: tuple[int, ...]
    reveal_type(tuple(x for x in (1, 2) if x))  # revealed: tuple[Literal[1, 2], ...]
    reveal_type(tuple(x for x in () if x))  # revealed: tuple[()]
```

### Unpacking in the yielded element

```toml
[environment]
python-version = "3.15"
```

A starred element yields each of its own items:

```py
def _(pairs: tuple[tuple[int, int], tuple[int, int]]):
    reveal_type(tuple(*pair for pair in pairs))  # revealed: tuple[int, int, int, int]
```

### Unions

Each generator in a union yields its own items, and one whose items are unknown leaves the union's
unknown:

```py
from types import GeneratorType

def _(flag: bool, plain: GeneratorType[int, None, None]):
    # revealed: tuple[int] | tuple[int, int]
    reveal_type(tuple((int(x) for x in (1,)) if flag else (int(x) for x in (1, 2))))

    # revealed: tuple[int, ...]
    reveal_type(tuple((int(x) for x in (1,)) if flag else plain))
```

A union never lets one generator's items stand for another value, even one of a narrower type, or
one held in a tuple:

```py
from types import GeneratorType
from typing import NewType, TypeVar

Numbers = NewType("Numbers", GeneratorType[int, None, None])
G = TypeVar("G", bound=GeneratorType[int, None, None])

def _(flag: bool, numbers: Numbers, g: G):
    # revealed: tuple[int, ...]
    reveal_type(tuple(numbers if flag else (int(x) for x in (1, 2))))

    # revealed: tuple[int, ...]
    reveal_type(tuple(g if flag else (int(x) for x in (1, 2))))

    # error: [invalid-assignment] "Not enough values to unpack: Expected 2"
    ((a, b),) = ((int(x) for x in (1, 2)),) if flag else ((int(x) for x in (1,)),)
```

### Still a generator of the same type

The number of items only refines iteration. Everywhere else the generator is an ordinary instance of
its type:

```py
from types import GeneratorType
from typing_extensions import assert_type

assert_type((str(x) for x in (1, 2, 3)), GeneratorType[str, None, None])  # ok
```

### A generator that may have been advanced

Advancing a generator removes items from it, so the number of items is only known for a generator
nothing has had the chance to advance. Once a generator is bound to a name, or is handed to a call
that may give it back, its items are no longer known:

```py
from typing import TypeVar

T = TypeVar("T")

def identity(value: T) -> T:
    return value

g = (str(x) for x in (1, 2, 3))
first = next(g)
reveal_type(tuple(g))  # revealed: tuple[str, ...]

reveal_type(tuple(identity(str(x) for x in (1, 2, 3))))  # revealed: tuple[str, ...]
reveal_type(tuple(walrus := (str(x) for x in (1, 2, 3))))  # revealed: tuple[str, ...]
```

An operator is a call too. Repeating a tuple repeats the generator in it, which the first unpacking
then exhausts:

```py
# error: [refutable-unpacking]
# error: [refutable-unpacking]
(a, b), (c, d) = ((str(x) for x in (1, 2)),) * 2
```

The same holds for an attribute assigned in a method:

```py
class Numbers:
    def __init__(self) -> None:
        self.items = (str(x) for x in (1, 2, 3))

numbers = Numbers()
reveal_type(tuple(numbers.items))  # revealed: tuple[str, ...]
```

A parameter default is a single generator shared by every call:

```py
def from_default(g=(str(x) for x in (1, 2))):
    reveal_type(tuple(g))  # revealed: tuple[str, ...]

from_lambda = lambda g=(str(x) for x in (1, 2)): tuple(g)
reveal_type(from_lambda())  # revealed: tuple[str, ...]
```

A function that returns a generator expression makes a new generator on each call, but its inferred
return type is the generator's type, so that it agrees with an override that annotates it:

```py
from types import GeneratorType

class Base:
    def numbers(self):
        return (str(x) for x in (1, 2, 3))

class Derived(Base):
    def numbers(self) -> GeneratorType[str, None, None]:  # ok
        return (str(x) for x in range(3))

reveal_type(tuple(Base().numbers()))  # revealed: tuple[str, ...]
```

### A variable the generator rebinds

A `:=` in a generator expression binds in the enclosing scope, so a later clause iterates the new
value on every pass of the clause before it but the first. Its number of items is known only when
both values have the same length:

```py
t = (1, 2, 3)
# revealed: tuple[tuple[()], ...]
reveal_type(tuple((t := ()) for x in (1, 2) for y in t))

u = (1, 2)
# revealed: tuple[tuple[Literal[0], Literal[0]], tuple[Literal[0], Literal[0]], tuple[Literal[0], Literal[0]], tuple[Literal[0], Literal[0]]]
reveal_type(tuple((u := (0, 0)) for x in (1, 2) for y in u))
```

### `typeof`

`typeof` describes a place, so it doesn't include the items:

```by
let g: typeof (x for x in (1, 2, 3)) = (x for x in (1, 2, 3))
reveal_type(tuple(g))  # revealed: final (*: 1 | 2 | 3)
```

## Async generators

For async generator expressions, we infer specialized `AsyncGeneratorType` instance types:

```py
import asyncio
from typing import AsyncGenerator

async def slow_numbers() -> AsyncGenerator[int, None]:
    current = 0
    while True:
        await asyncio.sleep(1)
        yield current
        current += 1

async def main() -> None:
    slow_squares = (x**2 async for x in slow_numbers())

    reveal_type(slow_squares)  # revealed: AsyncGeneratorType[int, None]

    async for s in slow_squares:
        reveal_type(s)  # revealed: int
        print(s)

asyncio.run(main())
```

An `await` expression in the generator expression's implicit scope also makes it asynchronous:

```py
async def is_even(value: int) -> bool:
    return value % 2 == 0

async def filter_values() -> None:
    values: list[int] = [1, 2, 3]
    generator = (value for value in values if await is_even(value))
    reveal_type(generator)  # revealed: AsyncGeneratorType[int, None]
    await anext(generator, None)
```

This includes `await` expressions in the yielded element and in the iterable of any `for` clause
after the first:

```py
async def get_values(value: int = 0) -> list[int]:
    return [value]

async def get_value(value: int) -> int:
    return value

async def await_locations() -> None:
    reveal_type([await get_value(x)] for x in [1])  # revealed: AsyncGeneratorType[list[int], None]
    reveal_type(y for x in [1] for y in await get_values(x))  # revealed: AsyncGeneratorType[int, None]
```

The iterable in the first `for` clause is evaluated in the enclosing scope, so an `await` there does
not make the generator expression asynchronous. The same rule means that the first iterable of a
nested generator expression can make the outer generator asynchronous:

```py
async def first_iterable() -> None:
    reveal_type(x for x in await get_values())  # revealed: GeneratorType[int, None, None]
    outer = ((y for y in await get_values()) for _ in [1])
    reveal_type(outer)  # revealed: AsyncGeneratorType[GeneratorType[int, None, None], None]
```

An asynchronous nested generator expression does not make the outer generator asynchronous, but an
asynchronous nested container comprehension does:

```py
from collections.abc import AsyncIterator

async def async_values() -> AsyncIterator[int]:
    yield 1

async def nested_comprehensions() -> None:
    nested_generator = ((await get_value(x) for x in [1]) for _ in [1])
    reveal_type(nested_generator)  # revealed: GeneratorType[AsyncGeneratorType[int, None], None, None]
    reveal_type([x async for x in async_values()] for _ in [1])  # revealed: AsyncGeneratorType[list[int], None]
    reveal_type({x async for x in async_values()} for _ in [1])  # revealed: AsyncGeneratorType[set[int], None]
    reveal_type({x: x async for x in async_values()} for _ in [1])  # revealed: AsyncGeneratorType[dict[int, int], None]
```
