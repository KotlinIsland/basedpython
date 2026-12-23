# `TypedDict` and `Self` in type parameters

`TypedDict` can be the bound of a type parameter, and `Self` can be a bound or a default:

```python
def f[T: TypedDict](x: T) -> T: ...

class Node:
    def link[T: Self](self, other: T) -> T: ...

class Ctx[T = Self]:
    def __enter__(self) -> T: ...
```

this works in `.py` and `.by` files

## `TypedDict` as a bound

`T: TypedDict` accepts any `TypedDict`:

```python
class Movie(TypedDict):
    name: str

class Book(TypedDict):
    title: str
    pages: int

def f[T: TypedDict](x: T) -> T:
    return x

reveal_type(f(Movie(name="a")))           # Movie
reveal_type(f(Book(title="b", pages=1)))  # Book

f(1)              # error: `Literal[1]` does not satisfy upper bound `TypedDict`
f({"name": "a"})  # error: `dict[str, str]` does not satisfy upper bound `TypedDict`
```

it can be used for generic classes, `type[T]` and `TypeVar("T", bound=TypedDict)` too

anywhere else `TypedDict` is not a type. it cannot be the annotation of a parameter, or one of the constraints of a
type parameter (`invalid-type-form`)

### `**kwargs`

`**kwargs: Unpack[T]` accepts the fields of the `TypedDict` as keyword arguments:

```python
class Thing(TypedDict):
    name: str
    count: int

class A[ExtraArgs: TypedDict]:
    def do_it(self, **extra: Unpack[ExtraArgs]): ...

a: A[Thing] = A()
a.do_it(name="x", count=1)
a.do_it(name=1, count=1)  # error: expected `str`, found `Literal[1]`
a.do_it(name="x")         # error: no argument provided for `count`
```

for a type parameter of the function itself, the `TypedDict` is made from the arguments:

```python
def g[T: TypedDict](**kw: Unpack[T]) -> T: ...

reveal_type(g(name="a"))  # <TypedDict with items 'name'>
```

in that case no other parameter can use `T`:

```python
def f[T: TypedDict](proto: T, **kw: Unpack[T]) -> T: ...  # error: must be a TypedDict, not `T@f`
```

see also [keyword-variadic packs](keyword-variadic.md)

## `Self` as a bound

a type parameter of a method can be bounded by `Self`, which is the type of the receiver:

```python
class Node:
    def link[T: Self](self, other: T) -> T:
        return other

class Unrelated: ...

def f(node: Node):
    node.link(Unrelated())  # error: `Unrelated` does not satisfy upper bound `Node`
```

a type parameter of a class cannot be bounded by `Self` (`invalid-type-form`)

## `Self` as a default

when a type parameter of a class defaults to `Self`, it is the type that the member is used on, including for
subclasses:

```python
class Ctx[T = Self]:
    def __enter__(self) -> T: ...
    def __exit__(self, *args: object): ...

class Sub(Ctx): ...
class SubSub(Sub): ...

with Sub() as x:
    reveal_type(x)  # Sub

with SubSub() as y:
    reveal_type(y)  # SubSub
```

a type argument replaces the default, so for a subclass of `Ctx[int]` the value is an `int`
