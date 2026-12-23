# tuple type literals

a tuple type can be written as a tuple of types:

```by
point: (int, int)
record: (int, str, bytes)
nested: (int, (str, bytes))
maybe: (int, str) | None
one: (int,)

def origin() -> (int, int):
    return (0, 0)
```

transpiles to:

```python
point: tuple[int, int]
record: tuple[int, str, bytes]
nested: tuple[int, tuple[str, bytes]]
maybe: tuple[int, str] | None
one: tuple[int]

def origin() -> tuple[int, int]:
    return (0, 0)
```

a tuple of one element needs a trailing comma, because `(int)` is the same as `int`

`(*: int)` is a tuple of any number of `int`s, and `(str, *: int)` is a `str` followed by any number
of `int`s

when an element has a name, as in `(x: int, y: int)`, the type is an
[anonymous named tuple](anonymous-named-tuple.md)

## unpacking

`*` includes the elements of another tuple type:

```by
type Pair = (int, str)
type Triple = (bool, *Pair)  # (bool, int, str)
type Same = (*Pair)          # (int, str)
```

`*: *Pair` means the same as `*Pair`, as it does for [callable types](callable.md#variadic-args).
`*: Pair` is any number of `Pair`s

## several runs

a tuple holds any number of runs, each where it is written, so joining two tuples
keeps the order of what they hold:

```by
def f(numbers: (*: int), names: (*: str)):
    both = numbers + names  # (*: int, *: str)
```

a value is assignable where its elements can be shared out between the runs in
order. `(1, 2, "a")` is a `(*: int, *: str)`, and `("a", 1)` is not. a function
joins two packs the same way:

```by
def concat[*A, *B](a: (*A), b: (*B)) -> (*A, *B):
    return (*a, *b)
```

python's typing spec allows a tuple one run at most, so a python type checker
reports the lowered `tuple[*tuple[int, ...], *tuple[str, ...]]`

## repetition

a tuple type multiplied by `int` is the tuple repeated any number of times, including none. it is
also the type of a tuple value multiplied by an `int`:

```by
def pairs(n: int) -> (int, str) * int:
    return (1, "a") * n

def first_pair(n: int) -> (int, str)?:
    items = (1, "a") * n
    if not items:
        return None
    return items[0], items[1]
```

it can be unpacked into a longer tuple:

```by
framed: (bytes, *(int, str) * int, bytes)
```

- a tuple has to be a whole number of repetitions, so `(1, "a", 2)` is not a `(int, str) * int`
- every `(int, str, int, str) * int` is an `(int, str) * int`, but not the other way around
- `(int,) * int` is the same as `(*: int)`

python cannot express the order of the elements, so the output only has their types:

```python
def pairs(n: int) -> tuple[int | str, ...]:
    return (1, "a") * n
```

## generator expressions

a tuple made from a generator expression has a known length when the length of what it iterates is
known:

```by
names = tuple(str(x) for x in (1, 2, 3))  # (str, str, str)
a, b, c = (str(x) for x in (1, 2, 3))
```

with several `for` clauses, the lengths are multiplied. an `if` makes the length unknown

the length is also unknown once the generator has been assigned to a variable or passed to a call,
because some of its elements may have been used:

```by
g = (str(x) for x in (1, 2, 3))
first = next(g)
rest = tuple(g)  # (*: str)
```
