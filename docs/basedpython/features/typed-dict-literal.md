# typed dict literals

a dict in a type position is a `TypedDict`:

```by
def get_user() -> {"name": str, "age": int}:
    return {"name": "a", "age": 1}
```

the order of the keys does not matter. `{"a": int, "b": str}` and `{"b": str, "a": int}` are the same type

every key has to be a valid python identifier, and not a keyword

## extra items

other keys are an error, unless the type has a `**: T` entry. then they have to be a `T`:

```by
a: {"key": int} = {"key": 1, "z": "a"}           # error: unknown key "z"
b: {"key": int, **: str} = {"key": 1, "z": "a"}  # ok
```

## nesting

```by
user: {"name": str, "address": {"city": str, "zip": str}} = {
    "name": "a",
    "address": {"city": "b", "zip": "c"},
}
```

## type parameters

a field can use the type parameters of the class or function that it is written in:

```by
class B[T]:
    def get(self) -> {"a": T}: ...

def f(b: B[int]):
    reveal_type(b.get())  # {"a": int}
```

`{**Kwargs}` adds the fields of a [keyword-variadic pack](keyword-variadic.md)

## display

the type is displayed in the same syntax, with the keys sorted:

```by
def f(x: {"name": str, "age": int}):
    reveal_type(x)  # {"age": int, "name": str}
```

## transpilation

each type becomes a `TypedDict` class at the top of the module:

```python
class _TypedDict_cd700e75(TypedDict, closed=True):
    age: "int"
    name: "str"
```

a type with `**: T` has `extra_items="T"` in place of `closed=True`, and one with `{**Kwargs}` has
`extra_items="object"`

`closed` and `extra_items` are from [PEP 728](https://peps.python.org/pep-0728/), and python has them from 3.15. they
work on older versions too, without `typing_extensions` being installed. `typing.is_typeddict` and
`typing.get_type_hints` accept the classes, and `__closed__`, `__extra_items__`, `__readonly_keys__` and
`__mutable_keys__` are set. `__extra_items__` is not defined on a closed class before 3.15

a dict that is not in a type position is not changed
