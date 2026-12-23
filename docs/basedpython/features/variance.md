# variance

`in` and `out` declare the variance of a type parameter:

```by
class Source[out T]: ...
class Sink[in T]: ...
class Both[in out T]: ...
```

| declaration | variance      | meaning                                           |
| ----------- | ------------- | ------------------------------------------------- |
| `out T`     | covariant     | `Source[Dog]` can be assigned to `Source[Animal]` |
| `in T`      | contravariant | `Sink[Animal]` can be assigned to `Sink[Dog]`     |
| `in out T`  | invariant     | neither `Both` can be assigned to the other       |
| `T`         | inferred      | depends on how the class uses `T`                 |

```by
class Bare[T]:
    def get(self) -> T: ...

class Pinned[in out T]:
    def get(self) -> T: ...

def f(a: Bare[int], b: Pinned[int]):
    c: Bare[object] = a    # ok, inferred as covariant
    d: Pinned[object] = b  # error
```

## an unused type parameter is bivariant

when a class does not use its type parameter, the type argument makes no difference:

```by
class A[T]:
    x: int = 1

def f(a: A[int]):
    b: A[str] = a  # ok
```

the typing specification makes this parameter covariant. to do the same, turn off
`bivariant-unused-type-parameters`:

```toml
[tool.basedpython.analysis]
bivariant-unused-type-parameters = false
```

the setting of the module that declares the class is used

## the declaration has to match the usage

the type of a parameter is an input, and a return type is an output. an `out T` can only be used in an output, and an
`in T` can only be used in an input. a mutable attribute is both:

```by
class A[out T]:
    def set(self, value: T): ...  # error: [invalid-generic-class]

class B[out T]:  # error: [invalid-generic-class]
    x: T
```

the parameters of a constructor are not checked

an `out T` can be used in an input when the member is [private](safe-variance.md), or when the type is
[`Overlapping[T]`](overlapping.md)

a type alias is checked against its value:

```by
type Alias[out T] = list[T]  # error: [invalid-variance-declaration]
```

a function, a method or a `type def` cannot declare a variance:

```by
def f[out T](t: T): ...  # error: [invalid-variance-declaration]
```

## use-site variance

`in` and `out` can be used on a type argument, to change the variance for one annotation:

```by
def read(data: list[out int]):
    reveal_type(data[0])  # int
    data[0] = 1           # error

def write(data: list[in int]):
    data[0] = 1           # ok
    reveal_type(data[0])  # object

def f(a: list[bool], b: list[object]):
    read(a)
    write(b)
```

- `list[out int]` accepts a list of any subtype of `int`. it can be read as `int`, and not written to
- `list[in int]` accepts a list of any supertype of `int`. an `int` can be written to it, and it is read as `object`
- `list[in out int]` is the same as `list[int]`

each type argument has its own variance:

```by
def f(m: dict[str, out int]):
    reveal_type(m["a"])  # int
    m["a"] = 1           # error

def g(m: dict[str, in int]):
    m["a"] = 1           # ok
```

when the type parameter is already declared as `in` or `out`, using the same one has no effect

a [parametric type test](types-at-runtime.md#type-tests) uses the variance too, so `a is A[out int]` is true for an `A[bool]`

## transpilation

for python 3.12 and above, the keywords are removed, and the variance is recorded with a decorator for the type tests:

```python
@_by_variance(1)
class Source[T]: ...
@_by_variance(2)
class Sink[T]: ...
@_by_variance(0)
class Both[T]: ...
```

for older versions a `TypeVar` is used, with its `covariant` or `contravariant` argument:

```python
_T = TypeVar("_T", covariant=True)
@_by_variance(1)
class Source(Generic[_T]): ...
```

a keyword on a type argument is removed, so `list[out int]` becomes `list[int]`

## inlay hints

the editor shows the inferred variance of a type parameter that does not declare one:

```by
class Source[⟨out ⟩T]:
    def get(self) -> T: ...

type Alias[⟨in out ⟩T] = list[T]
```

there is no hint for a bivariant type parameter. in a `.py` file the hint is shown, but it cannot be inserted
