# frozen container displays

where a `frozenset` or a `frozendict` is expected, a `{…}` display creates one:

```by
b: frozenset[int] = {1, 2}
```

transpiles to:

```python
b: frozenset[int] = frozenset({1, 2})
```

`frozendict` works the same way. it needs python 3.15:

```by
a: frozendict[str, int] = {"x": 1}
```

transpiles to:

```python
a: frozendict[str, int] = frozendict({"x": 1})
```

## empty sets

`{}` is an empty set where a set is expected:

```by
d: set[int] = {}
e: frozenset[int] = {}
```

transpiles to:

```python
d: set[int] = set()
e: frozenset[int] = frozenset()
```

everywhere else `{}` is an empty dict, as in python

## where it applies

the conversion applies to an argument, a `return`, an annotated assignment and an element of
another display:

```by
def takes(fs: frozenset[str]): ...

takes({"a"})

def gives() -> frozenset[int]:
    return {1, 2}

nested: list[frozenset[int]] = [{1}, {2}]
```

only a display written in that position is converted. a variable that holds a `set`, or a set
comprehension, is not:

```by
t = {1, 2}
b: frozenset[int] = t  # error: `set[int]` is not assignable to `frozenset[int]`
```

to convert those, call `frozenset(t)`

this is the [`__of__`](conversions.md#__of__) conversion, which an
[extension](conversions.md#conversions-from-an-extension) can define for other types too

## elements that need a conversion

only one conversion is applied, so the elements of a display that becomes frozen are not
converted themselves:

```by
class Meters:
    init(value: float)

    @classmethod
    def __of__(cls, value: int) -> Self:
        return cls(float(value))

lengths: list[Meters] = [1, 2]      # ok, only the elements are converted
frozen: frozenset[Meters] = {1, 2}  # error: `set[int]` is not assignable to `frozenset[Meters]`
```

convert the elements explicitly:

```by
frozen: frozenset[Meters] = frozenset({Meters.__of__(1), Meters.__of__(2)})
```

the same goes for one frozen display directly inside another:

```by
ok: list[frozenset[int]] = [{1}]
no: frozendict[str, frozenset[int]] = {"a": {1}}  # error: [invalid-assignment]
yes: frozendict[str, frozenset[int]] = {"a": frozenset({1})}
```
